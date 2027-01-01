use super::*;
use std::fs;
use std::time::Duration;
use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW};

fn write(path: &Path, attrs: u32) {
    fs::write(path, b"new").unwrap();
    let wide = crate::win::wide_path(path);
    unsafe {
        SetFileAttributesW(
            windows::core::PCWSTR(wide.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(attrs),
        )
        .unwrap()
    };
}

fn start(kind: OpKind, paths: &[&Path], dest: Option<PathBuf>) -> Job {
    Job::start(
        1,
        OpRequest {
            kind,
            sources: paths.iter().map(|p| Source::Fs(p.to_path_buf())).collect(),
            mask: "*.*".into(),
            dest: dest.map(Dest::Dir),
        },
        egui::Context::default(),
        None,
    )
}

fn wait(job: &Job, condition: impl Fn(&Progress) -> bool) -> Progress {
    let start = Instant::now();
    loop {
        let p = job.progress();
        if condition(&p) {
            return p;
        }
        if p.finished || start.elapsed() > Duration::from_secs(8) {
            job.cancel();
            panic!("Unexpected job state: {p:?}");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn delete_processes_ordinary_files_first_and_limits_all_to_matching_attributes() {
    let dir = tempfile::tempdir().unwrap();
    let [a, b, c, d] = ["A", "B", "система", "plain"].map(|s| dir.path().join(s));
    write(&a, ATTR_HIDDEN);
    write(&b, ATTR_HIDDEN);
    write(&c, ATTR_SYSTEM);
    fs::write(&d, b"plain").unwrap();
    let job = start(OpKind::Delete { recycle: false }, &[&a, &c, &b, &d], None);
    let p = wait(&job, |p| p.confirmation.is_some());
    let (change, path) = p.confirmation.unwrap();
    assert!(path.ends_with('A') && !d.exists() && a.exists() && b.exists());
    assert_eq!(p.confirmation_attrs, ATTR_HIDDEN);
    job.decide(Decision::ConfirmAll { change, path });
    wait(&job, |p| {
        p.confirmation.is_some() && p.confirmation_attrs == ATTR_SYSTEM
    });
    assert!(!a.exists() && !b.exists() && c.exists());
    job.decide(Decision::Skip);
    let p = wait(&job, |p| p.finished);
    assert!(p.errors.is_empty() && p.transfer_skipped && !p.cancelled);
    assert!(!a.exists() && !b.exists() && c.exists());
    assert_eq!(p.done_sources.len(), 3);
}

#[test]
fn changed_folder_asks_again_and_all_for_folders_does_not_authorize_hidden_children() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("ShareX");
    fs::create_dir(&folder).unwrap();
    write(&folder.join("hidden.png"), ATTR_HIDDEN);
    let job = start(OpKind::Delete { recycle: false }, &[&folder], None);
    let (change, path) = wait(&job, |p| p.confirmation.is_some())
        .confirmation
        .unwrap();
    fs::write(folder.join("new.png"), b"screenshot").unwrap();
    set_dir_mtime(&folder, SystemTime::now() - Duration::from_secs(60)).unwrap();
    job.decide(Decision::ConfirmChange {
        change,
        path: path.clone(),
    });
    wait(&job, |p| p.folder_changed && p.confirmation.is_some());
    job.decide(Decision::ConfirmAll { change, path });
    wait(&job, |p| {
        p.confirmation
            .as_ref()
            .is_some_and(|(_, path)| path.ends_with("hidden.png"))
    });
    job.decide(Decision::Skip);
    let p = wait(&job, |p| p.finished);
    assert!(p.errors.is_empty() && p.done_sources.is_empty());
    assert!(folder.join("hidden.png").exists() && !folder.join("new.png").exists());
}

#[test]
fn protected_prompts_wait_for_ordinary_files_in_all_approved_folders() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let top = root.join("hidden.png");
    let first = root.join("2026-12");
    let second = root.join("2027-01");
    let hidden = first.join("1/ChatGPT.png");
    let system = second.join("system.txt");
    fs::create_dir_all(first.join("1")).unwrap();
    fs::create_dir_all(second.join("clean")).unwrap();
    write(&top, ATTR_HIDDEN);
    write(&hidden, ATTR_HIDDEN);
    write(&system, ATTR_SYSTEM);
    for path in [
        first.join("1/ordinary.png"),
        first.join("plain.txt"),
        second.join("clean/ordinary.png"),
    ] {
        fs::write(path, b"plain").unwrap();
    }
    let job = start(
        OpKind::Delete { recycle: false },
        &[&top, &first, &second],
        None,
    );
    let (change, path) = wait(&job, |p| p.confirmation.is_some())
        .confirmation
        .unwrap();
    assert_eq!(
        change,
        Change::Delete {
            recycle: false,
            nonempty: true
        }
    );
    job.decide(Decision::ConfirmAll { change, path });
    let p = wait(&job, |p| {
        p.confirmation_attrs == ATTR_HIDDEN && p.confirmation.is_some()
    });
    assert_eq!((p.files_done, p.files_total), (3, 6));
    assert!(!first.join("1/ordinary.png").exists() && !first.join("plain.txt").exists());
    assert!(!second.join("clean").exists());
    assert!(top.exists() && hidden.exists() && system.exists());
    let (change, path) = p.confirmation.unwrap();
    job.decide(Decision::ConfirmAll { change, path });
    wait(&job, |p| {
        p.confirmation_attrs == ATTR_SYSTEM && p.confirmation.is_some()
    });
    job.decide(Decision::Skip);
    let p = wait(&job, |p| p.finished);
    assert!(p.errors.is_empty() && p.transfer_skipped, "{p:?}");
    assert!(!top.exists() && !first.exists());
    assert_eq!(fs::read(system).unwrap(), b"new");
    assert_eq!(p.done_sources, ["hidden.png", "2026-12"]);
}

#[test]
fn nested_delete_cancel_and_late_files_keep_the_parent_without_repeating_ordinary_work() {
    for cancel in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("2026-12(1)");
        let plain = folder.join("ordinary.png");
        let hidden = folder.join("hidden.png");
        let late = folder.join("new screenshot.png");
        fs::create_dir(&folder).unwrap();
        fs::write(&plain, b"plain").unwrap();
        write(&hidden, ATTR_HIDDEN);
        let job = Job::start_controlled(
            1,
            OpRequest {
                kind: OpKind::Delete { recycle: false },
                sources: vec![Source::Fs(folder.clone())],
                dest: None,
                mask: String::new(),
            },
            egui::Context::default(),
            None,
            None,
            CopyPolicy {
                confirm_nonempty_delete: false,
                ..Default::default()
            },
        );
        let (change, path) = wait(&job, |p| p.confirmation.is_some())
            .confirmation
            .unwrap();
        assert_eq!(path, hidden.display().to_string());
        assert!(!plain.exists());
        if cancel {
            job.cancel();
        } else {
            fs::write(&late, b"external").unwrap();
            job.decide(Decision::ConfirmChange { change, path });
        }
        let p = wait(&job, |p| p.finished);
        assert!(p.done_sources.is_empty() && folder.exists());
        assert_eq!(p.cancelled, cancel);
        assert_eq!(hidden.exists(), cancel);
        if cancel {
            assert!(p.errors.is_empty());
        } else {
            assert_eq!(fs::read(&late).unwrap(), b"external");
            assert_eq!(p.errors.len(), 1);
        }
    }
}

#[test]
fn skipping_one_protected_child_does_not_skip_other_children_or_delete_the_parent() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("source");
    fs::create_dir(&folder).unwrap();
    for name in ["one", "two"] {
        write(&folder.join(name), ATTR_HIDDEN);
    }
    let job = start(OpKind::Delete { recycle: false }, &[&folder], None);
    let (change, path) = wait(&job, |p| p.confirmation.is_some())
        .confirmation
        .unwrap();
    job.decide(Decision::ConfirmChange { change, path });
    let (_, kept) = wait(&job, |p| {
        p.confirmation_attrs == ATTR_HIDDEN && p.confirmation.is_some()
    })
    .confirmation
    .unwrap();
    job.decide(Decision::Skip);
    let (change, path) = wait(&job, |p| {
        p.confirmation
            .as_ref()
            .is_some_and(|(_, path)| path != &kept)
    })
    .confirmation
    .unwrap();
    job.decide(Decision::ConfirmChange {
        change,
        path: path.clone(),
    });
    let p = wait(&job, |p| p.finished);
    assert!(p.done_sources.is_empty() && p.transfer_skipped && p.errors.is_empty());
    assert_eq!(fs::read(kept).unwrap(), b"new");
    assert!(!Path::new(&path).exists());
}

