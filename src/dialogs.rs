//! Modal dialogs, including job progress and the overwrite prompt.

use crate::app::App;
use crate::attributes::BITS as ATTR_BITS;
use crate::checksum::Algorithm;
use crate::config::{Config, HotlistEntry, QuickSearchMode, ThemeMode};
use crate::{fonts, format};
use crate::ops::{Decision, OpKind, OpRequest, Source};
use crate::panel::{FileFilter, Side};
use crate::theme::Palette;
use egui::{Align, Context, Key, Layout, RichText, Ui};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

/// Archive formats offered by the pack dialog.
const PACK_FORMATS: [&str; 6] = [".zip", ".7z", ".tar", ".tar.gz", ".tar.xz", ".tar.bz2"];

/// The archive extension at the end of `name` (".tar.gz" before ".gz"), or "".
fn archive_suffix(name: &str) -> &str {
    let lower = name.to_ascii_lowercase();
    let mut best = "";
    for ext in PACK_FORMATS {
        if lower.ends_with(ext) && ext.len() > best.len() {
            best = ext;
        }
    }
    &name[name.len() - best.len()..]
}

pub enum ConfirmAction {
    CloseTab(Side, u64),
    Delete(Vec<Source>, bool),
    /// Add a connection made with Ctrl+N to the saved list.
    SaveSite(Box<crate::remote::sites::Site>),
    /// Upload an edited temporary copy back to its server directory.
    Upload(PathBuf, std::sync::Arc<crate::remote::Connection>, String),
    ReplaceChecksum { dir: PathBuf, files: Vec<PathBuf>, out: PathBuf, algorithm: Algorithm },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputKind {
    RenameTab(Side, u64),
    MkDir,
    NewFile,
    /// Rename the folder `App::tree_target` (from a separate tree).
    TreeRename,
    /// New folder inside `App::tree_target`.
    TreeMkDir,
    SelectGroup { select: bool, include_dirs: bool },
    CustomFilter,
}

pub struct AttrState {
    pub paths: Vec<PathBuf>,
    pub flags: [Option<bool>; 4],
    pub time: String,
    pub set_time: bool,
    pub recursive: bool,
}

pub(crate) struct ChecksumDialog {
    result: Option<Result<crate::checksum::Report, &'static str>>,
    receiver: Receiver<crate::checksum::Report>,
    cancel: Arc<AtomicBool>,
    only_errors: bool,
}

pub(crate) struct FileChange {
    title: &'static str,
    result: Receiver<(String, bool)>,
    cancel: Arc<AtomicBool>,
}

impl FileChange {
    fn start(ctx: &Context, title: &'static str, work: impl FnOnce(&AtomicBool) -> (String, bool) + Send + 'static) -> Dialog {
        let (tx, result) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(work(&flag));
            ctx.request_repaint();
        });
        Dialog::FileChange(Self { title, result, cancel })
    }

    fn checksums(ctx: &Context, dir: PathBuf, files: Vec<PathBuf>, out: PathBuf, algorithm: Algorithm, replace: bool) -> Dialog {
        Self::start(ctx, "Create checksum files", move |cancel| {
            match crate::checksum::create_manifest(&dir, &files, &out, algorithm, replace, cancel) {
                Ok(count) => (format!("Wrote {count} checksum(s) to {}", out.display()), false),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => ("Cancelled. No checksum file was replaced.".into(), false),
                Err(e) => (format!("{}: {e}", out.display()), true),
            }
        })
    }
}

impl Drop for FileChange {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for ChecksumDialog {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub enum Dialog {
    Message { title: String, text: String, error: bool },
    AdminView {
        path: PathBuf,
        target: Option<egui::ViewportId>,
        result: Option<Receiver<std::io::Result<Option<crate::viewer::ViewerFile>>>>,
    },
    AdminFolder {
        retry: crate::app::FolderRetry,
        result: Option<Receiver<crate::win::admin_listing::Result>>,
    },
    CreateChecksums { dir: PathBuf, files: Vec<PathBuf>, algorithm: Algorithm },
    ChecksumVerification(ChecksumDialog),
    FileChange(FileChange),
    Confirm { title: String, text: String, action: ConfirmAction },
    Input { kind: InputKind, prompt: String, text: String, history: Vec<String>, init: bool },
    Transfer { mv: bool, sources: Vec<Source>, label: String, target: String, src_dir: Option<PathBuf>, init: bool },
    Pack { label: String, sources: Vec<Source>, target: String, src_dir: PathBuf, move_files: bool, init: bool },
    Unpack { archives: Vec<PathBuf>, target: String, separate: bool, init: bool },
    Attributes(AttrState),
    RemotePermissions(Box<crate::remote_permissions::RemotePermissions>),
    RemoteProperties(Box<crate::remote_properties::RemotePropertiesDialog>),
    Occupied { what: String, result: Option<crate::vfs::OccupiedSpace> },
    Hotlist { entries: Vec<HotlistEntry>, sel: usize, reveal: bool },
    Options { config: Box<Config>, font_error: Option<String> },
    MultiRename(Box<crate::rename::RenameTool>),
    Sync(Box<crate::sync::SyncTool>),
    Tree(Box<crate::tree::TreeDialog>),
    About,
    Keyboard,
    /// Saved FTP/SFTP connections (Ctrl+F).
    Sites { sel: usize },
    SiteEdit(Box<crate::remote_ui::SiteEdit>),
    /// Connect to a URL (Ctrl+N).
    QuickConnect { text: String, error: Option<String>, init: bool },
    Password(Box<crate::remote_ui::PasswordState>),
    HostKey { req: Box<crate::remote_ui::ConnectRequest>, info: crate::remote::HostKeyInfo },
    Certificate { req: Box<crate::remote_ui::ConnectRequest>, info: crate::remote::CertInfo },
    Connecting { label: String },
    /// Change button bar.
    BarEditor(Box<crate::bar_ui::BarEditor>),
    /// Edit "?" parameters before a button's program starts.
    RunParams(Box<crate::bar_ui::PendingRun>),
}

impl Dialog {
    pub fn input(kind: InputKind, prompt: &str, text: String, history: Vec<String>) -> Dialog {
        Dialog::Input { kind, prompt: prompt.to_string(), text, history, init: true }
    }

    pub(crate) fn verify_checksums(manifests: Vec<(PathBuf, Algorithm)>, ctx: Context) -> Self {
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        std::thread::spawn(move || {
            if let Some(report) = crate::checksum::verify(&manifests, &flag) {
                let _ = sender.send(report);
            }
            ctx.request_repaint();
        });
        Self::ChecksumVerification(ChecksumDialog { result: None, receiver, cancel, only_errors: false })
    }

