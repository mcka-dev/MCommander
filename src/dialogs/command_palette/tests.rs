use super::*;
use crate::{config::ViewMode, ui::tests::test_app};
#[test]
fn command_palette_custom_menu_and_metadata_do_not_leak_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _) = test_app(dir.path(), ViewMode::Brief);
    std::fs::write(
        dir.path().join("custom.mnu"),
        r#"POPUP "&Tools"
POPUP "&Reports"
MENUITEM "&Compare notes", 2022
MENUITEM "Future", cm_UnknownFutureCommand
END_POPUP
END_POPUP
STARTMENU
"#,
    )
    .unwrap();
    std::fs::write(
        app.user_command_file(),
        "[em_demo]\ncmd=secretProgram.exe\nparam=privateArgument123\n",
    )
    .unwrap();
    app.custom_menu = crate::main_menu_file::Layout::from_setting("custom.mnu", &app.cfg.file).unwrap();
    app.cmdline = "sessionDraft123".into();
    app.reload_start_menu();
    assert!(unavailable(&app, &Cmd::StartMenuItem(1)).is_none());
    assert!(needs_confirmation(&app, &Cmd::StartMenuItem(1)));
    assert!(unavailable(&app, &Cmd::StartMenuItem(999)).is_some());
    let Dialog::Palette(mut state) = open(&app) else {
        panic!()
    };
    state.query = "reports notes".into();
    state.update(&app.palette_recent);
    let found = &state.index[state.results.current().unwrap()];
    assert_eq!(found.target.path, "Tools  ›  Reports");
    assert!(matches!(found.target.target, Target::Command(Cmd::CompareContent)));
    state.query = "em_demo".into();
    state.update(&app.palette_recent);
    let found = &state.index[state.results.current().unwrap()];
    assert!(matches!(&found.target.target,Target::Command(cmd) if needs_confirmation(&app,cmd)));
    for query in ["privateArgument123", "secretProgram.exe", "sessionDraft123"] {
        state.query = query.into();
        state.update(&app.palette_recent);
        assert!(state.results.hits.is_empty());
    }
    state.query = "future".into();
    state.update(&app.palette_recent);
    assert!(state.index[state.results.current().unwrap()].target.disabled.is_some());
}

#[test]
fn command_palette_catalog_and_ranking() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _) = test_app(dir.path(), ViewMode::Brief);
    let Dialog::Palette(mut state) = open(&app) else {
        panic!()
    };
    println!(
        "catalog {} commands {} settings {}",
        state.index.len(),
        commands::tc_commands().len(),
        options::SETTINGS.len()
    );
    for cmd in commands::tc_commands() {
        state.query = cmd.name.into();
        state.update(&app.palette_recent);
        assert!(
            matches!(&state.index[state.results.current().unwrap()].target.target,Target::Command(c) if c==&cmd.cmd),
            "{}",
            cmd.name
        );
    }
    for (_, rows) in commands::main_menu()
        .into_iter()
        .chain([("Help", commands::help_menu())])
    {
        for cmd in rows.into_iter().filter_map(|r| r.cmd) {
            assert!(
                state
                    .index
                    .iter()
                    .any(|e| matches!(&e.target.target,Target::Command(c) if *c==cmd))
            );
        }
    }
    for setting in options::SETTINGS.iter() {
        state.query = format!("settings:{}", setting.title);
        state.update(&app.palette_recent);
        assert!(
            state
                .results
                .hits
                .iter()
                .any(|i| matches!(state.index[*i].target.target,Target::Setting(s) if s==setting.target)),
            "{}",
            setting.title
        );
    }
    for (query, cmd) in [
        ("", Cmd::Options),
        ("cm_Config", Cmd::Options),
        ("2022", Cmd::CompareContent),
        ("compare content", Cmd::CompareContent),
        ("сравнить папки", Cmd::CompareDirs),
        ("commands:сщьзфку", Cmd::CompareContent),
        ("ftp hidden", Cmd::FtpHiddenFiles),
        ("Ctrl+Shift+O", Cmd::CmdCopyTargetPath),
    ] {
        state.query = query.into();
        state.update(&app.palette_recent);
        let hit = &state.index[state.results.current().unwrap()];
        assert!(
            matches!(&hit.target.target,Target::Command(c) if *c==cmd),
            "{query} => {}",
            hit.title
        );
    }
    for (query, term) in [
        ("InterfaceScale", "Interface scale"),
        ("масштаб", "Interface scale"),
        ("ShowHidden", "Show hidden files"),
        ("settings:ftp hidden", "Request hidden files"),
        ("корзина", "Delete to recycle"),
        ("VerifyCopy", "Verify after copying"),
        ("UseEverythingInstance", "Everything instance"),
    ] {
        state.query = query.into();
        state.update(&app.palette_recent);
        let hit = &state.index[state.results.current().unwrap()];
        assert!(hit.title.starts_with(term), "{query} => {}", hit.title);
    }
    state.query = "😀".repeat(2000);
    state.update(&app.palette_recent);
    assert!(state.results.hits.is_empty());
}
#[test]
fn command_palette_recent_is_bounded_unique_and_keeps_settings_separate() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _) = test_app(dir.path(), ViewMode::Brief);
    let setting = options::SETTINGS
        .iter()
        .find(|e| e.title == "Interface scale")
        .unwrap()
        .target;
    let history = &mut app.palette_recent;
    for command in [
        Cmd::Search,
        Cmd::CompareContent,
        Cmd::SetDarkMode(true),
        Cmd::SetDarkMode(false),
        Cmd::Options,
        Cmd::SetDarkMode(true),
    ] {
        history.remember(&Target::Command(command));
    }
    history.remember(&Target::Setting(setting));
    assert_eq!(history.0.len(), 5);
    assert_eq!(history.position(&Target::Command(Cmd::Search)), None);
    assert_eq!(history.position(&Target::Command(Cmd::SetDarkMode(true))), Some(1));
    let Dialog::Palette(mut state) = open(&app) else {
        panic!()
    };
    state.update(&app.palette_recent);
    let selection = |state: &State| state.index[state.results.current().unwrap()].target.target.clone();
    assert!(matches!(selection(&state), Target::Setting(s) if s == setting));
    assert_eq!(state.results.hits.len(), state.index.len());
    for query in ["commands:", "cm_EnableDarkMode", "2951"] {
        state.query = query.to_string();
        state.update(&app.palette_recent);
        assert!(matches!(selection(&state), Target::Command(Cmd::SetDarkMode(true))));
    }
    state.query = "cm_DisableDarkMode".into();
    state.update(&app.palette_recent);
    assert!(matches!(selection(&state), Target::Command(Cmd::SetDarkMode(false))));
    for query in ["---", "_", ":", "commands:..."] {
        state.query = query.into();
        state.update(&app.palette_recent);
        assert_eq!(state.results.current(), None);
    }
    state.query.clear();
    state.update(&app.palette_recent);
    assert!(matches!(selection(&state), Target::Setting(s) if s == setting));
}

