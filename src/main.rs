#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! MCommander - a dual-pane file manager for Windows inspired by Total Commander.

mod app;
mod archive;
mod archive_edit;
mod associations;
mod attributes;
mod bar_ui;
mod buttonbar;
mod checksum;
mod commands;
mod comments;
mod compare_view;
mod config;
mod create_names;
mod custom_columns;
mod file_colors;
mod dialogs;
mod file_list;
mod file_parts;
mod fonts;
mod format;
mod icons;
mod ignore_list;
mod ini;
mod internet_shortcut;
mod language;
mod mask;
mod menu;
mod navigation;
mod main_menu_file;
mod mime_file;
mod operation_log;
mod ops;
mod paint_icons;
mod panel;
mod panel_format;
mod path_completion;
mod sync_navigation;
mod quick_preview;
mod params;
mod plugins;
mod printing;
mod remote;
mod remote_permissions;
mod remote_properties;
mod remote_ui;
mod rename;
mod safe_output;
mod search;
mod septree;
mod shortcuts;
mod sync;
mod system_info;
mod tab_file;
mod tc_regex;
mod text_edit;
mod texture_cache;
mod theme;
mod thumbs;
mod transfer_queue;
mod tree;
mod ui;
mod update;
mod user_commands;
mod start_menu;
mod vfs;
mod viewer;
mod view_modes;
mod watch;
mod win;

use app::{Options, Step};
use panel::Side;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::OnceLock;
use win::instance::{Navigation, Profile, TabOpen};

/// The egui context, for background threads that need to request repaints.
pub static CTX: OnceLock<egui::Context> = OnceLock::new();

const ICON_PNG: &[u8] = include_bytes!("../res/mcommander-256.png");

fn usage() -> &'static str {
    "MCommander [left_path] [right_path] [options]\n\n\
     /L=path        left panel directory\n\
     /R=path        right panel directory\n\
     /I=file.ini    use this settings file\n\
     /F=file.ini    use this FTP settings file\n\
     /D=seconds     delay startup\n\
     /A             focus an archive in its containing directory\n\
     /P             open the parent and focus the supplied name\n\
     /P=L or /P=R   select the active panel\n\
     /T             open paths in new tabs\n\
     /B             open background tabs in an existing instance\n\
     /O             pass paths to an existing instance when available\n\
     /O0            pass paths only if an existing instance is running\n\
     /N             start a new window\n\
     /S             interpret left and right as source and target\n\
     /S=C|F|L|S    start Compare, Find Files, Lister or Synchronize directly\n\
     /M=0|1|2       set light, system or dark mode\n\
     --size=WxH     initial window size\n\
     --keys=K1,K2   scripted input for tests (Down, Ctrl+F3, Text:abc, Wait:300,\n\
                    NumPlus, NumMinus, NumStar, CtrlC, CtrlV, Click:x;y, RClick:x;y,\n\
                    RDown:x;y, RUp:x;y, LDown:x;y, LUp:x;y, Move:x;y, Shot:file.png, Exit)\n"
}

