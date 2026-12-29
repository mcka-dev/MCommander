use super::*;
use crate::ops::{Decision, Job, OpKind};
use std::os::windows::fs::OpenOptionsExt;
use std::time::{Duration, Instant};

const RESTRICTED: &str = "D:P(A;OICI;FRFX;;;AU)(A;OICI;FR;;;SY)";
const WRITABLE: &str = "D:P(A;OICI;FA;;;OW)(A;OICI;FR;;;BU)";

struct RestoreAccess(security::Descriptor, File);

impl Drop for RestoreAccess {
    fn drop(&mut self) {
        let _ = self.0.restore_access(&self.1);
    }
}

fn dacl(path: &Path, sddl: &str) -> RestoreAccess {
    let file = security::test_restore_handle(path).unwrap();
    let restore = security::Descriptor::private_directory(&file).unwrap();
    let _ = security::test_dacl(path, sddl).unwrap();
    RestoreAccess(restore, file)
}

fn start(src: &Path, dest: &Path, rules: Option<Box<TransferRules>>) -> Job {
    Job::start(
        1,
        OpRequest {
            kind: OpKind::CopyWithPermissions {
                verify: true,
                rules,
            },
            sources: vec![Source::Fs(src.to_owned())],
            dest: Some(Dest::Dir(dest.to_owned())),
            mask: "*.*".into(),
        },
        egui::Context::default(),
        None,
    )
}

fn wait(job: &Job, mut during: impl FnMut(&crate::ops::Progress)) -> crate::ops::Progress {
    let start = Instant::now();
    loop {
        let progress = job.progress();
        if progress.finished {
            return progress;
        }
        during(&progress);
        assert!(
            start.elapsed() < Duration::from_secs(8),
            "NTFS copy did not finish: {progress:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn assert_no_stage(dir: &Path) {
    assert!(dir.read_dir().unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("mc-ntfs-copy-")
    }));
}

#[test]
fn ntfs_copy_publishes_unicode_tree_with_owner_and_acl() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("out");
    fs::create_dir(&dest).unwrap();
    check_unicode_tree_permissions(dir.path(), &dest);
}

#[test]
#[ignore = "set MCOMMANDER_TEST_NTFS_DEST to a writable test directory on a second local NTFS volume"]
fn ntfs_copy_preserves_tree_permissions_across_real_volumes() {
    let source = tempfile::tempdir().unwrap();
    let root = PathBuf::from(std::env::var_os("MCOMMANDER_TEST_NTFS_DEST")
        .expect("Set MCOMMANDER_TEST_NTFS_DEST"));
    let destination = tempfile::tempdir_in(root).unwrap();
    let drive = |path: &Path| crate::vfs::Location::fs(path.canonicalize().unwrap())
        .drive_letter().expect("Expected a local drive letter");
    let source_drive = drive(source.path());
    let destination_drive = drive(destination.path());
    assert_ne!(source_drive, destination_drive);
    for drive in [source_drive, destination_drive] {
        assert_eq!(crate::win::volume::read(drive).unwrap().filesystem, "NTFS");
    }
    check_unicode_tree_permissions(source.path(), destination.path());
}

fn check_unicode_tree_permissions(parent: &Path, dest: &Path) {
    let source = parent.join("папка 한글");
    let child = source.join("вложено");
    let file = child.join("данные.txt");
    fs::create_dir_all(&child).unwrap();
    fs::write(&file, b"source data").unwrap();
    let _root_security = dacl(&source, RESTRICTED);
    let _child_security = dacl(&child, WRITABLE);
    let _file_security = dacl(&file, RESTRICTED);
    let result = wait(&start(&source, dest, None), |_| {});
    assert!(result.errors.is_empty() && !result.cancelled, "{result:?}");
    let root = dest.join(source.file_name().unwrap());
    let nested = root.join("вложено");
    let copied = nested.join("данные.txt");
    assert_eq!(fs::read(&copied).unwrap(), b"source data");
    for (from, to) in [(&source, &root), (&child, &nested), (&file, &copied)] {
        assert_eq!(
            security::test_sddl(from).unwrap(),
            security::test_sddl(to).unwrap(),
            "{}",
            from.display()
        );
    }
    assert_eq!(fs::read(file).unwrap(), b"source data");
    assert_no_stage(dest);
}

