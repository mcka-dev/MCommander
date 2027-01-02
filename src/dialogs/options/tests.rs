use super::*;
use crate::{config::ViewMode, ui::tests::test_app};

#[test]
fn options_search_reveals_required_controls_without_changing_their_values() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _) = test_app(tmp.path(), ViewMode::Brief);
    app.cfg.operation_log.enabled = true;
    app.cfg.operation_log.rotation = crate::operation_log::Rotation::Never;
    app.cfg.thumbnails.labels_enabled = false;
    app.cfg.thumbnails.zoom_percent = 130;
    let target = |title: &str| SETTINGS.iter().find(|e| e.title == title).unwrap().target;
    for (query, expected) in [
        ("Thumbnail labels", "Show details under file names"),
        ("Thumbnail zoom", "Thumbnail zoom"),
        ("Keep copies", "Rotation"),
    ] {
        let found = target(query);
        let Dialog::Options {
            config, state, page, ..
        } = open(&app.cfg, found.route(), Some(found))
        else {
            panic!()
        };
        assert_eq!(page, found.route());
        assert_eq!(state.mark, Some(target(expected)));
        assert!(!config.thumbnails.labels_enabled);
        assert_eq!(config.thumbnails.zoom_percent, 130);
        assert_eq!(config.operation_log.rotation, crate::operation_log::Rotation::Never);
    }
}
#[test]
fn options_all_search_targets_and_command_routes() {
    let tmp = tempfile::tempdir().unwrap();
    let (app, ctx) = test_app(tmp.path(), ViewMode::Brief);
    ctx.all_styles_mut(|s| s.animation_time = 0.);
    for c in crate::commands::tc_commands() {
        if let Cmd::ConfigurePage(p) = c.cmd {
            let Dialog::Options { page, .. } = open(&app.cfg, p, None) else {
                panic!()
            };
            assert!(PAGES.iter().any(|e| e.route == page), "{}", c.name);
        }
    }
    for entry in SETTINGS.iter() {
        let target = entry.target;
        let Dialog::Options {
            mut config,
            mut page,
            mut state,
            mut font_error,
        } = open(&app.cfg, target.route(), Some(target))
        else {
            panic!()
        };
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(458., 300.))),
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                ui.set_width(398.);
                ui.set_max_height(224.);
                assert!(state.body(ui, &mut page, &mut config, &mut font_error).is_none());
                assert!(
                    ui.min_rect().width() <= 402.,
                    "{} overflows: {:?}",
                    entry.title,
                    ui.min_rect()
                );
            })
            .textures_delta
            .clear();
        }
        assert!(!state.jump, "{}", entry.title);
        assert_eq!(page, target.route());
        assert!(font_error.is_none());
    }
}
#[test]
fn options_immediate_history_preserves_unknown_keys_and_unrelated_sections() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _) = test_app(tmp.path(), ViewMode::Brief);
    let path = &app.cfg.file;
    std::fs::write(path,"[Configuration]\nTheme=light\n[LeftHistory]\n0=old\nVisible0=1\nExtra=keep\n[FrequentFolders]\nPath0=untouched\n").unwrap();
    app.cfg.directory_history = Default::default();
    app.cfg.save_history_only(false).unwrap();
    let saved = crate::ini::Ini::load(path).unwrap();
    assert_eq!(saved.get("Configuration", "Theme"), Some("light"));
    assert_eq!(saved.get("LeftHistory", "Extra"), Some("keep"));
    assert_eq!(saved.get("LeftHistory", "0"), None);
    assert_eq!(saved.get("LeftHistory", "Visible0"), None);
    assert_eq!(saved.get("FrequentFolders", "Path0"), Some("untouched"));
}
#[test]
fn options_locked_profile_is_retryable_and_cancel_does_not_publish() {
    use std::os::windows::fs::OpenOptionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, ctx) = test_app(tmp.path(), ViewMode::Brief);
    app.cfg.save().unwrap();
    let before = std::fs::read(&app.cfg.file).unwrap();
    let original = app.cfg.show_hidden;
    let Dialog::Options {
        mut config, mut state, ..
    } = open(&app.cfg, OptionsPage::General, None)
    else {
        panic!()
    };
    config.show_hidden = !original;
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&app.cfg.file)
        .unwrap();
    assert!(publish(&mut app, &ctx, &config, &mut state, false).is_err());
    assert_eq!(app.cfg.show_hidden, original);
    assert_eq!(std::fs::read(&app.cfg.file).unwrap(), before);
    drop(lock);
    publish(&mut app, &ctx, &config, &mut state, false).unwrap();
    assert_eq!(Config::load(app.cfg.file.clone()).show_hidden, !original);
}
