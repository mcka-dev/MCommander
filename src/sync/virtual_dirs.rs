use super::{CompareState, FileInfo, FileMap, Item, State, compare_dates_with, default_action};
use crate::archive::{ArchiveIndex, Format, safe_join};
use crate::archive_edit::Stamp;
use crate::mask::MaskSet;
use crate::ops::{Dest, OpKind, OpRequest, Source};
use crate::remote::{self, JobSession};
use crate::vfs::{self, Location};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(super) fn resolve(
    path: PathBuf,
    bindings: &[Option<Location>; 2],
    text: &str,
) -> Result<Location, String> {
    for location in bindings.iter().flatten() {
        match location {
            Location::Remote { conn, .. } if conn.params.protocol.is_ftp() => {
                if let Some(path) = text
                    .strip_prefix(&conn.url_prefix())
                    .filter(|path| path.starts_with('/'))
                    && !path.chars().any(char::is_control)
                {
                    return Ok(Location::Remote {
                        conn: conn.clone(),
                        path: remote::normalize(path, "/"),
                    });
                }
            }
            Location::Archive { .. } if location.display() == text => return Ok(location.clone()),
            _ => {}
        }
    }
    if text.contains("://") {
        return Err(
            "Open the FTP folder in a panel before loading this synchronization profile.".into(),
        );
    }
    if !path.is_dir()
        && let Some((archive, inner)) = vfs::split_archive_path(&path)
    {
        if crate::archive::format_of(&archive.to_string_lossy()) != Some(Format::Zip) {
            return Err("Only ZIP archives are supported for synchronization.".into());
        }
        return Ok(Location::Archive { archive, inner });
    }
    Ok(Location::fs(path))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct VirtualRoots {
    locations: [Location; 2],
    archive_stamp: Option<Stamp>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VirtualCopy {
    roots: VirtualRoots,
    from: usize,
    names: [String; 2],
    files: [Option<FileInfo>; 2],
}

impl VirtualRoots {
    pub(super) fn copy(&self, item: &Item, from: usize) -> VirtualCopy {
        VirtualCopy {
            roots: self.clone(),
            from,
            names: [&item.left_rel, &item.right_rel]
                .map(|name| name.as_ref().unwrap_or(&item.rel).clone()),
            files: [item.left, item.right],
        }
    }
}

impl VirtualCopy {
    pub(crate) fn size(&self) -> u64 {
        self.files[self.from].unwrap().0
    }

    pub(crate) fn archive_stamp(&self) -> Option<Stamp> {
        self.roots.archive_stamp
    }

    pub(crate) fn archive_target(&self) -> Option<&Path> {
        match &self.roots.locations[1 - self.from] {
            Location::Archive { archive, .. } => Some(archive),
            _ => None,
        }
    }

    pub(crate) fn request(&self, stamp: Option<Stamp>) -> Result<OpRequest, String> {
        for ((root, name), expected) in self.roots.locations.iter().zip(&self.names).zip(self.files)
        {
            let actual = stat(root, name, stamp)?;
            if actual != expected {
                return Err(format!(
                    "File changed since comparison: {}{name}",
                    root.display()
                ));
            }
        }
        let from = self.from;
        let to = 1 - from;
        let name = &self.names[to];
        let (parent, name) = name.rsplit_once('/').unwrap_or(("", name));
        let (size, modified) = self.files[from].unwrap();
        let source = match &self.roots.locations[from] {
            Location::Fs(root) => Source::Fs(safe_path(root, &self.names[from])?),
            Location::Archive { archive, inner } => Source::Archive {
                archive: archive.clone(),
                inner: append(inner, &self.names[from]),
                is_dir: false,
            },
            Location::Remote { conn, path } => Source::Remote {
                conn: conn.clone(),
                path: remote::join(path, &self.names[from]),
                is_dir: false,
                is_link: false,
                size,
                modified,
            },
            _ => unreachable!("unsupported synchronization location"),
        };
        let dest = match &self.roots.locations[to] {
            Location::Fs(root) => Dest::Dir(if parent.is_empty() {
                root.clone()
            } else {
                safe_path(root, parent)?
            }),
            Location::Archive { archive, inner } => Dest::Archive {
                archive: archive.clone(),
                inner: append(inner, parent),
            },
            Location::Remote { conn, path } => Dest::Remote {
                conn: conn.clone(),
                dir: if parent.is_empty() {
                    path.clone()
                } else {
                    remote::join(path, parent)
                },
            },
            _ => unreachable!("unsupported synchronization location"),
        };
        Ok(OpRequest {
            kind: OpKind::Copy,
            sources: vec![source],
            dest: Some(dest),
            mask: name.to_owned(),
        })
    }
}

fn append(dir: &str, name: &str) -> String {
    match (dir.is_empty(), name.is_empty()) {
        (true, _) => name.into(),
        (_, true) => dir.into(),
        _ => format!("{dir}/{name}"),
    }
}

fn safe_path(root: &Path, name: &str) -> Result<PathBuf, String> {
    safe_join(root, name)
        .ok_or_else(|| format!("Invalid or redirected path: {} / {name}", root.display()))
}

fn stat(root: &Location, relative: &str, stamp: Option<Stamp>) -> Result<Option<FileInfo>, String> {
    let io_message = |error: io::Error| format!("{}: {error}", root.display());
    let conflict = || {
        format!(
            "Path changed since comparison: {}{relative}",
            root.display()
        )
    };
    match root {
        Location::Fs(root) => match safe_path(root, relative)?.symlink_metadata() {
            Ok(meta) if meta.is_file() => Ok(Some((
                meta.len(),
                Some(meta.modified().map_err(io_message)?),
            ))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            _ => Err(conflict()),
        },
        Location::Archive { archive, inner } => {
            if Stamp::read(archive).map_err(io_message)? != stamp.ok_or_else(conflict)? {
                return Err(conflict());
            }
            let idx = ArchiveIndex::open(archive).map_err(io_message)?;
            let name = append(inner, relative);
            let mut matching = idx
                .items
                .iter()
                .filter(|item| item.path.to_lowercase() == name.to_lowercase());
            match matching.next() {
                None => Ok(None),
                Some(item) if !item.is_dir && item.path == name && matching.next().is_none() => {
                    Ok(Some((item.size, item.modified)))
                }
                _ => Err(conflict()),
            }
        }
        Location::Remote { conn, path } => {
            let mut session = JobSession::open(conn).map_err(io_message)?;
            let mut dir = path.clone();
            let mut parts = relative.split('/').peekable();
            while let Some(part) = parts.next() {
                let entries = session.call(|fs| fs.list(&dir)).map_err(io_message)?;
                let mut matching = entries
                    .iter()
                    .filter(|entry| entry.name.to_lowercase() == part.to_lowercase());
                let Some(entry) = matching.next() else {
                    return Ok(None);
                };
                if entry.is_link
                    || entry.name != part
                    || matching.next().is_some()
                    || entry.is_dir != parts.peek().is_some()
                {
                    return Err(conflict());
                }
                if !entry.is_dir {
                    return Ok(Some((entry.size, entry.modified)));
                }
                dir = remote::join(&dir, part);
            }
            Err(conflict())
        }
        _ => Err(conflict()),
    }
}

type DirectoryMap = BTreeMap<String, String>;
type Tree = (FileMap, DirectoryMap);

fn collect(
    root: &Location,
    subdirs: bool,
    mask: &MaskSet,
    state: &CompareState,
) -> Result<(Tree, Option<Stamp>, Duration), String> {
    let io_message = |error: io::Error| format!("{}: {error}", root.display());
    let mut stamp = None;
    let mut tolerance = Duration::from_secs(2);
    let mut tree = (FileMap::new(), DirectoryMap::new());
    let mut names = BTreeMap::new();
    let mut record = |name: String, is_dir, is_link, info: FileInfo| -> Result<bool, String> {
        state.check()?;
        if !name.split('/').all(vfs::valid_file_name) {
            return Err(format!("Unsupported synchronization name: {name}"));
        }
        let key = name.to_lowercase();
        if let Some(other) = names.insert(key.clone(), name.clone()) {
            return Err(format!(
                "Ambiguous names in {}: {other} and {name}",
                root.display()
            ));
        }
        let selected = if is_dir {
            subdirs
        } else {
            mask.matches(name.rsplit('/').next().unwrap(), false)
        };
        if !selected {
            return Ok(false);
        }
        if is_link {
            return Err(format!("Cannot synchronize a link: {name}"));
        }
        if is_dir {
            tree.1.insert(key, name);
        } else {
            tree.0.insert(key, (name, info.0, info.1));
        }
        Ok(true)
    };
    match root {
        Location::Fs(path) => {
            let (files, dirs) = super::collect(path, subdirs, mask, state)?;
            tree.0 = files
                .into_iter()
                .map(|(key, (name, size, date))| {
                    (
                        key.replace('\\', "/"),
                        (name.replace('\\', "/"), size, date),
                    )
                })
                .collect();
            tree.1 = dirs
                .into_iter()
                .map(|(key, name)| (key.replace('\\', "/"), name.replace('\\', "/")))
                .collect();
        }
        Location::Archive { archive, inner } => {
            let before = Stamp::read(archive).map_err(io_message)?;
            let index = ArchiveIndex::open(archive).map_err(io_message)?;
            if !inner.is_empty()
                && !index.items.iter().any(|entry| {
                    entry.path == *inner && entry.is_dir
                        || entry
                            .path
                            .strip_prefix(inner)
                            .is_some_and(|suffix| suffix.starts_with('/'))
                })
            {
                return Err(format!("ZIP folder does not exist: {inner}"));
            }
            let mut stack = vec![String::new()];
            while let Some(parent) = stack.pop() {
                for entry in index.children(&append(inner, &parent)) {
                    let name = append(&parent, &entry.name);
                    if record(
                        name.clone(),
                        entry.is_dir,
                        entry.is_link(),
                        (entry.size, entry.modified),
                    )? && entry.is_dir
                    {
                        stack.push(name);
                    }
                }
            }
            if Stamp::read(archive).map_err(io_message)? != before {
                return Err("The ZIP archive changed during comparison.".into());
            }
            stamp = Some(before);
        }
        Location::Remote { conn, path } => {
            let mut session = JobSession::open(conn).map_err(io_message)?;
            let mut stack = vec![String::new()];
            while let Some(parent) = stack.pop() {
                state.check()?;
                let dir = if parent.is_empty() {
                    path.clone()
                } else {
                    remote::join(path, &parent)
                };
                let (entries, step) = session
                    .call(|fs| fs.list_for_sync(&dir))
                    .map_err(io_message)?;
                tolerance = tolerance.max(step);
                for entry in entries {
                    if matches!(entry.name.as_str(), "." | "..") {
                        continue;
                    }
                    if !vfs::valid_file_name(&entry.name) {
                        return Err(format!("Unsupported FTP name: {}", entry.name));
                    }
                    let relative = append(&parent, &entry.name);
                    if record(
                        relative.clone(),
                        entry.is_dir,
                        entry.is_link,
                        (entry.size, entry.modified),
                    )? && entry.is_dir
                    {
                        if relative.matches('/').count() >= 128 {
                            return Err("The FTP folder tree is too deep.".into());
                        }
                        stack.push(relative);
                    }
                }
            }
        }
        _ => return Err("Choose a directory, ZIP folder or connected FTP folder.".into()),
    }
    Ok((tree, stamp, tolerance))
}

pub(super) fn compare(
    locations: [Location; 2],
    subdirs: bool,
    mask: &MaskSet,
    ignore_date: bool,
    state: &CompareState,
    recheck: &HashSet<String>,
) -> Result<(Vec<Item>, VirtualRoots), String> {
    let (Some(local), None) = (
        locations.iter().find_map(Location::fs_path),
        locations.iter().filter_map(Location::fs_path).nth(1),
    ) else {
        return Err("ZIP and FTP synchronization requires one Windows folder.".into());
    };
    if !local.is_dir() {
        return Err(format!("Directory does not exist: {}", local.display()));
    }
    if let Some(archive) = locations.iter().find_map(|location| match location {
        Location::Archive { archive, .. } => Some(archive),
        _ => None,
    }) && archive
        .canonicalize()
        .ok()
        .zip(local.canonicalize().ok())
        .is_some_and(|(archive, local)| archive.starts_with(local))
    {
        return Err(
            "Choose a local folder that does not contain the ZIP being synchronized.".into(),
        );
    }
    let ((left, ld), ls, lt) = collect(&locations[0], subdirs, mask, state)?;
    let ((right, rd), rs, rt) = collect(&locations[1], subdirs, mask, state)?;
    for (dirs, files, other_dirs) in [(&ld, &right, &rd), (&rd, &left, &ld)] {
        if let Some((_, path)) = dirs.iter().find(|(key, path)| {
            files.contains_key(*key) || other_dirs.get(*key).is_some_and(|other| other != *path)
        }) {
            return Err(format!("Conflicting directory in the comparison: {path}"));
        }
    }
    let mut items = Vec::new();
    for key in left.keys().chain(right.keys()).collect::<BTreeSet<_>>() {
        state.check()?;
        let a = left.get(key);
        let b = right.get(key);
        let name = &a.or(b).unwrap().0;
        if state.ignored.hides(&local.join(name), false)
            || locations.iter().any(|loc| {
                loc.remote().is_some_and(|(conn, path)| {
                    state
                        .ignored
                        .hides_remote(conn, &remote::join(path, name), false)
                })
            })
        {
            continue;
        }
        let status = match (a, b) {
            (Some((a, sa, ta)), Some((b, sb, tb))) => {
                let order = compare_dates_with(*ta, *tb, lt.max(rt));
                let compare_transferred =
                    !ignore_date && !order.is_eq() && sa == sb && recheck.contains(key);
                let same_contents =
                    compare_transferred && same_ftp_contents(&locations, [a, b], state)?;
                if same_contents {
                    State::Equal
                } else if ignore_date || order.is_eq() {
                    if sa == sb {
                        State::Equal
                    } else {
                        State::Differ
                    }
                } else if order.is_gt() {
                    State::LeftNewer
                } else {
                    State::RightNewer
                }
            }
            (Some(_), None) => State::LeftOnly,
            _ => State::RightOnly,
        };
        items.push(Item {
            rel: name.clone(),
            left_rel: a.map(|row| row.0.clone()),
            right_rel: b.map(|row| row.0.clone()),
            left: a.map(|row| (row.1, row.2)),
            right: b.map(|row| (row.1, row.2)),
            state: status,
            action: default_action(status),
        });
    }
    Ok((
        items,
        VirtualRoots {
            locations,
            archive_stamp: ls.or(rs),
        },
    ))
}

fn same_ftp_contents(
    locations: &[Location; 2],
    paths: [&str; 2],
    state: &CompareState,
) -> Result<bool, String> {
    let remote_index = usize::from(locations[1].remote().is_some());
    let Some((conn, dir)) = locations[remote_index].remote() else {
        return Ok(false);
    };
    let local_index = 1 - remote_index;
    let root = locations[local_index].fs_path().unwrap();
    let local = safe_path(root, paths[local_index])?;
    let remote = remote::join(dir, paths[remote_index]);
    let result = (|| {
        let mut session = JobSession::open(conn)?;
        let mut comparison = CompareFile {
            local: std::fs::File::open(local)?,
            equal: true,
            scratch: [0; 16 * 1024],
        };
        session.call_once(|fs| {
            fs.download(&remote, &mut comparison, &mut |_| {
                !state.cancel.load(std::sync::atomic::Ordering::Relaxed)
            })
        })?;
        Ok(comparison.equal && comparison.local.read(&mut [0])? == 0)
    })();
    result.map_err(|error: io::Error| format!("{remote}: {error}"))
}

struct CompareFile {
    local: std::fs::File,
    equal: bool,
    scratch: [u8; 16 * 1024],
}

impl Write for CompareFile {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        for chunk in data.chunks(self.scratch.len()) {
            if !self.equal {
                break;
            }
            let compare = &mut self.scratch[..chunk.len()];
            match self.local.read_exact(compare) {
                Ok(()) => self.equal = compare == chunk,
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => self.equal = false,
                Err(error) => return Err(error),
            }
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::{Job, Progress};
    use crate::remote::live_tests::{servers, trust_in};
    use crate::sync::SyncTool;
    use std::{fs, io::Write};

    fn compare_again(tool: &mut SyncTool) {
        tool.start(&egui::Context::default());
        (tool.items, tool.virtual_roots) = tool
            .running
            .take()
            .unwrap()
            .recv_timeout(Duration::from_secs(8))
            .unwrap()
            .unwrap();
    }

    fn transfer(tool: &SyncTool) -> Progress {
        let rows: Vec<_> = (0..tool.items.len()).collect();
        let mut plan = tool.plan(&rows);
        plan.ask_overwrites = false;
        let request = OpRequest {
            kind: OpKind::CopyPairs(plan),
            sources: vec![],
            dest: None,
            mask: String::new(),
        };
        let job = Job::start(1, request, egui::Context::default(), None);
        let deadline = std::time::Instant::now() + Duration::from_secs(8);
        loop {
            let progress = job.progress();
            if progress.finished {
                return progress;
            }
            assert!(std::time::Instant::now() < deadline, "{}", progress.current);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn zip_subfolders_copy_in_both_directions_and_repeat_comparison() {
        let local = tempfile::tempdir().unwrap();
        let container = tempfile::tempdir().unwrap();
        let archive = container.path().join("archive.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
        for (name, bytes) in [
            ("root/deep dir/из ZIP.txt", b"from ZIP".as_slice()),
            ("keep.txt", b"unchanged"),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
        fs::create_dir(local.path().join("local dir")).unwrap();
        fs::write(local.path().join("local dir/в ZIP.txt"), b"from Windows").unwrap();
        let mut tool = SyncTool::from_panels(
            &Location::fs(local.path()),
            &Location::Archive {
                archive: archive.clone(),
                inner: "root".into(),
            },
        )
        .unwrap();
        tool.ignore_date = true;
        compare_again(&mut tool);
        assert_eq!(tool.items.len(), 2);
        let result = transfer(&tool);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(
            fs::read(local.path().join("deep dir/из ZIP.txt")).unwrap(),
            b"from ZIP"
        );
        let mut zip = crate::archive::open_archive(&archive).unwrap();
        use std::io::Read;
        let mut bytes = Vec::new();
        zip.by_name("root/local dir/в ZIP.txt")
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        assert_eq!(bytes, b"from Windows");
        assert!(zip.by_name("keep.txt").is_ok());
        compare_again(&mut tool);
        assert!(tool.items.iter().all(|item| item.state == State::Equal));
    }

    #[test]
    fn ftp_list_and_mlsd_transfer_both_directions_and_detect_stale_target() {
        for listing in [remote::FtpListing::List, remote::FtpListing::Mlsd] {
            let local = tempfile::tempdir().unwrap();
            let server = tempfile::tempdir().unwrap();
            fs::create_dir(local.path().join("new folder")).unwrap();
            fs::write(local.path().join("new folder/upload.txt"), b"upload\n").unwrap();
            fs::write(server.path().join("download.txt"), b"download\n").unwrap();
            let mut params = remote::ConnParams::new(remote::Protocol::Ftp, "127.0.0.1");
            params.port = servers::ftp(server.path(), None);
            params.ftp_listing = listing;
            params.transfer_mode = remote::TransferMode::Ascii;
            let trust = trust_in(local.path());
            let session = remote::connect(&params, &trust).unwrap();
            let conn = remote::Connection::new(params, "fixture".into(), trust, session);
            let mut tool = SyncTool::from_panels(
                &Location::fs(local.path()),
                &Location::Remote {
                    conn,
                    path: "/".into(),
                },
            )
            .unwrap();
            compare_again(&mut tool);
            assert_eq!(tool.items.len(), 2);
            let target = local.path().join("download.txt");
            fs::write(&target, b"external target").unwrap();
            let result = transfer(&tool);
            assert!(!result.errors.is_empty());
            assert_eq!(fs::read(&target).unwrap(), b"external target");
            assert!(!server.path().join("new folder").exists());
            fs::remove_file(&target).unwrap();
            compare_again(&mut tool);
            let result = transfer(&tool);
            assert!(result.errors.is_empty(), "{:?}", result.errors);
            assert_eq!(fs::read(&target).unwrap(), b"download\n");
            assert_eq!(
                fs::read(server.path().join("new folder/upload.txt")).unwrap(),
                b"upload\n"
            );
            let different_time =
                std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
            let uploaded = local.path().join("new folder/upload.txt");
            fs::OpenOptions::new()
                .write(true)
                .open(&uploaded)
                .unwrap()
                .set_modified(different_time)
                .unwrap();
            tool.recheck_after_transfer();
            compare_again(&mut tool);
            assert!(
                tool.items.iter().all(|item| item.state == State::Equal),
                "{:?}",
                tool.items
            );
            fs::write(&uploaded, b"changed").unwrap();
            fs::OpenOptions::new()
                .write(true)
                .open(&uploaded)
                .unwrap()
                .set_modified(different_time)
                .unwrap();
            compare_again(&mut tool);
            assert_ne!(
                tool.items
                    .iter()
                    .find(|item| item.rel.ends_with("upload.txt"))
                    .unwrap()
                    .state,
                State::Equal
            );
        }
    }
}