#[test]
fn copy_and_move_defer_protected_sources_and_nested_conflicts_until_ordinary_files_finish() {
    for moving in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let dst = dir.path().join("out");
        let tree = dir.path().join("folder");
        let hidden = dir.path().join("hidden");
        let normal = dir.path().join("other");
        fs::create_dir(&tree).unwrap();
        fs::create_dir_all(dst.join("folder")).unwrap();
        write(&hidden, ATTR_HIDDEN | ATTR_SYSTEM);
        for p in [&normal, &tree.join("a"), &tree.join("b")] {
            fs::write(p, b"new").unwrap();
        }
        fs::write(dst.join("folder/a"), b"old").unwrap();
        let job = start(
            if moving { OpKind::Move } else { OpKind::Copy },
            &[&hidden, &tree, &normal],
            Some(dst.clone()),
        );
        let (change, path) = wait(&job, |p| p.confirmation.is_some())
            .confirmation
            .unwrap();
        assert_eq!(change, if moving { Change::Move } else { Change::Copy });
        assert_eq!(fs::read(dst.join("other")).unwrap(), b"new");
        assert_eq!(fs::read(dst.join("folder/b")).unwrap(), b"new");
        assert_eq!(normal.exists(), !moving);
        assert!(hidden.exists() && !dst.join("hidden").exists());
        job.decide(Decision::ConfirmChange { change, path });
        wait(&job, |p| p.conflict.is_some());
        assert_eq!(fs::read(dst.join("hidden")).unwrap(), b"new");
        assert_eq!(hidden.exists(), !moving);
        job.decide(Decision::Skip);
        let p = wait(&job, |p| p.finished);
        assert!(p.errors.is_empty(), "{p:?}");
        assert_eq!(p.done_sources, ["other", "hidden"]);
        assert_eq!(fs::read(tree.join("a")).unwrap(), b"new");
        assert_eq!(fs::read(dst.join("folder/a")).unwrap(), b"old");
    }
}

