use super::*;
use std::time::Instant;

const FIXTURE: &str = r#"
use std::{env, fs, time::Duration};
fn main() {
    let exe = env::current_exe().unwrap();
    let root = exe.parent().unwrap();
    let output = env::args_os().rev().nth(1).unwrap();
    match fs::read_to_string(root.join("mode")).unwrap().as_str() {
        "fail" => {
            fs::write(output, b"incomplete archive").unwrap();
            std::process::exit(2);
        }
        "wait" => {
            fs::copy(root.join("fixture.zip"), output).unwrap();
            fs::write(root.join("ready"), b"").unwrap();
            while !root.join("continue").exists() { std::thread::sleep(Duration::from_millis(5)); }
        }
        _ => { fs::copy(root.join("fixture.zip"), output).unwrap(); }
    }
}
"#;

fn zip(path: &Path, name: &str, data: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut zip = zip::ZipWriter::new(File::create(path)?);
    zip.start_file(name, zip::write::SimpleFileOptions::default())?;
    zip.write_all(data)?;
    zip.finish()?;
    Ok(())
}

fn fixture(root: &Path, mode: &str, contents: &[u8]) -> io::Result<Program> {
    let source = root.join("fixture.rs");
    let exe = root.join("archiver fixture.exe");
    fs::write(&source, FIXTURE)?;
    fs::write(root.join("mode"), mode)?;
    zip(&root.join("fixture.zip"), "selected.txt", contents)?;
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let command = Command::new(rustc)
        .arg(source)
        .arg("-o")
        .arg(&exe)
        .output()?;
    assert!(
        command.status.success(),
        "{}",
        String::from_utf8_lossy(&command.stderr)
    );
    Ok(Program {
        tool: Tool::SevenZip,
        path: exe,
        reader: None,
    })
}

#[test]
fn external_packer_never_publishes_invalid_or_changed_contents() -> io::Result<()> {
    for mode in ["fail", "bad-content"] {
        let dir = tempfile::tempdir()?;
        let program = fixture(dir.path(), mode, b"wrong bytes")?;
        let source = dir.path().join("selected.txt");
        fs::write(&source, b"right bytes")?;
        let archive = dir.path().join("existing.zip");
        zip(&archive, "retained.txt", b"existing")?;
        let bytes = fs::read(&archive)?;
        let result = update(
            &program,
            &archive,
            &[AddItem {
                source: source.clone(),
                name: "selected.txt".into(),
            }],
            Some(Stamp::read(&archive)?),
            &PackSettings::default(),
            &AtomicBool::new(false),
        );
        assert!(result.is_err());
        assert_eq!(fs::read(archive)?, bytes);
        assert_eq!(fs::read(source)?, b"right bytes");
    }
    Ok(())
}

