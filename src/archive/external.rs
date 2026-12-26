//! External command-line packer profiles and verified publication.

use super::{AddItem, ArchiveIndex, Encryption, Format, PackSettings};
use crate::{archive_edit::Stamp, ini::Ini, safe_output};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Profiles {
    pub seven_zip: String,
    pub prefer_external_zip: bool,
    pub rar: String,
    pub arj: String,
    pub lha: String,
}

impl Profiles {
    const SECTION: &str = "ExternalPackers";

    pub fn read(ini: &Ini) -> Self {
        let value = |key| ini.get_or(Self::SECTION, key, "").to_string();
        Self {
            seven_zip: value("SevenZip"),
            prefer_external_zip: ini.get_bool(Self::SECTION, "PreferExternalZip", false),
            rar: value("Rar"),
            arj: value("Arj"),
            lha: value("Lha"),
        }
    }

    pub fn write(&self, ini: &mut Ini) {
        ini.set(
            Self::SECTION,
            "PreferExternalZip",
            u8::from(self.prefer_external_zip),
        );
        for (key, value) in [
            ("SevenZip", &self.seven_zip),
            ("Rar", &self.rar),
            ("Arj", &self.arj),
            ("Lha", &self.lha),
        ] {
            ini.set(Self::SECTION, key, value);
        }
    }

    pub fn reader_override(&self) -> Option<PathBuf> {
        let value = self.seven_zip.trim().trim_matches('"');
        (!value.is_empty()).then(|| PathBuf::from(crate::vfs::expand_env(value)))
    }

    fn for_format(&self, format: Format) -> Option<(Tool, &str, Option<&'static str>)> {
        match format {
            Format::Zip | Format::SevenZ => {
                Some((Tool::SevenZip, &self.seven_zip, Some("7-Zip/7z.exe")))
            }
            Format::Rar => Some((Tool::Rar, &self.rar, Some("WinRAR/Rar.exe"))),
            Format::Legacy("ARJ") => Some((Tool::Arj, &self.arj, None)),
            Format::Legacy("LZH") => Some((Tool::Lha, &self.lha, None)),
            _ => None,
        }
    }

    pub fn program(&self, format: Format) -> io::Result<Program> {
        let (tool, configured, installed) =
            self.for_format(format).ok_or(io::ErrorKind::Unsupported)?;
        let path = if configured.trim().is_empty() {
            std::env::var_os("ProgramFiles")
                .zip(installed)
                .map(|(root, app)| PathBuf::from(root).join(app))
                .unwrap_or_default()
        } else {
            PathBuf::from(crate::vfs::expand_env(configured.trim().trim_matches('"')))
        };
        if !path.is_absolute()
            || !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
            || !path.is_file()
        {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "Choose an installed {} executable in Options > Archive tools.",
                    tool.label()
                ),
            ));
        }
        Ok(Program {
            tool,
            path: path.canonicalize()?,
            reader: self.reader_override(),
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    SevenZip,
    Rar,
    Arj,
    Lha,
}

impl Tool {
    fn label(self) -> &'static str {
        match self {
            Self::SevenZip => "7-Zip",
            Self::Rar => "RAR",
            Self::Arj => "ARJ",
            Self::Lha => "LHA",
        }
    }
}

pub(crate) struct Program {
    tool: Tool,
    path: PathBuf,
    reader: Option<PathBuf>,
}

