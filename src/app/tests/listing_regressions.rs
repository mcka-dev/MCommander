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