#[test]
fn ntfs_copy_replaces_or_preserves_existing_file_as_one_unit() {
    for action in ["replace", "cancel", "locked"] {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out");
        fs::create_dir(&dest).unwrap();
        let source = dir.path().join("данные.txt");
        let target = dest.join("данные.txt");
        fs::write(&source, b"new data").unwrap();
        fs::write(&target, b"original").unwrap();
        let _source_security = dacl(&source, RESTRICTED);
        let _ = security::test_dacl(&target, WRITABLE).unwrap();
        let old_acl = security::test_sddl(&target).unwrap();
        let source_acl = security::test_sddl(&source).unwrap();
        let _lock = (action == "locked").then(|| {
            fs::OpenOptions::new()
                .read(true)
                .share_mode(3)
                .open(&target)
                .unwrap()
        });
        let job = start(&source, &dest, None);
        let mut answered = false;
        let progress = wait(&job, |p| {
            if p.conflict.is_some() && !answered {
                answered = true;
                job.decide(if action == "cancel" {
                    Decision::Cancel
                } else {
                    Decision::Overwrite
                });
            }
        });
        assert!(answered);
        match action {
            "replace" => {
                assert!(
                    progress.errors.is_empty() && !progress.cancelled,
                    "{progress:?}"
                );
                assert_eq!(fs::read(&target).unwrap(), b"new data");
                assert_eq!(security::test_sddl(&target).unwrap(), source_acl);
            }
            _ => {
                assert!(progress.cancelled || !progress.errors.is_empty());
                assert_eq!(fs::read(&target).unwrap(), b"original");
                assert_eq!(security::test_sddl(&target).unwrap(), old_acl);
            }
        }
        assert_eq!(fs::read(&source).unwrap(), b"new data");
        assert_eq!(security::test_sddl(&source).unwrap(), source_acl);
        assert_no_stage(&dest);
    }
}

#[test]
fn ntfs_tree_failure_keeps_the_source_and_does_not_publish_a_partial_folder() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let dest = dir.path().join("out");
    let file = source.join("a.txt");
    let locked = source.join("z.txt");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&dest).unwrap();
    fs::write(&file, b"copied first").unwrap();
    fs::write(&locked, b"locked").unwrap();
    let mut readonly = file.metadata().unwrap().permissions();
    readonly.set_readonly(true);
    fs::set_permissions(&file, readonly).unwrap();
    let _first_security = dacl(&file, RESTRICTED);
    let acl = security::test_sddl(&file).unwrap();
    let lock = fs::OpenOptions::new()
        .write(true)
        .share_mode(0)
        .open(&locked)
        .unwrap();
    let result = wait(&start(&source, &dest, None), |_| {});
    assert!(!result.errors.is_empty() && !result.cancelled);
    assert!(
        result.bytes_done != 0,
        "the first file should have been staged"
    );
    assert!(!dest.join("source").exists());
    assert_eq!(security::test_sddl(&file).unwrap(), acl);
    assert_eq!(fs::read(&file).unwrap(), b"copied first");
    drop(lock);
    assert_eq!(fs::read(&locked).unwrap(), b"locked");
    assert_no_stage(&dest);
    drop(_first_security);
    super::super::clear_readonly(&file);
}

#[test]
fn ntfs_filtered_merge_leaves_existing_directory_and_unselected_child_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let dest = dir.path().join("out");
    let target = dest.join("source");
    let unrelated = target.join("keep.bin");
    fs::create_dir(&source).unwrap();
    fs::create_dir_all(&target).unwrap();
    fs::write(source.join("copy.txt"), b"copy").unwrap();
    fs::write(source.join("skip.bin"), b"skip").unwrap();
    fs::write(&unrelated, b"keep").unwrap();
    let _ = security::test_dacl(&target, WRITABLE).unwrap();
    let target_acl = security::test_sddl(&target).unwrap();
    let keep_acl = security::test_sddl(&unrelated).unwrap();
    let _source_security = dacl(&source, RESTRICTED);
    let _file_security = dacl(&source.join("copy.txt"), RESTRICTED);
    let rules = Box::new(TransferRules {
        spec: "*.txt".into(),
        preset: None,
        plugins: Vec::new(),
        relative_to: None,
        ignored: Default::default(),
    });
    let result = wait(&start(&source, &dest, Some(rules)), |_| {});
    assert!(result.errors.is_empty() && !result.cancelled, "{result:?}");
    assert_eq!(security::test_sddl(&target).unwrap(), target_acl);
    assert_eq!(security::test_sddl(&unrelated).unwrap(), keep_acl);
    assert_eq!(fs::read(unrelated).unwrap(), b"keep");
    assert_eq!(fs::read(target.join("copy.txt")).unwrap(), b"copy");
    assert_eq!(
        security::test_sddl(&source.join("copy.txt")).unwrap(),
        security::test_sddl(&target.join("copy.txt")).unwrap()
    );
    assert!(!target.join("skip.bin").exists());
}

