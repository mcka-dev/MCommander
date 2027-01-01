//! FTP/FTPS/SFTP in the user interface: connecting (with password, host key
//! and certificate questions), the saved connections dialog (Ctrl+F), new
//! connections by URL (Ctrl+N), disconnecting (Ctrl+Shift+F) and uploading
//! files that were edited after downloading them.

use crate::app::{App, BgMsg};
use crate::dialogs::{ConfirmAction, Dialog, action_button, buttons, default_enter, enter, modal, modal_layout};
use crate::ops::{Dest, OpKind, OpRequest, Source};
use crate::panel::{FileFilter, Panel, Side};
use crate::remote::sites::{self, Site};
use crate::remote::{self, CertInfo, ConnParams, ConnectError, Connection, HostKeyInfo, Protocol, RemoteFs, Secret, Trust, TrustStore};
use crate::vfs::Location;
use crate::win::instance::TabOpen;
use egui::{Context, RichText};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// Everything needed to (re)try a connection after a question was answered.
#[derive(Clone, Debug)]
pub struct ConnectRequest {
    pub side: Side,
    pub name: String,
    pub params: ConnParams,
    /// Index of the saved connection this came from.
    pub site: Option<usize>,
    /// Save the typed password in the Credential Manager once login works.
    pub store_password: bool,
    /// Host key / certificate fingerprints accepted for this session only.
    pub accepted: Vec<String>,
    /// Made with Ctrl+N (offer to save it when disconnecting).
    pub adhoc: bool,
    pub filter: Option<FileFilter>,
    pub(crate) startup: Option<TabOpen>,
    pub(crate) download_list: Option<Box<remote::download_list::ListWork>>,
}

/// What to do once a server file has been downloaded to a temporary folder.
pub enum After {
    Open(PathBuf),
    View(PathBuf),
    BuiltinView(PathBuf),
    ExternalView(PathBuf),
    Edit { local: PathBuf, conn: Arc<Connection>, remote_dir: String, new: bool },
}

/// A downloaded file opened in the editor; changes are offered for upload.
pub struct RemoteEdit {
    pub local: PathBuf,
    pub conn: Arc<Connection>,
    pub remote_dir: String,
    pub modified: Option<SystemTime>,
    new: bool,
}

pub(crate) struct RemoteDrive {
    pub conn: Arc<Connection>,
    pub number: usize,
    pub dirs: [String; 2],
    adhoc: bool,
}

pub struct PasswordState {
    pub req: ConnectRequest,
    pub text: String,
    pub save: bool,
    pub error: Option<String>,
    pub init: bool,
}

pub struct SiteEdit {
    /// Position in the saved list; `None` for a new connection.
    pub index: Option<usize>,
    pub name: String,
    pub protocol: Protocol,
    pub host: String,
    pub port: String,
    pub user: String,
    pub anonymous: bool,
    pub password: String,
    pub save_password: bool,
    pub dir: String,
    pub passive: bool,
    pub ftp_listing: remote::FtpListing,
    pub ftp_list_utc_offset: i16,
    pub ftp_list_pattern: String,
    pub ftp_list_sample: String,
    pub ftp_list_preview: Option<Result<String, String>>,
    ftp_proxy: remote::ftp_proxy::Proxy,
    ftp_proxy_password: String,
    pub timeout_seconds: u16,
    pub transfer_mode: remote::TransferMode,
    pub ascii_masks: String,
    pub key_file: String,
    pub error: Option<String>,
    pub init: bool,
    /// Credential Manager target of the site as it was before editing.
    old_target: Option<String>,
}

impl SiteEdit {
    pub fn new_site(defaults: &remote::FtpDefaults) -> SiteEdit {
        let mut params = ConnParams::new(Protocol::Ftp, "");
        defaults.apply(&mut params);
        SiteEdit::from_site(None, &Site::new("", params))
    }

    pub fn from_site(index: Option<usize>, site: &Site) -> SiteEdit {
        let p = &site.params;
        let anonymous = p.protocol.is_ftp() && (p.user.is_empty() || p.user.eq_ignore_ascii_case("anonymous"));
        SiteEdit {
            index,
            name: site.name.clone(),
            protocol: p.protocol,
            host: p.host.clone(),
            port: p.port.to_string(),
            user: if anonymous { String::new() } else { p.user.clone() },
            anonymous: anonymous && !p.host.is_empty(),
            password: String::new(),
            save_password: site.save_password,
            dir: p.remote_dir.clone(),
            passive: p.passive,
            ftp_listing: p.ftp_listing,
            ftp_list_utc_offset: p.ftp_list_utc_offset,
            ftp_list_pattern: p.ftp_list_pattern.clone(),
            ftp_list_sample: String::new(),
            ftp_list_preview: None,
            ftp_proxy: p.ftp_proxy.clone(),
            ftp_proxy_password: String::new(),
            timeout_seconds: p.timeout_seconds,
            transfer_mode: p.transfer_mode,
            ascii_masks: p.ascii_masks.clone(),
            key_file: p.key_file.as_ref().map(|k| k.to_string_lossy().into_owned()).unwrap_or_default(),
            error: None,
            init: true,
            old_target: (index.is_some() && site.save_password).then(|| Site::credential_target(p)),
        }
    }

