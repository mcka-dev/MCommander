use super::{dialog_key, draw_frame, test_app};
use crate::app::App;
use crate::archive::{Format, PackSettings, external};
use crate::config::ViewMode;
use crate::dialogs::Dialog;
use crate::panel::Side;
use crate::vfs::Location;
use egui::{Context, Key};
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[test]
fn lister_html_bookmarks_open_from_command_and_standalone_arguments() -> io::Result<()> {
    let files = tempfile::tempdir()?;
    let html = files.path().join("отчет.html");
    fs::write(&html, "<h1>Отчет</h1><p id='раздел'>Данные</p>")?;
    let name = "отчет.html#раздел";
    let (mut app, ctx) = test_app(files.path(), ViewMode::Brief);
    app.run_command_line(&format!(r#"cm_List /T5C65001 "{name}""#), false);
    let viewer = app.viewers.last().unwrap();
    assert_eq!(viewer.display_state().0, html);
    assert_eq!(viewer.startup_text_position(), Some((1, 0)));
    app.start_standalone(
        &ctx,
        crate::app::Standalone::Lister,
        [Some(files.path().join(name).display().to_string()), None],
        "",
    );
    let viewer = app.viewers.last().unwrap();
    assert_eq!(viewer.display_state().1, crate::viewer::Mode::Html);
    assert_eq!(viewer.startup_text_position(), Some((1, 0)));

    let literal = files.path().join(name);
    fs::write(&literal, "Literal name")?;
    app.run_command_line(&format!(r#"cm_List /T5 "{name}""#), false);
    let viewer = app.viewers.last().unwrap();
    assert_eq!(viewer.display_state().0, literal);
    assert_eq!(viewer.startup_text_position(), None);
    Ok(())
}

#[test]
fn imported_rename_and_undo_continue_only_after_successful_changes() -> io::Result<()> {
    let work = tempfile::tempdir()?;
    let source = work.path().join("draft-001.txt");
    let destination = work.path().join("report-001.txt");
    fs::write(&source, b"draft")?;
    fs::write(&destination, b"keep existing")?;
    let (mut app, ctx) = test_app(work.path(), ViewMode::Brief);
    app.cfg.import_tc_audit(&crate::ini::Ini::parse(concat!(
        "[Rename]\n",
        "Report_name=[N]\nReport_ext=[E]\n",
        "Report_search=draft-(\\d+)\nReport_replace=report-$1\n",
        "Report_params=0|1|1|1|1|0|0|0|1\n",
    )));
    let command = r#"SELECTFILES draft-001.txt,MULTIRENAME ==Report,cm_MkDir /N="after rename"G"#;
    app.run_command_line(command, false);
    pump_until(&mut app, &ctx, |app| {
        matches!(app.dialog, Some(Dialog::Message { error: true, .. }))
    });
    assert_eq!(fs::read(&source)?, b"draft");
    assert_eq!(fs::read(&destination)?, b"keep existing");
    assert!(!work.path().join("after rename").exists());
    app.dialog = None;
    fs::remove_file(&destination)?;
    app.run_command_line(command, false);
    assert!(super::finish_command_transfers(&mut app, &ctx).is_empty());
    assert_eq!(fs::read(&destination)?, b"draft");
    assert!(!source.exists());
    assert!(work.path().join("after rename").exists());

    app.run_command_line(r#"MULTIRENAME <UNDO>,cm_MkDir /N="after undo"G"#, false);
    assert!(super::finish_command_transfers(&mut app, &ctx).is_empty());
    assert_eq!(fs::read(&source)?, b"draft");
    assert!(!destination.exists());
    assert!(work.path().join("after undo").exists());
    app.run_command_line(r#"MULTIRENAME <UNDO>,cm_MkDir /N="unexpected"G"#, false);
    assert!(matches!(
        app.dialog,
        Some(Dialog::Message { error: true, .. })
    ));
    assert!(!work.path().join("unexpected").exists());
    Ok(())
}

#[track_caller]
fn pump_until(app: &mut App, ctx: &Context, mut done: impl FnMut(&mut App) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        draw_frame(app, ctx, vec![]);
        if done(app) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "Command chain timed out: WFX jobs={}, chains={}, selection={:?}, status={}",
            app.wfx_jobs.len(),
            app.button_chains.len(),
            app.selection_result,
            app.toast.as_ref().map_or("", |t| &t.text)
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "requires installed 7-Zip, RAR, ARJ and LHA CLIs"]
fn real_external_packers_stop_move_chains_and_keep_both_versions() -> io::Result<()> {
    let configured = |name| std::env::var(name).map_err(io::Error::other);
    let profiles = external::Profiles {
        seven_zip: configured("MCOMMANDER_TEST_7ZIP_EXE")?,
        rar: configured("MCOMMANDER_TEST_RAR_EXE")?,
        arj: configured("MCOMMANDER_TEST_ARJ_EXE")?,
        lha: configured("MCOMMANDER_TEST_LHA_EXE")?,
        prefer_external_zip: true,
    };
    for (ext, format) in [
        ("zip", Format::Zip),
        ("7z", Format::SevenZ),
        ("rar", Format::Rar),
        ("arj", Format::Legacy("ARJ")),
        ("lzh", Format::Legacy("LZH")),
    ] {
        let work = tempfile::tempdir()?;
        let source_folder = work.path().join("source");
        fs::create_dir(&source_folder)?;
        let source = source_folder.join("report.txt");
        let archive = work.path().join(format!("data.{ext}"));
        let program = profiles.program(format)?;
        fs::write(&source, b"old destination")?;
        external::update(
            &program,
            &archive,
            &[crate::archive::AddItem {
                source: source.clone(),
                name: "report.txt".into(),
            }],
            None,
            &PackSettings::default(),
            &AtomicBool::new(false),
        )?;
        fs::write(&source, b"new source")?;
        let (mut app, ctx) = test_app(&source_folder, ViewMode::Brief);
        app.cfg.external_packers = profiles.clone();
        assert_archive_move_stops(&mut app, &ctx, &archive, &source)?;
    }
    Ok(())
}

pub(crate) fn assert_archive_move_stops(
    app: &mut App,
    ctx: &Context,
    archive: &std::path::Path,
    source: &std::path::Path,
) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let name = source.file_name().unwrap().to_str().unwrap();
    let source_folder = source.parent().unwrap();
    let ext = archive.extension().unwrap().to_str().unwrap();
    let original = fs::read(archive)?;
    let original_source = fs::read(source)?;
    app.go(
        Side::Left,
        Location::Archive {
            archive: archive.into(),
            inner: String::new(),
        },
        None,
    );
    pump_until(app, ctx, |app| {
        let target = app.tab(Side::Left);
        assert!(target.error.is_none(), "{ext}: {:?}", target.error);
        target.loading.is_none()
            && matches!(&target.loc, Location::Archive { archive: path, .. } if path == archive)
            && target.index_of(name).is_some()
    });
    for (scenario, mode) in [("conflict", 3), ("cancel", 1), ("write denied", 2)] {
        let lock = (mode == 2)
            .then(|| {
                fs::OpenOptions::new()
                    .read(true)
                    .share_mode(1)
                    .open(archive)
            })
            .transpose()?;
        app.run_command_line(
            &format!(r#"SELECTFILES "{name}",cm_RenMov /O{mode}G,cm_MkDir /N="continued"G"#),
            false,
        );
        assert!(!app.button_chains.is_empty(), "{ext}: {scenario}");
        let job = &app.jobs[0];
        if mode == 1 {
            super::wait_for_job(job, |progress| {
                progress.conflict.is_some() || progress.finished
            });
            assert!(
                job.progress().conflict.is_some(),
                "{ext}: {:?}",
                job.progress()
            );
            job.cancel();
        }
        super::wait_for_job(job, |progress| progress.finished);
        let progress = job.progress();
        assert!(
            match mode {
                3 => progress.transfer_skipped,
                1 => progress.cancelled,
                _ => !progress.errors.is_empty(),
            },
            "{ext}: {scenario}: {progress:?}"
        );
        drop(lock);
        let _ = super::finish_command_transfers(app, ctx);
        assert_eq!(fs::read(source)?, original_source, "{ext}: {scenario}");
        assert_eq!(fs::read(archive)?, original, "{ext}: {scenario}");
        assert!(
            !source_folder.join("continued").exists(),
            "{ext}: {scenario}"
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires the installed Secure FTP Unicode WFX plugin"]
fn real_unicode_wfx_stops_move_chains_and_keeps_both_versions() -> io::Result<()> {
    // Secure FTP keeps connection profiles and callbacks in DLL globals.
    const RUN_CASE: &str = "MCOMMANDER_TEST_SECURE_FTP_CHAIN_CASE";
    if let Ok(case) = std::env::var(RUN_CASE) {
        return check_secure_ftp_move_chain(&case);
    }
    for case in ["skip", "cancel", "denied"] {
        let output = std::process::Command::new(std::env::current_exe()?)
            .env(RUN_CASE, case)
            .args(["ui::tests::parameter_chains::real_unicode_wfx_stops_move_chains_and_keeps_both_versions",
                "--exact", "--ignored", "--nocapture"])
            .output()?;
        assert!(
            output.status.success(),
            "{case}: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

fn check_secure_ftp_move_chain(case: &str) -> io::Result<()> {
    use crate::plugins::filesystem::Execution;
    use crate::plugins::{Kind, Plugin};
    use crate::remote::live_tests::servers::{SftpFault, sftp_with_fault};

    let module = PathBuf::from(std::env::var_os("ProgramFiles").unwrap())
        .join(r"totalcmd\plugins\wfx\sftpplug\sftpplug.wfx64");
    let (fault, mode) = match case {
        "skip" => (SftpFault::None, 3),
        "cancel" => (SftpFault::SlowDownload, 2),
        "denied" => (SftpFault::RefuseDownload, 2),
        _ => return Err(io::Error::other("Unknown Secure FTP test case")),
    };
    let host = crate::plugins::lister::tests::Parent::new();
    let local = tempfile::tempdir()?;
    let remote = tempfile::tempdir()?;
    let name = "данные 한글.txt";
    let source = remote.path().join(name);
    let destination = local.path().join(name);
    let bytes = if fault == SftpFault::SlowDownload {
        vec![b'n'; 1024 * 1024]
    } else {
        b"new source".to_vec()
    };
    fs::write(&source, &bytes)?;
    fs::write(&destination, b"old destination")?;
    let server = sftp_with_fault(remote.path(), "fixture", "fixture-password", 0, fault);
    let (mut app, ctx) = test_app(local.path(), ViewMode::Brief);
    app.wfx = crate::plugins::filesystem::Runtime::new(Some(host.0));
    let plugin = Plugin::new(module.clone(), Kind::FileSystem, true);
    app.cfg.plugins.push(plugin.clone());
    fs::write(
        local.path().join("sftpplug.ini"),
        format!(
            "[1]\r\nserver=127.0.0.1:{}\r\nuser=fixture\r\nutf8=1\r\nunixlinebreaks=1\r\n",
            server.port
        ),
    )?;
    let open = app.wfx.run(plugin, app.cfg.file.clone(), None, |session| {
        session.execute(0, "\\1", "open")
    })?;
    let Execution::Navigate(dir) = open else {
        panic!("Secure FTP did not navigate")
    };
    let dir = format!("{}\\", dir.trim_end_matches('\\'));
    app.go(
        Side::Left,
        Location::Wfx {
            module: Arc::new(module.clone()),
            title: "Secure FTP".into(),
            dir,
        },
        None,
    );
    pump_until(&mut app, &ctx, |app| {
        answer_sftp_prompt(app);
        let target = app.tab(Side::Left);
        assert!(target.error.is_none(), "{fault:?}: {:?}", target.error);
        target.loading.is_none()
            && matches!(target.loc, Location::Wfx { .. })
            && target
                .index_of(name)
                .is_some_and(|index| target.entries[index].size == bytes.len() as u64)
    });
    if fault == SftpFault::None {
        let modules = tempfile::tempdir()?;
        let wdx = modules.path().join("fixture.wdx64");
        fs::copy(crate::plugins::tests::build_fixture(modules.path()), &wdx)?;
        app.cfg.plugins.push(Plugin::new(wdx, Kind::Content, true));
        app.cfg.import_tc_audit(&crate::ini::Ini::parse(concat!(
            "[Searches]\n",
            "Report_SearchFor=*.txt\n",
            "Report_plugin=fixture.Label.long contains пример\n",
        )));
        app.run_command_line(
            r#"SELECTFILESL >Report,cm_MkDir /N="selection finished"G"#,
            false,
        );
        assert!(!app.button_chains.is_empty());
        pump_until(&mut app, &ctx, |app| {
            answer_sftp_prompt(app);
            assert!(app.selection_result != Some(false));
            app.button_chains.is_empty() && app.jobs.is_empty()
        });
        let tab = app.tab(Side::Left);
        assert!(tab.entries[tab.index_of(name).unwrap()].selected.get());
        assert_eq!(app.active, Side::Right);
        assert!(local.path().join("selection finished").is_dir());
    }
    app.active = Side::Left;
    app.run_command_line(
        &format!(r#"SELECTFILES "{name}",cm_RenMov /O{mode}HG,cm_MkDir /N="continued"G"#),
        false,
    );
    assert!(!app.button_chains.is_empty());
    if fault == SftpFault::SlowDownload {
        pump_until(&mut app, &ctx, |app| {
            answer_sftp_prompt(app);
            assert!(
                !app.wfx_jobs.is_empty(),
                "WFX finished before the cancellation: {}",
                match &app.dialog {
                    Some(Dialog::Message { text, .. }) => text,
                    _ => app.toast.as_ref().map_or("", |t| &t.text),
                }
            );
            server.download_attempts.load(Ordering::Relaxed) != 0
        });
        let Some(Dialog::WfxBusy(cancel)) = &app.dialog else {
            panic!("WFX progress dialog missing")
        };
        let cancel = Arc::clone(cancel);
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        assert!(cancel.load(Ordering::Relaxed));
    }
    let mut errors = Vec::new();
    pump_until(&mut app, &ctx, |app| {
        answer_sftp_prompt(app);
        if matches!(app.dialog, Some(Dialog::Message { error: true, .. })) {
            let Some(Dialog::Message { text, .. }) = app.dialog.take() else {
                unreachable!()
            };
            errors.push(text);
        }
        app.wfx_jobs.is_empty() && app.button_chains.is_empty()
    });
    assert_eq!(
        errors.is_empty(),
        fault != SftpFault::RefuseDownload,
        "{fault:?}: {errors:?}"
    );
    if fault == SftpFault::RefuseDownload {
        assert_ne!(server.download_attempts.load(Ordering::Relaxed), 0);
    }
    assert_eq!(fs::read(&source)?, bytes);
    assert_eq!(fs::read(&destination)?, b"old destination");
    assert!(!remote.path().join("continued").exists() && !local.path().join("continued").exists());
    assert_eq!(fs::read_dir(remote.path())?.count(), 1);
    assert!(!fs::read_dir(local.path())?.any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("mc-wfx-")
    }));
    Ok(())
}

fn answer_sftp_prompt(app: &mut App) {
    answer_sftp_prompt_with(app, "fixture-password");
}

fn answer_sftp_prompt_with(app: &mut App, password: &str) {
    if matches!(app.dialog, Some(Dialog::WfxRequest { .. })) {
        let Some(Dialog::WfxRequest {
            request, resume, ..
        }) = app.dialog.take()
        else {
            unreachable!()
        };
        let reply = match request.kind {
            2 => password,
            8..=10 => "",
            kind => panic!("Unexpected WFX request {kind}: {}", request.message),
        };
        let _ = request.reply.send(Some(reply.into()));
        app.dialog = resume.map(|dialog| *dialog);
    }
}

#[test]
#[ignore = "requires installed Secure FTP WFX and the public read-only Rebex test server"]
fn external_rebex_secure_ftp_wfx_lists_and_downloads() -> io::Result<()> {
    use crate::plugins::{Kind, Plugin};
    use crate::plugins::filesystem::Execution;
    use crate::remote::{self, ConnParams, Protocol, Secret};

    let local = tempfile::tempdir()?;
    let module = PathBuf::from(std::env::var_os("ProgramFiles").unwrap())
        .join(r"totalcmd\plugins\wfx\sftpplug\sftpplug.wfx64");
    let host = crate::plugins::lister::tests::Parent::new();
    let (mut app, ctx) = test_app(local.path(), ViewMode::Brief);
    app.wfx = crate::plugins::filesystem::Runtime::new(Some(host.0));
    let plugin = Plugin::new(module.clone(), Kind::FileSystem, true);
    app.cfg.plugins.push(plugin.clone());
    fs::write(local.path().join("sftpplug.ini"), "[1]\r\nserver=test.rebex.net:22\r\nuser=demo\r\nutf8=1\r\nunixlinebreaks=1\r\n")?;
    let opened = app.wfx.run(plugin.clone(), app.cfg.file.clone(), None, |session| session.execute(0, "\\1", "open"))?;
    let Execution::Navigate(dir) = opened else { panic!("Secure FTP did not navigate") };
    let dir = format!("{}\\", dir.trim_end_matches('\\'));
    app.go(Side::Left, Location::Wfx { module: Arc::new(module), title: "Secure FTP".into(), dir: dir.clone() }, None);
    let name = "readme.txt";
    pump_until(&mut app, &ctx, |app| {
        answer_sftp_prompt_with(app, "password");
        let panel = app.tab(Side::Left);
        assert!(panel.error.is_none(), "{:?}", panel.error);
        panel.loading.is_none() && panel.index_of(name).is_some()
    });
    let output = local.path().join(name);
    app.active = Side::Left;
    app.run_command_line("SELECTFILES readme.txt,cm_Copy /O2G", false);
    pump_until(&mut app, &ctx, |app| {
        answer_sftp_prompt_with(app, "password");
        app.button_chains.is_empty() && app.jobs.is_empty() && output.is_file()
    });

    let mut params = ConnParams::new(Protocol::Ftps, "test.rebex.net");
    params.user = "demo".into();
    params.password = Some(Secret("password".into()));
    let trust = remote::live_tests::trust_in(local.path());
    let mut session = remote::connect(&params, &trust).map_err(io::Error::from)?;
    let mut expected = Vec::new();
    session.download("/readme.txt", &mut expected, &mut |_| true)?;
    assert!(!expected.is_empty());
    assert_eq!(fs::read(output)?, expected);
    app.wfx.run(plugin, app.cfg.file.clone(), None, move |session| session.disconnect(&dir))?;
    Ok(())
}

#[test]
fn download_list_reuses_password_and_certificate_dialogs_and_can_cancel() -> io::Result<()> {
    use crate::remote::live_tests::{fixture, servers};
    use super::{dialog_label, pointer_button};

    let remote = fixture();
    let test = tempfile::tempdir()?;
    let (mut app, ctx) = test_app(test.path(), ViewMode::Brief);
    let tls = servers::self_signed(test.path());
    let port = servers::ftp(remote.path(), Some(&tls));
    let list = test.path().join("download-list.txt");
    let output = test.path().join("downloaded.txt");
    let content = format!("ftps://test@127.0.0.1:{port}/hello.txt -> downloaded.txt\n");
    fs::write(&list, &content)?;
    let select = |app: &mut App, label: &str| {
        let frame = draw_frame(app, &ctx, vec![]);
        let point = dialog_label(&frame, label);
        for pressed in [true, false] {
            draw_frame(app, &ctx, pointer_button(point, pressed, egui::Modifiers::NONE));
        }
    };
    for accept in [false, true] {
        app.queue_ftp_download_list(list.clone(), test.path().to_path_buf());
        pump_until(&mut app, &ctx, |app| matches!(app.dialog, Some(Dialog::Password(_))));
        let Some(Dialog::Password(state)) = &mut app.dialog else { unreachable!() };
        state.text = "test".into();
        select(&mut app, "OK");
        pump_until(&mut app, &ctx, |app| matches!(app.dialog, Some(Dialog::Certificate { .. })));
        assert!(!output.exists() && app.jobs.is_empty());
        if accept {
            fs::write(&list, "unrelated edit to the source list")?;
            select(&mut app, "Connect once");
            pump_until(&mut app, &ctx, |app| app.jobs.is_empty() && output.is_file());
            assert_eq!(fs::read(&output)?, b"hello world");
        } else {
            select(&mut app, "Cancel");
            assert!(app.dialog.is_none() && app.jobs.is_empty());
            assert!(!output.exists());
        }
        assert!(app.atab().loc.remote().is_none());
    }
    Ok(())
}

#[test]
fn show_and_print_menus_use_their_own_filter_and_printing_scope() -> io::Result<()> {
    use crate::commands::{Cmd, PanelRef};
    use crate::panel::FileFilter;
    use super::modified_key;

    let local = tempfile::tempdir()?;
    let cursor = local.path().join("cursor.txt");
    let marked = local.path().join("marked.txt");
    fs::write(&cursor, b"cursor")?;
    fs::write(&marked, b"marked")?;
    let (mut app, ctx) = test_app(local.path(), ViewMode::Brief);
    let tab = app.atab_mut();
    tab.set_cursor(tab.index_of("cursor.txt").unwrap());
    let index = tab.index_of("marked.txt").unwrap();
    tab.entries.set_selected(index, true);
    tab.last_custom_filter = Some(FileFilter::Custom("*.txt".into()));

    app.open_main_menu(4);
    let items = &app.popup.as_ref().unwrap().items;
    let mask = items.iter().find(|row| row.cmd == Some(Cmd::LastCustomFilter(PanelRef::Source))).unwrap();
    assert_eq!(mask.detail, "*.txt");
    assert!(items.iter().any(|row| row.cmd == Some(Cmd::ShowOnlySelected)));
    app.popup = None;
    draw_frame(&mut app, &ctx, modified_key(Key::F1, egui::Modifiers::SHIFT));
    assert!(app.popup.as_ref().unwrap().items.iter().any(|item| item.cmd == Some(Cmd::ConfigureColumns)));
    app.popup = None;

    draw_frame(&mut app, &ctx, modified_key(Key::F9, egui::Modifiers::CTRL));
    assert!(matches!(app.dialog.take(), Some(Dialog::PrintFiles(paths)) if paths == [cursor]));
    app.open_main_menu(0);
    assert!(app.popup.as_ref().unwrap().items.iter().any(|item| item.cmd == Some(Cmd::PrintMenu)));
    app.exec(&ctx, Cmd::PrintMenu);
    let items = &app.popup.as_ref().unwrap().print_submenu.as_ref().unwrap().items;
    assert!(items.iter().any(|item| item.cmd == Some(Cmd::PrintDirectory { recursive: false })));
    assert!(items.iter().any(|item| item.cmd == Some(Cmd::PrintDirectory { recursive: true })));
    app.exec(&ctx, Cmd::PrintFileContents);
    assert!(matches!(app.dialog.take(), Some(Dialog::PrintFiles(paths)) if paths == [marked]));
    let unregistered = local.path().join(format!("file.mcommander-print-test-{}", std::process::id()));
    fs::write(&unregistered, b"unregistered extension")?;
    assert!(crate::printing::print_file(&unregistered).is_err());
    Ok(())
}

#[test]
fn print_submenu_cascades_on_hover_and_keeps_the_files_menu_open() {
    use super::{dialog_label, pointer_button, render_frame};
    use egui::{Event, Modifiers, Pos2, RawInput, Rect, vec2};

    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("report.txt"), "test").unwrap();
    let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
    ctx.all_styles_mut(|style| style.animation_time = 0.0);
    app.atab_mut().set_cursor(1);
    let draw = |app: &mut App, events| render_frame(app, &ctx, RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1320.0, 760.0))),
        events,
        ..Default::default()
    });
    let files = dialog_label(&draw(&mut app, vec![]), "Files");
    for pressed in [true, false] {
        draw(&mut app, pointer_button(files, pressed, Modifiers::NONE));
    }
    let frame = draw(&mut app, vec![]);
    let print = dialog_label(&frame, "Print");
    let quit = dialog_label(&frame, "Quit");
    let hover = |app: &mut App, pos| {
        draw(app, vec![Event::PointerMoved(pos)]);
        draw(app, vec![]);
        draw(app, vec![])
    };
    let frame = hover(&mut app, print);
    let list = dialog_label(&frame, "Print File List...");
    let contents = dialog_label(&frame, "Print File Contents...");
    assert!(list.x > print.x && (list.y - print.y).abs() <= 2.0);
    assert_eq!(dialog_label(&frame, "Quit"), quit);
    hover(&mut app, contents);
    let popup = app.popup.as_ref().unwrap();
    assert_eq!(popup.menu, Some(0));
    assert_eq!(popup.print_submenu.as_ref().unwrap().sel, 2);
    assert!(app.dialog.is_none());

    hover(&mut app, quit);
    assert!(app.popup.as_ref().unwrap().print_submenu.is_none());
    hover(&mut app, print);
    app.popup.as_mut().unwrap().opened = Instant::now() - Duration::from_secs(1);
    draw(&mut app, pointer_button(Pos2::new(1200.0, 700.0), true, Modifiers::NONE));
    draw(&mut app, pointer_button(Pos2::new(1200.0, 700.0), false, Modifiers::NONE));
    assert!(app.popup.is_none() && app.dialog.is_none());

    for pressed in [true, false] {
        draw(&mut app, pointer_button(files, pressed, Modifiers::NONE));
    }
    draw(&mut app, vec![]);
    hover(&mut app, print);
    app.popup.as_mut().unwrap().opened = Instant::now() - Duration::from_secs(1);
    for pressed in [true, false] {
        draw(&mut app, pointer_button(list, pressed, Modifiers::NONE));
    }
    assert!(app.popup.is_none());
    assert!(matches!(app.dialog, Some(Dialog::Print(_))));
}

#[test]
fn print_submenu_keyboard_returns_to_print_and_runs_the_selected_command() {
    use crate::commands::Cmd;

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("report.txt");
    fs::write(&file, "test").unwrap();
    let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
    app.atab_mut().set_cursor(1);
    app.open_main_menu(0);
    let popup = app.popup.as_mut().unwrap();
    let print = popup.items.iter().position(|item| item.cmd == Some(Cmd::PrintMenu)).unwrap();
    popup.sel = print;
    for (open, dismiss) in [(Key::ArrowRight, Key::ArrowLeft), (Key::Enter, Key::Escape)] {
        draw_frame(&mut app, &ctx, dialog_key(open));
        assert!(app.popup.as_ref().unwrap().print_submenu.is_some());
        draw_frame(&mut app, &ctx, dialog_key(dismiss));
        let popup = app.popup.as_ref().unwrap();
        assert_eq!((popup.menu, popup.sel), (Some(0), print));
        assert!(popup.print_submenu.is_none());
        assert!(app.dialog.is_none());
    }
    draw_frame(&mut app, &ctx, dialog_key(Key::ArrowRight));
    draw_frame(&mut app, &ctx, dialog_key(Key::ArrowUp));
    draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
    assert!(app.popup.is_none());
    assert!(matches!(&app.dialog, Some(Dialog::PrintFiles(paths)) if *paths == [file]));
}
