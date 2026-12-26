use super::*;
use crate::archive::{PackSettings, WcxOutput};
use crate::ops::{CopyPolicy, Decision, Job, OpKind, OpRequest, Source};
use std::fs;

struct JobFixture {
    dir: tempfile::TempDir,
    _second_volume: Option<tempfile::TempDir>,
    source: PathBuf,
    first: PathBuf,
    second: PathBuf,
    packers: Packers,
}

impl JobFixture {
    fn new() -> io::Result<Self> {
        let dir = tempfile::tempdir()?;
        let second_volume = std::env::var_os("MCOMMANDER_TEST_WCX_MEDIA")
            .map(tempfile::tempdir_in)
            .transpose()?;
        let source = dir.path().join("источник");
        let first = dir.path().join("первый носитель");
        let second = second_volume
            .as_ref()
            .unwrap_or(&dir)
            .path()
            .join("第二 носитель");
        for folder in [&source, &first, &second] {
            fs::create_dir(folder)?;
        }
        fs::write(source.join("данные.txt"), b"sample")?;
        fs::write(source.join("第二.txt"), b"sample")?;
        let packers = volume_fixture(dir.path(), "mvol");
        Ok(Self {
            dir,
            _second_volume: second_volume,
            source,
            first,
            second,
            packers,
        })
    }

    fn job(&self, move_files: bool) -> Job {
        Job::start_controlled(
            1,
            OpRequest {
                kind: OpKind::Pack {
                    archive: self.first.join("тома.mvol"),
                    move_files,
                    settings: PackSettings {
                        wcx_output: WcxOutput::Media,
                        ..Default::default()
                    },
                },
                sources: vec![Source::Fs(self.source.clone())],
                dest: None,
                mask: "*.*".into(),
            },
            egui::Context::default(),
            None,
            None,
            CopyPolicy {
                packers: self.packers.clone(),
                ..Default::default()
            },
        )
    }

    fn select_first(&self, job: &Job) -> io::Result<String> {
        let prompt = wait_for_prompt(job, 1, false);
        assert_eq!(prompt.total, 2);
        assert_eq!(prompt.suggested, self.first.join("тома.mvol.001"));
        job.decide(Decision::VolumeFolder(self.first.clone()));
        wait_for_prompt(job, 2, false);
        assert_eq!(job.progress().files_done, 1);
        fs::read_to_string(self.first.join("тома.mvol.001"))
    }

    fn assert_sources(&self, saved: &str) -> io::Result<()> {
        assert_eq!(fs::read(self.source.join("данные.txt"))?, b"sample");
        assert_eq!(fs::read(self.source.join("第二.txt"))?, b"sample");
        assert_eq!(fs::read_to_string(self.first.join("тома.mvol.001"))?, saved);
        assert_eq!(self.first.read_dir()?.count(), 1);
        Ok(())
    }
}