    fn to_site(&self) -> Result<Site, String> {
        let host = self.host.trim();
        if host.is_empty() {
            return Err("Enter the host name (or IP address) of the server.".into());
        }
        // "host:port" or a URL typed into the host field.
        let mut p = if host.contains("://") || host.matches(':').count() == 1 {
            let mut p = remote::parse_url(host)?;
            if !host.contains("://") {
                p.protocol = self.protocol;
            }
            p
        } else {
            let mut p = ConnParams::new(self.protocol, host);
            p.port = self.port.trim().parse().map_err(|_| format!("Invalid port: {}", self.port))?;
            p
        };
        p.user = if self.anonymous && p.protocol.is_ftp() { String::new() } else { self.user.trim().to_string() };
        p.remote_dir = self.dir.trim().to_string();
        p.passive = self.passive;
        p.ftp_listing = self.ftp_listing;
        p.ftp_list_utc_offset = self.ftp_list_utc_offset;
        if p.protocol.is_ftp() {
            remote::ftp_listing::Pattern::compile(&self.ftp_list_pattern).map_err(|error| error.to_string())?;
            p.ftp_proxy = self.ftp_proxy.clone();
            p.ftp_proxy.address = p.ftp_proxy.address.trim().to_owned();
            p.ftp_proxy.validate()?;
            if p.protocol == Protocol::FtpsImplicit && p.ftp_proxy.applies_to(&p.host) {
                return Err("The selected proxy supports FTP and explicit FTPS.".into());
            }
        }
        p.ftp_list_pattern.clone_from(&self.ftp_list_pattern);
        p.timeout_seconds = self.timeout_seconds;
        p.transfer_mode = self.transfer_mode;
        p.ascii_masks.clone_from(&self.ascii_masks);
        p.key_file = (p.protocol == Protocol::Sftp && !self.key_file.trim().is_empty()).then(|| PathBuf::from(self.key_file.trim()));
        let name = if self.name.trim().is_empty() { p.host.clone() } else { self.name.trim().to_string() };
        Ok(Site { name, params: p, save_password: self.save_password && !(self.anonymous && self.protocol.is_ftp()) })
    }
}

impl App {
    pub fn trust_store(&self) -> TrustStore {
        TrustStore::beside(&self.cfg.file)
    }

    /// Connects in the background; asks for a password first when needed.
    pub fn start_connect(&mut self, req: ConnectRequest) {
        if req.params.needs_password() {
            let save = req.site.is_some_and(|i| self.cfg.sites.get(i).is_some_and(|s| s.save_password));
            self.dialog = Some(Dialog::Password(Box::new(PasswordState { req, text: String::new(), save, error: None, init: true })));
            return;
        }
        self.connect_attempt += 1;
        let attempt = self.connect_attempt;
        self.connecting = Some(attempt);
        self.dialog = Some(Dialog::Connecting { label: format!("Connecting to {} ...", req.params.url_prefix()) });
        let trust = Trust { store: self.trust_store(), accepted: req.accepted.clone() };
        let tx = self.bg_tx.clone();
        let ctx = crate::CTX.get().cloned().unwrap_or_default();
        std::thread::spawn(move || {
            let result = remote::connect(&req.params, &trust).map(|mut s| {
                let home = s.home().unwrap_or_else(|_| "/".into());
                (s, home)
            });
            let _ = tx.send(BgMsg::Connected { attempt, req: Box::new(req), result });
            ctx.request_repaint();
        });
    }

    pub fn finish_connect(&mut self, attempt: u64, req: ConnectRequest, result: Result<(Box<dyn RemoteFs>, String), ConnectError>) {
        if self.connecting != Some(attempt) {
            return; // Cancelled meanwhile.
        }
        self.connecting = None;
        if matches!(self.dialog, Some(Dialog::Connecting { .. })) {
            self.dialog = None;
        }
        match result {
            Ok((session, home)) => {
                if req.store_password {
                    if let Some(pw) = &req.params.password {
                        if let Err(e) = sites::write_credential(&Site::credential_target(&req.params), &req.params.user, &pw.0) {
                            self.toast(format!("Could not save the password: {e}"));
                        }
                    }
                }
                let trust = Trust { store: self.trust_store(), accepted: req.accepted.clone() };
                let conn = Connection::new(req.params, req.name, trust, session);
                if conn.params.protocol.is_ftp() && self.cfg.ftp_defaults.hidden { conn.set_ftp_hidden(true); }
                if let Some(mut work) = req.download_list {
                    work.connections.push(conn);
                    self.resume_ftp_download_list(*work);
                    return;
                }
                let number = self.remote_drives.last().map_or(1, |drive| drive.number + 1);
                self.remote_drives.push(RemoteDrive {
                    conn: conn.clone(),
                    number,
                    dirs: [home.clone(), home.clone()],
                    adhoc: req.adhoc,
                });
                let loc = Location::Remote { conn, path: home };
                match req.startup {
                    Some(TabOpen::New) => self.open_new_tab(req.side, loc, None, true, req.filter),
                    Some(TabOpen::Background) => self.open_new_tab(req.side, loc, None, false, req.filter),
                    Some(TabOpen::Current) => self.go_filtered(req.side, loc, None, req.filter),
                    None => {
                        self.active = req.side;
                        self.go_filtered(req.side, loc, None, req.filter);
                    }
                }
            }
            Err(ConnectError::HostKey(info)) => self.dialog = Some(Dialog::HostKey { req: Box::new(req), info }),
            Err(ConnectError::Certificate(info)) => self.dialog = Some(Dialog::Certificate { req: Box::new(req), info }),
            Err(ConnectError::Auth(msg)) => {
                let save = req.store_password;
                self.dialog = Some(Dialog::Password(Box::new(PasswordState { req, text: String::new(), save, error: Some(msg), init: true })));
            }
            Err(ConnectError::Other(msg)) => self.error(format!("Could not connect to {}\n\n{msg}", req.params.url_prefix())),
        }
    }

    pub fn connect_site(&mut self, index: usize) {
        self.connect_site_at(index, self.active, None);
    }

    pub(crate) fn connect_site_at(&mut self, index: usize, side: Side, startup: Option<TabOpen>) {
        let Some(site) = self.cfg.sites.get(index) else { return };
        let req = ConnectRequest {
            side,
            name: site.name.clone(),
            params: site.resolved(),
            site: Some(index),
            store_password: false,
            accepted: Vec::new(),
            adhoc: false,
            filter: None,
            startup,
            download_list: None,
        };
        self.start_connect(req);
    }

