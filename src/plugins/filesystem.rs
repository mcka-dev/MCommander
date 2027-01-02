//! Directory listing and operations through the Unicode WFX interface.
mod session;
mod metadata;
mod windows_ui;
mod sftp_profiles;
mod transfer;
pub(crate) use sftp_profiles::import_connections;
pub(crate) use session::{Execution, Prompt, Request, Runtime, Session};
pub(crate) use session::{cancelled, in_connection};
pub(crate) use transfer::{Transfer, TransferOptions};
use super::{Kind, Plugin};
use crate::ignore_list::IgnoreList;
use crate::vfs::{FileEntry, Location, ShellTarget};
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use windows::Win32::Foundation::{ERROR_NO_MORE_FILES, ERROR_SUCCESS, FILETIME, GetLastError, HANDLE, INVALID_HANDLE_VALUE, SetLastError};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, WIN32_FIND_DATAW};

type Progress<T> = extern "system" fn(i32, *mut T, *mut T, i32) -> i32;
type Log<T> = extern "system" fn(i32, i32, *mut T);
type RequestProc<T> = extern "system" fn(i32, i32, *mut T, *mut T, *mut T, i32) -> i32;
type Init<T> = unsafe extern "system" fn(i32, Progress<T>, Log<T>, RequestProc<T>) -> i32;
type First = unsafe extern "system" fn(*mut u16, *mut WIN32_FIND_DATAW) -> HANDLE;
type Next = unsafe extern "system" fn(HANDLE, *mut WIN32_FIND_DATAW) -> i32;
type Close = unsafe extern "system" fn(HANDLE) -> i32;
extern "system" fn progress<T>(_: i32, _: *mut T, _: *mut T, _: i32) -> i32 { i32::from(session::cancelled()) }

pub(crate) fn execution_target(location: &Location, path: &str) -> Option<Location> {
    let Location::Wfx { module, title, .. } = location else { return None };
    let mut plugin_path = path;
    if let Some((head, tail)) = crate::vfs::unc_parts(path) {
        if head.eq_ignore_ascii_case(title) || head.eq_ignore_ascii_case(module.file_stem()?.to_str()?) {
            plugin_path = tail;
        } else {
            return Some(if tail.is_empty() { Location::Network(Some(head.into())) } else { Location::fs(path) });
        }
    } else if std::path::Path::new(path).is_absolute() {
        return Some(Location::fs(path));
    } else if !path.starts_with('\\') {
        return None;
    }
    let mut dir = String::from("\\");
    for part in plugin_path.split('\\').filter(|part| !part.is_empty()) {
        if matches!(part, "." | "..") || part.contains(['/', '\0']) { return None; }
        dir.push_str(part);
        dir.push('\\');
    }
    Some(Location::Wfx { module: module.clone(), title: title.clone(), dir })
}

struct Search(HANDLE, Close);
impl Drop for Search {
    fn drop(&mut self) { unsafe { (self.1)(self.0); } }
}

static CALL: Mutex<()> = Mutex::new(());

fn root_name(plugin: &Plugin) -> String {
    let _call = CALL.lock().unwrap();
    let name = (|| {
        type RootName = unsafe extern "system" fn(*mut u8, i32);
        let module = plugin.load().ok()?;
        let function = unsafe { std::mem::transmute::<_, RootName>(module.symbol(b"FsGetDefRootName\0")?) };
        let mut bytes = [0; 260];
        unsafe { function(bytes.as_mut_ptr(), bytes.len() as i32); }
        let end = bytes.iter().position(|&byte| byte == 0)?;
        let name = crate::ini::decode_tc_text(&bytes[..end], windows::Win32::Globalization::CP_ACP);
        let name = name.trim();
        (!matches!(name, "" | "." | "..") && !name.contains(['\\', '/']) && !name.chars().any(char::is_control))
            .then(|| name.to_owned())
    })();
    name.unwrap_or_else(|| plugin.name().to_owned())
}