fn wait_for_prompt(job: &Job, number: usize, failed: bool) -> VolumePrompt {
    let start = Instant::now();
    loop {
        let progress = job.progress();
        if let Some(prompt) = &progress.volume
            && prompt.number == number
            && prompt.error.is_some() == failed
        {
            return prompt.clone();
        }
        assert!(
            !progress.finished && start.elapsed() < Duration::from_secs(8),
            "{progress:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn wcx_media_writes_each_verified_volume_to_the_selected_folder() -> io::Result<()> {
    let fixture = JobFixture::new()?;
    let job = fixture.job(false);
    let saved = fixture.select_first(&job)?;
    job.decide(Decision::VolumeFolder(fixture.second.clone()));
    let progress = finish(&job);
    assert!(
        progress.errors.is_empty() && !progress.cancelled,
        "{progress:?}"
    );
    assert_eq!(progress.files_done, 2);
    assert_eq!(fixture.second.read_dir()?.count(), 1);
    let second = fs::read_to_string(fixture.second.join("тома.mvol.002"))?;
    assert_ne!(saved, second);
    for member in ["данные.txt", "第二.txt"] {
        assert!(
            [saved.as_str(), second.as_str()]
                .iter()
                .any(|entry| entry.ends_with(member))
        );
    }
    fixture.assert_sources(&saved)
}

#[test]
fn wcx_media_cancel_at_next_volume_keeps_sources_and_saved_volume() -> io::Result<()> {
    let fixture = JobFixture::new()?;
    let job = fixture.job(true);
    let saved = fixture.select_first(&job)?;
    fs::write(fixture.second.join("другие данные.txt"), b"keep")?;
    job.cancel();
    let progress = finish(&job);
    assert!(
        progress.cancelled
            && progress
                .errors
                .iter()
                .any(|e| e.contains("Already saved volumes (1)")),
        "{progress:?}"
    );
    assert!(progress.done_sources.is_empty());
    assert_eq!(fs::read(fixture.second.join("другие данные.txt"))?, b"keep");
    assert_eq!(fixture.second.read_dir()?.count(), 1);
    fixture.assert_sources(&saved)
}

#[test]
fn wcx_media_moves_sources_only_after_the_last_volume_is_saved() -> io::Result<()> {
    let fixture = JobFixture::new()?;
    let job = fixture.job(true);
    let saved = fixture.select_first(&job)?;
    fixture.assert_sources(&saved)?;
    job.decide(Decision::VolumeFolder(fixture.second.clone()));
    let progress = finish(&job);
    assert!(
        !progress.cancelled && progress.errors.is_empty(),
        "{progress:?}"
    );
    assert!(!fixture.source.exists());
    assert!(fixture.second.join("тома.mvol.002").is_file());
    Ok(())
}

#[test]
fn wcx_media_preserves_conflicting_volume_and_retries_the_same_number() -> io::Result<()> {
    let fixture = JobFixture::new()?;
    let job = fixture.job(false);
    let saved = fixture.select_first(&job)?;
    let existing = fixture.second.join("тома.mvol.002");
    fs::write(&existing, b"existing")?;
    job.decide(Decision::VolumeFolder(fixture.second.clone()));
    let failure = wait_for_prompt(&job, 2, true);
    assert!(
        failure
            .error
            .unwrap()
            .contains("The volume already exists.")
    );
    assert_eq!(fs::read(&existing)?, b"existing");
    assert_eq!(fixture.second.read_dir()?.count(), 1);
    fixture.assert_sources(&saved)?;

    let retry = fixture.dir.path().join("retry");
    fs::create_dir(&retry)?;
    job.decide(Decision::VolumeFolder(retry.clone()));
    let progress = finish(&job);
    assert!(
        progress.errors.is_empty() && !progress.cancelled,
        "{progress:?}"
    );
    assert!(retry.join("тома.mvol.002").is_file());
    assert_eq!(fs::read(existing)?, b"existing");
    fixture.assert_sources(&saved)
}

#[test]
fn wcx_media_cannot_write_after_media_path_disappears_keeps_all_data() -> io::Result<()> {
    let fixture = JobFixture::new()?;
    let job = fixture.job(true);
    let saved = fixture.select_first(&job)?;
    let marker = fixture.second.join("keep.txt");
    fs::write(&marker, b"existing")?;
    let removed = fixture.second.join("removed media");
    fs::create_dir(&removed)?;
    fs::remove_dir(&removed)?;
    job.decide(Decision::VolumeFolder(removed.clone()));
    let failure = wait_for_prompt(&job, 2, true);
    assert!(failure.error.unwrap().contains("тома.mvol.002"));
    job.cancel();
    let progress = finish(&job);
    assert!(
        progress.cancelled && progress.done_sources.is_empty(),
        "{progress:?}"
    );
    assert!(!removed.exists());
    assert_eq!(fs::read(marker)?, b"existing");
    assert_eq!(fixture.second.read_dir()?.count(), 1);
    fixture.assert_sources(&saved)
}

#[test]
fn wcx_media_write_permission_failure_never_publishes_an_incomplete_volume() -> io::Result<()> {
    use crate::win::ntfs_security::{self, Descriptor};

    struct Restore(Descriptor, File);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = self.0.restore_access(&self.1);
        }
    }

    let fixture = JobFixture::new()?;
    let marker = fixture.second.join("keep.txt");
    fs::write(&marker, b"existing")?;
    let job = fixture.job(true);
    let saved = fixture.select_first(&job)?;
    let folder = ntfs_security::test_restore_handle(&fixture.second)?;
    let restore = Restore(Descriptor::private_directory(&folder)?, folder);
    ntfs_security::test_dacl(
        &fixture.second,
        "D:P(D;;0x2;;;WD)(A;OICI;FRFX;;;AU)(A;OICI;FR;;;SY)",
    )?;
    let denied = File::create_new(fixture.second.join("probe")).unwrap_err();
    assert_eq!(denied.kind(), io::ErrorKind::PermissionDenied);
    job.decide(Decision::VolumeFolder(fixture.second.clone()));
    assert!(
        wait_for_prompt(&job, 2, true)
            .error
            .unwrap()
            .contains("тома.mvol.002")
    );
    job.cancel();
    let progress = finish(&job);
    assert!(
        progress.cancelled && progress.done_sources.is_empty(),
        "{progress:?}"
    );
    drop(restore);
    assert_eq!(fs::read(marker)?, b"existing");
    assert_eq!(fixture.second.read_dir()?.count(), 1);
    fixture.assert_sources(&saved)
}