fn parse_step(token: &str) -> Option<Step> {
    let t = token.trim();
    if let Some(v) = t.strip_prefix("Text:") {
        return Some(Step::Text(v.to_string()));
    }
    if let Some(v) = t.strip_prefix("Wait:") {
        return v.parse().ok().map(Step::Wait);
    }
    let pos = |v: &str| -> Option<egui::Pos2> {
        let (x, y) = v.split_once(';')?;
        Some(egui::pos2(x.trim().parse().ok()?, y.trim().parse().ok()?))
    };
    use egui::PointerButton::{Primary, Secondary};
    for (prefix, button, pressed, click) in [
        ("Click:", Primary, true, true),
        ("LDown:", Primary, true, false),
        ("LUp:", Primary, false, false),
        ("RClick:", Secondary, true, true),
        ("RDown:", Secondary, true, false),
        ("RUp:", Secondary, false, false),
    ] {
        if let Some(v) = t.strip_prefix(prefix) {
            return Some(Step::Mouse { pos: pos(v)?, button, pressed, click });
        }
    }
    if let Some(v) = t.strip_prefix("Move:") {
        return pos(v).map(Step::Move);
    }
    if let Some(v) = t.strip_prefix("ShotSearch:") {
        return Some(Step::ShotSearch(PathBuf::from(v)));
    }
    if let Some(v) = t.strip_prefix("ShotChild:") {
        return Some(Step::ShotChild(PathBuf::from(v)));
    }
    if let Some(v) = t.strip_prefix("Shot:") {
        return Some(Step::Shot(PathBuf::from(v)));
    }
    let raw = |vk: u16, ctrl: bool| Some(Step::Raw(win::RawKey { vk, ctrl, shift: false, alt: false }));
    match t {
        "Exit" => return Some(Step::Exit),
        "NumPlus" => return raw(win::VK_NUM_PLUS, false),
        "NumMinus" => return raw(win::VK_NUM_MINUS, false),
        "NumStar" => return raw(win::VK_NUM_STAR, false),
        "NumSlash" => return raw(win::VK_NUM_SLASH, false),
        "CtrlC" => return raw(0x43, true),
        "CtrlX" => return raw(0x58, true),
        "CtrlV" => return raw(0x56, true),
        _ => {}
    }
    let mut mods = egui::Modifiers::NONE;
    let mut name = t;
    loop {
        if let Some(r) = name.strip_prefix("Ctrl+") {
            mods.ctrl = true;
            mods.command = true;
            name = r;
        } else if let Some(r) = name.strip_prefix("Alt+") {
            mods.alt = true;
            name = r;
        } else if let Some(r) = name.strip_prefix("Shift+") {
            mods.shift = true;
            name = r;
        } else {
            break;
        }
    }
    let key = match name {
        "Up" => egui::Key::ArrowUp,
        "Down" => egui::Key::ArrowDown,
        "Left" => egui::Key::ArrowLeft,
        "Right" => egui::Key::ArrowRight,
        "Esc" => egui::Key::Escape,
        other => egui::Key::from_name(other)?,
    };
    Some(Step::Key(key, mods))
}