#[test]
fn ntfs_copy_preserves_inherited_entries_across_different_parent_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let dest = dir.path().join("out");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&dest).unwrap();
    let _ = security::test_dacl(&source, "D:P(A;OICI;FA;;;AU)(A;OICI;FR;;;SY)").unwrap();
    let _ = security::test_dacl(&dest, WRITABLE).unwrap();
    let file = source.join("inherited.txt");
    fs::write(&file, b"data").unwrap();
    let acl = security::test_sddl(&file).unwrap();
    assert!(acl.contains("ID"), "expected an inherited ACE in {acl}");
    let result = wait(&start(&file, &dest, None), |_| {});
    assert!(result.errors.is_empty(), "{result:?}");
    let copied = security::test_sddl(&dest.join("inherited.txt")).unwrap();
    assert_inherited_file_security_preserved(&acl, &copied);
    assert_eq!(security::test_sddl(&file).unwrap(), acl);
}

fn assert_inherited_file_security_preserved(acl: &str, copied: &str) {
    let (source_header, source_entries) = acl.split_once('(').unwrap();
    let (target_header, target_entries) = copied.split_once('(').unwrap();
    assert_eq!(
        source_header.split_once("D:").unwrap().0,
        target_header.split_once("D:").unwrap().0
    );
    assert!(target_header.contains("D:P"), "{copied}");
    assert_eq!(target_entries, source_entries.replace(";ID;", ";;"));
}

#[test]
fn ntfs_copy_cancelled_during_data_transfer_keeps_old_bytes_and_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("out");
    fs::create_dir(&dest).unwrap();
    let source = dir.path().join("large.dat");
    let target = dest.join("large.dat");
    let data = vec![45u8; 2 * 1024 * 1024];
    fs::write(&source, &data).unwrap();
    fs::write(&target, b"original").unwrap();
    let _source_security = dacl(&source, RESTRICTED);
    let _ = security::test_dacl(&target, WRITABLE).unwrap();
    let source_acl = security::test_sddl(&source).unwrap();
    let target_acl = security::test_sddl(&target).unwrap();
    let control = std::sync::Arc::new(crate::transfer_queue::Control::default());
    control.set(false, 1);
    let job = Job::start_controlled(
        1,
        OpRequest {
            kind: OpKind::CopyWithPermissions {
                verify: true,
                rules: None,
            },
            sources: vec![Source::Fs(source.clone())],
            dest: Some(Dest::Dir(dest.clone())),
            mask: "*.*".into(),
        },
        egui::Context::default(),
        None,
        Some(control),
        Default::default(),
    );
    let mut overwrite = false;
    let result = wait(&job, |p| {
        if p.conflict.is_some() && !overwrite {
            overwrite = true;
            job.decide(Decision::Overwrite);
        }
        if p.bytes_done > 0 {
            job.cancel();
        }
    });
    assert!(result.cancelled && result.errors.is_empty(), "{result:?}");
    assert!(result.bytes_done != 0 && result.files_done == 0);
    assert_eq!(fs::read(&source).unwrap(), data);
    assert_eq!(fs::read(&target).unwrap(), b"original");
    assert_eq!(security::test_sddl(&source).unwrap(), source_acl);
    assert_eq!(security::test_sddl(&target).unwrap(), target_acl);
    assert_no_stage(&dest);
}

#[test]
fn ntfs_tree_publish_collision_does_not_replace_the_concurrent_destination() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let dest = dir.path().join("out");
    let target = dest.join("source");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&dest).unwrap();
    let _folder_permissions = dacl(&source, WRITABLE);
    let data = vec![34u8; 2 * 1024 * 1024];
    let file = source.join("data");
    fs::write(&file, &data).unwrap();
    let _file_permissions = dacl(&file, RESTRICTED);
    let control = std::sync::Arc::new(crate::transfer_queue::Control::default());
    control.set(false, 1);
    let job = Job::start_controlled(
        1,
        OpRequest {
            kind: OpKind::CopyWithPermissions {
                verify: true,
                rules: None,
            },
            sources: vec![Source::Fs(source.clone())],
            dest: Some(Dest::Dir(dest.clone())),
            mask: "*.*".into(),
        },
        egui::Context::default(),
        None,
        Some(control.clone()),
        Default::default(),
    );
    let mut old_acl = None;
    let result = wait(&job, |p| {
        if p.bytes_done > 0 && old_acl.is_none() {
            fs::create_dir(&target).unwrap();
            fs::write(target.join("keep.txt"), b"keep").unwrap();
            old_acl = Some(security::test_sddl(&target).unwrap());
            control.set(false, 0);
        }
    });
    assert!(
        !result.cancelled && !result.errors.is_empty() && result.files_done == 0,
        "{result:?}"
    );
    assert_eq!(security::test_sddl(&target).unwrap(), old_acl.unwrap());
    assert_eq!(fs::read(target.join("keep.txt")).unwrap(), b"keep");
    assert!(!target.join("data").exists());
    assert_eq!(fs::read(file).unwrap(), data);
    assert_no_stage(&dest);
}

