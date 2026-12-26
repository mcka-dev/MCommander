use super::*;
use crate::archive::WcxOutput;
use crate::ops::{CopyPolicy, Job, OpKind, OpRequest, Source};
use std::fs;

struct Fixture {
    dir: tempfile::TempDir,
    packers: Packers,
    source: PathBuf,
    member: String,
}

impl Fixture {
    fn new(name: &str) -> io::Result<Self> {
        let dir = tempfile::tempdir()?;
        let mut plugin = Plugin::new(
            build_fixture_with(dir.path(), &["--cfg", "extended", "--cfg", "wcx_sfx"]),
            Kind::Packer,
            true,
        );
        plugin.archive_extension = "7z".into();
        let packers = Packers::new(&[plugin], &dir.path().join("config.ini"));
        let source = dir.path().join("источник");
        fs::create_dir(&source)?;
        fs::write(source.join(name), b"sample")?;
        fs::write(source.join("第二.txt"), b"sample")?;
        Ok(Self {
            dir,
            packers,
            source,
            member: name.into(),
        })
    }

    fn output(&self) -> PathBuf {
        self.dir.path().join("самораспаковка.exe")
    }

    fn job(&self, moving: bool) -> Job {
        let request = OpRequest {
            kind: OpKind::Pack {
                archive: self.output().with_extension("7z"),
                move_files: moving,
                settings: crate::archive::PackSettings {
                    wcx_output: WcxOutput::Sfx,
                    ..Default::default()
                },
            },
            sources: vec![Source::Fs(self.source.clone())],
            dest: None,
            mask: "*.*".into(),
        };
        let policy = CopyPolicy {
            packers: self.packers.clone(),
            ..Default::default()
        };
        Job::start_controlled(1, request, egui::Context::default(), None, None, policy)
    }

    fn assert_preserved_sources(&self) -> io::Result<()> {
        assert_eq!(fs::read(self.source.join(&self.member))?, b"sample");
        assert_eq!(fs::read(self.source.join("第二.txt"))?, b"sample");
        assert!(!self.dir.path().read_dir()?.any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("mc-wcx-")
        }));
        Ok(())
    }
}

#[test]
fn wcx_sfx_publishes_a_verified_executable_and_reopens_as_an_archive() -> io::Result<()> {
    let fixture = Fixture::new("данные.txt")?;
    let existing_archive = fixture.output().with_extension("7z");
    fs::write(&existing_archive, b"existing archive")?;
    let result = finish(&fixture.job(false));
    assert!(result.errors.is_empty() && !result.cancelled, "{result:?}");
    let output = fixture.output();
    assert_eq!(fixture.packers.test(&output)?, 2);
    let index = fixture.packers.open(&output, None)?;
    let extracted = fixture.dir.path().join("извлечено.txt");
    crate::archive::extract_one(&index, "источник/第二.txt", &extracted)?;
    assert_eq!(fs::read(extracted)?, b"sample");
    assert_eq!(fs::read(existing_archive)?, b"existing archive");
    fixture.assert_preserved_sources()
}

#[test]
fn wcx_sfx_cancel_after_partial_executable_keeps_move_sources() -> io::Result<()> {
    let fixture = Fixture::new("wait.txt")?;
    let job = fixture.job(true);
    let stage = wait_for_staged_write(fixture.dir.path(), &job);
    assert!(stage.join(fixture.output().file_name().unwrap()).is_file());
    assert!(!fixture.output().exists());
    job.cancel();
    let result = finish(&job);
    assert!(result.cancelled && result.errors.is_empty(), "{result:?}");
    assert!(!fixture.output().exists());
    fixture.assert_preserved_sources()
}

#[test]
fn wcx_sfx_preserves_existing_and_concurrent_destinations() -> io::Result<()> {
    let fixture = Fixture::new("wait.txt")?;
    let target = fixture.output();
    fs::write(&target, b"existing")?;
    let result = finish(&fixture.job(true));
    assert!(
        result.errors.iter().any(|e| e.contains("already exists")),
        "{result:?}"
    );
    assert_eq!(fs::read(&target)?, b"existing");
    fixture.assert_preserved_sources()?;

    fs::remove_file(&target)?;
    let job = fixture.job(true);
    let stage = wait_for_staged_write(fixture.dir.path(), &job);
    fs::write(&target, b"concurrent")?;
    fs::write(stage.join("fixture-continue"), b"")?;
    let result = finish(&job);
    assert!(
        !result.cancelled && result.errors.iter().any(|e| e.contains("already exists")),
        "{result:?}"
    );
    assert_eq!(fs::read(target)?, b"concurrent");
    fixture.assert_preserved_sources()
}

#[test]
fn wcx_sfx_rejects_failed_writes_and_plain_archives_with_exe_extension() -> io::Result<()> {
    for (name, expected) in [
        ("write-error.txt", "error 19"),
        ("plain.txt", "Windows self-extracting executable"),
    ] {
        let fixture = Fixture::new(name)?;
        let result = finish(&fixture.job(true));
        assert!(
            !result.cancelled && result.errors.iter().any(|e| e.contains(expected)),
            "{result:?}"
        );
        assert!(!fixture.output().exists());
        fixture.assert_preserved_sources()?;
    }
    Ok(())
}
