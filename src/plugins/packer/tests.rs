use super::*;
use crate::plugins::tests::build_fixture_with;
use std::time::{Duration, Instant};

mod media;
mod sfx;
mod volumes;

fn wait_for_staged_write(root: &Path, job: &crate::ops::Job) -> PathBuf {
    let start = Instant::now();
    loop {
        for entry in root.read_dir().unwrap() {
            let stage = entry.unwrap().path();
            if stage.join("fixture-ready").is_file() {
                return stage;
            }
        }
        let progress = job.progress();
        assert!(
            !progress.finished && start.elapsed() < Duration::from_secs(8),
            "{progress:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn finish(job: &crate::ops::Job) -> crate::ops::Progress {
    let start = Instant::now();
    loop {
        let progress = job.progress();
        if progress.finished {
            return progress;
        }
        assert!(start.elapsed() < Duration::from_secs(8), "{progress:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn volume_fixture(dir: &Path, extension: &str) -> Packers {
    let mut plugin = Plugin::new(
        build_fixture_with(dir, &["--cfg", "extended", "--cfg", "wcx_volumes"]),
        Kind::Packer,
        true,
    );
    plugin.archive_extension = extension.into();
    Packers::new(&[plugin], &dir.join("config.ini"))
}

#[test]
fn unicode_wcx_requests_volume_during_listing_test_and_extraction() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let packers = volume_fixture(dir.path(), "seg");
    let first = dir.path().join("многотомный.seg");
    let second = dir.path().join("選択.vol2");
    std::fs::write(&first, "первый.txt")?;
    std::fs::write(&second, "第二.txt")?;
    let cancel = AtomicBool::new(false);
    assert_eq!(
        packers
            .open_cancellable(&first, None, &AtomicBool::new(true))
            .unwrap_err()
            .kind(),
        io::ErrorKind::Interrupted,
    );
    fn select(hint: &Path) -> Option<PathBuf> {
        assert_eq!(hint.file_name()?.to_str()?, "данные.vol2");
        Some(hint.with_file_name("選択.vol2"))
    }
    let select: fn(&Path) -> Option<PathBuf> = select;
    PICK_VOLUME.with(|pick| {
        scoped(pick, Some(select), || {
            let index = packers.open(&first, None)?;
            assert_eq!(
                index
                    .items
                    .iter()
                    .map(|item| item.path.as_str())
                    .collect::<Vec<_>>(),
                ["первый.txt", "第二.txt"]
            );
            assert_eq!(packers.test(&first)?, 2);
            let output = dir.path().join("распаковано.txt");
            crate::archive::extract_one(&index, "第二.txt", &output)?;
            assert_eq!(std::fs::read(output)?, b"sample");
            Ok::<_, io::Error>(())
        })?;
        scoped(pick, Some(|_| None), || {
            let error = packers.open(&first, None).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::Interrupted);
            assert_eq!(
                packers.test(&first).unwrap_err().kind(),
                io::ErrorKind::Interrupted
            );
        });
        scoped(
            pick,
            Some(|_| panic!("staged writes cannot request an external volume")),
            || {
                let target = dir.path().join("новый.seg");
                let source = dir.path().join("sample.txt");
                std::fs::write(&source, b"sample")?;
                let error = packers
                    .update(
                        &target,
                        &[AddItem {
                            source: source.clone(),
                            name: "sample.txt".into(),
                        }],
                        None,
                        None,
                        false,
                        &cancel,
                    )
                    .unwrap_err();
                assert!(error.to_string().contains("another volume"));
                assert!(!target.exists());
                assert_eq!(std::fs::read(source)?, b"sample");
                assert_eq!(std::fs::read_to_string(&first)?, "первый.txt");
                assert_eq!(std::fs::read_to_string(&second)?, "第二.txt");
                Ok::<_, io::Error>(())
            },
        )
    })?;
    Ok(())
}

#[test]
fn unicode_wcx_publishes_one_alias_output_and_rejects_an_extra_volume() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let packers = volume_fixture(dir.path(), "plugin_zip");
    let cancel = AtomicBool::new(false);
    for (name, success) in [("данные.txt", true), ("extra.txt", false)] {
        let output = dir.path().join(name).with_extension("plugin_zip");
        let source = dir.path().join(name);
        std::fs::write(&source, b"sample")?;
        let result = packers.update(
            &output,
            &[AddItem {
                source: source.clone(),
                name: name.into(),
            }],
            None,
            None,
            false,
            &cancel,
        );
        if success {
            result?;
            assert_eq!(packers.open(&output, None)?.items[0].path, name);
        } else {
            assert!(result.unwrap_err().to_string().contains("additional files"));
            assert!(!output.exists());
        }
        assert!(!output.with_extension("zip").exists());
        assert!(!output.with_extension("z01").exists());
        assert_eq!(std::fs::read(source)?, b"sample");
    }
    Ok(())
}

#[test]
#[ignore = "requires Total7zip x64 and the 7-Zip CLI"]
fn total7zip_reads_split_unicode_archive() -> io::Result<()> {
    isolated_total7zip_test("total7zip_reads_split_unicode_archive", || {
        total7zip_reads_archive(false)
    })
}

#[test]
#[ignore = "requires Total7zip x64 and the 7-Zip CLI"]
fn total7zip_copy_keeps_renamed_members_for_o6_and_o9() -> io::Result<()> {
    isolated_total7zip_test("total7zip_copy_keeps_renamed_members_for_o6_and_o9", || {
        use crate::ops::{CopyPolicy, Dest, Job, OpKind, OpRequest, OverwriteMode, Source, TransferBehavior};
        use std::time::UNIX_EPOCH;

        let dir = tempfile::tempdir()?;
        let packers = total7zip(dir.path(), "7zip_zip")?;
        let path = dir.path().join("архив.7zip_zip");
        let name = "данные 한글.txt";
        let input = dir.path().join(name);
        let now = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        let write = |bytes: &[u8], seconds: u64| -> io::Result<()> {
            std::fs::write(&input, bytes)?;
            File::options().write(true).open(&input)?.set_modified(now + Duration::from_secs(seconds))
        };
        write(b"original", 0)?;
        let retained = dir.path().join("retained.txt");
        std::fs::write(&retained, b"unselected")?;
        packers.update(
            &path,
            &[
                AddItem { source: input.clone(), name: name.into() },
                AddItem { source: retained, name: "retained.txt".into() },
            ],
            None, None, false, &AtomicBool::new(false),
        )?;
        for (mode, age, bytes, skip) in [
            (OverwriteMode::RenameTarget, 60, b"second".as_slice(), false),
            (OverwriteMode::RenameOlder, 0, b"skip".as_slice(), true),
            (OverwriteMode::RenameOlder, 120, b"third".as_slice(), false),
        ] {
            write(bytes, age)?;
            let before = std::fs::read(&path)?;
            let job = Job::start_controlled(
                1,
                OpRequest {
                    kind: OpKind::Copy, sources: vec![Source::Fs(input.clone())],
                    dest: Some(Dest::Archive { archive: path.clone(), inner: String::new() }),
                    mask: "*.*".into(),
                },
                egui::Context::default(), None, None,
                CopyPolicy {
                    packers: packers.clone(),
                    transfer: TransferBehavior { overwrite: Some(mode), ..Default::default() },
                    ..Default::default()
                },
            );
            let progress = finish(&job);
            assert!(progress.errors.is_empty() && !progress.cancelled, "{progress:?}");
            assert_eq!(progress.transfer_skipped, skip);
            assert_eq!(std::fs::read(&input)?, bytes);
            if skip {
                assert_eq!(std::fs::read(&path)?, before);
            }
        }
        let index = packers.open(&path, None)?;
        for (name, bytes) in [
            (name, b"third".as_slice()), ("данные 한글(1).txt", b"original"), ("данные 한글(2).txt", b"second"),
            ("retained.txt", b"unselected"),
        ] {
            let extracted = dir.path().join("extracted");
            crate::archive::extract_one(&index, name, &extracted)?;
            assert_eq!(std::fs::read(&extracted)?, bytes);
            std::fs::remove_file(extracted)?;
        }
        Ok(())
    })
}

#[test]
#[ignore = "requires Total7zip x64 and the 7-Zip CLI"]
fn total7zip_stops_move_chains_and_keeps_both_versions() -> io::Result<()> {
    isolated_total7zip_test("total7zip_stops_move_chains_and_keeps_both_versions", || {
        let work = tempfile::tempdir()?;
        let packers = total7zip(work.path(), "7zip_zip")?;
        let folder = work.path().join("source");
        std::fs::create_dir(&folder)?;
        let name = "данные 한글.txt";
        let source = folder.join(name);
        let archive = work.path().join("архив.7zip_zip");
        std::fs::write(&source, b"old destination")?;
        packers.update(&archive, &[AddItem { source: source.clone(), name: name.into() }],
            None, None, false, &AtomicBool::new(false))?;
        std::fs::write(&source, b"new source")?;
        let (mut app, ctx) = crate::ui::tests::test_app(&folder, crate::config::ViewMode::Brief);
        app.zips.set_packers(packers);
        crate::ui::tests::parameter_chains::assert_archive_move_stops(&mut app, &ctx, &archive, &source)
    })
}

#[test]
#[ignore = "requires Total7zip x64, the 7-Zip CLI and an interactive Windows desktop"]
fn total7zip_reads_encrypted_unicode_archive() -> io::Result<()> {
    isolated_total7zip_test("total7zip_reads_encrypted_unicode_archive", || {
        total7zip_reads_archive(true)
    })
}

#[test]
#[ignore = "requires Total7zip x64, the 7-Zip CLI and an interactive Windows desktop"]
fn total7zip_packs_encrypted_unicode_archive() -> io::Result<()> {
    isolated_total7zip_test(
        "total7zip_packs_encrypted_unicode_archive",
        pack_encrypted_archive,
    )
}

#[test]
#[ignore = "requires Total7zip x64, the 7-Zip CLI and an interactive Windows desktop"]
fn total7zip_creates_numbered_unicode_volume_set() -> io::Result<()> {
    isolated_total7zip_test("total7zip_creates_numbered_unicode_volume_set", || {
        let exe =
            std::env::var_os("MCOMMANDER_TEST_7ZIP_EXE").expect("Set MCOMMANDER_TEST_7ZIP_EXE");
        let dir = tempfile::tempdir()?;
        let packers = total7zip(dir.path(), "7z")?;
        let name = "данные 한글.bin";
        let source = dir.path().join(name);
        let bytes = volume_sample();
        std::fs::write(&source, &bytes)?;
        let folder = dir.path().join("тома.7z");
        let gui = std::fs::canonicalize(dir.path().join("plugin"))?;
        with_total7zip_input(Some(&gui), Total7zipInput::Volumes, || {
            packers.create_special(
                &folder,
                &[AddItem {
                    source: source.clone(),
                    name: name.into(),
                }],
                crate::archive::WcxOutput::Volumes,
                true,
                &AtomicBool::new(false),
            )
        })?;
        let first = folder.join("тома.7z.001");
        assert!(first.is_file() && folder.join("тома.7z.002").is_file());
        assert!(packers.can_enter(&first));
        let check = |password| {
            std::process::Command::new(&exe)
                .args(["t", password])
                .arg(&first)
                .output()
        };
        assert!(!check("-pwrong-test-password")?.status.success());
        let check = check("-pmc-wcx-test-secret")?;
        assert!(
            check.status.success(),
            "{}",
            String::from_utf8_lossy(&check.stderr)
        );
        assert_eq!(std::fs::read(source)?, bytes);
        Ok(())
    })
}

fn volume_sample() -> Vec<u8> {
    let mut state = 0x482f57ac_u32;
    (0..512 * 1024)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect()
}

#[test]
#[ignore = "requires Total7zip x64, 7-Zip, an interactive desktop and a second writable Windows volume"]
fn total7zip_writes_correct_volumes_to_two_windows_media() -> io::Result<()> {
    isolated_total7zip_test(
        "total7zip_writes_correct_volumes_to_two_windows_media",
        || {
            use std::os::windows::io::AsRawHandle;
            use windows::Win32::{
                Foundation::HANDLE, Storage::FileSystem::GetVolumeInformationByHandleW,
            };

            fn volume_serial(path: &Path) -> io::Result<u32> {
                let file = File::open(path)?;
                let mut serial = 0;
                unsafe {
                    GetVolumeInformationByHandleW(
                        HANDLE(file.as_raw_handle()),
                        None,
                        Some(&mut serial),
                        None,
                        None,
                        None,
                    )
                }
                .map_err(io::Error::from)?;
                Ok(serial)
            }

            let cli =
                std::env::var_os("MCOMMANDER_TEST_7ZIP_EXE").expect("Set MCOMMANDER_TEST_7ZIP_EXE");
            let second_root = std::env::var_os("MCOMMANDER_TEST_WCX_MEDIA")
                .expect("Set MCOMMANDER_TEST_WCX_MEDIA");
            let first = tempfile::tempdir()?;
            let second = tempfile::tempdir_in(second_root)?;
            let joined = tempfile::tempdir()?;
            let packers = total7zip(first.path(), "7z")?;
            let name = "данные 한글.bin";
            let source = first.path().join(name);
            let bytes = volume_sample();
            std::fs::write(&source, &bytes)?;
            let base = first.path().join("набор.7z");
            let gui = std::fs::canonicalize(first.path().join("plugin"))?;
            let mut written = 0;
            let mut parts = Vec::new();
            with_total7zip_input(Some(&gui), Total7zipInput::Volumes, || {
                packers.create_on_media(
                    &base,
                    &[AddItem {
                        source: source.clone(),
                        name: name.into(),
                    }],
                    true,
                    &AtomicBool::new(false),
                    &mut |prompt| {
                        if let Some(error) = prompt.error {
                            return Err(io::Error::other(error));
                        }
                        let folder = if prompt.number == 1 {
                            first.path()
                        } else {
                            second.path()
                        };
                        parts.push(folder.join(prompt.suggested.file_name().unwrap()));
                        Ok(folder.to_owned())
                    },
                    &mut written,
                )
            })?;
            assert!(written >= 2 && written == parts.len());
            assert_ne!(volume_serial(&parts[0])?, volume_serial(&parts[1])?);
            for part in &parts {
                std::fs::copy(part, joined.path().join(part.file_name().unwrap()))?;
            }
            let output = std::process::Command::new(cli)
                .args(["t", "-pmc-wcx-test-secret"])
                .arg(joined.path().join(parts[0].file_name().unwrap()))
                .output()?;
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(std::fs::read(source)?, bytes);
            Ok(())
        },
    )
}

#[test]
#[ignore = "requires Total7zip x64, the 7-Zip CLI and an interactive Windows desktop"]
fn total7zip_creates_and_runs_unicode_sfx() -> io::Result<()> {
    isolated_total7zip_test("total7zip_creates_and_runs_unicode_sfx", || {
        let cli =
            std::env::var_os("MCOMMANDER_TEST_7ZIP_EXE").expect("Set MCOMMANDER_TEST_7ZIP_EXE");
        let dir = tempfile::tempdir()?;
        let packers = total7zip(dir.path(), "7z")?;
        let name = "данные 한글.txt";
        let source = dir.path().join(name);
        let bytes = b"Total7zip SFX round trip";
        std::fs::write(&source, bytes)?;
        let path = dir.path().join("самораспаковка.7z");
        let gui = std::fs::canonicalize(dir.path().join("plugin"))?;
        with_total7zip_input(Some(&gui), Total7zipInput::Sfx, || {
            packers.create_special(
                &path,
                &[AddItem {
                    source: source.clone(),
                    name: name.into(),
                }],
                crate::archive::WcxOutput::Sfx,
                false,
                &AtomicBool::new(false),
            )
        })?;
        let executable = path.with_extension("exe");
        let check = std::process::Command::new(cli)
            .arg("t")
            .arg(&executable)
            .output()?;
        assert!(
            check.status.success(),
            "{}",
            String::from_utf8_lossy(&check.stderr)
        );
        let output = dir.path().join("извлечено");
        std::fs::create_dir(&output)?;
        let mut extractor = std::process::Command::new(executable)
            .current_dir(&output)
            .arg("-y")
            .arg(format!("-o{}", output.display()))
            .spawn()?;
        let start = Instant::now();
        let result = loop {
            if let Some(result) = extractor.try_wait()? {
                break result;
            }
            if start.elapsed() > Duration::from_secs(8) {
                let _ = extractor.kill();
                let _ = extractor.wait();
                return Err(io::Error::other("The test SFX did not finish extracting."));
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        assert!(result.success(), "{result}");
        assert_eq!(std::fs::read(output.join(name))?, bytes);
        assert_eq!(std::fs::read(source)?, bytes);
        Ok(())
    })
}

fn isolated_total7zip_test(name: &str, run: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    const CHILD: &str = "MCOMMANDER_TOTAL7ZIP_TEST_CHILD";
    if std::env::var(CHILD).as_deref() == Ok(name) {
        return run();
    }
    // Some releases place Total7zip.xml in the working directory.
    let dir = tempfile::tempdir()?;
    let plugin = std::fs::canonicalize(
        std::env::var_os("MCOMMANDER_TEST_TOTAL7ZIP").expect("Set MCOMMANDER_TEST_TOTAL7ZIP"),
    )?;
    let zip = std::fs::canonicalize(
        std::env::var_os("MCOMMANDER_TEST_7ZIP_EXE").expect("Set MCOMMANDER_TEST_7ZIP_EXE"),
    )?;
    let stdout = dir.path().join("stdout");
    let stderr = dir.path().join("stderr");
    let mut child = std::process::Command::new(std::env::current_exe()?)
        .current_dir(dir.path())
        .env(CHILD, name)
        .env("MCOMMANDER_TEST_TOTAL7ZIP", plugin)
        .env("MCOMMANDER_TEST_7ZIP_EXE", zip)
        .args([
            &format!("plugins::packer::tests::{name}"),
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .stdout(File::create(&stdout)?)
        .stderr(File::create(&stderr)?)
        .spawn()?;
    let start = std::time::Instant::now();
    while child.try_wait()?.is_none() {
        if start.elapsed() > std::time::Duration::from_secs(20) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "Total7zip test process timed out: {}",
                    std::fs::read_to_string(&stderr)?
                ),
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    if !child.wait()?.success() {
        return Err(io::Error::other(format!(
            "{}{}",
            std::fs::read_to_string(stdout)?,
            std::fs::read_to_string(stderr)?
        )));
    }
    Ok(())
}

fn pack_encrypted_archive() -> io::Result<()> {
    let exe = std::env::var_os("MCOMMANDER_TEST_7ZIP_EXE").expect("Set MCOMMANDER_TEST_7ZIP_EXE");
    let dir = tempfile::tempdir()?;
    let packers = total7zip(dir.path(), "7zip_zip")?;
    let name = "данные 한글.txt";
    let input = dir.path().join(name);
    let content = b"Total7zip encrypted WCX fixture";
    std::fs::write(&input, content)?;
    let path = dir.path().join("защищено.7zip_zip");
    let location = std::fs::canonicalize(dir.path().join("plugin"))?;
    with_total7zip_password(Some(&location), || {
        packers.update(
            &path,
            &[AddItem {
                source: input.clone(),
                name: name.into(),
            }],
            None,
            None,
            true,
            &AtomicBool::new(false),
        )
    })?;
    let run = |password: &str| {
        std::process::Command::new(&exe)
            .arg("t")
            .arg("-tzip")
            .arg(password)
            .arg(&path)
            .output()
    };
    let wrong = run("-pwrong-test-password")?;
    assert!(
        !wrong.status.success(),
        "7-Zip accepted the wrong test password"
    );
    let correct = run("-pmc-wcx-test-secret")?;
    assert!(
        correct.status.success(),
        "{}",
        String::from_utf8_lossy(&correct.stderr)
    );
    assert_eq!(std::fs::read(input)?, content);
    Ok(())
}

fn total7zip(dir: &Path, extension: &str) -> io::Result<Packers> {
    let plugin_path = PathBuf::from(
        std::env::var_os("MCOMMANDER_TEST_TOTAL7ZIP").expect("Set MCOMMANDER_TEST_TOTAL7ZIP"),
    );
    let base = plugin_path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let isolated = dir.join("plugin");
    std::fs::create_dir_all(isolated.join("64"))?;
    let local = isolated.join("Total7zip.wcx64");
    std::fs::copy(&plugin_path, &local)?;
    for binary in ["64/7z.dll", "64/7zG.exe"] {
        std::fs::copy(base.join(binary), isolated.join(binary))?;
        std::fs::copy(
            base.join(binary),
            isolated.join(Path::new(binary).file_name().unwrap()),
        )?;
    }
    if base.join("7z.sfx").is_file() {
        std::fs::copy(base.join("7z.sfx"), isolated.join("7z.sfx"))?;
    }
    let mut plugin = Plugin::from_path(local, true).unwrap();
    assert_eq!(plugin.kind, Kind::Packer);
    plugin.archive_extension = extension.into();
    Ok(Packers::new(&[plugin], &dir.join("config.ini")))
}

fn total7zip_reads_archive(encrypted: bool) -> io::Result<()> {
    let exe = std::env::var_os("MCOMMANDER_TEST_7ZIP_EXE").expect("Set MCOMMANDER_TEST_7ZIP_EXE");
    let dir = tempfile::tempdir()?;
    let packers = total7zip(dir.path(), "001")?;
    let name = "данные 한글.txt";
    let content = vec![b'x'; 8192];
    std::fs::write(dir.path().join(name), &content)?;
    let mut command = std::process::Command::new(exe);
    command.current_dir(dir.path()).args(["a", "-t7z", "-mx=0"]);
    if encrypted {
        command.args(["-pmc-wcx-test-secret", "-mhe=on"]);
    }
    let output = command.args(["-v2k", "тома.7z", name]).output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(dir.path().join("тома.7z.003").is_file());
    let path = dir.path().join("тома.7z.001");
    let verify = || {
        let index = packers.open(&path, None)?;
        assert_eq!(index.format, crate::archive::Format::Wcx);
        assert_eq!(index.items.len(), 1);
        assert_eq!(index.items[0].path, name);
        assert_eq!(packers.test(&path)?, 1);
        let extracted = dir.path().join("извлечено.txt");
        crate::archive::extract_one(&index, name, &extracted)?;
        assert_eq!(std::fs::read(extracted)?, content);
        Ok(())
    };
    if encrypted {
        with_total7zip_password(None, verify)
    } else {
        verify()
    }
}

fn with_total7zip_password(
    gui_dir: Option<&Path>,
    verify: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    with_total7zip_input(gui_dir, Total7zipInput::Password, verify)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Total7zipInput {
    Password,
    Volumes,
    Sfx,
}

fn with_total7zip_input(
    gui_dir: Option<&Path>,
    input: Total7zipInput,
    verify: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    use windows::Win32::{
        Foundation::{CloseHandle, HWND, LPARAM, WPARAM},
        System::Threading::{
            GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
        UI::WindowsAndMessaging::*,
    };
    use windows::core::{BOOL, w};

    struct Dialogs<'a> {
        answered: Vec<HWND>,
        expired: bool,
        gui_dir: Option<&'a Path>,
        input: Total7zipInput,
    }

    unsafe extern "system" fn answer(dialog: HWND, data: LPARAM) -> BOOL {
        let dialogs = unsafe { &mut *(data.0 as *mut Dialogs<'_>) };
        if !unsafe { IsWindowVisible(dialog) }.as_bool() {
            return true.into();
        }
        if dialogs.expired {
            let mut title = [0; 120];
            let len = unsafe { GetWindowTextW(dialog, &mut title) };
            if len > 0 && !dialogs.answered.contains(&dialog) {
                eprintln!(
                    "Total7zip dialog timed out: {}",
                    String::from_utf16_lossy(&title[..len as usize])
                );
                dialogs.answered.push(dialog);
            }
            let _ = unsafe { PostMessageW(Some(dialog), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            return true.into();
        }
        if dialogs.answered.contains(&dialog) {
            return true.into();
        }
        let Ok(ok) = (unsafe { GetDlgItem(Some(dialog), IDOK.0) }) else {
            return true.into();
        };
        let mut previous = None;
        let mut filled = false;
        let volume_control = unsafe { GetDlgItem(Some(dialog), 105) };
        // The size control identifies 7-Zip's compression dialog.
        if dialogs.input == Total7zipInput::Volumes
            && let Ok(combo) = volume_control
            && let Ok(edit) = unsafe { FindWindowExW(Some(combo), None, w!("Edit"), None) }
        {
            // IDC_COMPRESS_VOLUME in 7-Zip's public CompressDialogRes.h.
            let size = w!("128k");
            let result = unsafe {
                SendMessageTimeoutW(
                    edit,
                    WM_SETTEXT,
                    WPARAM(0),
                    LPARAM(size.as_ptr() as isize),
                    SMTO_ABORTIFHUNG,
                    1000,
                    None,
                )
            };
            filled |= result.0 != 0;
        }
        if dialogs.input == Total7zipInput::Sfx && volume_control.is_ok() {
            filled = true;
        }
        while let Ok(edit) = unsafe { FindWindowExW(Some(dialog), previous, w!("Edit"), None) } {
            previous = Some(edit);
            if unsafe { GetWindowLongW(edit, GWL_STYLE) } & ES_PASSWORD as i32 == 0 {
                continue;
            }
            let password = w!("mc-wcx-test-secret");
            let result = unsafe {
                SendMessageTimeoutW(
                    edit,
                    WM_SETTEXT,
                    WPARAM(0),
                    LPARAM(password.as_ptr() as isize),
                    SMTO_ABORTIFHUNG,
                    1000,
                    None,
                )
            };
            filled |= result.0 != 0;
        }
        if filled {
            let _ = unsafe { PostMessageW(Some(ok), BM_CLICK, WPARAM(0), LPARAM(0)) };
            dialogs.answered.push(dialog);
        }
        true.into()
    }

    unsafe extern "system" fn answer_gui(dialog: HWND, data: LPARAM) -> BOOL {
        use std::os::windows::ffi::OsStringExt;
        if !unsafe { IsWindowVisible(dialog) }.as_bool() {
            return true.into();
        }
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(dialog, Some(&mut pid)) };
        let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
        else {
            return true.into();
        };
        let mut buffer = [0; 1024];
        let mut len = buffer.len() as u32;
        let result = unsafe {
            QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                windows::core::PWSTR(buffer.as_mut_ptr()),
                &mut len,
            )
        };
        let _ = unsafe { CloseHandle(process) };
        if result.is_ok() {
            let path = PathBuf::from(std::ffi::OsString::from_wide(&buffer[..len as usize]));
            if path
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case("7zG.exe"))
                && let Ok(path) = std::fs::canonicalize(path)
                && unsafe { &*(data.0 as *const Dialogs<'_>) }
                    .gui_dir
                    .is_some_and(|dir| path.starts_with(dir))
            {
                return unsafe { answer(dialog, data) };
            }
        }
        true.into()
    }

    let done = AtomicBool::new(false);
    let thread = unsafe { GetCurrentThreadId() };
    std::thread::scope(|scope| {
        let ui = scope.spawn(|| {
            let mut dialogs = Dialogs {
                answered: Vec::new(),
                expired: false,
                gui_dir,
                input,
            };
            let start = std::time::Instant::now();
            let mut showed_prompt = false;
            while !done.load(Ordering::Acquire) {
                dialogs.expired = start.elapsed() > std::time::Duration::from_secs(8);
                dialogs
                    .answered
                    .retain(|&window| unsafe { IsWindow(Some(window)) }.as_bool());
                let data = LPARAM((&mut dialogs as *mut Dialogs<'_>) as isize);
                let _ = unsafe { EnumThreadWindows(thread, Some(answer), data) };
                if gui_dir.is_some() {
                    let _ = unsafe { EnumWindows(Some(answer_gui), data) };
                }
                showed_prompt |= !dialogs.answered.is_empty();
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            (dialogs.expired, showed_prompt)
        });
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(verify));
        done.store(true, Ordering::Release);
        let (expired, showed_prompt) = ui.join().unwrap();
        assert!(!expired, "Total7zip dialog timed out");
        result.unwrap_or_else(|panic| std::panic::resume_unwind(panic))?;
        if input != Total7zipInput::Sfx {
            assert!(showed_prompt, "Total7zip did not open the expected dialog");
        }
        Ok(())
    })
}
