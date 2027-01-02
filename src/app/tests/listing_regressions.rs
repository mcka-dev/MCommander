use super::*;

fn fill(dir: &Path, n: usize) {
    for i in 0..n {
        std::fs::write(dir.join(format!("a{i:05}.txt")), []).unwrap();
    }
}

fn settle(app: &mut App, ctx: &egui::Context) {
    let start = Instant::now();
    while app
        .panels
        .iter()
        .any(|panel| panel.tabs.iter().any(|tab| tab.loading.is_some()))
    {
        assert!(start.elapsed().as_secs() < 10);
        app.poll_background(ctx);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

fn setup(dir: &Path) -> (App, egui::Context) {
    let (mut app, ctx) = crate::ui::tests::test_app(dir, ViewMode::Full);
    app.cfg.refresh.changes = false;
    app.update_watches();
    settle(&mut app, &ctx);
    (app, ctx)
}

#[test]
fn rename_after_shell_new() {
    for count in [2047, 2048] {
        let dir = tempfile::tempdir().unwrap();
        fill(dir.path(), count - 1);
        let (mut app, ctx) = setup(dir.path());
        let side = app.active;
        std::fs::write(dir.path().join("created.txt"), []).unwrap();
        app.refresh_after_shell(side, dir.path());
        settle(&mut app, &ctx);
        assert!(app.atab().index_of("created.txt").is_some());
        assert_eq!(app.rename.as_ref().unwrap().original, "created.txt");
        app.finish_rename(false);
        for n in ["more.txt", "another.txt"] {
            std::fs::write(dir.path().join(n), []).unwrap();
        }
        app.refresh_after_shell(side, dir.path());
        settle(&mut app, &ctx);
        assert!(app.rename.is_none());
    }
}

#[test]
fn two_background_tabs() {
    let dir = tempfile::tempdir().unwrap();
    for n in ["A", "B"] {
        let path = dir.path().join(n);
        std::fs::create_dir(&path).unwrap();
        fill(&path, 2049);
    }
    let (mut app, ctx) = setup(dir.path());
    let side = app.active;
    for n in ["A", "B"] {
        let i = app.atab().index_of(n).unwrap();
        app.atab_mut().set_cursor(i);
        app.exec(&ctx, Cmd::OpenDirInNewTab);
    }
    settle(&mut app, &ctx);
    let tabs = &app.panels[side.index()].tabs;
    assert_eq!(tabs.len(), 3);
    assert_eq!(tabs[0].id, app.atab().id);
    assert_eq!(tabs[1].loc, Location::fs(dir.path().join("B")));
    assert_eq!(tabs[2].loc, Location::fs(dir.path().join("A")));
    for tab in &tabs[1..] {
        assert!(tab.index_of("a02048.txt").is_some());
    }
    app.exec(&ctx, Cmd::OpenDirInNewTab);
    let panel = &mut app.panels[side.index()];
    let cancel = panel.tabs[1].listing_cancel.clone().unwrap();
    panel.close_tab(1);
    assert!(cancel.load(Ordering::Relaxed));
    settle(&mut app, &ctx);
    assert_eq!(app.panels[side.index()].tabs.len(), 3);
}

#[test]
fn refresh_while_ready_message_is_queued() {
    let dir = tempfile::tempdir().unwrap();
    fill(dir.path(), 2049);
    let (mut app, ctx) = setup(dir.path());
    let side = app.active;
    app.refresh(side);
    assert!(app.atab().loading.is_some());
    loop {
        let msg = app
            .bg_rx
            .recv_timeout(std::time::Duration::from_secs(8))
            .unwrap();
        if matches!(&msg, BgMsg::Listed(reply) if reply.tab_id == app.atab().id) {
            app.bg_tx.send(msg).unwrap();
            break;
        }
    }
    std::fs::write(dir.path().join("later.txt"), []).unwrap();
    app.refresh(side);
    settle(&mut app, &ctx);
    assert!(
        app.atab().index_of("later.txt").is_some(),
        "lost second refresh"
    );
}

#[test]
fn cancel_mask_change() {
    let dir = tempfile::tempdir().unwrap();
    fill(dir.path(), 2049);
    let (mut app, ctx) = setup(dir.path());
    app.exec(&ctx, Cmd::ShowPrograms);
    assert!(app.atab_mut().cancel_listing());
    app.poll_background(&ctx);
    let t = app.atab();

    assert_eq!(t.filter, FileFilter::All);
    assert!(t.index_of("a00000.txt").is_some());
    app.exec(&ctx, Cmd::ShowPrograms);
    settle(&mut app, &ctx);
    assert_eq!(app.atab().filter, FileFilter::Programs);
    assert!(app.atab().index_of("a00000.txt").is_none());
    app.atab_mut()
        .set_search_text("abc".into(), Default::default());
    app.atab_mut().set_only_selected(true);
    app.exec(&ctx, Cmd::ShowAll);
    assert!(app.atab_mut().cancel_listing());
    assert_eq!(app.atab().filter, FileFilter::Programs);
    assert_eq!(app.atab().search_text, "abc");
    assert!(app.atab().only_selected);
    app.exec(&ctx, Cmd::ShowAll);
    settle(&mut app, &ctx);
    assert_eq!(app.atab().filter, FileFilter::All);
    assert!(app.atab().search_text.is_empty());
    assert!(!app.atab().only_selected);
    assert!(app.atab().index_of("a00000.txt").is_some());
}

fn exercise_cancel(app: &mut App, ctx: &egui::Context, target: Location, expected: &str) {
    let side = app.active;
    let origin = app.atab().loc.clone();
    for _ in 0..8 {
        app.go(side, target.clone(), None);
        let flag = app.atab().listing_cancel.clone().expect("background listing");
        let events = [true, false].map(|pressed| Event::Key {
            key: Key::Escape, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE,
        }).to_vec();
        ctx.run_ui(egui::RawInput { events, ..Default::default() }, |_| app.handle_input(ctx, &[]))
            .textures_delta.clear();
        assert!(flag.load(Ordering::Relaxed));
        assert!(app.atab().loading.is_none());
        assert_eq!(app.atab().loc, origin);
        app.go(side, target.clone(), Some(expected));
        settle(app, ctx);
        assert_eq!(app.atab().loc, target, "{:?}", app.atab().error);
        assert_eq!(app.atab().cursor_entry().unwrap().name, expected);
        app.go(side, origin.clone(), None);
        settle(app, ctx);
        assert_eq!(app.atab().loc, origin);
    }
}

#[test]
fn panel_cache_cancel_and_reenter_ftp_ftps_sftp() {
    use crate::remote::{ConnParams, Connection, Protocol, Secret, connect, live_tests, trust};
    use live_tests::servers;
    let root = live_tests::fixture();
    let state = tempfile::tempdir().unwrap();
    let (mut app, ctx) = setup(state.path());
    let tls = servers::self_signed(state.path());
    let ssh = servers::sftp(root.path(), "test", "test");
    let mut trust = live_tests::trust_in(state.path());
    trust.accepted.push(trust::cert_fingerprint(&tls.der));
    trust.store.save_host_key("127.0.0.1", ssh.port, &ssh.host_key.to_openssh().unwrap()).unwrap();
    for (protocol, port) in [
        (Protocol::Ftp, servers::ftp(root.path(), None)),
        (Protocol::Ftps, servers::ftp(root.path(), Some(&tls))),
        (Protocol::Sftp, ssh.port),
    ] {
        let mut params = ConnParams::new(protocol, "127.0.0.1");
        params.port = port;
        params.user = "test".into();
        params.password = Some(Secret("test".into()));
        params.key_file = Some(state.path().join("no-private-key"));
        let session = connect(&params, &trust).unwrap();
        let conn = Connection::new(params, "test".into(), trust.clone(), session);
        exercise_cancel(&mut app, &ctx, Location::Remote { conn, path: "/sub dir".into() }, "inner.txt");
    }
}

#[test]
fn panel_cache_cancel_and_reenter_wfx_and_wcx() {
    use crate::plugins::{Kind, Plugin, packer::Packers, tests::build_fixture};
    let dir = tempfile::tempdir().unwrap();
    let dll = build_fixture(dir.path());
    let archive = dir.path().join("архив.mcd");
    std::fs::write(&archive, "папка\\\nпапка\\текст.txt\n").unwrap();
    let mut packer = Plugin::new(dll.clone(), Kind::Packer, true);
    packer.archive_extension = ".mcd".into();
    let (mut app, ctx) = setup(dir.path());
    app.cfg.plugins = vec![Plugin::new(dll.clone(), Kind::FileSystem, true), packer];
    app.zips.set_packers(Packers::new(&app.cfg.plugins, &app.cfg.file));
    let wfx = Location::Wfx { module: Arc::new(dll), title: "Test".into(), dir: "\\cache\\".into() };
    exercise_cancel(&mut app, &ctx, wfx, "вложенный.txt");
    exercise_cancel(&mut app, &ctx, Location::Archive { archive, inner: "папка".into() }, "текст.txt");
}

#[test]
#[ignore = "requires access to the workspace through the local SMB administrative share"]
fn panel_cache_cancel_and_reenter_smb() {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
    let tmp = tempfile::tempdir_in(base).unwrap();
    let dir = tmp.path().join("Сеть Ⅳ");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("проверка.txt"), []).unwrap();
    let unc = format!(r"\\localhost\{}", dir.display().to_string().replacen(':', "$", 1));
    let (mut app, ctx) = setup(tmp.path());
    exercise_cancel(&mut app, &ctx, Location::fs(unc), "проверка.txt");
}