#[test]
fn ntfs_copy_preserves_the_source_when_destination_is_its_hard_link() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("out");
    fs::create_dir(&dest).unwrap();
    let source = dir.path().join("item");
    let target = dest.join("item");
    fs::write(&source, b"keep original").unwrap();
    fs::hard_link(&source, &target).unwrap();
    let acl = security::test_sddl(&source).unwrap();
    let job = start(&source, &dest, None);
    let mut answered = false;
    let result = wait(&job, |p| {
        if p.conflict.is_some() && !answered {
            answered = true;
            job.decide(Decision::Overwrite);
        }
    });
    assert!(answered && !result.errors.is_empty(), "{result:?}");
    assert_eq!(security::test_sddl(&source).unwrap(), acl);
    assert_eq!(fs::read(&target).unwrap(), b"keep original");
    fs::write(&source, b"still linked").unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"still linked");
    assert_no_stage(&dest);
}

#[test]
#[ignore = "requires an elevated Windows token with SeSecurityPrivilege and SeRestorePrivilege"]
fn ntfs_copy_preserves_another_owner_and_audit_acl() {
    let privilege = security::AuditPrivilege::enable().expect("Cannot acquire a thread token");
    assert!(privilege.audit, "SeSecurityPrivilege is required");
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("out");
    fs::create_dir(&dest).unwrap();
    let source = dir.path().join("file.txt");
    fs::write(&source, b"audit test").unwrap();
    security::test_owner_and_audit(&source).unwrap();
    let original = security::test_sddl_with_audit(&source, true).unwrap();
    assert!(
        original.starts_with("O:BA") && original.contains("(AU;"),
        "{original}"
    );
    let result = wait(&start(&source, &dest, None), |_| {});
    assert!(result.errors.is_empty(), "{result:?}");
    let target = dest.join("file.txt");
    assert_eq!(
        security::test_sddl_with_audit(&target, true).unwrap(),
        original
    );
    assert_eq!(fs::read(target).unwrap(), b"audit test");
}

#[test]
#[ignore = "requires MCOMMANDER_TEST_NTFS_SMB_ROOT on a writable NTFS SMB share"]
fn ntfs_copy_through_a_real_smb_share() {
    use std::path::{Component, Prefix};
    let root = PathBuf::from(
        std::env::var_os("MCOMMANDER_TEST_NTFS_SMB_ROOT")
            .expect("Set MCOMMANDER_TEST_NTFS_SMB_ROOT"),
    );
    assert!(
        matches!(root.components().next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..)))
    );
    let local = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir_in(root).unwrap();
    let parent = local.path().join("source");
    fs::create_dir(&parent).unwrap();
    let _parent_security = dacl(&parent, "D:P(A;OICI;FA;;;AU)(A;OICI;FR;;;SY)");
    let source = parent.join("данные.txt");
    fs::write(&source, b"SMB NTFS copy").unwrap();
    let acl = security::test_sddl(&source).unwrap();
    assert!(acl.contains(";ID;"), "{acl}");
    let result = wait(&start(&source, remote.path(), None), |_| {});
    assert!(result.errors.is_empty(), "{result:?}");
    let copied = remote.path().join("данные.txt");
    assert_eq!(fs::read(&copied).unwrap(), b"SMB NTFS copy");
    let copied_acl = security::test_sddl(&copied).unwrap();
    assert_inherited_file_security_preserved(&acl, &copied_acl);
    let back = local.path().join("back");
    fs::create_dir(&back).unwrap();
    let result = wait(&start(&copied, &back, None), |_| {});
    assert!(result.errors.is_empty(), "{result:?}");
    let round_trip = back.join("данные.txt");
    assert_inherited_file_security_preserved(&acl, &security::test_sddl(&round_trip).unwrap());
    assert_eq!(fs::read(round_trip).unwrap(), b"SMB NTFS copy");
    assert_eq!(fs::read(&source).unwrap(), b"SMB NTFS copy");
    assert_eq!(security::test_sddl(&source).unwrap(), acl);
    assert_no_stage(remote.path());
}