    pub fn connect_url(&mut self, text: &str, filter: Option<FileFilter>) -> Result<(), String> {
        self.connect_url_at(text, filter, self.active, None)
    }

    pub(crate) fn connect_url_at(&mut self, text: &str, filter: Option<FileFilter>, side: Side, startup: Option<TabOpen>) -> Result<(), String> {
        let text = text.trim();
        if remote::web_download::is_web_url(text) {
            let folder = self.tab(side).loc.fs_path().or_else(|| self.tab(side.other()).loc.fs_path())
                .ok_or("Open a local destination folder before downloading a URL.")?;
            let download = remote::web_download::Download::new(text, folder.to_owned()).map_err(str::to_owned)?;
            self.transfer_queue.enqueue([crate::ops::OpRequest {
                kind: crate::ops::OpKind::WebDownload(download), sources: Vec::new(), dest: None, mask: String::new(),
            }]);
            self.transfer_queue.visible = true;
            self.ctx_clone().request_repaint();
            return Ok(());
        }
        let mut params = remote::parse_url(text)?;
        self.cfg.ftp_defaults.apply(&mut params);
        let text = text.trim();
        let address = text.split_once("://").map_or(text, |(_, address)| address);
        let end = address.find('/').unwrap_or(address.len());
        let authority = &address[..end];
        let path = &address[end..];
        if let Some((userinfo, host)) = authority.rsplit_once('@')
            && let Some((user, _)) = userinfo.split_once(':')
        {
            let prefix = &text[..text.len() - address.len()];
            crate::config::Config::push_history(&mut self.cfg.ftp_history, &format!("{prefix}{user}@{host}{path}"));
        } else {
            crate::config::Config::push_history(&mut self.cfg.ftp_history, text);
        }
        let req = ConnectRequest { side, name: params.host.clone(), params, site: None, store_password: false, accepted: Vec::new(), adhoc: true, filter, startup, download_list: None };
        self.start_connect(req);
        Ok(())
    }

    pub(crate) fn goto_remote_drive(&mut self, side: Side, id: u64) {
        let Some(drive) = self.remote_drives.iter().find(|drive| drive.conn.id == id) else { return };
        let tab = self.tab(side);
        let current = tab.loc.remote().is_some_and(|(conn, _)| conn.id == id);
        let loading = tab.loading.as_ref().and_then(Location::remote).is_some_and(|(conn, _)| conn.id == id);
        self.active = side;
        self.focus = crate::app::MainFocus::Panel;
        if loading {
            return;
        }
        if current {
            self.tab_mut(side).loading = None;
        } else {
            let loc = Location::Remote { conn: drive.conn.clone(), path: drive.dirs[side.index()].clone() };
            self.go(side, loc, None);
        }
    }

    /// Ctrl+Shift+F: every tab showing this server returns to the local
    /// directory it came from; the connection is closed.
    pub fn disconnect(&mut self, side: Side) {
        let Some(conn) = self.tab(side).loc.remote().map(|(c, _)| c.clone()) else {
            self.toast("The active panel is not connected to a server");
            return;
        };
        let lo = self.list_opts();
        let home = std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\".into());
        for s in [Side::Left, Side::Right] {
            let active = self.panels[s.index()].active;
            for i in 0..self.panels[s.index()].tabs.len() {
                let tab = &mut self.panels[s.index()].tabs[i];
                if tab.loading.as_ref().and_then(Location::remote).is_some_and(|(c, _)| c.id == conn.id) {
                    tab.loading = None;
                }
                if tab.loc.remote().is_none_or(|(c, _)| c.id != conn.id) {
                    continue;
                }
                let back = Panel::last_local(tab).unwrap_or_else(|| Location::fs(&home));
                tab.locked_name = None;
                tab.locked_root = None;
                if i == active {
                    self.go(s, back.clone(), None);
                } else {
                    let _ = tab.go(back.clone(), None, lo, &mut self.zips);
                }
                let tab = &mut self.panels[s.index()].tabs[i];
                if tab.loc.remote().is_some_and(|(c, _)| c.id == conn.id) {
                    // A slow or unavailable local folder must not leave the closed session visible.
                    let _ = tab.finish_go(back, Ok((Vec::new(), None)), None, None);
                }
            }
            // Drop the server from the histories so it isn't revisited.
            for tab in &mut self.panels[s.index()].tabs {
                let pos = tab.hist_pos.min(tab.history.len().saturating_sub(1));
                let current = tab.history.get(pos).cloned();
                tab.history.retain(|l| l.remote().is_none_or(|(c, _)| c.id != conn.id));
                if tab.history.is_empty() {
                    tab.history.push(tab.loc.clone());
                }
                tab.hist_pos = current.and_then(|c| tab.history.iter().position(|l| *l == c)).unwrap_or(tab.history.len() - 1);
            }
        }
        conn.close();
        self.remote_edits.retain(|e| e.conn.id != conn.id);
        self.toast(format!("Disconnected from {}", conn.url_prefix()));
        if let Some(index) = self.remote_drives.iter().position(|drive| drive.conn.id == conn.id)
            && self.remote_drives.remove(index).adhoc
        {
            let site = Site::new(&conn.name, conn.params.clone());
            self.dialog = Some(Dialog::Confirm {
                title: "Disconnect".into(),
                text: format!("Save the connection to {} in the connection list (Ctrl+F)?", conn.url_prefix()),
                action: ConfirmAction::SaveSite(Box::new(site)),
            });
        }
    }

    /// Downloads the entry at `index` of a server panel to a temporary
    /// folder, then opens, views or edits it.
    pub fn fetch_then(&mut self, side: Side, index: usize, what: &str) {
        if let Some(source) = self.source_at(side, index) {
            self.fetch_source(source, what);
        }
    }

