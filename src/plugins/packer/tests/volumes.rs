use super::*;
use crate::ops::{Job, OpKind, OpRequest, Source};
use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::time::{Duration, Instant};
use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;

struct JobFixture {
    temporary: tempfile::TempDir,
    source: PathBuf,
    target: PathBuf,
    packers: Packers,
}

impl JobFixture {
    fn new(first: &str) -> io::Result<Self> {
        let temporary = tempfile::tempdir()?;
        let source = temporary.path().join("источник");
        fs::create_dir(&source)?;
        fs::write(source.join(first), b"sample")?;
        fs::write(source.join("第二.txt"), b"sample")?;
        let target = temporary.path().join("набор.mvol");
        let packers = volume_fixture(temporary.path(), "mvol");
        Ok(Self {
            temporary,
            source,
            target,
            packers,
        })
    }

    fn job(&self, moving: bool) -> Job {
        let request = OpRequest {
            kind: OpKind::Pack {
                archive: self.target.clone(),
                move_files: moving,
                settings: crate::archive::PackSettings {
                    plugin_volumes: true,
                    ..Default::default()
                },
            },
            sources: vec![Source::Fs(self.source.clone())],
            dest: None,
            mask: "*.*".into(),
        };
        let policy = crate::ops::CopyPolicy {
            packers: self.packers.clone(),
            ..Default::default()
        };
        Job::start_controlled(1, request, egui::Context::default(), None, None, policy)
    }

    fn assert_source(&self, first: &str) -> io::Result<()> {
        assert_eq!(fs::read(self.source.join(first))?, b"sample");
        assert_eq!(fs::read(self.source.join("第二.txt"))?, b"sample");
        assert!(!self.temporary.path().read_dir()?.any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("mc-wcx-")
        }));
        Ok(())
    }

    fn wait_for_first_volume(&self, job: &Job) -> PathBuf {
        let start = Instant::now();
        loop {
            for entry in self.temporary.path().read_dir().unwrap() {
                let ready = entry.unwrap().path().join("fixture-ready");
                if ready.is_file() {
                    return ready.parent().unwrap().to_owned();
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
}

fn finish(job: &Job) -> crate::ops::Progress {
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

#[test]
fn wcx_volume_set_is_published_and_the_first_volume_reopens() -> io::Result<()> {
    let fixture = JobFixture::new("первый.txt")?;
    let result = finish(&fixture.job(false));
    assert!(result.errors.is_empty() && !result.cancelled, "{result:?}");
    let first = fixture.target.join("набор.mvol.001");
    assert!(first.is_file() && fixture.target.join("набор.mvol.002").is_file());
    assert!(fixture.packers.can_enter(&first));
    assert!(!fixture.packers.writable(&first));
    assert_eq!(fixture.packers.test(&first)?, 2);
    let index = fixture.packers.open(&first, None)?;
    let output = fixture.temporary.path().join("выход.txt");
    crate::archive::extract_one(&index, "источник/第二.txt", &output)?;
    assert_eq!(fs::read(output)?, b"sample");
    fixture.assert_source("первый.txt")
}

#[test]
fn wcx_volume_set_cancelled_after_the_first_part_keeps_all_move_sources() -> io::Result<()> {
    let fixture = JobFixture::new("wait.txt")?;
    let job = fixture.job(true);
    fixture.wait_for_first_volume(&job);
    job.cancel();
    let result = finish(&job);
    assert!(result.cancelled && result.errors.is_empty(), "{result:?}");
    assert!(!fixture.target.exists());
    fixture.assert_source("wait.txt")
}

#[test]
fn wcx_volume_set_publish_conflict_preserves_the_concurrent_destination() -> io::Result<()> {
    let fixture = JobFixture::new("wait.txt")?;
    let job = fixture.job(true);
    let staging = fixture.wait_for_first_volume(&job);
    fs::create_dir(&fixture.target)?;
    let occupant = fixture.target.join("набор.mvol.001");
    fs::write(&occupant, b"existing")?;
    fs::write(staging.join("fixture-continue"), b"")?;
    let result = finish(&job);
    assert!(!result.cancelled && !result.errors.is_empty(), "{result:?}");
    assert_eq!(fs::read(occupant)?, b"existing");
    assert_eq!(fixture.target.read_dir()?.count(), 1);
    fixture.assert_source("wait.txt")
}

#[test]
fn wcx_volume_set_rejects_a_write_failure_gap_or_outside_path() -> io::Result<()> {
    for (name, expected) in [
        ("write-error.txt", "error 19"),
        ("gap.txt", "incomplete"),
        ("redirect.txt", "cannot be changed safely"),
    ] {
        let fixture = JobFixture::new(name)?;
        let result = finish(&fixture.job(true));
        assert!(
            !result.cancelled && result.errors.iter().any(|error| error.contains(expected)),
            "{result:?}"
        );
        assert!(!fixture.target.exists());
        fixture.assert_source(name)?;
    }
    Ok(())
}

#[test]
fn wcx_volume_set_flush_failure_in_a_later_part_leaves_no_destination() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let output = dir.path().join("stage");
    fs::create_dir(&output)?;
    let name = output.join("архив.mvol");
    let first = name.with_file_name("архив.mvol.001");
    let second = name.with_file_name("архив.mvol.002");
    fs::write(&first, b"first")?;
    fs::write(&second, b"second")?;
    let final_folder = dir.path().join("архив.mvol");
    let cancel = AtomicBool::new(false);
    let volumes = volume::Set::collect(&name, &cancel)?;
    let _hold = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .open(&second)?;
    assert!(
        volumes
            .publish(&name, &final_folder, &cancel)
            .unwrap_err()
            .to_string()
            .contains("архив.mvol.002")
    );
    assert_eq!(fs::read(first)?, b"first");
    assert_eq!(fs::read(second)?, b"second");
    assert!(!final_folder.exists());
    Ok(())
}