#[test]
fn move_into_new_folder_does_not_bypass_hidden_children_or_leave_completed_siblings() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("tree");
    let dst = dir.path().join("target");
    for sub in ["a", "b"] {
        fs::create_dir_all(src.join(sub)).unwrap();
        write(&src.join(sub).join("hidden"), ATTR_HIDDEN);
        fs::write(src.join(sub).join("ordinary"), b"plain").unwrap();
    }
    let job = start(OpKind::Move, &[&src], Some(dst.clone()));
    wait(&job, |p| p.confirmation.is_some());
    assert!(dst.join("tree/a/ordinary").exists() && dst.join("tree/b/ordinary").exists());
    job.decide(Decision::Skip);
    let (change, path) = wait(&job, |p| {
        p.confirmation
            .as_ref()
            .is_some_and(|(_, path)| path.ends_with(r"b\hidden"))
    })
    .confirmation
    .unwrap();
    job.decide(Decision::ConfirmChange { change, path });
    let p = wait(&job, |p| p.finished);
    assert!(p.errors.is_empty() && p.done_sources.is_empty(), "{p:?}");
    assert!(src.join("a/hidden").exists() && !src.join("b").exists());
    assert!(dst.join("tree/b/hidden").exists());
}

#[test]
fn ntfs_copy_with_a_filter_defers_hidden_files_and_preserves_the_filter() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("tree");
    let dst = dir.path().join("out");
    let plain = dir.path().join("ordinary.txt");
    fs::create_dir(&src).unwrap();
    write(&src.join("hidden.txt"), ATTR_HIDDEN);
    fs::write(src.join("ignored.bin"), b"ignore").unwrap();
    fs::write(&plain, b"first").unwrap();
    let rules = Box::new(TransferRules {
        spec: "*.txt".into(),
        preset: None,
        plugins: Vec::new(),
        relative_to: None,
        ignored: Default::default(),
    });
    let job = start(
        OpKind::CopyWithPermissions {
            verify: true,
            rules: Some(rules),
        },
        &[&src, &plain],
        Some(dst.clone()),
    );
    let (change, path) = wait(&job, |p| p.confirmation.is_some())
        .confirmation
        .unwrap();
    assert_eq!(change, Change::Copy);
    assert!(path.ends_with("hidden.txt"));
    assert_eq!(fs::read(dst.join("ordinary.txt")).unwrap(), b"first");
    job.decide(Decision::ConfirmChange { change, path });
    let p = wait(&job, |p| p.finished);
    assert!(p.errors.is_empty(), "{p:?}");
    assert_eq!(fs::read(dst.join("tree/hidden.txt")).unwrap(), b"new");
    assert!(!dst.join("tree/ignored.bin").exists());
}