    pub fn attributes(paths: Vec<PathBuf>) -> Dialog {
        use std::os::windows::fs::MetadataExt;
        let metas: Vec<_> = paths.iter().filter_map(|p| std::fs::metadata(p).ok()).collect();
        let mut flags = [None; 4];
        for (i, (bit, _)) in ATTR_BITS.iter().enumerate() {
            let on = metas.iter().filter(|m| m.file_attributes() & bit != 0).count();
            flags[i] = if on == 0 {
                Some(false)
            } else if on == metas.len() {
                Some(true)
            } else {
                None
            };
        }
        let time = metas.first().and_then(|m| m.modified().ok()).map(format::datetime_secs).unwrap_or_default();
        Dialog::Attributes(AttrState { paths, flags, time, set_time: false, recursive: false })
    }
}

fn modal_frame(ctx: &Context) -> egui::Frame {
    egui::Frame::window(&ctx.global_style()).inner_margin(egui::Margin::same(14))
}

/// Shows a modal with a title; returns the inner value and whether Escape
/// was pressed.
pub(crate) fn modal<R>(ctx: &Context, id: &str, title: &str, pal: &Palette, width: f32, add: impl FnOnce(&mut Ui) -> R) -> (R, bool) {
    modal_layout(ctx, id, title, pal, width, |ui| scroll_panel(ui, pal, "dialog-body", f32::INFINITY, add))
}

fn modal_layout<R>(ctx: &Context, id: &str, title: &str, pal: &Palette, width: f32, add: impl FnOnce(&mut Ui) -> R) -> (R, bool) {
    let frame = modal_frame(ctx).fill(pal.face);
    let modal = egui::Modal::new(egui::Id::unique(id)).frame(frame);
    if !egui::Popup::is_any_open(ctx)
        && let Some(focused) = ctx.memory(|m| m.focused())
        && ctx.read_response(focused).is_none_or(|r| r.layer_id != modal.area.layer())
    {
        ctx.memory_mut(|m| m.surrender_focus(focused));
    }
    let resp = modal.show(ctx, |ui| {
        ui.set_width(width);
        ui.label(RichText::new(title).strong().size(ui.style().text_styles[&egui::TextStyle::Body].size + 1.5));
        ui.add_space(8.0);
        // An Area starts with its last measured size, even if the viewport has changed.
        let body = ui.available_rect_before_wrap();
        let title_height = body.top() - ui.min_rect().top();
        let max_height = (ctx.content_rect().height() - frame.total_margin().sum().y - title_height - 12.0).max(0.0);
        let bounds = egui::Rect::from_min_size(body.min, egui::vec2(width, max_height));
        ui.scope_builder(egui::UiBuilder::new().max_rect(bounds), add).inner
    });
    let esc = resp.is_top_modal && !resp.any_popup_open && ctx.input(|i| i.key_pressed(Key::Escape));
    (resp.inner, esc)
}

pub(crate) fn scroll_panel<R>(ui: &mut Ui, pal: &Palette, id: &str, max_height: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    scroll_panel_with(ui, pal, id, max_height, |area, ui| area.show(ui, add))
}

pub(crate) fn scroll_panel_with<R>(
    ui: &mut Ui, pal: &Palette, id: &str, max_height: f32,
    draw: impl FnOnce(egui::ScrollArea, &mut Ui) -> egui::scroll_area::ScrollAreaOutput<R>,
) -> R {
    use egui::scroll_area::ScrollBarVisibility;

    let width = crate::ui::COMPACT_SCROLL_W;
    let scroll_id = ui.make_persistent_id(("shared-scroll-track", id));
    let offset_id = scroll_id.with("track-offset");
    let next_offset = ui.data_mut(|data| data.remove_temp::<f32>(offset_id));
    let mut area = egui::ScrollArea::vertical()
        .id_salt(id)
        .max_height(max_height)
        .min_scrolled_height(0.0)
        .auto_shrink([false, true])
        .scroll_bar_visibility(ScrollBarVisibility::AlwaysHidden)
        .content_margin(egui::Margin { right: width as i8, ..egui::Margin::ZERO });
    if let Some(offset) = next_offset {
        area = area.vertical_scroll_offset(offset);
    }
    let output = draw(area, ui);
    let view = output.inner_rect;
    let overflow = output.content_size.y - view.height();
    if overflow > 1.0 && view.is_positive() {
        let track = egui::Rect::from_min_max(view.right_top() - egui::vec2(width, 0.0), view.right_bottom());
        let visible = view.height().round() as usize;
        let total = visible + overflow.ceil() as usize;
        let offset = output.state.clamped_offset().y.round() as usize;
        let step = (ui.spacing().interact_size.y + ui.spacing().item_spacing.y).round() as usize;
        if let Some(next) = crate::ui::scroll_track_with_step(ui, pal, scroll_id, track, total, visible, true, offset, step)
            && next != offset
        {
            ui.data_mut(|data| data.insert_temp(offset_id, (next as f32).min(overflow)));
            ui.ctx().request_repaint();
        }
    }
    output.inner
}

/// Caps a list while leaving room for controls below it. The dialog body can
/// still scroll when there is too little room for both the list and the controls.
pub(crate) fn list_height(ui: &Ui, preferred: f32, below: f32) -> f32 {
    (ui.available_height() - below).clamp(48.0, preferred)
}

const ACTION_HEIGHT: f32 = 24.0;
const ACTION_TOP_SPACE: f32 = 10.0;

fn action_footer_height(ui: &Ui) -> f32 {
    ACTION_TOP_SPACE + ACTION_HEIGHT + ui.spacing().item_spacing.y
}

fn scroll_above_actions(ui: &mut Ui, pal: &Palette, id: &str, add: impl FnOnce(&mut Ui)) {
    let height = (ui.available_height() - action_footer_height(ui)).max(0.0);
    scroll_panel(ui, pal, id, height, add);
}

pub(crate) fn action_button<'a>(ui: &Ui, label: &'a str, width: f32, default: bool) -> egui::Button<'a> {
    let button = egui::Button::new(label).min_size(egui::vec2(width, ACTION_HEIGHT));
    if default {
        button.stroke(egui::Stroke::new(1.5, ui.visuals().widgets.active.bg_stroke.color))
    } else {
        button
    }
}

/// With no focused control, the first arrow moves from the visual default.
fn initial_button_focus(ui: &Ui, count: usize, default: Option<usize>) -> Option<usize> {
    let default = default?;
    if count < 2 || !ui.is_visible() || ui.memory(|m| m.focused().is_some()) || egui::Popup::is_any_open(ui.ctx()) {
        return None;
    }
    ui.input(|i| i.events.iter().rev().find_map(|event| match event {
        egui::Event::Key { key, pressed: true, modifiers, .. } if modifiers.is_none() => match key {
            Key::ArrowLeft => Some((default + count - 1) % count),
            Key::ArrowRight => Some((default + 1) % count),
            _ => None,
        },
        _ => None,
    }))
}

fn button_choices(ui: &mut Ui, labels: &[&str], width: f32, default: Option<usize>) -> Option<(usize, egui::Response)> {
    let initial_focus = initial_button_focus(ui, labels.len(), default);
    let rtl = ui.layout().main_dir == egui::Direction::RightToLeft;
    let mut clicked = None;
    for offset in 0..labels.len() {
        let i = if rtl { labels.len() - 1 - offset } else { offset };
        let response = ui.add(action_button(ui, labels[i], width, default == Some(i)));
        if initial_focus == Some(i) {
            // egui resolves arrow focus at the end of the frame. This first move already picked its target.
            ui.memory_mut(|m| {
                m.request_focus(response.id);
                m.move_focus(egui::FocusDirection::None);
            });
            ui.ctx().request_repaint();
        }
        if response.clicked() {
            clicked = Some((i, response));
        }
    }
    clicked
}

fn clicked_button(ui: &mut Ui, labels: &[&str], default: Option<usize>) -> Option<(usize, egui::Response)> {
    ui.add_space(ACTION_TOP_SPACE);
    let bounds = egui::Rect::from_min_size(ui.next_widget_position(), egui::vec2(ui.available_width(), ACTION_HEIGHT));
    ui.scope_builder(egui::UiBuilder::new().max_rect(bounds).layout(Layout::right_to_left(Align::Center)), |ui| {
        button_choices(ui, labels, 84.0, default)
    }).inner
}

/// A focused control handles Enter first. The default is used only if Enter is still unhandled.
pub(crate) fn buttons(ui: &mut Ui, labels: &[&str], default: Option<usize>) -> Option<usize> {
    clicked_button(ui, labels, default).map(|(i, _)| i).or_else(|| default.filter(|_| default_enter(ui)))
}

fn shift_on_confirmation(ui: &Ui, response: &egui::Response) -> bool {
    let pointer = response.clicked_by(egui::PointerButton::Primary);
    let keyboard = !pointer && response.has_focus();
    // Sample the event that confirmed Yes, since Shift may change later in the same frame.
    ui.input(|i| i.events.iter().rev().find_map(|event| match event {
        egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers }
            if pointer && response.interact_rect.contains(*pos) => Some(modifiers.shift_only()),
        egui::Event::Key { key: Key::Enter | Key::Space, pressed: true, modifiers, .. }
            if keyboard => Some(modifiers.shift_only()),
        _ => None,
    }).unwrap_or(false))
}

pub(crate) fn enter(ui: &Ui) -> bool {
    ui.input(|i| i.key_pressed(Key::Enter) && !i.modifiers.any() && !i.key_pressed(Key::Escape))
}

pub(crate) fn default_enter(ui: &Ui) -> bool {
    ui.is_visible()
        && ui.memory(|m| m.focused().is_none())
        && !egui::Popup::is_any_open(ui.ctx())
        && enter(ui)
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter))
}

/// Focuses a text field and selects the char range `from..to` *before* it is
/// drawn: egui collapses the selection of fields that do not have focus.
pub fn focus_select(ui: &Ui, id: egui::Id, from: usize, to: usize) {
    ui.memory_mut(|m| m.request_focus(id));
    let mut state = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
    state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(from), egui::text::CCursor::new(to))));
    state.store(ui.ctx(), id);
}