pub(crate) fn network_roots(plugins: &[Plugin], ignore: &IgnoreList) -> Vec<FileEntry> {
    let mut names = std::collections::HashSet::new();
    plugins.iter().filter(|plugin| plugin.enabled && plugin.kind == Kind::FileSystem
        && !ignore.hides_plugin(plugin.name(), "\\", true)).map(|plugin| {
        let title = root_name(plugin);
        let base = if title.is_empty() { "WFX plugin" } else { &title };
        let mut name = base.to_owned();
        let mut index = 2;
        while !names.insert(name.to_lowercase()) {
            name = format!("{base} ({index})");
            index += 1;
        }
        let mut entry = FileEntry::parent_entry(None, FILE_ATTRIBUTE_DIRECTORY.0);
        entry.name = name;
        entry.is_parent = false;
        entry.shell = Some(Arc::new(ShellTarget {
            id: None,
            original_path: None,
            navigation: Some(Location::Wfx {
                module: Arc::new(plugin.path.clone()), title: Arc::from(entry.name.as_str()), dir: "\\".into(),
            }),
        }));
        entry
    }).collect()
}

fn timestamp(time: FILETIME) -> Option<SystemTime> {
    let ticks = (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    if ticks == 0 || ticks == u64::MAX - 1 { return None; }
    let epoch = SystemTime::UNIX_EPOCH - Duration::from_secs(11_644_473_600);
    epoch.checked_add(Duration::new(ticks / 10_000_000, (ticks % 10_000_000) as u32 * 100))
}

#[cfg(test)]
fn list(plugin: &Plugin, dir: &str, ignore: &IgnoreList) -> io::Result<Vec<FileEntry>> {
    let settings = tempfile::tempdir()?;
    let session = Session::open(plugin, &settings.path().join("mcommander.ini"))?;
    list_session(&session, plugin.name(), dir, ignore)
}

pub(crate) fn walk(
    session: &Session, plugin: &str, root:&str, ignore:&IgnoreList, op:i32,
    cancel:&std::sync::atomic::AtomicBool,
    mut visit:impl FnMut(&FileEntry, &str,usize)->io::Result<bool>,
)->io::Result<()> {
    let _status=session.status(root,op);
    let mut stack=vec![(root.to_owned(),0usize)];
    while let Some((dir,depth))=stack.pop(){
        if cancel.load(std::sync::atomic::Ordering::Relaxed){return Err(io::ErrorKind::Interrupted.into());}
        if depth>=256{return Err(io::Error::other("WFX directory nesting limit reached."));}
        for e in list_session(session,plugin,&dir,ignore)? {
            if cancel.load(std::sync::atomic::Ordering::Relaxed){return Err(io::ErrorKind::Interrupted.into());}
            if e.is_link(){continue;}
            let mut path=format!("{dir}{}",e.name);
            if visit(&e,&path,depth)? && e.is_dir {
                path.push('\\');
                stack.push((path,depth+1));
            }
        }
    }
    Ok(())
}

pub(crate) fn list_session(session: &Session, plugin: &str, dir: &str, ignore: &IgnoreList) -> io::Result<Vec<FileEntry>> {
    if ignore.hides_plugin(plugin, dir, true) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    // Signatures from fsplugin.h. The search handle is closed before unloading the module.
    let first = unsafe { std::mem::transmute::<_, First>(session.symbol(b"FsFindFirstW\0")?) };
    let next = unsafe { std::mem::transmute::<_, Next>(session.symbol(b"FsFindNextW\0")?) };
    let close = unsafe { std::mem::transmute::<_, Close>(session.symbol(b"FsFindClose\0")?) };
    let _status = session.status(dir, 1);
    let mut path = session::path_buffer(dir)?;
    let mut data = WIN32_FIND_DATAW::default();
    unsafe { SetLastError(ERROR_SUCCESS); }
    let handle = unsafe { first(path.as_mut_ptr(), &mut data) };
    if handle == INVALID_HANDLE_VALUE {
        if unsafe { GetLastError() } == ERROR_NO_MORE_FILES { return Ok(Vec::new()); }
        return Err(io::Error::other("Cannot list this WFX directory."));
    }
    let _search = Search(handle, close);
    let mut entries = Vec::new();
    for _ in 0..1_000_000 {
        let n = data.cFileName.iter().position(|&w| w == 0).ok_or(io::ErrorKind::InvalidData)?;
        let name = String::from_utf16(&data.cFileName[..n]).map_err(io::Error::other)?;
        let folder = data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
        let mode = (data.dwFileAttributes & 0x80000000 != 0).then_some(data.dwReserved0);
        let attrs = if mode.is_some_and(|mode| mode & 0xf000 == 0xa000) {
            data.dwFileAttributes | crate::format::ATTR_REPARSE
        } else { data.dwFileAttributes };
        if !matches!(name.as_str(), "" | "." | "..") && !name.contains(['/', '\\'])
            && !ignore.hides_plugin(plugin, &format!("{dir}{name}"), folder) {
            entries.push(FileEntry {
                name, is_dir: folder, is_parent: false, attrs,
                size: if folder { 0 } else { u64::from(data.nFileSizeHigh) << 32 | u64::from(data.nFileSizeLow) },
                modified: timestamp(data.ftLastWriteTime), created: timestamp(data.ftCreationTime),
                selected: Default::default(), dir_size: None, full_path: None, shell: None, wsl_link: None, display: None,
                mode,
            });
        }
        data = WIN32_FIND_DATAW::default();
        if cancelled() { return Err(io::ErrorKind::Interrupted.into()); }
        if unsafe { next(handle, &mut data) } == 0 { return Ok(entries); }
    }
    Err(io::Error::other("Too many entries in the WFX directory."))
}

pub(super) struct Browser {
    plugin: Plugin,
    dir: String,
    runtime: Runtime,
    config: std::path::PathBuf,
    result: std::sync::mpsc::Receiver<io::Result<Vec<FileEntry>>>,
    listing: Option<io::Result<Vec<FileEntry>>>,
}

impl Browser {
    pub fn open(plugin: Plugin, dir: String, ignore: Arc<IgnoreList>, ctx: egui::Context, runtime: Runtime, config: std::path::PathBuf) -> Self {
        let (sender, result) = std::sync::mpsc::channel();
        let state = Self { plugin: plugin.clone(), dir: dir.clone(), runtime: runtime.clone(), config: config.clone(), result, listing: None };
        std::thread::spawn(move || {
            let name = plugin.name().to_owned();
            let _ = sender.send(runtime.run(plugin, config, None, move |session|
                list_session(session, &name, &dir, &ignore)));
            ctx.request_repaint();
        });
        state
    }

    pub fn draw(&mut self, ui: &mut egui::Ui, ignore: &std::sync::Arc<IgnoreList>) {
        ui.label(format!("{}:{} (read only)", self.plugin.name(), self.dir));
        if self.listing.is_none() { self.listing = self.result.try_recv().ok(); }
        let mut go = None;
        match &self.listing {
            None => { ui.spinner(); return; }
            Some(result) => {
                if self.dir != "\\" && ui.button("[..]").clicked() {
                    go = self.dir.trim_end_matches('\\').rfind('\\').map(|i| self.dir[..=i].to_owned());
                }
                match result {
                    Err(e) => { ui.label(e.to_string()); }
                    Ok(rows) => {
                        egui::ScrollArea::vertical().id_salt("wfx-browser").max_height(160.0)
                            .show_rows(ui, 20.0, rows.len(), |ui, range| {
                                for row in &rows[range] {
                                    let name = &row.name;
                                    if row.is_dir {
                                        if ui.button(format!("[{name}]")).clicked() { go = Some(format!("{}{name}\\", self.dir)); }
                                    } else { ui.label(name); }
                                }
                            });
                    }
                }
            }
        }
        if let Some(dir) = go {
            *self = Self::open(self.plugin.clone(), dir, ignore.clone(), ui.ctx().clone(), self.runtime.clone(), self.config.clone());
        }
    }
}

#[test]
fn wfx_listing_filters_plugin_specific_global_and_inherited_exclusions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Sample.wfx64");
    std::fs::copy(super::tests::build_fixture(dir.path()), &path).unwrap();
    let plugin = Plugin::from_path(path, true).unwrap();
    assert_eq!(list(&plugin, "\\", &IgnoreList::default()).unwrap().len(), 4);
    let ignore = IgnoreList::parse("sample:*.tmp\n*:*secret*\nSample:cache\\\nother:*.txt");
    let rows = list(&plugin, "\\", &ignore).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name, "данные.txt");
    assert!(!rows[0].is_dir);
    assert!(list(&plugin, "\\cache\\", &ignore).is_err());
    assert!(!ignore.hides(std::path::Path::new("C:\\file.tmp"), false));
}