    pub(crate) fn fetch_source(&mut self, source: Source, what: &str) {
        let Source::Remote { conn, path, is_dir: false, .. } = &source else { return; };
        let Some((dir, name)) = remote::split(path) else { return; };
        let stage = match tempfile::Builder::new().prefix("mcommander-remote-").tempdir() {
            Ok(stage) => stage,
            Err(error) => { self.error(format!("Could not create temporary directory: {error}")); return; }
        };
        let Some(local) = crate::archive::safe_join(stage.path(), &name) else { self.error("Unsafe remote file name."); return; };
        let tmp = stage.keep();
        let after = match what {
            "view" => After::View(local),
            "builtin view" => After::BuiltinView(local),
            "external view" => After::ExternalView(local),
            "edit" => After::Edit { local, conn: conn.clone(), remote_dir: dir, new: false },
            _ => After::Open(local),
        };
        let id = self.start_job(OpRequest { kind: OpKind::CopyReplace, sources: vec![source], dest: Some(Dest::Dir(tmp)), mask: "*.*".into() });
        self.job_after.insert(id, crate::app::JobAfter::Download(after));
    }

    pub fn run_after(&mut self, after: After) {
        match after {
            After::Open(p) => self.shell_open(&p),
            After::View(p) => self.open_viewer(p),
            After::BuiltinView(p) => self.open_viewer_with_mode(p, true),
            After::ExternalView(p) => self.launch_file_program(&p, true),
            After::Edit { local, conn, remote_dir, new } => {
                let name = local.file_name().unwrap_or_default().to_string_lossy();
                let editor = self.cfg.file_program_for_path(&name, Some(&local), false);
                if editor.trim().is_empty() || editor.eq_ignore_ascii_case("none") { return; }
                let modified = std::fs::metadata(&local).and_then(|m| m.modified()).ok();
                match crate::associations::launch(editor, &local) {
                    Ok(()) => {
                        self.remote_edits.retain(|e| e.local != local);
                        self.remote_edits.push(RemoteEdit { local, conn, remote_dir, modified, new });
                    }
                    Err(e) => self.error(format!("Could not start editor \"{editor}\": {e}")),
                }
            }
        }
    }

    pub(crate) fn edit_new_remote(&mut self, name: &str, conn: Arc<Connection>, remote_dir: String) {
        let Some(name) = crate::archive::normalize_inner(name).filter(|name| !name.contains('/')) else {
            self.error("Invalid file name.");
            return;
        };
        let tx = self.bg_tx.clone();
        let ctx = self.ctx_clone();
        std::thread::spawn(move || {
            let result = (|| -> std::io::Result<(tempfile::TempDir, PathBuf, bool)> {
                let stage = tempfile::Builder::new().prefix("mc-remote-edit-").tempdir()?;
                let local = crate::archive::safe_join(stage.path(), &name).ok_or(std::io::ErrorKind::InvalidInput)?;
                let mut session = remote::JobSession::open(&conn)?;
                let exists = session.call(|fs| fs.list(&remote_dir))?.into_iter().find(|entry| entry.name == name);
                if exists.as_ref().is_some_and(|entry| entry.is_dir || entry.is_link) {
                    return Err(std::io::Error::other("The name belongs to a folder or link."));
                }
                if exists.is_some() {
                    let path = remote::join(&remote_dir, &name);
                    session.call(|fs| fs.download(&path, &mut std::fs::File::create(&local)?, &mut |_| true))?;
                } else {
                    std::fs::File::create_new(&local)?;
                }
                Ok((stage, local, exists.is_none()))
            })().map_err(|error| format!("{name}: {error}"));
            let _ = tx.send(BgMsg::RemoteEditPrepared { conn, dir: remote_dir, result });
            ctx.request_repaint();
        });
    }

    pub(crate) fn finish_remote_edit(&mut self, conn: Arc<Connection>, remote_dir: String,
        result: Result<(tempfile::TempDir, PathBuf, bool), String>) {
        match result {
            Ok((stage, local, new)) => {
                self.run_after(After::Edit { local: local.clone(), conn, remote_dir, new });
                if self.remote_edits.iter().any(|edit| edit.local == local) {
                    let _ = stage.keep();
                }
            }
            Err(error) => self.error(error),
        }
    }

    /// Offers to upload server files that were changed in the editor.
    pub fn check_remote_edits(&mut self) {
        if self.remote_edits.is_empty() || self.dialog.is_some() || self.edits_checked.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.edits_checked = Instant::now();
        for e in &mut self.remote_edits {
            let now = std::fs::metadata(&e.local).and_then(|m| m.modified()).ok();
            if now.is_some() && now != e.modified {
                e.modified = now;
                let name = e.local.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.dialog = Some(Dialog::Confirm {
                    title: "Upload changed file".into(),
                    text: format!("\"{name}\" was changed in the editor.\n\nUpload it to {}{}?", e.conn.url_prefix(), remote::join(&e.remote_dir, &name)),
                    action: ConfirmAction::Upload(e.local.clone(), e.conn.clone(), e.remote_dir.clone(), e.new),
                });
                break;
            }
        }
    }

    pub fn upload_edited(&mut self, local: PathBuf, conn: Arc<Connection>, dir: String, new: bool) {
        let kind = if new { OpKind::Copy } else { OpKind::CopyReplace };
        self.start_job(OpRequest { kind, sources: vec![Source::Fs(local)], dest: Some(Dest::Remote { conn, dir }), mask: "*.*".into() });
    }