#[test]
fn external_packer_cancellation_and_publish_conflict_preserve_files() -> io::Result<()> {
    for cancel_during_pack in [true, false] {
        let dir = tempfile::tempdir()?;
        let program = fixture(dir.path(), "wait", b"contents")?;
        let source = dir.path().join("selected.txt");
        fs::write(&source, b"contents")?;
        let archive = dir.path().join("new.zip");
        let cancel = AtomicBool::new(false);
        let result = std::thread::scope(|scope| {
            let job = scope.spawn(|| {
                update(
                    &program,
                    &archive,
                    &[AddItem {
                        source: source.clone(),
                        name: "selected.txt".into(),
                    }],
                    None,
                    &PackSettings::default(),
                    &cancel,
                )
            });
            let start = Instant::now();
            while !dir.path().join("ready").exists() {
                if job.is_finished() || start.elapsed() > Duration::from_secs(8) {
                    cancel.store(true, Ordering::Relaxed);
                    return job
                        .join()
                        .unwrap()
                        .and(Err(io::Error::other("The packer never became ready.")));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            if cancel_during_pack {
                cancel.store(true, Ordering::Relaxed);
            } else {
                let result = fs::write(&archive, b"new destination")
                    .and_then(|_| fs::write(dir.path().join("continue"), b""));
                if let Err(error) = result {
                    cancel.store(true, Ordering::Relaxed);
                    return Err(error);
                }
            }
            job.join().unwrap()
        });
        if cancel_during_pack {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
            assert!(!archive.exists());
        } else {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("destination changed")
            );
            assert_eq!(fs::read(archive)?, b"new destination");
        }
        assert_eq!(fs::read(source)?, b"contents");
        assert!(!dir.path().read_dir()?.any(|p| {
            p.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("mc-ext-pack-")
        }));
    }
    Ok(())
}

#[test]
fn external_packer_profiles_round_trip_without_guessing_relative_programs() {
    let config = Ini::parse(
        r"
[ExternalPackers]
SevenZip=C:\Пакеры\7z.exe
PreferExternalZip=1
Rar=D:\Portable Apps\Rar.exe
Arj=arj.exe
Lha=C:\LHA\lha.exe
",
    );
    let profiles = Profiles::read(&config);
    assert!(profiles.prefer_external_zip);
    let mut saved = Ini::default();
    profiles.write(&mut saved);
    assert_eq!(profiles, Profiles::read(&saved));
    assert!(profiles.program(Format::Legacy("ARJ")).is_err());
}

fn native(tool: Tool, ext: &str, exe: &Path, unicode: bool) -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let program = Program {
        tool,
        path: exe.canonicalize()?,
        reader: None,
    };
    let archive = dir.path().join(format!("архив с пробелами.{ext}"));
    let name = if unicode {
        "данные 한글.txt"
    } else {
        "read me.txt"
    };
    let folder = dir.path().join("source");
    fs::create_dir(&folder)?;
    fs::write(folder.join(name), b"retain me")?;
    fs::write(folder.join("other.txt"), b"replace")?;
    let entries = super::super::expand_sources(&[folder.clone()], "")?;
    let cancel = AtomicBool::new(false);
    let settings = PackSettings::default();
    update(&program, &archive, &entries, None, &settings, &cancel)?;
    assert_eq!(super::super::test_archive(&archive)?, 2);

    fs::write(folder.join("other.txt"), b"updated")?;
    let stamp = Stamp::read(&archive)?;
    update(
        &program,
        &archive,
        &[AddItem {
            source: folder.join("other.txt"),
            name: "source/other.txt".into(),
        }],
        Some(stamp),
        &settings,
        &cancel,
    )?;
    let index = ArchiveIndex::open(&archive)?;
    for (name, data) in [(name, &b"retain me"[..]), ("other.txt", &b"updated"[..])] {
        let out = dir.path().join(name);
        super::super::extract_one(&index, &format!("source/{name}"), &out)?;
        assert_eq!(fs::read(out)?, data);
    }
    assert_eq!(fs::read(folder.join(name))?, b"retain me");
    Ok(())
}

#[test]
#[ignore = "requires installed 7-Zip and WinRAR CLI"]
fn external_packer_writes_and_updates_real_zip_7z_and_rar() -> io::Result<()> {
    let seven = std::env::var_os("MCOMMANDER_TEST_7ZIP_EXE").unwrap();
    let rar = std::env::var_os("MCOMMANDER_TEST_RAR_EXE").unwrap();
    native(Tool::SevenZip, "zip", Path::new(&seven), true)?;
    native(Tool::SevenZip, "7z", Path::new(&seven), true)?;
    native(Tool::Rar, "rar", Path::new(&rar), true)
}

#[test]
#[ignore = "requires the 7-Zip CLI"]
fn external_packer_copy_keeps_renamed_members_for_o6_and_o9() -> io::Result<()> {
    let exe = std::env::var_os("MCOMMANDER_TEST_7ZIP_EXE").ok_or(io::ErrorKind::NotFound)?;
    let profiles = Profiles {
        seven_zip: PathBuf::from(exe).to_string_lossy().into_owned(), prefer_external_zip: true,
        ..Default::default()
    };
    check_packer_conflict_modes(profiles, Format::Zip, "data.zip")
}