#[derive(Default)]
struct Startup {
    size: Option<[f32; 2]>,
    parent: bool,
    focus_archive: bool,
    tab: TabOpen,
    instance: InstanceMode,
    source_target: bool,
    side: Option<Side>,
    theme: Option<config::ThemeMode>,
    ftp_file: Option<PathBuf>,
    delay: u64,
    tool: Option<(app::Standalone, String)>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum InstanceMode {
    #[default]
    New,
    Reuse,
    RunningOnly,
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<(Options, Startup), String> {
    let mut opts = Options { config: config::default_config_path(), left: None, right: None, steps: VecDeque::new() };
    let mut start = Startup::default();
    let mut positional = Vec::new();
    for arg in args {
        let lower = arg.to_lowercase();
        if lower == "/?" || lower == "--help" || lower == "-h" {
            return Err(usage().to_string());
        } else if lower.starts_with("/l=") {
            opts.left = Some(arg[3..].trim_matches('"').to_string());
        } else if lower.starts_with("/r=") {
            opts.right = Some(arg[3..].trim_matches('"').to_string());
        } else if lower.starts_with("/i=") {
            opts.config = PathBuf::from(arg[3..].trim_matches('"'));
        } else if lower.starts_with("/f=") {
            let path = arg[3..].trim_matches('"');
            if path.is_empty() { return Err("/F requires the FTP settings file name.".into()); }
            start.ftp_file = Some(PathBuf::from(path));
        } else if let Some(seconds) = lower.strip_prefix("/d=") {
            start.delay = seconds.parse().map_err(|_| "/D requires a non-negative number of seconds.")?;
        } else if lower == "/a" {
            start.focus_archive = true;
        } else if lower == "/p" {
            start.parent = true;
        } else if lower == "/t" || lower == "/b" {
            start.tab = if lower == "/t" { TabOpen::New } else { TabOpen::Background };
        } else if matches!(lower.as_str(), "/n" | "/o" | "/o0") {
            start.instance = match lower.as_str() {
                "/o" => InstanceMode::Reuse,
                "/o0" => InstanceMode::RunningOnly,
                _ => InstanceMode::New,
            };
        } else if lower == "/s" {
            start.source_target = true;
        } else if lower.starts_with("/s=") {
            let (kind, arguments) = arg[3..].split_once(':').unwrap_or((&arg[3..], ""));
            let tool = match kind.to_ascii_lowercase().as_str() {
                "c" => app::Standalone::Compare,
                "f" => app::Standalone::Find,
                "l" => app::Standalone::Lister,
                "s" => app::Standalone::Sync,
                _ => return Err(format!("Unsupported standalone tool: {kind}")),
            };
            if start.tool.replace((tool, arguments.to_owned())).is_some() {
                return Err("Supply only one standalone tool.".into());
            }
        } else if lower == "/p=l" || lower == "/p=r" {
            start.side = Some(if lower.ends_with('l') { Side::Left } else { Side::Right });
        } else if let Some(value) = lower.strip_prefix("/m=") {
            start.theme = Some(match value {
                "0" => config::ThemeMode::Light,
                "1" => config::ThemeMode::System,
                "2" => config::ThemeMode::Dark,
                _ => return Err("/M requires 0, 1 or 2.".into()),
            });
        } else if let Some(v) = arg.strip_prefix("--size=") {
            let (w, h) = v.split_once('x').ok_or("bad --size")?;
            let dimensions: [f32; 2] = [w.parse().map_err(|_| "bad --size")?, h.parse().map_err(|_| "bad --size")?];
            if dimensions.iter().any(|d| !d.is_finite() || *d <= 0.0) {
                return Err("bad --size".into());
            }
            start.size = Some(dimensions);
        } else if let Some(v) = arg.strip_prefix("--keys=") {
            for tok in v.split(',').filter(|t| !t.trim().is_empty()) {
                opts.steps.push_back(parse_step(tok).ok_or_else(|| format!("unknown key step: {tok}"))?);
            }
        } else if arg.starts_with('-') || arg.starts_with('/') && !arg.starts_with("//") {
            return Err(format!("Unsupported startup option: {arg}"));
        } else {
            positional.push(arg);
        }
    }
    let mut pos = positional.into_iter();
    if opts.left.is_none() {
        opts.left = pos.next();
    }
    if opts.right.is_none() {
        opts.right = pos.next();
    }
    if pos.next().is_some() {
        return Err("Supply at most two startup paths.".into());
    }
    Ok((opts, start))
}

fn window_icon() -> Option<egui::IconData> {
    let img = image::load_from_memory(ICON_PNG).ok()?.into_rgba8();
    let (width, height) = img.dimensions();
    Some(egui::IconData { rgba: img.into_raw(), width, height })
}

fn forwarding_path(base: &std::path::Path, input: &str) -> String {
    let input = input.trim().trim_matches('"');
    if input.is_empty() || input.contains("://") || app::shell_location(input).is_some() {
        return input.to_owned();
    }
    if let Some((command, value)) = input.split_once(':') {
        if command.eq_ignore_ascii_case("FTPOPEN") { return input.to_owned(); }
        if command.eq_ignore_ascii_case("LOADLIST") {
            return format!("LOADLIST:{}", vfs::resolve_input_path(base, value).display());
        }
    }
    vfs::resolve_input_path(base, input).to_string_lossy().into_owned()
}

fn main() -> eframe::Result {
    if let Some(result) = win::admin_listing::helper(std::env::args_os().skip(1)) {
        std::process::exit(result.err().map_or(0, |e| e.raw_os_error().unwrap_or(1)));
    }
    // The release build has no console, so record panics for diagnosis.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let line = format!("{} {info}\n", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(std::env::temp_dir().join("mcommander-panic.log"))
            .and_then(|mut f| std::io::Write::write_all(&mut f, line.as_bytes()));
        default_hook(info);
    }));
    let (mut opts, start) = match parse_args(std::env::args().skip(1)) {
        Ok(v) => v,
        Err(msg) => {
            startup_message(&msg);
            return Ok(());
        }
    };
    if start.delay > 0 {
        std::thread::sleep(std::time::Duration::from_secs(start.delay));
    }
    let paths = [opts.left.take(), opts.right.take()];
    let profile = start.tool.is_none().then(|| Profile::new(&opts.config, start.ftp_file.as_deref()));
    let may_forward = profile.is_some() && start.instance != InstanceMode::New && opts.steps.is_empty();
    let startup_lock = match profile.as_ref().map(Profile::lock).transpose() {
        Ok(lock) => lock,
        Err(error) if may_forward => { startup_message(&error); return Ok(()); }
        Err(_) => None,
    };
    let mut request = Navigation {
        paths: [None, None], parent: start.parent, focus_archive: start.focus_archive,
        source_target: start.source_target, side: start.side, tab: start.tab,
    };
    if may_forward && let Some(profile) = &profile {
        let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("C:\\"));
        request.paths = paths.each_ref().map(|path| path.as_ref().map(|path| forwarding_path(&base, path)));
        match profile.forward(&request) {
            Ok(true) => return Ok(()),
            Ok(false) if start.instance == InstanceMode::RunningOnly => return Ok(()),
            Ok(false) => {}
            Err(error) => { startup_message(&error); return Ok(()); }
        }
    }
    let mut cfg = config::Config::load(opts.config.clone());
    if let Some(file) = &start.ftp_file {
        let file = std::env::current_dir().map_or_else(|_| file.clone(), |base| vfs::resolve_input_path(&base, &file.to_string_lossy()));
        if let Err(error) = cfg.use_site_file(file.clone()) {
            startup_message(&format!("{}: {error}", file.display()));
            return Ok(());
        }
    }
    if let Some(theme) = start.theme {
        cfg.theme = theme;
    }
    let active = start.side.unwrap_or(if cfg.active_right { Side::Right } else { Side::Left });
    cfg.active_right = active == Side::Right;
    request.paths = paths;
    if request.tab == TabOpen::Background { request.tab = TabOpen::New; }
    let size = start.size;
    let saved = cfg.window.filter(|_| size.is_none());
    let center = saved.is_none();
    let maximized = cfg.maximized && size.is_none();
    let instance_number = win::instance::Number::claim();
    let number = instance_number.as_ref().map_or(1, win::instance::Number::get);
    let title = start.tool.as_ref().map_or_else(|| app::main_window_title(number), |(tool, _)| tool.title().to_owned());
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(title)
        .with_app_id("MCommander")
        .with_drag_and_drop(false)
        .with_inner_size(size.or(saved.map(|[_, _, w, h]| [w, h])).unwrap_or([1100.0, 820.0]))
        .with_min_inner_size([640.0, 420.0]);
    if let Some(icon) = window_icon() {
        viewport = viewport.with_icon(std::sync::Arc::new(icon));
    }
    if let Some([x, y, _, _]) = saved {
        viewport = viewport.with_position([x, y]);
    }
    let native = eframe::NativeOptions { viewport, centered: center, ..Default::default() };
    eframe::run_native(
        "MCommander",
        native,
        Box::new(move |cc| {
            if let Some(hwnd) = win::hwnd_of(cc) {
                win::fit_startup_window(hwnd, center);
            }
            // Validate the normal bounds before maximizing, so Restore stays on screen.
            if maximized {
                cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
            }
            let _ = CTX.set(cc.egui_ctx.clone());
            let mut app = app::App::new(cc, cfg, opts);
            app.instance_number = number;
            if let Some((tool, arguments)) = start.tool {
                app.start_standalone(&cc.egui_ctx, tool, request.paths, &arguments);
            } else {
                if let (Some(hwnd), Some(profile)) = (app.hwnd, profile) {
                    match win::instance::Registration::new(hwnd, profile, cc.egui_ctx.clone()) {
                        Ok(registration) => app.instance = Some(registration),
                        Err(error) => app.toast(format!("Could not register this window for /O: {error}")),
                    }
                }
                app.queue_startup_paths(request);
            }
            drop(startup_lock);
            Ok(Box::new(app))
        }),
    )
}