impl Program {
    fn run(
        &self,
        format: Format,
        parent: &Path,
        staged: &Path,
        settings: &PackSettings,
        cancel: &AtomicBool,
    ) -> io::Result<()> {
        let password =
            (settings.encryption != Encryption::None).then_some(settings.password.0.as_str());
        let command = || {
            let mut command = Command::new(&self.path);
            command
                .creation_flags(CREATE_NO_WINDOW.0)
                .current_dir(parent)
                .stdin(if password.is_some() {
                    Stdio::piped()
                } else {
                    Stdio::null()
                })
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            command
        };
        let mut packing = command();
        match self.tool {
            Tool::SevenZip => {
                let kind = if format == Format::Zip {
                    "-tzip"
                } else {
                    "-t7z"
                };
                packing
                    .args(["a", kind, "-y", "-spd"])
                    .arg(format!("-mx={}", settings.level.min(9)));
                if password.is_some() {
                    packing.arg("-p");
                    if format == Format::Zip {
                        packing.arg(match settings.encryption {
                            Encryption::Aes128 => "-mem=AES128",
                            Encryption::Aes192 => "-mem=AES192",
                            _ => "-mem=AES256",
                        });
                    } else if settings.encrypt_headers {
                        packing.arg("-mhe=on");
                    }
                }
                packing.arg("--").arg(staged).arg(".");
            }
            Tool::Rar => {
                packing.args(["a", "-cfg-", "-r", "-inul", "-o+"]);
                if password.is_some() {
                    packing.arg(if settings.encrypt_headers {
                        "-hp"
                    } else {
                        "-p"
                    });
                }
                packing.arg("--").arg(staged).arg("*");
            }
            Tool::Arj => {
                let relative = Path::new("..").join(staged.file_name().unwrap());
                packing.args(["a", "-r", "-y"]).arg(relative).arg("*.*");
            }
            Tool::Lha => {
                let relative = Path::new("..").join(staged.file_name().unwrap());
                packing.args(["aq2", "--"]).arg(&relative);
                let mut units = 0;
                for entry in parent.read_dir()? {
                    let name = entry?.file_name();
                    let len = name.encode_wide().count() + 4;
                    if units + len > 16_384 {
                        self.run_command(&mut packing, cancel, None)?;
                        packing = command();
                        packing.args(["aq2", "--"]).arg(&relative);
                        units = 0;
                    }
                    packing.arg(name);
                    units += len;
                }
            }
        }
        self.run_command(&mut packing, cancel, password)
    }