#[test]
fn move_rechecks_the_source_after_waiting_for_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let dst = dir.path().join("out");
    fs::create_dir(&dst).unwrap();
    let src = dir.path().join("file");
    fs::write(&src, b"source").unwrap();
    fs::write(dst.join("file"), b"keep").unwrap();
    let job = start(OpKind::Move, &[&src], Some(dst.clone()));
    wait(&job, |p| p.conflict.is_some());
    fs::write(&src, b"changed during comparison").unwrap();
    job.decide(Decision::Overwrite);
    let p = wait(&job, |p| p.finished);
    assert_eq!(p.errors.len(), 1);
    assert!(p.done_sources.is_empty());
    assert_eq!(fs::read(src).unwrap(), b"changed during comparison");
    assert_eq!(fs::read(dst.join("file")).unwrap(), b"keep");
}

#[test]
fn cancelling_deferred_copy_keeps_completed_files_and_skips_pending_ones() {
    let dir = tempfile::tempdir().unwrap();
    let dst = dir.path().join("out");
    let [a, b, c] = ["A", "B", "plain"].map(|s| dir.path().join(s));
    write(&a, ATTR_SYSTEM);
    write(&b, ATTR_HIDDEN);
    fs::write(&c, b"plain").unwrap();
    let job = start(OpKind::Copy, &[&a, &b, &c], Some(dst.clone()));
    wait(&job, |p| p.confirmation.is_some());
    job.cancel();
    let p = wait(&job, |p| p.finished);
    assert!(p.cancelled && p.errors.is_empty());
    assert_eq!(p.done_sources, ["plain"]);
    assert_eq!(fs::read(dst.join("plain")).unwrap(), b"plain");
    assert!(a.exists() && b.exists() && c.exists());
    assert!(!dst.join("A").exists() && !dst.join("B").exists());
}

#[test]
fn delayed_move_keeps_replaced_target_and_source() {
    let dir = tempfile::tempdir().unwrap();
    let dst = dir.path().join("out");
    fs::create_dir(&dst).unwrap();
    let first = dir.path().join("first");
    let second = dir.path().join("second");
    for p in [&first, &second, &dst.join("first"), &dst.join("second")] {
        fs::write(p, b"test").unwrap();
    }
    let job = start(OpKind::Move, &[&first, &second], Some(dst.clone()));
    wait(&job, |p| p.conflict.is_some());
    fs::write(dst.join("second"), b"external change").unwrap();
    job.decide(Decision::OverwriteAll);
    let p = wait(&job, |p| p.finished);
    assert_eq!(p.errors.len(), 1);
    assert_eq!(p.done_sources, ["first"]);
    assert_eq!(fs::read(second).unwrap(), b"test");
    assert_eq!(fs::read(dst.join("second")).unwrap(), b"external change");
}

#[test]
fn delete_skip_all_keeps_only_matching_protected_items_for_one_job() {
    let dir = tempfile::tempdir().unwrap();
    let [a, b, both, plain] = ["A", "B", "система", "plain"].map(|s| dir.path().join(s));
    write(&a, ATTR_HIDDEN);
    write(&b, ATTR_HIDDEN);
    write(&both, ATTR_HIDDEN | ATTR_SYSTEM);
    fs::write(&plain, b"plain").unwrap();
    let job = start(
        OpKind::Delete { recycle: false },
        &[&a, &b, &both, &plain],
        None,
    );
    let p = wait(&job, |p| p.confirmation.is_some());
    let first = p.confirmation.unwrap();
    assert_eq!(p.confirmation_attrs, ATTR_HIDDEN);
    assert!(!plain.exists());
    job.decide(Decision::SkipAll);
    let p = wait(&job, |p| {
        p.confirmation.is_some() && p.confirmation.as_ref() != Some(&first)
    });
    let (change, path) = p.confirmation.unwrap();
    assert_eq!(p.confirmation_attrs, ATTR_HIDDEN | ATTR_SYSTEM);
    assert!(path.ends_with("система"));
    job.decide(Decision::ConfirmChange { change, path });
    let p = wait(&job, |p| p.finished);
    assert!(p.errors.is_empty() && p.transfer_skipped && !p.cancelled);
    assert_eq!(p.done_sources, ["plain", "система"]);
    assert!(!both.exists());
    for path in [&a, &b] {
        assert_eq!(fs::read(path).unwrap(), b"new");
    }

    let next = start(OpKind::Delete { recycle: false }, &[&a], None);
    let p = wait(&next, |p| p.confirmation.is_some());
    assert_eq!(p.confirmation.unwrap(), first);
    next.cancel();
    assert!(wait(&next, |p| p.finished).cancelled);
}