fn startup_message(message: &str) {
    use windows::{Win32::UI::WindowsAndMessaging::{MB_OK, MessageBoxW}, core::PCWSTR};
    let wide: Vec<_> = message.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { MessageBoxW(None, PCWSTR(wide.as_ptr()), windows::core::w!("MCommander"), MB_OK) };
    eprintln!("{message}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_startup_flags_and_does_not_turn_invalid_options_into_paths() {
        let args = ["/P=R", "/M=2", "/T", "/S", "/A", "/P", "/L=FTPOPEN:work", "/R=D:\\data files", "/F=ftp profile.ini", "/D=5"];
        let (opts, start) = parse_args(args.map(str::to_owned)).unwrap();
        assert_eq!(opts.left.as_deref(), Some("FTPOPEN:work"));
        assert_eq!(opts.right.as_deref(), Some("D:\\data files"));
        assert_eq!(start.tab, TabOpen::New);
        assert!(start.source_target && start.focus_archive && start.parent);
        assert_eq!(start.side, Some(Side::Right));
        assert_eq!(start.theme, Some(config::ThemeMode::Dark));
        assert_eq!(start.ftp_file, Some(PathBuf::from("ftp profile.ini")));
        assert_eq!(start.delay, 5);
        assert!(parse_args(["/D=-1".to_owned()]).is_err());
        assert!(parse_args(["/unexpected=bad".to_owned()]).is_err());
    }

    #[test]
    fn parses_instance_selection_and_resolves_paths_for_the_receiving_process() {
        for (args, mode) in [(["/N", "/O"], InstanceMode::Reuse), (["/O", "/N"], InstanceMode::New),
            (["/n", "/o0"], InstanceMode::RunningOnly)] {
            let (_, start) = parse_args(args.map(str::to_owned)).unwrap();
            assert_eq!(start.instance, mode);
        }
        let (_, start) = parse_args(["/O", "/B"].map(str::to_owned)).unwrap();
        assert_eq!(start.tab, TabOpen::Background);
        let base = std::path::Path::new(r"E:\work");
        assert_eq!(forwarding_path(base, r"relative\한글"), r"E:\work\relative\한글");
        assert_eq!(forwarding_path(base, "LOADLIST:names.txt"), r"LOADLIST:E:\work\names.txt");
        assert_eq!(forwarding_path(base, "FTPOPEN:Archive Server"), "FTPOPEN:Archive Server");
    }

    #[test]
    fn parses_standalone_modes_and_preserves_profile_names() {
        for (switch, expected) in [("/S=C", app::Standalone::Compare), ("/s=f", app::Standalone::Find),
            ("/S=L", app::Standalone::Lister), ("/S=S", app::Standalone::Sync)] {
            let (options, startup) = parse_args([switch, r"C:\Folder with spaces"].map(str::to_owned)).unwrap();
            assert_eq!(startup.tool, Some((expected, String::new())));
            assert_eq!(options.left.as_deref(), Some(r"C:\Folder with spaces"));
        }
        let (_, startup) = parse_args(["/S=F:L==Last Week".to_owned()]).unwrap();
        assert_eq!(startup.tool, Some((app::Standalone::Find, "L==Last Week".into())));
        assert!(parse_args(["/S=L".into(), "/S=S".into()]).is_err());
        assert_eq!(commands::tc_command("545").unwrap().cmd, commands::Cmd::SearchStandalone);
    }

    #[test]
    fn parses_key_steps() {
        assert!(matches!(parse_step("Down"), Some(Step::Key(egui::Key::ArrowDown, m)) if m.is_none()));
        assert!(matches!(parse_step("Ctrl+F3"), Some(Step::Key(egui::Key::F3, m)) if m.ctrl));
        assert!(matches!(parse_step("Alt+Shift+F9"), Some(Step::Key(egui::Key::F9, m)) if m.alt && m.shift));
        assert!(matches!(parse_step("Text:abc"), Some(Step::Text(t)) if t == "abc"));
        assert!(matches!(parse_step("NumPlus"), Some(Step::Raw(_))));
        assert!(parse_step("Bogus").is_none());
    }
}