    /// Runs a quick server command (rename, make directory) off the UI
    /// thread; the panel is refreshed and `focus` selected afterwards.
    pub fn remote_op(&mut self, side: Side, focus: Option<String>, op: impl FnOnce(&mut dyn RemoteFs) -> std::io::Result<()> + Send + 'static) {
        let Some((conn, _)) = self.tab(side).loc.remote().map(|(c, d)| (c.clone(), d.to_string())) else { return };
        let tx = self.bg_tx.clone();
        let ctx = crate::CTX.get().cloned().unwrap_or_default();
        std::thread::spawn(move || {
            let result = conn.with_once(op);
            let _ = tx.send(BgMsg::RemoteDone { side, focus, error: result.err().map(|e| e.to_string()) });
            ctx.request_repaint();
        });
    }

    pub fn import_tc_sites(&mut self) -> usize {
        let Some(path) = sites::find_tc_ftp_ini() else { return 0 };
        let Ok(ini) = crate::ini::Ini::load(&path) else { return 0 };
        let mut added = 0;
        for s in sites::import_tc(&ini) {
            if !self.cfg.sites.iter().any(|x| x.name == s.name) {
                self.cfg.sites.push(s);
                added += 1;
            }
        }
        added
    }
}

// ---- dialogs ------------------------------------------------------------------------------