/// Like [`focus_select`] for the main field of a modal dialog: applied on the
/// first two frames, because a modal's first frame is an invisible sizing
/// pass that drops keyboard focus.
pub fn focus_select_modal(ui: &Ui, id: egui::Id, first: bool, from: usize, to: usize) {
    let key = id.with("focus-frames");
    let left = if first { 2u8 } else { ui.data(|d| d.get_temp::<u8>(key)).unwrap_or(0) };
    if left > 0 {
        focus_select(ui, id, from, to);
        ui.data_mut(|d| d.insert_temp(key, left - 1));
    }
}

fn text_field(ui: &mut Ui, text: &mut String, id: &str, first: bool) {
    let id = egui::Id::unique(id);
    focus_select_modal(ui, id, first, 0, text.chars().count());
    ui.add(crate::text_edit::field(text, f32::INFINITY).id(id));
}

pub fn draw(app: &mut App, ctx: &Context) {
    if app.dialog.is_none() {
        draw_job(app, ctx);
        return;
    }
    let pal = app.pal.clone();
    let mut dialog = app.dialog.take().unwrap();
    let keep = match &mut dialog {
        Dialog::AdminView { path, target, result } => {
            if let Some(rx) = result {
                match rx.try_recv() {
                    Ok(Ok(Some(file))) => {
                        app.show_viewer_file(std::mem::take(path), file, *target);
                        if let Some(id) = *target {
                            ctx.send_viewport_cmd_to(id, egui::ViewportCommand::Focus);
                        }
                        false
                    }
                    Ok(Ok(None)) => false,
                    Ok(Err(err)) => {
                        app.error(format!("Cannot open for viewing.\n{}\n{err}", path.display()));
                        false
                    }
                    Err(TryRecvError::Disconnected) => {
                        app.error("The file reader stopped unexpectedly.");
                        false
                    }
                    Err(TryRecvError::Empty) => {
                        let (_, esc) = modal(ctx, "dlg-reading-file", "Open for viewing", &pal, 360.0, |ui| {
                            ui.spinner();
                            ui.label("Waiting for Windows...");
                        });
                        !esc
                    }
                }
            } else {
                let request = format!("Open for viewing:\n{}", path.display());
                match admin_prompt(ctx, &pal, &request, app.icons.shield(ctx)) {
                    Some(Decision::AsAdministrator) => {
                        let (tx, rx) = mpsc::channel();
                        let owner = app.hwnd.map(|h| h.0 as isize);
                        let path = path.clone();
                        let ctx = ctx.clone();
                        std::thread::spawn(move || {
                            let opened = crate::win::admin_listing::open_file(owner, &path)
                                .and_then(|file| file.map(crate::viewer::ViewerFile::read).transpose());
                            let _ = tx.send(opened);
                            ctx.request_repaint();
                        });
                        *result = Some(rx);
                        true
                    }
                    None => true,
                    _ => false,
                }
            }
        }
        Dialog::AdminFolder { retry, result } => {
            if let Some(rx) = result {
                match rx.try_recv() {
                    Ok(listing) => {
                        app.finish_folder_retry(retry, listing);
                        false
                    }
                    Err(TryRecvError::Disconnected) => {
                        app.error("The folder reader stopped unexpectedly.");
                        false
                    }
                    Err(TryRecvError::Empty) => {
                        let (_, esc) = modal(ctx, "dlg-reading-folder", "Open folder", &pal, 360.0, |ui| {
                            ui.spinner();
                            ui.label("Waiting for Windows...");
                        });
                        !esc
                    }
                }
            } else {
                let request = format!("List folder contents:\n{}", retry.path.display());
                match admin_prompt(ctx, &pal, &request, app.icons.shield(ctx)) {
                    Some(Decision::AsAdministrator) => {
                        let (tx, rx) = mpsc::channel();
                        let owner = app.hwnd.map(|h| h.0 as isize);
                        let path = retry.path.clone();
                        let opts = app.list_opts();
                        let ctx = ctx.clone();
                        std::thread::spawn(move || {
                            let _ = tx.send(crate::win::admin_listing::read(owner, &path, opts));
                            ctx.request_repaint();
                        });
                        *result = Some(rx);
                        true
                    }
                    None => true,
                    _ => false,
                }
            }
        }
        Dialog::Message { title, text, error } => {
            let (r, esc) = modal_layout(ctx, "dlg-msg", title, &pal, 440.0, |ui| {
                let color = if *error { pal.error } else { pal.text };
                scroll_above_actions(ui, &pal, "message", |ui| {
                    ui.add(egui::Label::new(RichText::new(text.as_str()).color(color)).wrap());
                });
                buttons(ui, &["OK"], Some(0)).is_some()
            });
            !(r || esc)
        }
        Dialog::CreateChecksums { dir, files, algorithm } => {
            let width = (ctx.content_rect().width() - 48.0).clamp(240.0, 480.0);
            let (choice, esc) = modal(ctx, "dlg-checksum-create", "Create checksum files", &pal, width, |ui| {
                ui.label(format!("Selected files: {}", files.len()));
                ui.horizontal_wrapped(|ui| {
                    for option in Algorithm::ALL {
                        ui.radio_value(algorithm, option, format!("{} (.{})", option.label(), option.extension()));
                    }
                });
                buttons(ui, &["Create", "Cancel"], Some(0))
            });
            match (choice, esc) {
                (Some(0), false) => {
                    let out = crate::checksum::output_path(dir, files, *algorithm);
                    let (dir, files, algorithm) = (std::mem::take(dir), std::mem::take(files), *algorithm);
                    app.dialog = Some(match out.symlink_metadata() {
                        Ok(_) => Dialog::Confirm {
                            title: "Replace checksum file".into(),
                            text: format!("Replace the existing checksum file at {}?", out.display()),
                            action: ConfirmAction::ReplaceChecksum { dir, files, out, algorithm },
                        },
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => FileChange::checksums(ctx, dir, files, out, algorithm, false),
                        Err(e) => Dialog::Message { title: "Create checksum files".into(), text: format!("{}: {e}", out.display()), error: true },
                    });
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::ChecksumVerification(state) => checksum_dialog(ctx, &pal, state),
        Dialog::FileChange(state) => {
            match state.result.try_recv() {
                Ok((text, error)) => {
                    app.refresh_all();
                    app.dialog = Some(Dialog::Message { title: state.title.into(), text, error });
                    return;
                }
                Err(TryRecvError::Disconnected) => {
                    app.refresh_all();
                    app.error("The operation stopped before returning a result.");
                    return;
                }
                Err(TryRecvError::Empty) => {}
            }
            let (r, esc) = modal(ctx, "dlg-file-change", state.title, &pal, 400.0, |ui| {
                ui.spinner();
                ui.label(if state.cancel.load(Ordering::Relaxed) { "Cancelling..." } else { "Working..." });
                buttons(ui, &["Cancel"], None)
            });
            if r.is_some() || esc {
                state.cancel.store(true, Ordering::Relaxed);
            }
            true
        }
        Dialog::Confirm { title, text, action } => {
            let can_recycle = matches!(action, ConfirmAction::Delete(_, true));
            let default = usize::from(matches!(action, ConfirmAction::ReplaceChecksum { .. }));
            let title = if can_recycle && ctx.input(|i| i.modifiers.shift_only()) { "Permanently delete" } else { title.as_str() };
            let (r, esc) = modal_layout(ctx, "dlg-confirm", title, &pal, 420.0, |ui| {
                scroll_above_actions(ui, &pal, "confirmation", |ui| {
                    ui.add(egui::Label::new(text.as_str()).wrap());
                    if can_recycle {
                        ui.add(egui::Label::new(RichText::new("Hold Shift when choosing Yes to bypass the recycle bin.").weak()).wrap());
                    }
                });
                clicked_button(ui, &["Yes", "No"], Some(default))
                    .map(|(i, response)| (i, i == 0 && can_recycle && shift_on_confirmation(ui, &response)))
                    .or_else(|| default_enter(ui).then_some((default, false)))
            });
            match (r, esc) {
                (Some((0, permanent)), false) => {
                    match action {
                        ConfirmAction::CloseTab(side, id) => app.close_tab(*side, *id),
                        ConfirmAction::Delete(sources, recycle) => {
                            let req = OpRequest { kind: OpKind::Delete { recycle: *recycle && !permanent }, sources: std::mem::take(sources), dest: None, mask: String::new() };
                            app.start_job(req);
                        }
                        ConfirmAction::SaveSite(site) => {
                            app.cfg.sites.push((**site).clone());
                            app.save_config();
                            app.toast("Connection saved (Ctrl+F)");
                        }
                        ConfirmAction::Upload(local, conn, dir) => {
                            app.upload_edited(local.clone(), conn.clone(), dir.clone());
                        }
                        ConfirmAction::ReplaceChecksum { dir, files, out, algorithm } => {
                            app.dialog = Some(FileChange::checksums(ctx, std::mem::take(dir), std::mem::take(files), std::mem::take(out), *algorithm, true));
                        }
                    }
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::Input { kind, prompt, text, history, init } => {
            let title = match kind {
                InputKind::MkDir | InputKind::TreeMkDir => "New folder",
                InputKind::NewFile => "Edit new file",
                InputKind::TreeRename => "Rename folder",
                InputKind::RenameTab(..) => "Rename/Lock tab",
                InputKind::SelectGroup { select: true, .. } => "Select",
                InputKind::SelectGroup { select: false, .. } => "Unselect",
                InputKind::CustomFilter => "Custom file filter",
            };
            let first = *init;
            *init = false;
            let (r, esc) = modal(ctx, "dlg-input", title, &pal, 420.0, |ui| {
                ui.label(prompt.as_str());
                text_field(ui, text, "dlg-input-text", first);
                if !history.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("History:").weak());
                        for h in history.iter().take(8) {
                            if ui.small_button(h).clicked() {
                                *text = h.clone();
                            }
                        }
                    });
                }
                buttons(ui, &["OK", "Cancel"], Some(0))
            });
            match (r, esc) {
                (Some(0), _) => {
                    let (kind, value) = (*kind, text.clone());
                    finish_input(app, kind, value);
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::Transfer { mv, sources, label, target, src_dir, init } => {
            let first = *init;
            *init = false;
            let title = if *mv { "Move / rename" } else { "Copy" };
            let (r, esc) = modal(ctx, "dlg-transfer", title, &pal, 520.0, |ui| {
                ui.label(label.as_str());
                let id = egui::Id::unique("dlg-transfer-target");
                // Select the file name part (after the last backslash), like TC.
                let start = target.rfind('\\').map(|i| target[..=i].chars().count()).unwrap_or(0);
                focus_select_modal(ui, id, first, start, target.chars().count());
                ui.add(crate::text_edit::field(target, f32::INFINITY).id(id));
                ui.add_space(4.0);
                ui.label(RichText::new("Wildcards rename on the fly: *.bak, new_*.*, h?.txt").weak().small());
                buttons(ui, &["OK", "Cancel"], Some(0))
            });
            match (r, esc) {
                (Some(0), _) => {
                    let (mv, sources, target, src_dir) = (*mv, std::mem::take(sources), target.clone(), src_dir.clone());
                    app.start_transfer(mv, sources, &target, src_dir);
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::Pack { label, sources, target, src_dir, move_files, init } => {
            let first = std::mem::take(init);
            let (r, esc) = modal(ctx, "dlg-pack", "Pack files", &pal, 520.0, |ui| {
                ui.label(label.as_str());
                let id = egui::Id::unique("dlg-pack-target");
                // Select the archive name without ".zip".
                let n = target.chars().count();
                let start = target.rfind('\\').map(|i| target[..=i].chars().count()).unwrap_or(0);
                let end = n - archive_suffix(target).chars().count();
                focus_select_modal(ui, id, first, start, end);
                ui.add(crate::text_edit::field(target, f32::INFINITY).id(id));
                // Format choice rewrites the extension (like TC's packer radio buttons).
                ui.horizontal(|ui| {
                    ui.label("Packer:");
                    let current = archive_suffix(target).to_ascii_lowercase();
                    for ext in PACK_FORMATS {
                        if ui.radio(current == *ext, ext.trim_start_matches('.').to_uppercase()).clicked() {
                            let stem_len = target.len() - archive_suffix(target).len();
                            target.truncate(stem_len);
                            target.push_str(ext);
                        }
                    }
                });
                ui.checkbox(move_files, "Move to archive (delete originals)");
                ui.label(RichText::new("Existing ZIP archives are updated; 7z and TAR archives are created new.").weak().small());
                buttons(ui, &["OK", "Cancel"], Some(0))
            });
            match (r, esc) {
                (Some(0), _) => {
                    let mut archive = PathBuf::from(crate::vfs::expand_env(target.trim().trim_matches('"')));
                    if archive.file_name().is_none() {
                        app.error("No archive name specified.");
                        return;
                    }
                    if archive.extension().is_none() {
                        archive.set_extension("zip");
                    }
                    let req = OpRequest {
                        kind: OpKind::Pack { archive: src_dir.join(archive), move_files: *move_files },
                        sources: std::mem::take(sources),
                        dest: None,
                        mask: "*.*".into(),
                    };
                    app.start_job(req);
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::Unpack { archives, target, separate, init } => {
            let first = std::mem::take(init);
            let what = if archives.len() == 1 {
                archives[0].file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            } else {
                format!("{} archives", archives.len())
            };
            let (r, esc) = modal(ctx, "dlg-unpack", "Unpack files", &pal, 520.0, |ui| {
                ui.label(format!("Unpack {what} to:"));
                let id = egui::Id::unique("dlg-unpack-target");
                focus_select_modal(ui, id, first, 0, target.chars().count());
                ui.add(crate::text_edit::field(target, f32::INFINITY).id(id));
                ui.checkbox(separate, "Unpack each archive to a separate subdirectory (name of the archive)");
                buttons(ui, &["OK", "Cancel"], Some(0))
            });
            match (r, esc) {
                (Some(0), _) => {
                    let (a, t, s) = (std::mem::take(archives), target.clone(), *separate);
                    app.start_unpack(a, &t, s);
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::RemotePermissions(state) => state.draw(app, ctx, &pal),
        Dialog::RemoteProperties(state) => state.draw(ctx, &pal),
        Dialog::Attributes(st) => {
            let (r, esc) = modal(ctx, "dlg-attr", "Change attributes", &pal, 400.0, |ui| {
                ui.label(format!("{} item(s)", st.paths.len()));
                ui.add_space(4.0);
                for (i, (_, name)) in ATTR_BITS.iter().enumerate() {
                    let mut on = st.flags[i].unwrap_or(false);
                    let label = if st.flags[i].is_none() { format!("{name} (mixed - unchanged)") } else { name.to_string() };
                    if ui.checkbox(&mut on, label).changed() {
                        st.flags[i] = Some(on);
                    }
                }
                ui.add_space(4.0);
                ui.checkbox(&mut st.set_time, "Change date/time (YYYY-MM-DD HH:MM:SS):");
                ui.add_enabled(st.set_time, crate::text_edit::field(&mut st.time, 200.0));
                ui.checkbox(&mut st.recursive, "Process subdirectory contents");
                buttons(ui, &["OK", "Cancel"], Some(0))
            });
            match (r, esc) {
                (Some(0), _) => {
                    let time = match st.set_time.then(|| crate::attributes::parse_time(&st.time)).transpose() {
                        Ok(time) => time,
                        Err(e) => { app.error(e); return; }
                    };
                    let (paths, flags, recursive) = (std::mem::take(&mut st.paths), st.flags, st.recursive);
                    app.dialog = Some(FileChange::start(ctx, "Change attributes", move |cancel| {
                        let report = crate::attributes::apply(paths, flags, time, recursive, cancel);
                        let mut text = if report.cancelled { "Cancelled. ".to_owned() } else { String::new() };
                        text.push_str(&format!("Changed {} item(s). Skipped {} link(s).", report.changed, report.skipped));
                        if !report.errors.is_empty() {
                            text.push_str("\n\n");
                            text.push_str(&report.errors.join("\n"));
                        }
                        (text, !report.errors.is_empty())
                    }));
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::Occupied { what, result } => {
            let (r, esc) = modal(ctx, "dlg-occupied", "Occupied space", &pal, 420.0, |ui| {
                ui.label(what.as_str());
                ui.add_space(6.0);
                match result {
                    None => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Calculating...");
                        });
                    }
                    Some(space) => {
                        if space.incomplete {
                            ui.colored_label(pal.error, "Incomplete result. Some items could not be read.");
                        }
                        egui::Grid::new("occ").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
                            ui.label("Total size:");
                            ui.label(format!("{} bytes ({})", format::thousands(space.bytes), format::human(space.bytes)));
                            ui.end_row();
                            for (label, size) in [("On source:", space.source), ("On target:", space.target)] {
                                ui.label(label);
                                ui.label(size.map_or_else(|| "Unavailable".into(), |n| format!("{} bytes", format::thousands(n))));
                                ui.end_row();
                            }
                            ui.label("Files:");
                            ui.label(format::thousands(space.files));
                            ui.end_row();
                            ui.label("Directories:");
                            ui.label(format::thousands(space.dirs));
                            ui.end_row();
                        });
                    }
                }
                buttons(ui, &["OK"], Some(0)).is_some()
            });
            if r || esc {
                app.size_cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                false
            } else {
                true
            }
        }
        Dialog::Hotlist { entries, sel, reveal } => {
            let current = app.atab().loc.fs_path().map(|p| HotlistEntry {
                name: app.atab().loc.caption(),
                path: p.to_string_lossy().into_owned(),
            });
            let width = (ctx.content_rect().width() - 48.0).clamp(0.0, 640.0);
            let (r, esc) = modal_layout(ctx, "dlg-hotlist", "Directory hotlist", &pal, width,
                |ui| hotlist_editor(ui, &pal, entries, sel, reveal, current, &app.cfg.hotlist));
            match (r, esc) {
                (Some(0), _) => {
                    app.cfg.hotlist = std::mem::take(entries);
                    app.save_config();
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::Options { config, font_error } => {
            let (r, esc) = modal_layout(ctx, "dlg-options", "Options", &pal, 560.0, |ui| options_ui(ui, &pal, config, font_error));
            match (r, esc) {
                (Some(0), _) if config.font_family != app.cfg.font_family && !fonts::set_ui_family(ctx, &config.font_family) => {
                    *font_error = Some(format!("Could not load {}. Select another font family.", config.font_family));
                    true
                }
                (Some(0), _) => {
                    let new = (**config).clone();
                    let size_changed = new.font_size != app.cfg.font_size;
                    let list_changed = new.show_hidden != app.cfg.show_hidden || new.show_system != app.cfg.show_system;
                    let tree_changed = new.separate_tree != app.cfg.separate_tree;
                    app.cfg = new;
                    if tree_changed {
                        app.set_separate_tree(app.cfg.separate_tree);
                    }
                    if size_changed {
                        crate::app::setup_font_style(ctx, app.cfg.font_size);
                    }
                    app.reapply_theme();
                    if list_changed {
                        app.refresh_visibility();
                    }
                    app.save_config();
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::MultiRename(tool) => {
            let (r, esc) = modal(ctx, "dlg-mrt", "Multi-Rename Tool", &pal, 820.0, |ui| tool.ui(ui, &pal));
            match r {
                crate::rename::RenameResult::Done(msg) => {
                    app.refresh_all();
                    app.toast(msg);
                    false
                }
                crate::rename::RenameResult::Error(msg) => {
                    app.refresh_all();
                    app.error(msg);
                    false
                }
                crate::rename::RenameResult::Close => false,
                crate::rename::RenameResult::Open => !esc,
            }
        }
        Dialog::Sync(tool) => {
            let (r, esc) = modal(ctx, "dlg-sync", "Synchronize directories", &pal, 940.0, |ui| tool.ui(ui, &pal));
            match r {
                crate::sync::SyncResult::Start(pairs) => {
                    app.start_job(OpRequest { kind: OpKind::CopyPairs(pairs), sources: Vec::new(), dest: None, mask: String::new() });
                    false
                }
                crate::sync::SyncResult::Close => false,
                crate::sync::SyncResult::Open => !esc,
            }
        }
        Dialog::Tree(tree) => {
            let (r, esc) = modal(ctx, "dlg-tree", "Change directory (tree)", &pal, 460.0, |ui| tree.ui(ui, &pal, &mut app.icons));
            match r {
                crate::tree::TreeResult::Go(p) => {
                    let side = app.active;
                    app.go(side, crate::vfs::Location::fs(p), None);
                    false
                }
                crate::tree::TreeResult::Close => false,
                crate::tree::TreeResult::Open => !esc,
            }
        }
        Dialog::About => {
            let (r, esc) = modal(ctx, "dlg-about", "About MCommander", &pal, 460.0, |ui| {
                ui.label(RichText::new(format!("MCommander {}", env!("CARGO_PKG_VERSION"))).size(20.0).strong());
                ui.label("A dual-pane file manager for Windows, written in Rust.");
                ui.add_space(8.0);
                ui.label("Inspired by Total Commander (c) Christian Ghisler. MCommander is an independent, clean-room reimplementation and is not affiliated with or endorsed by Ghisler Software.");
                ui.add_space(8.0);
                ui.label(format!("Settings: {}", app.cfg.file.display()));
                ui.hyperlink_to("github.com/Mad-Mange/MCommander", "https://github.com/Mad-Mange/MCommander");
                ui.label(RichText::new("MIT License. Built with egui/eframe and the windows crate.").weak());
                buttons(ui, &["OK"], Some(0)).is_some()
            });
            !(r || esc)
        }
        Dialog::Keyboard => {
            let (r, esc) = modal_layout(ctx, "dlg-keys", "Keyboard", &pal, 620.0, |ui| {
                scroll_above_actions(ui, &pal, "keys", |ui| {
                    egui::Grid::new("keys").num_columns(2).max_col_width(400.0).striped(true).spacing([18.0, 3.0]).show(ui, |ui| {
                        for (k, d) in crate::commands::KEYBOARD_HELP {
                            ui.label(RichText::new(*k).strong());
                            ui.label(*d);
                            ui.end_row();
                        }
                    });
                });
                buttons(ui, &["OK"], Some(0)).is_some()
            });
            !(r || esc)
        }
        Dialog::BarEditor(ed) => crate::bar_ui::draw_editor(app, ctx, ed),
        Dialog::RunParams(run) => crate::bar_ui::draw_run_params(app, ctx, run),
        Dialog::Sites { .. }
        | Dialog::SiteEdit(_)
        | Dialog::QuickConnect { .. }
        | Dialog::Password(_)
        | Dialog::HostKey { .. }
        | Dialog::Certificate { .. }
        | Dialog::Connecting { .. } => crate::remote_ui::draw_dialog(app, ctx, &mut dialog),
    };
    if keep && app.dialog.is_none() {
        app.dialog = Some(dialog);
    }
}

fn checksum_dialog(ctx: &Context, pal: &Palette, state: &mut ChecksumDialog) -> bool {
    use crate::checksum::Status;

    if state.result.is_none() {
        state.result = match state.receiver.try_recv() {
            Ok(report) => Some(Ok(report)),
            Err(TryRecvError::Disconnected) => Some(Err("Verification stopped before producing a report.")),
            Err(TryRecvError::Empty) => None,
        };
    }
    let width = (ctx.content_rect().width() - 48.0).clamp(240.0, 520.0);
    let (close, esc) = modal(ctx, "dlg-checksum", "Verify checksums", pal, width, |ui| {
        let report = match &state.result {
            None => {
                ui.label("Verifying checksums…");
                return clicked_button(ui, &["Cancel"], Some(0)).is_some();
            }
            Some(Err(message)) => {
                ui.colored_label(pal.error, *message);
                return buttons(ui, &["Close"], Some(0)).is_some();
            }
            Some(Ok(report)) => report,
        };
        ui.label(format!("Errors: {}", report.errors()));
        ui.label(format!("OK: {}   Not found: {}   Read errors: {}   Wrong checksums: {}   Invalid entries: {}",
            report.ok, report.missing, report.read_errors, report.mismatches, report.invalid));
        ui.separator();
        ui.checkbox(&mut state.only_errors, "Only errors");
        let height = list_height(ui, 340.0, action_footer_height(ui));
        scroll_panel(ui, pal, "checksum-results", height, |ui| {
            if state.only_errors && report.errors() == 0 {
                ui.label("No errors.");
            }
            for manifest in &report.manifests {
                if state.only_errors && manifest.rows.iter().all(|(status, _)| *status == Status::Ok) {
                    continue;
                }
                ui.label(RichText::new(&manifest.title).strong());
                for (status, text) in &manifest.rows {
                    if !state.only_errors || *status != Status::Ok {
                        let color = if *status == Status::Ok { pal.text } else { pal.error };
                        ui.colored_label(color, format!("{}: {text}", status.label()));
                    }
                }
                ui.add_space(6.0);
            }
        });
        buttons(ui, &["Close"], Some(0)).is_some()
    });
    !(close || esc)
}

fn finish_input(app: &mut App, kind: InputKind, value: String) {
    let side = app.active;
    match kind {
        InputKind::RenameTab(side, id) => {
            if let Some(tab) = app.panels[side.index()].tabs.iter_mut().find(|t| t.id == id) {
                tab.locked_name = Some(value.trim().replace(['\r', '\n'], " "));
            }
        }
        InputKind::MkDir => {
            let name = value.trim().to_string();
            if name.is_empty() {
                return;
            }
            match app.atab().loc.clone() {
                crate::vfs::Location::Fs(dir) | crate::vfs::Location::WslAlias { target: dir, .. } => {
                    let target = crate::vfs::resolve_input_path(&dir, &name);
                    app.create_folder(side, target, None);
                }
                crate::vfs::Location::Remote { path, .. } => {
                    let dirs: Vec<String> = name.split(['/', '\\']).filter(|p| !p.is_empty()).map(str::to_string).collect();
                    let first = dirs.first().cloned();
                    app.remote_op(side, first, move |fs| {
                        let mut at = path;
                        for d in &dirs {
                            at = crate::remote::join(&at, d);
                            if let Err(e) = fs.mkdir(&at) {
                                // An existing parent is fine for "a/b".
                                if d == dirs.last().unwrap() {
                                    return Err(e);
                                }
                            }
                        }
                        Ok(())
                    });
                }
                crate::vfs::Location::Archive { archive, inner } => {
                    let tmp = std::env::temp_dir().join("MCommander").join("mkdir").join(&name);
                    let _ = std::fs::create_dir_all(&tmp);
                    let item = crate::archive::AddItem { source: tmp, name: if inner.is_empty() { name.clone() } else { format!("{inner}/{name}") } };
                    let cancel = std::sync::atomic::AtomicBool::new(false);
                    if let Err(e) = crate::archive::rebuild(&archive, &|_| true, &[item], &mut |_, _| true, &cancel) {
                        app.error(e.to_string());
                    }
                    app.refresh(side);
                }
                _ => {}
            }
        }
        InputKind::TreeRename => {
            let Some(from) = app.tree_target.take() else { return };
            let (Some(parent), Some(old)) = (from.parent(), from.file_name()) else { return };
            let new = value.trim();
            if new.is_empty() || new == old.to_string_lossy() {
                return;
            }
            if new.contains(['\\', '/']) {
                app.error(format!("\"{new}\" is not a folder name."));
                return;
            }
            let to = parent.join(new);
            if to.exists() && !old.to_string_lossy().eq_ignore_ascii_case(new) {
                app.error(format!("\"{new}\" already exists."));
                return;
            }
            app.rename_local(side, from, to, true);
        }
        InputKind::TreeMkDir => {
            let Some(dir) = app.tree_target.take() else { return };
            let name = value.trim();
            if name.is_empty() {
                return;
            }
            let target = crate::vfs::resolve_input_path(&dir, name);
            app.create_folder(side, target, Some(dir));
        }
        InputKind::NewFile => {
            let Some(dir) = app.atab().loc.fs_path().map(|p| p.to_path_buf()) else { return };
            let path = crate::vfs::resolve_input_path(&dir, value.trim());
            if !path.exists() {
                if let Err(e) = std::fs::write(&path, b"") {
                    app.error(format!("{}: {e}", path.display()));
                    return;
                }
                app.refresh(side);
            }
            let editor = app.cfg.editor.clone();
            if let Err(e) = crate::win::spawn_detached(&editor, &format!("\"{}\"", path.display()), Some(&dir)) {
                app.error(format!("Could not start editor: {e}"));
            }
        }
        InputKind::SelectGroup { select, include_dirs } => {
            Config::push_history(&mut app.cfg.select_history, &value);
            let n = app.atab_mut().select_mask(&value, select, include_dirs);
            app.toast(format!("{} {n} item(s)", if select { "Selected" } else { "Unselected" }));
        }
        InputKind::CustomFilter => {
            Config::push_history(&mut app.cfg.select_history, &value);
            app.atab_mut().filter = FileFilter::from_mask(&value);
            app.refresh(side);
        }
    }
}

fn hotlist_editor(
    ui: &mut Ui, pal: &Palette, entries: &mut Vec<HotlistEntry>, sel: &mut usize, reveal: &mut bool,
    current: Option<HotlistEntry>, saved: &[HotlistEntry],
) -> Option<usize> {
    enum Action {
        New,
        Current,
        Separator,
        Move(usize),
        Delete,
    }

    let is_separator = |entry: &HotlistEntry| entry.name == "-" && entry.path.is_empty();
    let actions_width = 132.0;
    let list_width = ui.available_width() - actions_width - ui.spacing().item_spacing.x;
    let height = list_height(ui, 260.0, action_footer_height(ui) + 84.0);
    let reveal_selection = std::mem::take(reveal);
    let action = ui.horizontal_top(|ui| {
        let frame = egui::Frame::new().fill(pal.list_bg).stroke(egui::Stroke::new(1.0, pal.border))
            .corner_radius(4).inner_margin(egui::Margin::same(4));
        frame.show(ui, |ui| ui.vertical(|ui| {
            ui.set_width((list_width - frame.total_margin().sum().x).max(0.0));
            scroll_panel_with(ui, pal, "hotlist-entries", height, |area, ui| {
                area.auto_shrink([false, false]).min_scrolled_height(height).show(ui, |ui| {
                    for (index, entry) in entries.iter().enumerate() {
                        let label = if is_separator(entry) {
                            RichText::new("Separator").weak()
                        } else {
                            RichText::new(&entry.name)
                        };
                        let selected = *sel == index;
                        let row = ui.add(egui::Button::selectable(selected, "").left_text(label).truncate()
                            .min_size(egui::vec2(ui.available_width(), ACTION_HEIGHT)));
                        if row.clicked() {
                            *sel = index;
                        }
                        if selected && reveal_selection {
                            row.scroll_to_me(None);
                        }
                    }
                })
            });
        }));
        ui.vertical(|ui| {
            let selected = *sel < entries.len();
            let mut action = None;
            for (label, enabled, command) in [
                ("Add item", true, Action::New),
                ("Add current dir", current.is_some(), Action::Current),
                ("Add separator", true, Action::Separator),
                ("Move up", selected && *sel > 0, Action::Move(sel.saturating_sub(1))),
                ("Move down", *sel + 1 < entries.len(), Action::Move(*sel + 1)),
                ("Delete", selected, Action::Delete),
            ] {
                if ui.add_enabled(enabled, action_button(ui, label, actions_width, false)).clicked() {
                    action = Some(command);
                }
            }
            action
        }).inner
    }).inner;

    let focus_title = matches!(action, Some(Action::New));
    if let Some(action) = action {
        match action {
            Action::New => entries.push(HotlistEntry { name: "New item".into(), path: String::new() }),
            Action::Current => entries.extend(current),
            Action::Separator => entries.push(HotlistEntry { name: "-".into(), path: String::new() }),
            Action::Move(index) => entries.swap(*sel, index),
            Action::Delete => { entries.remove(*sel); }
        }
        *sel = match action {
            Action::Move(index) => index,
            Action::Delete => (*sel).min(entries.len().saturating_sub(1)),
            _ => entries.len() - 1,
        };
        *reveal = true;
        ui.ctx().request_repaint();
    }

    ui.add_space(8.0);
    let mut empty = HotlistEntry { name: String::new(), path: String::new() };
    let selected = entries.get_mut(*sel).filter(|entry| !is_separator(entry));
    let editable = selected.is_some();
    let entry = selected.unwrap_or(&mut empty);
    let field_width = (ui.available_width() - 96.0).max(0.0);
    ui.add_enabled_ui(editable, |ui| {
        egui::Grid::new("hotlist-fields").num_columns(2).min_col_width(76.0).spacing([8.0, 4.0]).show(ui, |ui| {
            let title_id = egui::Id::unique("hotlist-title");
            focus_select_modal(ui, title_id, focus_title, 0, entry.name.chars().count());
            let label = ui.label("Title");
            ui.add(crate::text_edit::field(&mut entry.name, field_width).id(title_id)).labelled_by(label.id);
            ui.end_row();
            let label = ui.label("Folder path");
            ui.add(crate::text_edit::field(&mut entry.path, field_width).id(egui::Id::unique("hotlist-path"))).labelled_by(label.id);
            ui.end_row();
        });
    });

    // Keep old entries readable, including separators written by older versions.
    let incomplete = entries.iter().position(|entry| (entry.name.trim().is_empty() || entry.path.trim().is_empty())
        && !is_separator(entry) && !saved.contains(entry));
    if incomplete.is_some() {
        ui.colored_label(pal.error, "Enter a title and folder path for each item.");
    }
    let result = buttons(ui, &["OK", "Cancel"], Some(0));
    if result == Some(0)
        && let Some(index) = incomplete
    {
        *sel = index;
        *reveal = true;
        ui.ctx().request_repaint();
        return None;
    }
    result
}

fn options_ui(ui: &mut Ui, pal: &Palette, cfg: &mut Config, font_error: &mut Option<String>) -> Option<usize> {
    scroll_above_actions(ui, pal, "options-fields", |ui| {
        options_fields(ui, cfg, font_error);
        ui.add_space(4.0);
        ui.label(RichText::new(format!("Settings file: {}", cfg.file.display())).weak().small());
    });
    buttons(ui, &["OK", "Cancel"], Some(0))
}

fn options_fields(ui: &mut Ui, cfg: &mut Config, font_error: &mut Option<String>) {
    egui::Grid::new("opts").num_columns(2).spacing([20.0, 6.0]).show(ui, |ui| {
        ui.label(RichText::new("Display").strong());
        ui.end_row();
        ui.label("Theme");
        ui.horizontal(|ui| {
            ui.radio_value(&mut cfg.theme, ThemeMode::Light, "Light");
            ui.radio_value(&mut cfg.theme, ThemeMode::Dark, "Dark");
            ui.radio_value(&mut cfg.theme, ThemeMode::System, "Follow Windows");
        });
        ui.end_row();
        ui.label("Font size");
        ui.add(egui::Slider::new(&mut cfg.font_size, 10.0..=18.0).step_by(0.5));
        ui.end_row();
        ui.label("Font family");
        let family = cfg.font_family.as_str();
        let selected = egui::ComboBox::from_id_salt("font-family").width(248.0).height(280.0).selected_text(family).show_ui(ui, |ui| {
            let mut selected = None;
            for name in fonts::installed_families() {
                if ui.selectable_label(name.eq_ignore_ascii_case(family), name).clicked() {
                    selected = Some(name);
                }
            }
            selected
        });
        if let Some(name) = selected.inner.flatten() {
            cfg.font_family.clone_from(name);
            *font_error = None;
        }
        ui.end_row();
        if let Some(error) = font_error.as_deref() {
            ui.label("");
            ui.colored_label(ui.visuals().error_fg_color, error);
            ui.end_row();
        }
        ui.label("File list");
        ui.vertical(|ui| {
            ui.checkbox(&mut cfg.show_hidden, "Show hidden files");
            ui.checkbox(&mut cfg.show_system, "Show system files");
            ui.checkbox(&mut cfg.dir_brackets, "Show square brackets around directories");
        });
        ui.end_row();
        ui.label("Window parts");
        ui.vertical(|ui| {
            ui.checkbox(&mut cfg.show_toolbar, "Button bar");
            ui.checkbox(&mut cfg.show_drive_buttons, "Drive buttons");
            ui.checkbox(&mut cfg.show_middle_bar, "Vertical button bar");
            ui.checkbox(&mut cfg.show_status, "Status lines");
            ui.checkbox(&mut cfg.show_cmdline, "Command line");
            ui.checkbox(&mut cfg.show_fkeys, "Function key buttons");
        });
        ui.end_row();
        ui.label("Separate tree");
        ui.vertical(|ui| {
            ui.horizontal(|ui| {
                ui.radio_value(&mut cfg.separate_tree, 0, "None");
                ui.radio_value(&mut cfg.separate_tree, 1, "One for both panels");
                ui.radio_value(&mut cfg.separate_tree, 2, "One for each panel");
            });
            ui.checkbox(&mut cfg.tree_follows_cursor, "Open the folder under the tree cursor in the panel");
        });
        ui.end_row();
        ui.label(RichText::new("Operation").strong());
        ui.end_row();
        ui.label("Quick search");
        ui.vertical(|ui| {
            egui::ComboBox::from_id_salt("qs").selected_text(cfg.quick_search.label()).show_ui(ui, |ui| {
                for m in QuickSearchMode::ALL {
                    ui.selectable_value(&mut cfg.quick_search, m, m.label());
                }
            });
            ui.checkbox(&mut cfg.filter_while_searching, "Hide non-matching files and folders (Ctrl+S)");
            ui.checkbox(&mut cfg.quick_search_beginning, "Names must start with the typed text (else: *text)");
            ui.checkbox(&mut cfg.quick_search_exact_end, "A typed dot must follow the text directly (win.i: not wincmd.ini)");
        });
        ui.end_row();
        ui.label("Mouse selection");
        ui.vertical(|ui| {
            ui.radio_value(&mut cfg.right_button_select, true, "Right button selects, hold it for the context menu (Total Commander)");
            ui.radio_value(&mut cfg.right_button_select, false, "Left button with Ctrl/Shift, right button for the context menu (Explorer)");
        });
        ui.end_row();
        ui.label("Selection");
        ui.vertical(|ui| {
            ui.checkbox(&mut cfg.space_calculates_dirs, "Space on a directory calculates its size");
            ui.checkbox(&mut cfg.num_plus_selects_dirs, "Num + / Num * include directories");
        });
        ui.end_row();
        ui.label("Delete");
        ui.vertical(|ui| {
            ui.checkbox(&mut cfg.use_recycle_bin, "Delete to recycle bin (Shift+Del deletes permanently)");
            ui.checkbox(&mut cfg.confirm_delete, "Confirm before deleting");
        });
        ui.end_row();
        ui.label(RichText::new("Programs").strong());
        ui.end_row();
        ui.label("Editor (F4)");
        ui.add(crate::text_edit::field(&mut cfg.editor, 320.0));
        ui.end_row();
        ui.label("Command prompt");
        ui.add(crate::text_edit::field(&mut cfg.terminal, 320.0));
        ui.end_row();
    });
}

// ---- job progress -----------------------------------------------------------------------

fn bar(ui: &mut Ui, frac: f32, text: String) {
    // ProgressBar takes its width literally (unlike TextEdit): an infinite
    // width turns into NaN layout during a modal's sizing pass.
    let frac = if frac.is_finite() { frac.clamp(0.0, 1.0) } else { 0.0 };
    ui.add(egui::ProgressBar::new(frac).text(text).desired_width(ui.available_width().min(2000.0)));
}

fn admin_prompt(ctx: &Context, pal: &Palette, request: &str, shield: Option<egui::TextureId>) -> Option<Decision> {
    let width = (ctx.content_rect().width() - 48.0).clamp(304.0, 500.0);
    let (choice, esc) = modal(ctx, "dlg-admin", "Access denied", pal, width, |ui| {
        let height = list_height(ui, 240.0, 76.0);
        scroll_panel(ui, pal, "admin-request", height, |ui| {
            ui.add(egui::Label::new(request).wrap());
        });
        ui.add_space(8.0);
        ui.label("Retry this operation with administrator permissions?");
        ui.add_space(12.0);
        let focus = initial_button_focus(ui, 2, Some(0));
        ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), ACTION_HEIGHT), Layout::right_to_left(Align::Center), |ui| {
            let size = egui::vec2(144.0, ACTION_HEIGHT);
            let admin = match shield {
                Some(id) => egui::Button::image_and_text((id, egui::Vec2::splat(16.0)), "As Administrator"),
                None => egui::Button::new("As Administrator"),
            };
            let approve = ui.add(admin.min_size(size));
            let cancel = ui.add(action_button(ui, "Cancel", size.x, true));
            if focus == Some(1) {
                approve.request_focus();
                ui.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
            }
            if cancel.clicked() || default_enter(ui) {
                Some(Decision::Cancel)
            } else if approve.clicked() {
                Some(Decision::AsAdministrator)
            } else {
                None
            }
        }).inner
    });
    if esc { Some(Decision::Cancel) } else { choice }
}

fn draw_job(app: &mut App, ctx: &Context) {
    let Some(idx) = app.jobs.iter().position(|j| !j.background) else { return };
    let pal = app.pal.clone();
    let p = app.jobs[idx].progress();
    if app.jobs[idx].is_cancelling() {
        modal(ctx, "dlg-progress", &p.title, &pal, 520.0, |ui| {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Cancelling...");
            });
        });
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        return;
    }
    if let Some(request) = &p.admin_request {
        let shield = app.icons.shield(ctx);
        let choice = admin_prompt(ctx, &pal, request, shield);
        if choice == Some(Decision::Cancel) {
            app.jobs[idx].cancel();
        } else if let Some(decision) = choice {
            app.jobs[idx].decide(decision);
        }
        return;
    }
    if p.shell_active {
        modal(ctx, "dlg-shell-operation", &p.title, &pal, 360.0, |ui| {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Waiting for Windows...");
            });
        });
        return;
    }
    if let Some(c) = &p.conflict {
        let (r, esc) = modal(ctx, "dlg-overwrite", "File exists!", &pal, 560.0, |ui| {
            ui.label("Overwrite:");
            ui.label(RichText::new(&c.target).strong());
            ui.label(format!(
                "{} bytes   {}",
                format::thousands(c.dst_size),
                c.dst_time.map(format::datetime_secs).unwrap_or_default()
            ));
            ui.add_space(6.0);
            ui.label("With:");
            ui.label(format!(
                "{} bytes   {}",
                format::thousands(c.src_size),
                c.src_time.map(format::datetime_secs).unwrap_or_default()
            ));
            ui.add_space(10.0);
            let choices = [
                ("Overwrite", Decision::Overwrite),
                ("Overwrite all", Decision::OverwriteAll),
                ("Skip", Decision::Skip),
                ("Skip all", Decision::SkipAll),
                ("Overwrite all older", Decision::OverwriteOlder),
                ("Rename copied", Decision::AutoRename),
                ("Auto-rename all", Decision::AutoRenameAll),
                ("Cancel", Decision::Cancel),
            ];
            let labels = choices.map(|(label, _)| label);
            let default = choices.iter().position(|&(_, decision)| decision == Decision::Skip);
            ui.horizontal_wrapped(|ui| button_choices(ui, &labels, 96.0, default)).inner
                .map(|(i, _)| choices[i].1)
                .or_else(|| default_enter(ui).then_some(Decision::Skip))
        });
        if let Some(d) = if esc { Some(Decision::Cancel) } else { r } {
            if d == Decision::Cancel {
                app.jobs[idx].cancel();
            } else {
                app.jobs[idx].decide(d);
            }
        }
        return;
    }
    let (r, esc) = modal(ctx, "dlg-progress", &p.title, &pal, 520.0, |ui| {
        if p.counting {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Counting files...");
            });
        } else {
            ui.add(egui::Label::new(RichText::new(&p.current).small()).truncate());
            if !p.target.is_empty() {
                ui.add(egui::Label::new(RichText::new(format!("-> {}", p.target)).small()).truncate());
            }
            ui.add_space(4.0);
            if p.cur_total > 0 {
                bar(ui, p.cur_done as f32 / p.cur_total as f32, format!("{} / {}", format::human(p.cur_done), format::human(p.cur_total)));
            }
            let frac = if p.bytes_total > 0 {
                p.bytes_done as f32 / p.bytes_total as f32
            } else if p.files_total > 0 {
                p.files_done as f32 / p.files_total as f32
            } else {
                0.0
            };
            let secs = p.started.elapsed().as_secs_f64().max(0.001);
            let speed = p.bytes_done as f64 / secs;
            bar(ui, frac, format!("{} / {} file(s)   {}/s", p.files_done, p.files_total, format::human(speed as u64)));
        }
        buttons(ui, &["Background", "Cancel"], Some(0))
    });
    match (r, esc) {
        (Some(0), _) => app.jobs[idx].background = true,
        (Some(1), _) | (_, true) => {
            app.jobs[idx].cancel();
            ctx.request_repaint();
        }
        _ => {}
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(100));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modal_uses_the_shared_scroll_track_when_its_content_overflows() {
        use egui::{Event, Modifiers, PointerButton, Pos2, Rect, Shape, vec2};

        for pal in [Palette::light(), Palette::dark()] {
            let ctx = Context::default();
            ctx.set_visuals(pal.visuals());
            ctx.all_styles_mut(|style| style.animation_time = 0.0);
            let draw = |height, events| {
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, height));
                let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |_| {
                    modal(&ctx, "test-dialog-scrollbar", "Test dialog", &pal, 440.0, |ui| {
                        for row in 0..28 {
                            ui.label(format!("Field {row}"));
                        }
                        buttons(ui, &["OK"], Some(0))
                    });
                });
                frame.textures_delta.clear();
                frame
            };
            let track = |frame: &egui::FullOutput, color| frame.shapes.iter().find_map(|clipped| match &clipped.shape {
                Shape::Rect(shape) if shape.fill == color && shape.rect.width() <= crate::ui::COMPACT_SCROLL_W + 1.0
                    && shape.rect.height() > 20.0 => Some(shape.rect),
                _ => None,
            });
            let visible = |frame: &egui::FullOutput, label| frame.shapes.iter().any(|clipped| match &clipped.shape {
                Shape::Text(text) => text.galley.text() == label && clipped.clip_rect.contains(text.pos + text.galley.size() * 0.5),
                _ => false,
            });
            let short = 230.0;
            draw(short, vec![]);
            let frame = draw(short, vec![]);
            let rail = track(&frame, pal.scrollbar_track).unwrap();
            let thumb = track(&frame, pal.scrollbar_thumb).unwrap();
            assert!(rail.contains_rect(thumb));
            assert!(visible(&frame, "Field 0"));
            assert!(!visible(&frame, "Field 27"));

            let from = thumb.center();
            let to = rail.center_bottom() + vec2(0.0, 8.0);
            let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            draw(short, vec![Event::PointerMoved(from)]);
            draw(short, vec![button(from, true)]);
            draw(short, vec![Event::PointerMoved(to)]);
            draw(short, vec![button(to, false)]);
            let frame = draw(short, vec![]);
            assert!(visible(&frame, "Field 27"));
            assert!(visible(&frame, "OK"));

            draw(820.0, vec![]);
            let frame = draw(820.0, vec![]);
            assert!(track(&frame, pal.scrollbar_track).is_none());
            assert!(visible(&frame, "Field 0"));
            assert!(visible(&frame, "Field 27"));
        }
    }

    #[test]
    fn administrator_retry_requires_an_explicit_choice() {
        for (arrow, key, expected) in [
            (false, Key::Enter, Decision::Cancel),
            (true, Key::Escape, Decision::Cancel),
            (true, Key::Enter, Decision::AsAdministrator),
        ] {
            let ctx = Context::default();
            let draw = |key: Option<Key>| {
                let mut choice = None;
                let events = key.into_iter().map(|key| egui::Event::Key {
                    key, physical_key: Some(key), pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
                }).collect();
                let mut frame = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |_| {
                    choice = admin_prompt(&ctx, &Palette::light(), "Create folder", None);
                });
                frame.textures_delta.clear();
                choice
            };
            assert_eq!(draw(None), None);
            assert_eq!(draw(None), None);
            if arrow {
                assert_eq!(draw(Some(Key::ArrowRight)), None);
            }
            assert_eq!(draw(Some(key)), Some(expected));
        }
    }

    #[test]
    fn pressing_shift_after_confirming_does_not_bypass_the_recycle_bin() {
        use egui::{Event, Modifiers, PointerButton, RawInput};

        let ctx = Context::default();
        let draw = |events| {
            let mut observed = None;
            let mut frame = ctx.run_ui(RawInput { events, ..Default::default() }, |ui| {
                let response = ui.button("Yes");
                let shift = response.clicked().then(|| shift_on_confirmation(ui, &response));
                observed = Some((response.rect.center(), shift));
            });
            frame.textures_delta.clear();
            observed.unwrap()
        };
        let (yes, _) = draw(vec![]);
        let button = |pressed| Event::PointerButton { pos: yes, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        draw(vec![Event::PointerMoved(yes), button(true)]);
        let (_, shift) = draw(vec![button(false), Event::ModifiersChanged(Modifiers::SHIFT)]);
        assert_eq!(shift, Some(false));
    }
}