    fn run_command(
        &self,
        command: &mut Command,
        cancel: &AtomicBool,
        password: Option<&str>,
    ) -> io::Result<()> {
        running(cancel)?;
        let mut child = command.spawn()?;
        if let Some(password) = password {
            let mut input = child
                .stdin
                .take()
                .expect("piped input for the packer password");
            let sent = writeln!(input, "{password}");
            drop(input);
            if let Err(error) = sent {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        }
        loop {
            if let Err(error) = running(cancel) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
            if let Some(status) = child.try_wait()? {
                if status.success() {
                    return Ok(());
                }
                return Err(io::Error::other(format!(
                    "{} could not write the staged archive ({status}).",
                    self.tool.label()
                )));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

#[derive(PartialEq, Eq)]
enum Member {
    Folder,
    File(blake3::Hash),
}

fn fingerprint(reader: &mut dyn Read, cancel: &AtomicBool) -> io::Result<blake3::Hash> {
    let mut hash = blake3::Hasher::new();
    let mut buffer = [0; 65536];
    loop {
        running(cancel)?;
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            return Ok(hash.finalize());
        }
        hash.update(&buffer[..read]);
    }
}

fn snapshot(
    index: &ArchiveIndex,
    manifest: &mut HashMap<String, Member>,
    cancel: &AtomicBool,
) -> io::Result<()> {
    super::validate_tree(index.items.iter().map(|e| (e.path.as_str(), e.is_dir)))?;
    for item in index.items.iter().filter(|item| item.is_dir) {
        manifest.insert(item.path.clone(), Member::Folder);
    }
    super::for_each_entry(
        index,
        &|_| true,
        &mut |item, reader| {
            manifest.insert(
                item.path.clone(),
                Member::File(fingerprint(reader, cancel)?),
            );
            Ok(true)
        },
        cancel,
    )?;
    if index
        .items
        .iter()
        .any(|item| !manifest.contains_key(&item.path))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The archive could not be fully verified.",
        ));
    }
    Ok(())
}

fn check_encrypted(index: &ArchiveIndex, password: &crate::remote::Secret) -> io::Result<()> {
    let files = index
        .items
        .iter()
        .filter(|item| !item.is_dir && item.size != 0);
    if files.clone().next().is_none() {
        return Err(io::Error::other(
            "Select a nonempty file to verify archive encryption.",
        ));
    }
    let encrypted = match index.format {
        Format::Zip => {
            let mut reader = super::open_archive(&index.path)?;
            let mut protected = true;
            for item in files {
                protected &= reader
                    .by_index_raw(item.index)
                    .map_err(super::other)?
                    .encrypted();
            }
            protected
        }
        Format::SevenZ => {
            let archive =
                sevenz_rust2::Archive::open_with_password(&index.path, &password.0.as_str().into())
                    .map_err(super::other)?;
            files.into_iter().all(|item| {
                archive
                    .stream_map
                    .file_block_index
                    .get(item.index)
                    .and_then(|block| *block)
                    .is_some_and(|block| {
                        archive.blocks[block].coders.iter().any(|coder| {
                            coder.encoder_method_id()
                                == sevenz_rust2::EncoderMethod::ID_AES256_SHA256
                        })
                    })
            })
        }
        Format::Rar => {
            let rar = super::rar_archive(&index.path, Some(password));
            let listing = rar.open_for_listing().map_err(super::other)?;
            let mut protected = true;
            for entry in listing {
                let entry = entry.map_err(super::other)?;
                if entry.is_file() && entry.unpacked_size != 0 {
                    protected &= entry.is_encrypted();
                }
            }
            protected
        }
        _ => false,
    };
    if encrypted {
        Ok(())
    } else {
        Err(io::Error::other(
            "The packer did not encrypt all archive contents.",
        ))
    }
}

fn running(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(io::ErrorKind::Interrupted.into())
    } else {
        Ok(())
    }
}

pub(crate) fn update(
    program: &Program,
    archive: &Path,
    entries: &[AddItem],
    expected: Option<Stamp>,
    settings: &PackSettings,
    cancel: &AtomicBool,
) -> io::Result<()> {
    update_checked(
        program,
        archive,
        entries,
        expected,
        settings,
        cancel,
        || Ok(()),
    )
}