/// Draws the FTP dialogs; returns whether the dialog stays open.
pub fn draw_dialog(app: &mut App, ctx: &Context, dialog: &mut Dialog) -> bool {
    let pal = app.pal.clone();
    match dialog {
        Dialog::Sites { sel } => {
            let n = app.cfg.sites.len();
            let (up, down) = ctx.input(|i| (i.key_pressed(egui::Key::ArrowUp), i.key_pressed(egui::Key::ArrowDown)));
            if up && *sel > 0 {
                *sel -= 1;
            }
            if down && *sel + 1 < n {
                *sel += 1;
            }
            let mut action = None;
            let width = (ctx.content_rect().width() - 48.0).clamp(0.0, 620.0);
            let (r, esc) = modal_layout(ctx, "dlg-sites", "Connect to server", &pal, width, |ui| {
                let action_width = 140.0;
                let height = crate::dialogs::list_height(ui, 260.0, 88.0);
                let list_width = (ui.available_width() - action_width - ui.spacing().item_spacing.x).max(0.0);
                ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width(list_width);
                        egui::Frame::NONE.fill(pal.input_bg).stroke(egui::Stroke::new(1.0, pal.border)).show(ui, |ui| {
                            ui.set_min_height(height);
                            crate::dialogs::scroll_panel_with(ui, &pal, "sites", height, |area, ui| area.auto_shrink([false, false]).show(ui, |ui| {
                                if n == 0 {
                                    ui.label(RichText::new("No saved connections yet. Click \"New connection...\".").weak());
                                }
                                ui.with_layout(egui::Layout::top_down_justified(egui::Align::LEFT), |ui| {
                                    for (i, s) in app.cfg.sites.iter().enumerate() {
                                        let text = format!("{}   ({})", s.name, s.params.url_prefix());
                                        let r = ui.add(egui::Button::selectable(*sel == i, text).truncate());
                                        if r.clicked() {
                                            *sel = i;
                                        }
                                        if r.double_clicked() || (r.has_focus() && enter(ui)) {
                                            *sel = i;
                                            action = Some("connect");
                                        }
                                    }
                                });
                            }));
                        });
                    });
                    ui.vertical(|ui| {
                        for (label, act, enabled) in [
                            ("Connect", "connect", n > 0),
                            ("New connection...", "new", true),
                            ("Duplicate", "dup", n > 0),
                            ("Edit...", "edit", n > 0),
                            ("Delete", "delete", n > 0),
                            ("Import from TC", "import", true),
                        ] {
                            let button = action_button(ui, label, action_width, enabled && act == "connect");
                            if ui.add_enabled(enabled, button).clicked() {
                                action = Some(act);
                            }
                        }
                    });
                });
                ui.label(RichText::new("Passwords are kept in the Windows Credential Manager. Ctrl+N connects to a URL directly.").weak().small());
                let close = buttons(ui, &["Close"], (n == 0).then_some(0));
                if close.is_none() && action.is_none() && n > 0 && default_enter(ui) {
                    action = Some("connect");
                }
                close
            });
            let sel = (*sel).min(n.saturating_sub(1));
            match action {
                Some("connect") if n > 0 => {
                    app.connect_site(sel);
                    false
                }
                Some("new") => {
                    app.dialog = Some(Dialog::SiteEdit(Box::new(SiteEdit::new_site(&app.cfg.ftp_defaults))));
                    false
                }
                Some("dup") => {
                    let mut s = app.cfg.sites[sel].clone();
                    s.name = format!("{} (copy)", s.name);
                    s.save_password = false;
                    app.cfg.sites.insert(sel + 1, s);
                    app.save_config();
                    app.dialog = Some(Dialog::Sites { sel: sel + 1 });
                    false
                }
                Some("edit") => {
                    let edit = SiteEdit::from_site(Some(sel), &app.cfg.sites[sel]);
                    app.dialog = Some(Dialog::SiteEdit(Box::new(edit)));
                    false
                }
                Some("delete") => {
                    let s = app.cfg.sites.remove(sel);
                    if s.save_password {
                        sites::delete_credential(&Site::credential_target(&s.params));
                    }
                    app.save_config();
                    app.dialog = Some(Dialog::Sites { sel: sel.saturating_sub(1) });
                    false
                }
                Some("import") => {
                    let added = app.import_tc_sites();
                    app.save_config();
                    app.toast(if added == 0 { "No new connections found in Total Commander's wcx_ftp.ini".to_string() } else { format!("Imported {added} connection(s) from Total Commander") });
                    true
                }
                _ => !(r.is_some() || esc),
            }
        }
        Dialog::SiteEdit(st) => {
            let first = std::mem::take(&mut st.init);
            let (r, esc) = modal(ctx, "dlg-site-edit", "Connection details", &pal, 520.0, |ui| site_form(ui, st, first));
            match (r, esc) {
                (Some(0), _) => match st.to_site().and_then(|site| save_site(app, st, site)) {
                    Ok(()) => false,
                    Err(e) => {
                        st.error = Some(e);
                        true
                    }
                },
                (Some(_), _) | (_, true) => {
                    app.dialog = Some(Dialog::Sites { sel: st.index.unwrap_or(0) });
                    false
                }
                _ => true,
            }
        }
        Dialog::QuickConnect { text, error, init } => {
            let first = std::mem::take(init);
            let history = app.cfg.ftp_history.clone();
            let (r, esc) = modal(ctx, "dlg-quick-connect", "New connection", &pal, 520.0, |ui| {
                ui.label("Server name or URL:");
                let id = egui::Id::unique("dlg-quick-url");
                crate::dialogs::focus_select_modal(ui, id, first, 0, text.chars().count());
                ui.add(crate::text_edit::field(text, f32::INFINITY).id(id));
                ui.label(RichText::new("FTP, FTPS, SFTP or an HTTP/HTTPS file URL").weak().small());
                if !history.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Recent:").weak());
                        for h in history.iter().take(8) {
                            if ui.small_button(h).clicked() {
                                *text = h.clone();
                            }
                        }
                    });
                }
                if let Some(e) = error.as_ref() {
                    ui.colored_label(pal.error, e);
                }
                buttons(ui, &[if remote::web_download::is_web_url(text.trim()) { "Download" } else { "Connect" }, "Cancel"], Some(0))
            });
            match (r, esc) {
                (Some(0), _) => {
                    let t = text.clone();
                    match app.connect_url(&t, None) {
                        Ok(()) => false,
                        Err(e) => {
                            *error = Some(e);
                            true
                        }
                    }
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::Password(st) => {
            let first = std::mem::take(&mut st.init);
            let can_save = st.req.site.is_some();
            let (r, esc) = modal(ctx, "dlg-password", "Password", &pal, 440.0, |ui| {
                if let Some(e) = &st.error {
                    ui.colored_label(pal.error, format!("Login failed: {e}"));
                    ui.add_space(4.0);
                }
                let who = if st.req.params.user.is_empty() { st.req.params.url_prefix() } else { format!("{}@{}", st.req.params.user, st.req.params.host) };
                ui.label(format!("Password for {who}:"));
                let id = egui::Id::unique("dlg-password-text");
                crate::dialogs::focus_select_modal(ui, id, first, 0, 0);
                ui.add(crate::text_edit::field(&mut st.text, f32::INFINITY).id(id).password());
                if can_save {
                    ui.checkbox(&mut st.save, "Save password (Windows Credential Manager)");
                }
                buttons(ui, &["OK", "Cancel"], Some(0))
            });
            match (r, esc) {
                (Some(0), _) => {
                    let mut req = st.req.clone();
                    req.params.password = Some(Secret(std::mem::take(&mut st.text)));
                    req.store_password = can_save && st.save;
                    if let (Some(i), true) = (req.site, can_save) {
                        if let Some(site) = app.cfg.sites.get_mut(i) {
                            if site.save_password != st.save {
                                site.save_password = st.save;
                                if !st.save {
                                    sites::delete_credential(&Site::credential_target(&site.params));
                                }
                                app.save_config();
                            }
                        }
                    }
                    app.start_connect(req);
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::HostKey { req, info } => {
            let (r, esc) = modal(ctx, "dlg-hostkey", if info.changed { "WARNING: host key changed" } else { "Unknown host key" }, &pal, 560.0, |ui| host_key_text(ui, &pal, info));
            match (r, esc) {
                (Some(0), _) => {
                    let store = app.trust_store();
                    if let Err(e) = store.save_host_key(&info.host, info.port, &info.openssh) {
                        app.toast(format!("Could not save the host key: {e}"));
                    }
                    let mut req = (**req).clone();
                    req.accepted.push(info.fingerprint.clone());
                    app.start_connect(req);
                    false
                }
                (Some(1), _) => {
                    let mut req = (**req).clone();
                    req.accepted.push(info.fingerprint.clone());
                    app.start_connect(req);
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::Certificate { req, info } => {
            let (r, esc) = modal(ctx, "dlg-cert", "Untrusted certificate", &pal, 560.0, |ui| cert_text(ui, &pal, info));
            match (r, esc) {
                (Some(0), _) => {
                    let store = app.trust_store();
                    if let Err(e) = store.save_cert(&info.host, info.port, &info.fingerprint) {
                        app.toast(format!("Could not save the certificate: {e}"));
                    }
                    let mut req = (**req).clone();
                    req.accepted.push(info.fingerprint.clone());
                    app.start_connect(req);
                    false
                }
                (Some(1), _) => {
                    let mut req = (**req).clone();
                    req.accepted.push(info.fingerprint.clone());
                    app.start_connect(req);
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::Connecting { label } => {
            let (r, esc) = modal(ctx, "dlg-connecting", "Connecting", &pal, 420.0, |ui| {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(label.as_str());
                });
                buttons(ui, &["Cancel"], Some(0))
            });
            ctx.request_repaint_after(Duration::from_millis(100));
            if r.is_some() || esc {
                app.connecting = None;
                return false;
            }
            true
        }
        _ => false,
    }
}

fn site_form(ui: &mut egui::Ui, st: &mut SiteEdit, first: bool) -> Option<usize> {
    egui::Grid::new("site-form").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
        ui.label("Session name:");
        let id = egui::Id::unique("site-name");
        crate::dialogs::focus_select_modal(ui, id, first, 0, st.name.chars().count());
        ui.add(crate::text_edit::field(&mut st.name, 360.0).id(id).hint_text("e.g. Home NAS"));
        ui.end_row();
        ui.label("Protocol:");
        let before = st.protocol;
        egui::ComboBox::from_id_salt("site-proto").selected_text(st.protocol.label()).width(360.0).show_ui(ui, |ui| {
            for p in Protocol::ALL {
                ui.selectable_value(&mut st.protocol, p, p.label());
            }
        });
        if st.protocol != before && st.port.trim() == before.default_port().to_string() {
            st.port = st.protocol.default_port().to_string();
        }
        ui.end_row();
        ui.label("Host name:");
        ui.horizontal(|ui| {
            ui.add(crate::text_edit::field(&mut st.host, 270.0).hint_text("server or IP address"));
            ui.label("Port:");
            ui.add(crate::text_edit::field(&mut st.port, 50.0));
        });
        ui.end_row();
        let ftp = st.protocol.is_ftp();
        if ftp {
            ui.label("");
            ui.checkbox(&mut st.anonymous, "Anonymous login");
            ui.end_row();
        }
        let named = !(ftp && st.anonymous);
        ui.label("User name:");
        ui.add_enabled(named, crate::text_edit::field(&mut st.user, 360.0));
        ui.end_row();
        ui.label("Password:");
        ui.vertical(|ui| {
            ui.add_enabled(named, crate::text_edit::field(&mut st.password, 360.0).password().hint_text(if st.old_target.is_some() { "(saved - leave empty to keep)" } else { "" }));
            ui.add_enabled(named, egui::Checkbox::new(&mut st.save_password, "Save password (Windows Credential Manager)"));
        });
        ui.end_row();
        ui.label("Timeout:");
        ui.add(egui::DragValue::new(&mut st.timeout_seconds).range(1..=3600).suffix(" s"));
        ui.end_row();
        ui.label("Remote dir:");
        ui.add(crate::text_edit::field(&mut st.dir, 360.0).hint_text("/ (optional)"));
        ui.end_row();
        if ftp {
            use remote::TransferMode;
            let name = |mode| match mode {
                TransferMode::Binary => "Binary",
                TransferMode::Ascii => "ASCII",
                TransferMode::Auto => "Automatic",
            };
            ui.label("Transfer mode:");
            egui::ComboBox::from_id_salt("ftp-transfer-mode")
                .selected_text(name(st.transfer_mode))
                .show_ui(ui, |ui| {
                    for mode in [TransferMode::Binary, TransferMode::Ascii, TransferMode::Auto] {
                        ui.selectable_value(&mut st.transfer_mode, mode, name(mode));
                    }
                });
            ui.end_row();
            if st.transfer_mode == TransferMode::Auto {
                ui.label("Text file masks:");
                ui.add(crate::text_edit::field(&mut st.ascii_masks, 360.0));
                ui.end_row();
            }
            ui.label("");
            ui.checkbox(&mut st.passive, "Passive mode for transfers (like a web browser)");
            ui.end_row();
            ui.label("Directory listing:");
            egui::ComboBox::from_id_salt("ftp-listing").selected_text(st.ftp_listing.label())
                .show_ui(ui, |ui| {
                    use remote::FtpListing::{Auto, List, Mlsd};
                    for mode in [Auto, Mlsd, List] {
                        ui.selectable_value(&mut st.ftp_listing, mode, mode.label());
                    }
                });
            ui.end_row();
            ui.label("LIST time zone:");
            ui.add(egui::DragValue::new(&mut st.ftp_list_utc_offset)
                .range(remote::FTP_LIST_UTC_OFFSET_RANGE).suffix(" min from UTC"))
                .on_hover_text("Enter 120 for a server using UTC+02:00. Applies only to LIST timestamps.");
            ui.end_row();
        } else {
            ui.label("Private key:");
            ui.add(crate::text_edit::field(&mut st.key_file, 360.0).hint_text("optional; default: keys in %USERPROFILE%\\.ssh"));
            ui.end_row();
        }
    });
    if st.protocol.is_ftp() {
        ui.collapsing("FTP proxy", |ui| {
            use remote::ftp_proxy::Method;
            egui::Grid::new("site-proxy").spacing([12.0, 6.0]).show(ui, |ui| {
                ui.label("Method");
                egui::ComboBox::from_id_salt("proxy-method").selected_text(st.ftp_proxy.method.label()).show_ui(ui, |ui| {
                    for method in Method::ALL {
                        ui.selectable_value(&mut st.ftp_proxy.method, method, method.label());
                    }
                });
                ui.end_row();
                if st.ftp_proxy.method == Method::Direct { return; }
                ui.label("Address");
                ui.add(crate::text_edit::custom(egui::TextEdit::singleline(&mut st.ftp_proxy.address)
                    .desired_width(320.0).hint_text("proxy.example.com:8080").char_limit(320)));
                ui.end_row();
                ui.label("User name");
                ui.add(crate::text_edit::custom(egui::TextEdit::singleline(&mut st.ftp_proxy.user)
                    .desired_width(320.0).char_limit(255)));
                ui.end_row();
                if st.ftp_proxy.method != Method::Socks4 {
                    ui.label("Password");
                    ui.add_enabled(!st.ftp_proxy.user.is_empty(),
                        crate::text_edit::custom(egui::TextEdit::singleline(&mut st.ftp_proxy_password)
                            .desired_width(320.0).char_limit(255)).password()
                            .hint_text("Leave blank to keep the saved password"))
                        .on_hover_text("Saved in Windows Credential Manager for this proxy and user.");
                    ui.end_row();
                }
                ui.label("Bypass for");
                ui.add(crate::text_edit::custom(egui::TextEdit::singleline(&mut st.ftp_proxy.bypass)
                    .desired_width(320.0).hint_text("localhost, *.example.com").char_limit(2048)));
                ui.end_row();
            });
        });
        ui.collapsing("Custom FTP LIST format", |ui| {
            ui.label("Use a regular expression with named captures: name, size, type, modified, skip.");
            let edited = ui.add(egui::TextEdit::singleline(&mut st.ftp_list_pattern).desired_width(f32::INFINITY).char_limit(4096)
                .hint_text(r"(?P<type>file|dir)\|(?P<size>\d+)\|(?P<name>.+)")).changed();
            let sample_changed = ui.add(egui::TextEdit::singleline(&mut st.ftp_list_sample).desired_width(f32::INFINITY).char_limit(4096)
                .hint_text("Paste a raw LIST line")).changed();
            if edited || sample_changed { st.ftp_list_preview = None; }
            if ui.button("Test sample").clicked() {
                st.ftp_list_preview = Some(remote::ftp_listing::Pattern::compile(&st.ftp_list_pattern)
                    .and_then(|pattern| {
                        let pattern = pattern.ok_or_else(|| std::io::Error::other("Enter a custom pattern first."))?;
                        if st.ftp_list_sample.is_empty() { return Err(std::io::Error::other("Enter a sample line.")); }
                        Ok(pattern.parse(&st.ftp_list_sample, st.ftp_list_utc_offset)?.map_or_else(|| "Line skipped".into(), |entry| {
                            let kind = if entry.is_link { "Link" } else if entry.is_dir { "Folder" } else { "File" };
                            let date = entry.modified.map(chrono::DateTime::<chrono::Utc>::from).map(|time| format!(" · {} UTC", time.format("%Y-%m-%d %H:%M:%S"))).unwrap_or_default();
                            format!("{kind} · {} · {} bytes{date}", entry.name, entry.size)
                        }))
                    }).map_err(|error| error.to_string()));
            }
            if let Some(preview) = &st.ftp_list_preview {
                match preview {
                    Ok(text) => { ui.label(text); }
                    Err(error) => { ui.colored_label(egui::Color32::from_rgb(200, 40, 40), error); }
                }
            }
            ui.small("Optional modified field: YYYY-MM-DD HH:MM:SS. Capture a header as skip to ignore it.");
        });
    }
    if let Some(e) = &st.error {
        ui.colored_label(egui::Color32::from_rgb(200, 40, 40), e);
    }
    buttons(ui, &["OK", "Cancel"], Some(0))
}

fn save_site(app: &mut App, st: &SiteEdit, site: Site) -> Result<(), String> {
    use remote::ftp_proxy::Method;
    let proxy = &site.params.ftp_proxy;
    if matches!(proxy.method, Method::HttpConnect | Method::Socks5)
        && !proxy.user.is_empty() && !st.ftp_proxy_password.is_empty()
    {
        if st.ftp_proxy_password.len() > 255 {
            return Err("The proxy password exceeds 255 bytes.".into());
        }
        sites::write_credential(&proxy.credential_target(), &proxy.user, &st.ftp_proxy_password)
            .map_err(|_| "Could not save the proxy password in Windows Credential Manager.")?;
    }
    let target = Site::credential_target(&site.params);
    if site.save_password {
        if !st.password.is_empty() {
            if let Err(e) = sites::write_credential(&target, &site.params.user, &st.password) {
                app.toast(format!("Could not save the password: {e}"));
            }
        } else if let Some(old) = st.old_target.as_ref().filter(|o| **o != target) {
            // The server or user changed: move the saved password along.
            if let Some(pw) = sites::read_credential(old) {
                let _ = sites::write_credential(&target, &site.params.user, &pw);
            }
        }
    }
    if let Some(old) = &st.old_target {
        if *old != target || !site.save_password {
            sites::delete_credential(old);
        }
    }
    let index = match st.index {
        Some(i) if i < app.cfg.sites.len() => {
            app.cfg.sites[i] = site;
            i
        }
        _ => {
            app.cfg.sites.push(site);
            app.cfg.sites.len() - 1
        }
    };
    app.save_config();
    app.dialog = Some(Dialog::Sites { sel: index });
    Ok(())
}

fn host_key_text(ui: &mut egui::Ui, pal: &crate::theme::Palette, info: &HostKeyInfo) -> Option<usize> {
    if info.changed {
        ui.colored_label(
            pal.error,
            "The host key of this server is different from the one saved before. Someone may be intercepting the connection (man-in-the-middle attack), or the server was reinstalled. Only continue if you know why the key changed.",
        );
    } else {
        ui.label("The server's host key is not known yet. Compare the fingerprint with the one shown on the server (e.g. ssh-keygen -lf) before trusting it.");
    }
    ui.add_space(6.0);
    egui::Grid::new("hostkey").num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
        ui.label("Server:");
        ui.label(format!("{}:{}", info.host, info.port));
        ui.end_row();
        ui.label("Key type:");
        ui.label(&info.algorithm);
        ui.end_row();
        ui.label("Fingerprint:");
        ui.label(RichText::new(&info.fingerprint).monospace());
        ui.end_row();
    });
    let labels: [&str; 3] = if info.changed { ["Replace saved key", "Connect once", "Cancel"] } else { ["Trust and save", "Connect once", "Cancel"] };
    buttons(ui, &labels, Some(2))
}

fn cert_text(ui: &mut egui::Ui, pal: &crate::theme::Palette, info: &CertInfo) -> Option<usize> {
    ui.colored_label(pal.error, format!("Windows does not trust the server's certificate: {}.", info.reason));
    ui.label("This is normal for self-signed certificates (home NAS, routers). Only continue if you trust this server.");
    ui.add_space(6.0);
    egui::Grid::new("cert").num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
        ui.label("Server:");
        ui.label(format!("{}:{}", info.host, info.port));
        ui.end_row();
        ui.label("SHA-256:");
        // Two lines of 16 bytes each, so the dialog keeps its size.
        let half = info.fingerprint.len().min(48);
        let fp = format!("{}\n{}", info.fingerprint[..half].trim_end_matches(':'), &info.fingerprint[half..]);
        ui.label(RichText::new(fp).monospace());
        ui.end_row();
    });
    buttons(ui, &["Always trust", "Connect once", "Cancel"], Some(2))
}