#[test]
#[ignore = "requires the WinRAR CLI"]
fn rar_copy_keeps_renamed_members_for_o6_and_o9() -> io::Result<()> {
    let exe = std::env::var_os("MCOMMANDER_TEST_RAR_EXE").ok_or(io::ErrorKind::NotFound)?;
    let profiles = Profiles { rar: PathBuf::from(exe).to_string_lossy().into_owned(), ..Default::default() };
    check_packer_conflict_modes(profiles, Format::Rar, "data.rar")
}

fn check_packer_conflict_modes(profiles: Profiles, format: Format, archive_name: &str) -> io::Result<()> {
    use crate::ops::{CopyPolicy, Dest, Job, OpKind, OpRequest, OverwriteMode, Source, TransferBehavior};
    use std::time::{SystemTime, UNIX_EPOCH};

    let program = profiles.program(format)?;
    let work = tempfile::tempdir()?;
    let file = work.path().join("данные.txt");
    let archive = work.path().join(archive_name);
    let unrelated = work.path().join("unrelated.txt");
    fs::write(&unrelated, b"unrelated")?;
    let write = |bytes: &[u8], time: SystemTime| -> io::Result<()> {
        fs::write(&file, bytes)?;
        File::options().write(true).open(&file)?.set_modified(time)
    };
    let old = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    write(b"original", old)?;
    update(&program, &archive, &[
        AddItem { source: file.clone(), name: "folder/данные.txt".into() },
        AddItem { source: unrelated, name: "unrelated.txt".into() },
    ],
        None, &PackSettings::default(), &AtomicBool::new(false))?;
    for (mode, age, bytes, skip) in [
        (OverwriteMode::RenameTarget, old + Duration::from_secs(60), b"second".as_slice(), false),
        (OverwriteMode::RenameOlder, old, b"skip".as_slice(), true),
        (OverwriteMode::RenameOlder, old + Duration::from_secs(120), b"third".as_slice(), false),
    ] {
        write(bytes, age)?;
        let before = fs::read(&archive)?;
        let job = Job::start_controlled(1, OpRequest {
            kind: OpKind::Copy, sources: vec![Source::Fs(file.clone())],
            dest: Some(Dest::Archive { archive: archive.clone(), inner: "folder".into() }), mask: "*.*".into(),
        }, egui::Context::default(), None, None, CopyPolicy {
            external_packers: profiles.clone(), transfer: TransferBehavior { overwrite: Some(mode), ..Default::default() }, ..Default::default()
        });
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            let progress = job.progress();
            if progress.finished {
                assert!(progress.errors.is_empty() && !progress.cancelled, "{progress:?}");
                assert_eq!(progress.transfer_skipped, skip);
                break;
            }
            assert!(Instant::now() < deadline, "{progress:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(fs::read(&file)?, bytes);
        if skip { assert_eq!(fs::read(&archive)?, before); }
    }
    let index = ArchiveIndex::open(&archive)?;
    for (name, data) in [("данные.txt", b"third".as_slice()), ("данные(1).txt", b"original"), ("данные(2).txt", b"second")] {
        let path = work.path().join("extracted");
        super::super::extract_one(&index, &format!("folder/{name}"), &path)?;
        assert_eq!(fs::read(&path)?, data);
        fs::remove_file(path)?;
    }
    let path = work.path().join("extracted");
    super::super::extract_one(&index, "unrelated.txt", &path)?;
    assert_eq!(fs::read(path)?, b"unrelated");
    Ok(())
}

#[test]
#[ignore = "requires the WinRAR CLI"]
fn external_packer_adds_files_to_an_open_rar_from_f5() -> io::Result<()> {
    use crate::ops::{CopyPolicy, Dest, Job, OpKind, OpRequest, Source};

    let exe = PathBuf::from(std::env::var_os("MCOMMANDER_TEST_RAR_EXE").unwrap());
    let profiles = Profiles {
        rar: exe.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let dir = tempfile::tempdir()?;
    let archive = dir.path().join("pack.rar");
    let original = dir.path().join("original.txt");
    let added = dir.path().join("данные 한글.txt");
    fs::write(&original, b"retained")?;
    fs::write(&added, b"added")?;
    let program = profiles.program(Format::Rar)?;
    update(
        &program,
        &archive,
        &[AddItem {
            source: original,
            name: "folder/original.txt".into(),
        }],
        None,
        &PackSettings::default(),
        &AtomicBool::new(false),
    )?;
    let job = Job::start_controlled(
        1,
        OpRequest {
            kind: OpKind::Copy,
            sources: vec![Source::Fs(added.clone())],
            dest: Some(Dest::Archive {
                archive: archive.clone(),
                inner: "folder".into(),
            }),
            mask: "*.*".into(),
        },
        egui::Context::default(),
        None,
        None,
        CopyPolicy {
            external_packers: profiles,
            ..Default::default()
        },
    );
    let start = Instant::now();
    loop {
        let progress = job.progress();
        if progress.finished {
            assert!(
                progress.errors.is_empty() && !progress.cancelled,
                "{progress:?}"
            );
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(8), "{progress:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
    let index = ArchiveIndex::open_builtin(&archive, Format::Rar, None)?;
    assert_eq!(super::super::test_archive(&archive)?, 2);
    let extracted = dir.path().join("extracted.txt");
    super::super::extract_one(&index, "folder/данные 한글.txt", &extracted)?;
    assert_eq!(fs::read(extracted)?, b"added");
    assert_eq!(fs::read(added)?, b"added");
    Ok(())
}

#[test]
#[ignore = "requires ARJ, LHA and an installed 7-Zip CLI"]
fn external_packer_writes_and_updates_real_arj_and_lzh() -> io::Result<()> {
    let arj = std::env::var_os("MCOMMANDER_TEST_ARJ_EXE").unwrap();
    let lha = std::env::var_os("MCOMMANDER_TEST_LHA_EXE").unwrap();
    native(Tool::Arj, "arj", Path::new(&arj), false)?;
    native(Tool::Lha, "lzh", Path::new(&lha), false)
}

#[test]
#[ignore = "requires installed 7-Zip and WinRAR CLI"]
fn external_packer_encrypts_zip_7z_and_rar_with_password_from_stdin() -> io::Result<()> {
    let seven = PathBuf::from(std::env::var_os("MCOMMANDER_TEST_7ZIP_EXE").unwrap());
    let rar = PathBuf::from(std::env::var_os("MCOMMANDER_TEST_RAR_EXE").unwrap());
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("input.txt");
    fs::write(&source, b"encrypted packer fixture")?;
    let entries = [AddItem {
        source,
        name: "input.txt".into(),
    }];
    let cancel = AtomicBool::new(false);
    for (ext, tool, exe) in [
        ("zip", Tool::SevenZip, &seven),
        ("7z", Tool::SevenZip, &seven),
        ("rar", Tool::Rar, &rar),
    ] {
        let archive = dir.path().join(format!("archive.{ext}"));
        let settings = PackSettings {
            encryption: Encryption::Aes256,
            password: crate::remote::Secret("packer-test-password".into()),
            encrypt_headers: true,
            ..Default::default()
        };
        let program = Program {
            tool,
            path: exe.canonicalize()?,
            reader: None,
        };
        update(&program, &archive, &entries, None, &settings, &cancel)
            .map_err(|error| io::Error::other(format!("{ext}: {error}")))?;
        assert!(
            super::super::unlock(
                &archive,
                crate::remote::Secret("wrong-test-password".into()),
                &cancel
            )
            .is_err()
        );
        super::super::unlock(&archive, settings.password, &cancel)?;
        let index = ArchiveIndex::open(&archive)?;
        let out = dir.path().join(format!("output-{ext}.txt"));
        super::super::extract_one(&index, "input.txt", &out)?;
        assert_eq!(fs::read(out)?, b"encrypted packer fixture");
    }
    Ok(())
}