pub(super) fn update_checked(
    program: &Program,
    archive: &Path,
    entries: &[AddItem],
    expected: Option<Stamp>,
    settings: &PackSettings,
    cancel: &AtomicBool,
    check_destination: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    running(cancel)?;
    let archive = std::path::absolute(archive)?;
    let format = super::format_of(&archive.to_string_lossy()).ok_or(io::ErrorKind::Unsupported)?;
    let password = if settings.encryption != Encryption::None {
        if expected.is_some() {
            return Err(io::Error::other(
                "Choose a new archive name when packing with a password.",
            ));
        }
        if !matches!(format, Format::Zip | Format::SevenZ | Format::Rar)
            || format != Format::Zip && settings.encryption != Encryption::Aes256
            || settings.password.0.is_empty()
            || settings.password.0.contains(['\r', '\n', '\0'])
        {
            return Err(io::Error::other(
                "Choose supported encryption and enter a single-line password.",
            ));
        }
        Some(settings.password.clone())
    } else {
        None
    };
    let parent = archive.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let target_matches = || -> io::Result<()> {
        match (archive.symlink_metadata(), expected) {
            (Err(error), None) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            (Ok(meta), Some(stamp))
                if meta.is_file()
                    && !safe_output::is_reparse(&meta)
                    && Stamp::read(&archive)? == stamp =>
            {
                Ok(())
            }
            (Err(error), _) => Err(error),
            _ => Err(io::Error::other(
                "The archive destination changed and was kept.",
            )),
        }
    };
    target_matches()?;
    super::validate_tree(
        entries
            .iter()
            .map(|item| (item.name.as_str(), item.source.is_dir())),
    )?;
    let stage = tempfile::Builder::new()
        .prefix("mc-ext-pack-")
        .tempdir_in(parent)?;
    let inputs = stage.path().join("input");
    fs::create_dir(&inputs)?;
    let extension = match format {
        Format::Zip => "zip",
        Format::SevenZ => "7z",
        Format::Rar => "rar",
        Format::Legacy("ARJ") => "arj",
        Format::Legacy("LZH") => "lzh",
        _ => return Err(io::ErrorKind::Unsupported.into()),
    };
    let output = stage.path().join("archive").with_extension(extension);
    let open = |password| {
        if matches!(format, Format::Legacy(_)) {
            ArchiveIndex::open_cli(&output, format, program.reader.as_deref())
        } else {
            ArchiveIndex::open_builtin(&output, format, password)
        }
    };
    let mut wanted = HashMap::new();
    if expected.is_some() {
        crate::ops::copy_file_with_progress(&archive, &output, cancel, false, true, |_| {})?;
        snapshot(&open(None)?, &mut wanted, cancel)?;
    }
    let mut newest = None;
    for item in entries {
        running(cancel)?;
        let destination =
            super::safe_join(&inputs, &item.name).ok_or(io::ErrorKind::InvalidInput)?;
        let meta = item.source.symlink_metadata()?;
        if safe_output::is_reparse(&meta) || !item.name.split('/').all(crate::vfs::valid_file_name)
        {
            return Err(io::Error::other(
                "The selected archive source is not an ordinary file or folder.",
            ));
        }
        let member = if meta.is_dir() {
            fs::create_dir_all(&destination)?;
            Member::Folder
        } else {
            fs::create_dir_all(destination.parent().unwrap())?;
            crate::ops::copy_file_with_progress(
                &item.source,
                &destination,
                cancel,
                false,
                true,
                |_| {},
            )?;
            newest = newest.max(meta.modified().ok());
            Member::File(fingerprint(&mut File::open(&item.source)?, cancel)?)
        };
        wanted.insert(item.name.clone(), member);
    }
    program.run(format, &inputs, &output, settings, cancel)?;
    if !output
        .symlink_metadata()
        .is_ok_and(|meta| meta.is_file() && !safe_output::is_reparse(&meta))
        || stage.path().read_dir()?.count() != 2
    {
        return Err(io::Error::other(
            "The packer must create exactly one ordinary archive.",
        ));
    }
    let index = open(password.clone())?;
    if let Some(password) = &password {
        check_encrypted(&index, password)?;
    }
    let mut actual = HashMap::new();
    snapshot(&index, &mut actual, cancel)?;
    // Formats can omit nonempty directories or materialize implicit parents.
    for entries in [&mut wanted, &mut actual] {
        let parents: std::collections::HashSet<_> = entries
            .keys()
            .flat_map(|name| {
                name.match_indices('/')
                    .map(|(pos, _)| name[..pos].to_owned())
            })
            .collect();
        entries.retain(|name, value| *value != Member::Folder || !parents.contains(name));
    }
    if wanted != actual {
        return Err(io::Error::other(
            "The external archive differs from the selected and retained files.",
        ));
    }
    let file = File::options().write(true).open(&output)?;
    if settings.newest_date
        && let Some(time) = newest
            .into_iter()
            .chain(
                index
                    .items
                    .iter()
                    .filter(|item| !item.is_dir)
                    .filter_map(|item| item.modified),
            )
            .max()
    {
        file.set_modified(time)?;
    }
    file.sync_all()?;
    drop(file);
    running(cancel)?;
    target_matches()?;
    check_destination()?;
    if expected.is_some() {
        safe_output::replace(&output, &archive)
    } else {
        safe_output::move_new(&output, &archive)
    }
}