#[test]
#[ignore = "requires the installed Total Commander Secure FTP WFX plugin"]
fn installed_sftp_wfx_exports_its_network_name_and_lists_its_root() -> io::Result<()> {
    let path = std::path::PathBuf::from(std::env::var_os("ProgramFiles").expect("Program Files"))
        .join(r"totalcmd\plugins\wfx\sftpplug\sftpplug.wfx64");
    let plugin = Plugin::from_path(path, true).unwrap();
    assert_eq!(root_name(&plugin), "Secure FTP");
    let tc = tempfile::tempdir()?;
    let local = tempfile::tempdir()?;
    let source = if let Some(path) = std::env::var_os("MCOMMANDER_TEST_TC_SFTP_INI") {
        std::path::PathBuf::from(path)
    } else {
        std::fs::write(tc.path().join("sftpplug.ini"), "[Server.andrei]\r\nserver=example.invalid\r\nuser=andrei\r\n")?;
        tc.path().join("wincmd.ini")
    };
    let mut cfg = crate::config::Config {
        file: local.path().join("mcommander.ini"),
        imported_from: Some(source.display().to_string()),
        plugins: vec![plugin.clone()],
        ..Default::default()
    };
    let root = tempfile::tempdir()?;
    std::fs::write(root.path().join("loopback.txt"), "test")?;
    let server = crate::remote::live_tests::servers::sftp(root.path(), "fixture", "fixture-password");
    std::fs::write(local.path().join("sftpplug.ini"), format!(
        "[1]\r\nserver=127.0.0.1:{}\r\nuser=fixture\r\nutf8=1\r\nunixlinebreaks=1\r\n", server.port
    ))?;
    assert!(import_connections(&mut cfg)? > 0);
    let host = crate::plugins::lister::tests::Parent::new();
    let owner = host.0.0 as usize;
    let runtime = Runtime::new(Some(host.0));
    let (rows, _) = crate::panel::read_wfx(
        &runtime, plugin.clone(), cfg.file.clone(), Arc::new(drop),
        "\\".into(), Arc::default(),
        crate::vfs::ListOptions { show_hidden: false, show_system: false, show_parent_in_root: false },
        None,
    ).map_err(|error| io::Error::other(error.message))?;
    let profiles = ["1", "Server.andrei", "_Quick Connection"];
    for expected in profiles.into_iter().chain(["_F7=new connection.txt"]) {
        assert!(rows.iter().any(|entry| entry.name == expected && !entry.is_dir), "Missing {expected}");
    }
    let help = rows.iter().find(|row| row.name == "_F7=new connection.txt").unwrap().clone();
    runtime.run(plugin.clone(), cfg.file.clone(), None, move |session| {
        let remote = format!("\\{}", help.name);
        assert!(matches!(session.execute(0, &remote, "open")?, Execution::Download));
        let Execution::LocalFile { path, stage, .. } = session.fetch_temp(&remote, &help, None)? else { panic!() };
        assert!(path.starts_with(stage.path()) && path.metadata()?.len() > 0);
        Ok(())
    })?;

    // Only the synthetic loopback connection may be opened, never an imported server.
    let ctx = egui::Context::default();
    let icons = runtime.clone();
    let path = plugin.path.clone();
    let locks = move || profiles.map(|name| {
        let entry = rows.iter().find(|row| row.name == name)?;
        icons.icon(&path, "\\", entry, &ctx)
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while locks().contains(&None) {
        assert!(std::time::Instant::now() < deadline, "Missing Secure FTP icons");
        std::thread::sleep(Duration::from_millis(5));
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let prompt: Prompt = Arc::new(move |request| {
        let _ = tx.send((request.kind, locks()));
        let reply = match request.kind {
            2 => Some("fixture-password".to_owned()),
            8..=10 => Some(String::new()),
            _ => None,
        };
        let _ = request.reply.send(reply);
    });
    let (done, result) = std::sync::mpsc::channel();
    let state = runtime.clone();
    std::thread::spawn(move || {
        let outcome = (0..2).try_for_each(|attempt| {
            // Opening a profile and reading its directory are separate jobs in the panel.
            let action = runtime.run(plugin.clone(), cfg.file.clone(), Some(prompt.clone()),
                |session| session.execute(0, "\\1", "open"))?;
            let Execution::Navigate(target) = action else {
                return Err(io::Error::other("Secure FTP did not navigate"));
            };
            if target.trim_matches('\\') != "1" {
                return Err(io::Error::other("Unexpected Secure FTP target"));
            }
            let module = plugin.path.clone();
            let state = state.clone();
            runtime.run(plugin.clone(), cfg.file.clone(), Some(prompt.clone()), move |session| {
                if attempt == 0 { windows_ui::check_quick_connect(session, owner); }
                let inactive = session.icon("\\1").expect("inactive lock");
                let quick = session.icon("\\_Quick Connection").expect("quick connection lock");
                assert_eq!(inactive.rgba, quick.rgba);
                assert!(session.icon("\\_F7=new connection.txt").is_none());
                let rows = list_session(session, "sftpplug", &target, &IgnoreList::default())?;
                let entry = rows.iter().find(|entry| entry.name == "loopback.txt")
                    .ok_or_else(|| io::Error::other("Missing file on loopback server"))?;
                if attempt == 0 {
                    use crate::ops::OverwriteMode;
                    let local = tempfile::tempdir()?;
                    let destination = local.path().join(&entry.name);
                    std::fs::write(&destination, b"existing")?;
                    let transfer = |overwrite| Transfer {
                        source: crate::vfs::Location::Wfx {
                            module: Arc::new(module.clone()), title: Arc::from("Secure FTP"), dir: target.clone(),
                        },
                        target: crate::vfs::Location::fs(local.path()),
                        entries: vec![entry.clone()],
                        moving: false,
                        ignore: Arc::default(),
                        options: TransferOptions { overwrite: Some(overwrite), ..Default::default() },
                    }.run(session);
                    assert!(matches!(transfer(OverwriteMode::Skip)?, Execution::TransferSkipped));
                    assert_eq!(std::fs::read(&destination)?, b"existing");
                    assert!(matches!(transfer(OverwriteMode::RenameTarget)?, Execution::RefreshBoth));
                    assert_eq!(std::fs::read(&destination)?, b"test");
                    assert_eq!(std::fs::read(local.path().join("loopback(1).txt"))?, b"existing");
                }
                assert_eq!(state.connection(&module, &target, None).as_deref(), Some("\\1"));
                let _ = list_session(session, "sftpplug", "\\", &IgnoreList::default())?;
                let active = session.icon("\\1").expect("connected lock");
                let green = |image: &crate::win::IconImage| image.rgba.chunks_exact(4)
                    .filter(|px| px[3] > 0 && px[1] > px[0].saturating_add(64) && px[1] > px[2].saturating_add(64)).count();
                assert!(green(&active) > green(&inactive));
                assert_eq!(state.connection(&module, "\\", Some("1")).as_deref(), Some("\\1"));
                session.disconnect("\\1")?;
                assert!(state.connection(&module, "\\", None).is_none());
                assert!(session.icon("\\1").unwrap().rgba == inactive.rgba);
                Ok(())
            })
        });
        let _ = done.send(outcome);
    });
    let outcome = result.recv_timeout(Duration::from_secs(30));
    let prompts = rx.try_iter().collect::<Vec<_>>();
    assert!(matches!(outcome, Ok(Ok(()))), "{outcome:?}, requests: {prompts:?}");
    assert!(prompts.iter().any(|(kind, _)| *kind == 2));
    assert!(prompts.iter().all(|(_, icons)| !icons.contains(&None)), "Locks missing during login: {prompts:?}");
    assert_eq!(std::fs::read(root.path().join("loopback.txt"))?, b"test");
    Ok(())
}