#[test]
fn command_palette_recent_excludes_private_or_dangerous_actions() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _) = test_app(dir.path(), ViewMode::Brief);
    assert!(needs_confirmation(&app, &Cmd::ImportTc));
    for cmd in [
        Cmd::Run("secret".into()),
        Cmd::UserCommand {
            name: "em_test".into(),
            params: "secret".into(),
        },
        Cmd::StartMenuItem(1),
        Cmd::Delete,
        Cmd::DeleteNow,
        Cmd::ClipPaste,
        Cmd::ImportTc,
        Cmd::FrequentFolder(dir.path().into()),
        Cmd::CommandPalette,
    ] {
        app.palette_recent.remember(&Target::Command(cmd));
    }
    app.palette_recent.remember(&Target::Unknown);
    assert!(app.palette_recent.0.is_empty());
}

#[test]
#[ignore = "Release measurements, run with --ignored --nocapture"]
fn command_palette_latency() {
    use std::time::Instant;
    let dir = tempfile::tempdir().unwrap();
    let (app, _) = test_app(dir.path(), ViewMode::Brief);
    let measure = |n: usize, mut f: Box<dyn FnMut(usize) + '_>| {
        let mut times = Vec::with_capacity(n);
        for i in 0..n + 20 {
            let t = Instant::now();
            f(i);
            if i >= 20 {
                times.push(t.elapsed().as_micros())
            }
        }
        times.sort_unstable();
        println!(
            "n={n} p50/p95/p99/max us {}/{}/{}/{}",
            times[n / 2],
            times[n * 95 / 100],
            times[n * 99 / 100],
            times[n - 1]
        );
    };
    measure(
        100,
        Box::new(|_| {
            std::hint::black_box(open(&app));
        }),
    );
    let Dialog::Palette(mut state) = open(&app) else {
        panic!()
    };
    for size in [state.index.len(), 1000, 10000] {
        if size != state.index.len() {
            state.index = (0..size)
                .map(|i| {
                    Entry::new(
                        Item {
                            path: String::new(),
                            key: String::new(),
                            binding: None,
                            checked: false,
                            disabled: None,
                            target: Target::Command(Cmd::ColumnSet(i)),
                        },
                        format!("Synthetic command {i}"),
                        "example file copy",
                        "",
                    )
                })
                .collect();
        }
        println!("size {}", state.index.len());
        measure(
            1000,
            Box::new(|i| {
                state.query = [
                    "cm_Config",
                    "toggle",
                    "сщьзфку",
                    "масштаб",
                    "copy",
                    "settings:ftp",
                    "not_found_qxz",
                    "2022",
                    "View",
                    "",
                ][i % 10]
                    .into();
                state.update(&app.palette_recent);
                std::hint::black_box(&state.results);
            }),
        );
    }
}
