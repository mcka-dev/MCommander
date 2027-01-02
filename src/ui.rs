//! Main window layout and the custom-drawn file panels.

use crate::app::{App, DragState, MainFocus, PathEdit, PopupPlacement, Preview};
use crate::commands::{self, Cmd, TabAction};
use crate::config::ViewMode;
use crate::format;
use crate::paint_icons::{self, Icon};
use crate::panel::{FileFilter, Side};
use crate::vfs::{FileEntry, Location, SortColumn, normalize_dir};
use egui::{Align2, Color32, CursorIcon, FontId, Key, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

mod drop_folders;

const DRIVEBAR_H: f32 = 25.0;
const INFO_H: f32 = 23.0;
const TABS_H: f32 = 21.0;
const HEADER_H: f32 = 18.0;
const COLHDR_H: f32 = 19.0;
const STATUS_H: f32 = 19.0;
const SCROLL_W: f32 = 16.0;
pub(crate) const COMPACT_SCROLL_W: f32 = 12.0;
const BRIEF_MIN_COLUMN_W: f32 = 190.0;
const FILE_MIN_ROW_H: f32 = 22.0;
const FILE_ICON_W: f32 = 16.0;
const FILE_ICON_INSET: f32 = 3.0;
const FILE_NAME_PAD: f32 = 4.0;
const FILE_NAME_INSET: f32 = FILE_ICON_INSET + FILE_ICON_W + FILE_NAME_PAD;
const DRAG_DISTANCE: f32 = 6.0;
const DRIVE_ICON_SIZE: f32 = 16.0;
const DRIVE_MENU_ICON_COLUMN: f32 = DRIVE_ICON_SIZE + 6.0;
const PLACE_MENU_ICON_SIZE: f32 = 20.0;
/// Gap between a separate tree and what is beside it (drag to resize).
const TREE_SPLIT: f32 = 5.0;

pub fn row_height(app: &App) -> f32 {
    (app.cfg.font_size + 4.5).round()
}

pub fn file_row_height(app: &App) -> f32 {
    row_height(app).max(FILE_MIN_ROW_H)
}

fn font(app: &App) -> FontId {
    FontId::proportional(app.cfg.font_size)
}

fn dropdown_chevron(ui: &Ui, center: Pos2, color: Color32) {
    let rect = Rect::from_center_size(center, vec2(12.0, 12.0));
    paint_icons::paint(ui.painter(), rect, Icon::ChevronDown, color);
}

pub fn draw(app: &mut App, ui: &mut Ui) {
    if app.mouse_rename.is_some() && ui.input(|i| {
        !i.focused || i.raw.events.iter().any(|e| matches!(e,
            egui::Event::PointerButton { pressed: true, .. } | egui::Event::PointerGone | egui::Event::MouseWheel { .. }
            | egui::Event::Key { pressed: true, .. } | egui::Event::Text(_) | egui::Event::Paste(_)
        ))
    }) {
        app.mouse_rename = None;
    }
    let pal = app.pal.clone();
    app.bar_areas = [Rect::NOTHING; 2];
    app.tree_rects = [Rect::NOTHING; 4];
    egui::Panel::top("menubar")
        .frame(egui::Frame::new().fill(pal.bar).inner_margin(egui::Margin::symmetric(2, 1)))
        .show(ui, |ui| menu_bar(app, ui));
    if app.cfg.show_toolbar {
        egui::Panel::top("toolbar")
            .frame(egui::Frame::new().fill(pal.bar).inner_margin(egui::Margin::symmetric(4, 3)))
            .show(ui, |ui| crate::bar_ui::draw_main(app, ui));
    }
    if !app.wfx_background.is_empty(){
        egui::Panel::top("wfx-background").show(ui,|ui|{
            ui.horizontal(|ui|{
                ui.spinner();
                ui.label(format!("WFX transfers in progress: {}",app.wfx_background.len()));
                if ui.button("Cancel transfers").clicked(){
                    for job in &app.wfx_background{job.store(true,std::sync::atomic::Ordering::Relaxed);}
                }
            });
        });
    }
    let endpoint = app.atab().loc.remote().map(|(conn, _)| conn.url_prefix())
        .or_else(|| app.wfx_connection().and_then(|(side, path)| {
            let Location::Wfx { title, .. } = &app.tab(side).loc else { return None };
            Some(format!(r"{title}  ·  CONNECT {path}"))
        }));
    if let Some(endpoint) = endpoint {
        egui::Panel::top("remote-connection")
            .frame(egui::Frame::new().fill(pal.face).inner_margin(egui::Margin::symmetric(8, 4)))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let fnt = font(app);
                    let button = egui::Button::new(RichText::new("Disconnect").font(fnt.clone()))
                        .min_size(vec2(96.0, 24.0));
                    if ui.add_enabled(app.main_input_available(), button)
                        .on_hover_text("Disconnect from server (Ctrl+Shift+F)").clicked()
                    {
                        app.pending.push(Cmd::FtpDisconnect);
                    }
                    ui.add_space(4.0);
                    ui.add(egui::Label::new(RichText::new(endpoint).font(fnt)).truncate());
                });
            });
    }
    if app.cfg.show_fkeys {
        egui::Panel::bottom("fkeys")
            .frame(egui::Frame::new().fill(pal.face).inner_margin(egui::Margin::symmetric(0, 0)))
            .exact_size(24.0)
            .show(ui, |ui| fkey_bar(app, ui));
    }
    if app.cfg.show_cmdline {
        egui::Panel::bottom("cmdline")
            .frame(egui::Frame::new().fill(pal.face).inner_margin(egui::Margin { left: 4, right: 4, top: 3, bottom: 2 }))
            .show(ui, |ui| command_line(app, ui));
    }
    egui::CentralPanel::no_frame().show(ui, |ui| {
        let window = ui.max_rect();
        // App::clear_color already clears the entire viewport to pal.face.
        // One separate tree: a column at the far left for the active panel.
        let full = if app.cfg.separate_tree == 1 {
            let w = tree_width(app, window.width() * 0.5);
            let tree = Rect::from_min_max(window.min + vec2(2.0, 2.0), pos2(window.left() + 2.0 + w, window.bottom() - 2.0));
            let side = app.active;
            crate::septree::draw(app, ui, tree, 0, side);
            tree_splitter(app, ui, Rect::from_min_max(pos2(tree.right(), window.top()), pos2(tree.right() + TREE_SPLIT, window.bottom())), 0);
            Rect::from_min_max(pos2(tree.right() + TREE_SPLIT, window.top()), window.max)
        } else {
            window
        };
        if app.cfg.show_drive_buttons {
            // The drive bar strip runs across the whole window, as in TC.
            ui.painter().rect_filled(Rect::from_min_size(full.min, vec2(full.width(), DRIVEBAR_H)), 0.0, pal.bar);
            if !app.cfg.two_drive_bars {
                drive_bar(app, ui, Rect::from_min_size(full.min, vec2(full.width(), DRIVEBAR_H)), app.active);
            }
        }
        // Separator under the toolbar, like the Windows toolbar edge.
        ui.painter().hline(window.x_range(), window.top(), Stroke::new(1.0, pal.border.gamma_multiply(0.5)));
        let full = if app.cfg.show_drive_buttons && !app.cfg.two_drive_bars {
            Rect::from_min_max(full.min + vec2(0.0, DRIVEBAR_H), full.max)
        } else { full };
        let thickness = if app.cfg.show_middle_bar {
            app.bars[1].button_size(crate::buttonbar::BarKind::Vertical) + 8.0
        } else {
            6.0
        };
        let stacked = app.cfg.stacked_panels;
        let layout = |ratio: f32| if stacked {
            let avail = (full.height() - thickness).max(0.0);
            let edge = (avail * ratio).round();
            let top = Rect::from_min_size(full.min, vec2(full.width(), edge));
            let mid = Rect::from_min_size(top.left_bottom(), vec2(full.width(), thickness));
            (top, mid, Rect::from_min_max(mid.left_bottom(), full.max))
        } else {
            let avail = (full.width() - thickness).max(0.0);
            let edge = (avail * ratio).round();
            let left = Rect::from_min_size(full.min, vec2(edge, full.height()));
            let mid = Rect::from_min_size(left.right_top(), vec2(thickness, full.height()));
            (left, mid, Rect::from_min_max(mid.right_top(), full.max))
        };
        // Apply the drag before both panels compute their visible rows and hit areas.
        let divider = if stacked { &mut app.cfg.stacked_divider } else { &mut app.cfg.divider };
        let resp = ui.interact(layout(*divider).1, egui::Id::unique("divider"), Sense::click_and_drag());
        if resp.dragged() && let Some(p) = resp.interact_pointer_pos() {
            let (position, span) = if stacked { (p.y - full.top(), full.height()) } else { (p.x - full.left(), full.width()) };
            if span > thickness { *divider = ((position - thickness / 2.0) / (span - thickness)).clamp(0.1, 0.9); }
        }
        if resp.double_clicked() { *divider = 0.5; }
        let (left, mid, right) = layout(*divider);
        app.panel_rects = [left, right];
        if left.is_positive() { draw_half(app, ui, left, Side::Left); }
        if right.is_positive() { draw_half(app, ui, right, Side::Right); }
        middle_bar(app, ui, mid, resp);
        drop_folders::draw(app, ui);
        draw_drag_overlay(app, ui);
        handle_external_drop(app, ui);
        if let Some(t) = &app.toast {
            let galley = ui.painter().layout_no_wrap(t.text.clone(), font(app), if t.error { pal.error } else { pal.text });
            let size = galley.size() + vec2(20.0, 10.0);
            let r = Rect::from_center_size(pos2(window.center().x, window.bottom() - 40.0), size);
            ui.painter().rect(r, 4.0, pal.bar, Stroke::new(1.0, pal.border), StrokeKind::Inside);
            ui.painter().galley(r.min + vec2(10.0, 5.0), galley, pal.text);
        }
    });
}

// ---- menu bar ---------------------------------------------------------------------

pub fn checked(app: &App, cmd: &Cmd) -> Option<bool> {
    let tab = app.atab();
    Some(match cmd {
        Cmd::Brief => tab.view == ViewMode::Brief,
        Cmd::PanelTree(panel) => app.tab(panel.side(app.active)).view == ViewMode::Tree,
        Cmd::Full => tab.view == ViewMode::Full,
        Cmd::Comments(panel) => app.tab(panel.side(app.active)).view == ViewMode::Comments,
        Cmd::Thumbnails => tab.view == ViewMode::Thumbs,
        Cmd::SortBy(c) => tab.sort.column == *c,
        Cmd::ReverseSort => tab.sort.reverse,
        Cmd::ShowAll => tab.filter == FileFilter::All && !tab.only_selected,
        Cmd::ShowOnlySelected => tab.only_selected,
        Cmd::ShowPrograms => tab.filter == FileFilter::Programs,
        Cmd::ShowCustom => matches!(tab.filter, FileFilter::Custom(_)),
        Cmd::ToggleHidden => app.cfg.show_hidden && app.cfg.show_system,
        Cmd::ToggleIgnoreList => app.cfg.ignore_enabled,
        Cmd::QuickView => app.quick_view,
        Cmd::ToggleStackedPanels => app.cfg.stacked_panels,
        Cmd::SyncChangeDir => app.sync_change_dir,
        Cmd::BranchView => tab.branch,
        Cmd::QuickFilter => !tab.search_text.is_empty(),
        Cmd::ToggleTheme => app.dark,
        Cmd::SeparateTree(n) => app.cfg.separate_tree == *n,
        Cmd::ToggleSeparateTree(n) => app.cfg.separate_tree == *n,
        Cmd::SwitchSeparateTree => app.cfg.separate_tree > 0,
        _ => return None,
    })
}

fn menu_bar(app: &mut App, ui: &mut Ui) {
    let mut rects = vec![Rect::NOTHING; app.menu_count()];
    let (fnt, color) = (font(app), app.pal.text);
    let open = app.popup.as_ref().and_then(|popup| popup.menu);
    let heading_focus = app.menu_focus.filter(|_| open.is_none());
    let alt = ui.input(|i| i.focused && i.modifiers.alt && !i.modifiers.ctrl && !i.modifiers.shift);
    let show_cues = app.menu_focus.is_some() || (alt && (open.is_some() || app.main_input_available()));
    let moving = ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO && !i.pointer.any_down() && !i.pointer.any_released());
    let mut target = None;
    let mut heading = |ui: &mut Ui, title, index, mnemonic| {
        let label = crate::menu::accel_title(title, if show_cues { mnemonic } else { None }, &fnt, color);
        let selected = heading_focus == Some(index);
        let response = ui.add(egui::Button::new(label).selected(selected).frame_when_inactive(selected));
        if response.clicked() {
            target = Some((index, true));
        } else if open.is_some_and(|open| open != index) && response.hovered() && moving {
            target = Some((index, false));
        }
        rects[index] = response.rect;
    };
    egui::MenuBar::new().ui(ui, |ui| {
        ui.spacing_mut().button_padding = vec2(7.0, 2.0);
        if let Some(layout) = &app.custom_menu {
            for (index, menu) in layout.0.iter().enumerate().filter(|(_, menu)| !menu.align_right) {
                heading(ui, &menu.label.text, index, menu.label.mnemonic);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                for (index, menu) in layout.0.iter().enumerate().rev().filter(|(_, menu)| menu.align_right) {
                    heading(ui, &menu.label.text, index, menu.label.mnemonic);
                }
            });
        } else {
            for (index, (title, _)) in commands::main_menu().into_iter().enumerate() {
                heading(ui, app.cfg.language.heading(index, title), index, "fmcnwosh".chars().nth(index));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let index = commands::MENU_COUNT - 1;
                heading(ui, app.cfg.language.heading(index, "Help"), index, Some('h'));
            });
        }
    });
    app.menu_rects = rects;
    if let Some((index, clicked)) = target {
        if clicked {
            app.menu_focus = None;
        }
        if clicked && open == Some(index) {
            app.popup = None;
        } else {
            app.open_main_menu(index);
        }
    }
}

/// Menu title with its Alt accelerator underlined, like Windows menus ("Sho_w").
// ---- F-key bar and command line ---------------------------------------------------

fn fkey_bar(app: &mut App, ui: &mut Ui) {
    use egui::Modifiers;

    const DEFAULT: &[(Key, &str)] = &[
        (Key::F3, "View"),
        (Key::F4, "Edit"),
        (Key::F5, "Copy"),
        (Key::F6, "Move"),
        (Key::F7, "NewFolder"),
        (Key::F8, "Delete"),
    ];
    const SHIFT: &[(Key, &str)] = &[
        (Key::F2, "Compare"),
        (Key::F3, "View alternate"),
        (Key::F4, "New file"),
        (Key::F5, "Copy here"),
        (Key::F6, "Rename"),
        (Key::F7, "New folder there"),
        (Key::F8, "Delete!"),
    ];
    const ALT: &[(Key, &str)] = &[
        (Key::F1, "Left drive"),
        (Key::F2, "Right drive"),
        (Key::F3, "Other viewer"),
        (Key::F5, "Pack"),
        (Key::F7, "Search"),
        (Key::F8, "History"),
        (Key::F9, "Unpack"),
    ];
    const CTRL: &[(Key, &str)] = &[
        (Key::F1, "Brief"),
        (Key::F2, "Full"),
        (Key::F3, "Name"),
        (Key::F4, "Ext"),
        (Key::F5, "Date"),
        (Key::F6, "Size"),
        (Key::F7, "Unsorted"),
        (Key::F8, "Tree"),
    ];
    const ALT_SHIFT: &[(Key, &str)] = &[
        (Key::F3, "Internal viewer"),
        (Key::F5, "Move to archive"),
        (Key::F7, "Separate search"),
        (Key::F9, "Test archive"),
    ];
    const CTRL_SHIFT: &[(Key, &str)] = &[
        (Key::F1, "Thumbnails"),
        (Key::F2, "Comments"),
        (Key::F5, "Create shortcuts"),
        (Key::F8, "Separate tree"),
    ];

    let (shift, alt, ctrl) = ui.input(|input| {
        let m = app.drag.as_ref()
            .and_then(|drag| drag_release(input, drag.button))
            .map_or(input.modifiers, |(_, modifiers)| modifiers);
        (m.shift, m.alt, m.ctrl)
    });
    let drop_at = drop_position(app, ui);
    // Keep the drop targets in the base row, even when a modifier is pressed.
    let (modifiers, keys) = if drop_at.is_some() {
        (Modifiers::NONE, DEFAULT)
    } else {
        match (shift, alt, ctrl) {
            (true, false, false) => (Modifiers::SHIFT, SHIFT),
            (false, true, false) => (Modifiers::ALT, ALT),
            (false, false, true) => (Modifiers::CTRL, CTRL),
            (true, true, false) => (Modifiers::ALT | Modifiers::SHIFT, ALT_SHIFT),
            (true, false, true) => (Modifiers::CTRL | Modifiers::SHIFT, CTRL_SHIFT),
            // Ctrl+Alt can also come from AltGr. It has no function-key row.
            _ => (Modifiers::NONE, DEFAULT),
        }
    };
    let full = ui.max_rect();
    let w = full.width() / (keys.len() + 1) as f32;
    let text_font = font(app);
    let pal = &app.pal;
    for (i, (key, caption)) in keys.iter().copied().chain([(Key::F4, "Exit")]).enumerate() {
        let exit = i == keys.len();
        let (modifiers, caption) = if exit {
            (Modifiers::ALT, caption)
        } else if drop_at.is_some() && shift && key == Key::F8 {
            (Modifiers::SHIFT, "Delete!")
        } else {
            (modifiers, caption)
        };
        let cmd = if exit {
            Cmd::Exit // The window manager handles Alt+F4.
        } else if let Some(cmd) = commands::map_key(key, modifiers, commands::KeyCtx { editing: false, brief: false }) {
            cmd
        } else {
            continue;
        };
        let shortcut = ui.ctx().format_shortcut(&egui::KeyboardShortcut::new(modifiers, key));
        let localized = if exit {
            app.cfg.language.function(6, "")
        } else if modifiers.is_none() {
            app.cfg.language.function(i, "")
        } else {
            ""
        };
        let caption = if localized.is_empty() {
            caption
        } else {
            localized.strip_prefix(&shortcut).unwrap_or(localized).trim_start()
        };
        let label = if !exit && app.panel_shortcut(key, modifiers).is_some_and(|bound| bound != cmd) {
            caption.to_owned()
        } else if !localized.is_empty() {
            localized.to_owned()
        } else {
            format!("{shortcut} {caption}")
        };
        let r = Rect::from_min_size(pos2(full.left() + i as f32 * w, full.top()), vec2(w, full.height()));
        // A release in another row must not activate its command.
        let id = ui.make_persistent_id(("fkey", key, modifiers.ctrl, modifiers.alt, modifiers.shift));
        let resp = ui.interact(r, id, Sense::click());
        let file_action = matches!(cmd, Cmd::View | Cmd::Edit);
        let dropping = matches!(cmd, Cmd::View | Cmd::Edit | Cmd::Delete | Cmd::DeleteNow)
            && drop_at.is_some_and(|p| r.contains(p));
        let unavailable = dropping && file_action && app.drag.as_ref().is_some_and(|drag| drag.file.is_none());
        if unavailable {
            app.drop_target = Some(DropTarget::Unavailable);
        } else if dropping {
            app.drop_target = Some(DropTarget::Key(cmd.clone()));
        }
        if dropping && !unavailable {
            ui.painter().rect(r.shrink(1.0), 2.0, pal.hover, Stroke::new(1.0, pal.accent), StrokeKind::Inside);
        } else if resp.hovered() {
            ui.painter().rect_filled(r.shrink(1.0), 2.0, pal.hover);
        }
        if i > 0 {
            ui.painter().vline(r.left(), r.y_range().shrink(4.0), Stroke::new(1.0, pal.border));
        }
        let label_rect = r.shrink2(vec2(3.0, 0.0));
        let painter = ui.painter().with_clip_rect(label_rect);
        let galley = painter.layout_job(truncated_single_line(label, &text_font, label_rect.width()));
        let (galley, resp) = if galley.elided {
            let resp = resp.on_hover_text(galley.job.text.as_str());
            (painter.layout_job(truncated_single_line(caption.to_owned(), &text_font, label_rect.width())), resp)
        } else {
            (galley, resp)
        };
        let text_pos = Align2::CENTER_CENTER.anchor_size(r.center(), galley.size()).min;
        painter.galley(text_pos, galley, pal.text);
        if resp.secondary_clicked() && matches!(cmd, Cmd::Delete | Cmd::DeleteNow) {
            app.pending.push(Cmd::RecycleBinMenu(r.left_top()));
        } else if resp.clicked() {
            app.pending.push(cmd);
        }
    }
}

pub(crate) fn command_line_menu_open(ctx: &egui::Context) -> bool {
    crate::text_edit::menu_open(ctx, egui::Id::unique("cmdline"))
}

pub(crate) fn request_command_line_menu(ctx: &egui::Context) {
    crate::text_edit::request_menu(ctx, egui::Id::unique("cmdline"));
}

pub(crate) fn set_command_selection(ctx: &egui::Context, text: &str, select_all: bool) {
    set_field_selection(ctx, egui::Id::unique("cmdline"), text, select_all);
}

fn set_field_selection(ctx: &egui::Context, id: egui::Id, text: &str, select_all: bool) {
    let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
    let end = egui::text::CCursor::new(text.chars().count());
    let start = if select_all { egui::text::CCursor::new(0) } else { end };
    state.cursor.set_char_range(Some(egui::text::CCursorRange::two(start, end)));
    state.store(ctx, id);
}

fn command_line(app: &mut App, ui: &mut Ui) {
    let loc = &app.atab().loc;
    let prompt = match loc.host_dir() {
        Some(dir) if loc.fs_path().is_none() => format!("{}>", dir.display()),
        _ => format!("{}>", loc.display().trim_end_matches('\\')),
    };
    let prompt = if prompt.len() == 3 && prompt.ends_with(":>") { prompt.replace(":>", ":\\>") } else { prompt };
    let total = ui.available_width();
    ui.horizontal(|ui| {
        let mut galley = ui.painter().layout_no_wrap(prompt.clone(), font(app), app.pal.text);
        let label_w = galley.size().x.max(total * 0.33 - 8.0).min(total * 0.6);
        // Too long: keep the end of the path ("...\scratchpad\sbx\left>").
        let mut shown: Vec<char> = prompt.chars().collect();
        while galley.size().x > label_w - 4.0 && shown.len() > 4 {
            shown.drain(..2);
            galley = ui.painter().layout_no_wrap(format!("\u{2026}{}", shown.iter().collect::<String>()), font(app), app.pal.text);
        }
        let (r, _) = ui.allocate_exact_size(vec2(label_w, 20.0), Sense::hover());
        ui.painter().galley(pos2(r.right() - galley.size().x - 2.0, r.center().y - galley.size().y / 2.0), galley, app.pal.text);
        let keys_free = app.main_input_available() && app.menu_focus.is_none();
        // Preview the highlighted entry without overwriting the draft or its undo history.
        let history = app.popup.as_ref().filter(|p| matches!(p.placement, PopupPlacement::CommandHistory) && app.dialog.is_none());
        let completion = app.popup.as_ref().is_some_and(|p| matches!(p.placement, PopupPlacement::PathCompletion(None))) && app.dialog.is_none();
        let id = if history.is_some() { egui::Id::unique("cmdline-preview") } else { egui::Id::unique("cmdline") };
        let editing = (keys_free || history.is_some() || completion) && app.focus == MainFocus::CommandLine;
        if !command_line_menu_open(ui.ctx()) {
            ui.memory_mut(|m| {
                if editing && !m.has_focus(id) {
                    m.request_focus(id);
                } else if !editing {
                    m.surrender_focus(id);
                }
            });
        }
        let border = if editing { app.pal.accent } else { app.pal.border };
        let frame = egui::Frame::new().fill(app.pal.input_bg).stroke(Stroke::new(1.0, border)).inner_margin(egui::Margin::symmetric(3, 1));
        let fnt = font(app);
        let mut preview;
        let edit = if let Some(popup) = history {
            preview = popup.items[popup.sel].label.as_str();
            set_field_selection(ui.ctx(), id, preview, true);
            egui::TextEdit::singleline(&mut preview)
        } else {
            egui::TextEdit::singleline(&mut app.cmdline)
        }
            .desired_width(ui.available_width() - 22.0)
            .font(fnt)
            .event_filter(egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true })
            .frame(frame);
        // TextEdit needs focus to paint a selection. Leave navigation to the popup.
        let events = (history.is_some() || completion).then(|| ui.input_mut(|i| std::mem::take(&mut i.events)));
        let resp = ui.add(crate::text_edit::custom(edit).id(id).menu_enabled(keys_free));
        if let Some(events) = events {
            ui.input_mut(|i| i.events = events);
        }
        if resp.changed() {
            app.cmd_recall = None;
            if keys_free { app.complete_directory_argument(ui.ctx(), true); }
        }
        if keys_free && (resp.has_focus() || resp.secondary_clicked() || command_line_menu_open(ui.ctx())) {
            app.focus = MainFocus::CommandLine;
            app.quick = None;
        }
        let (dr, dresp) = ui.allocate_exact_size(vec2(18.0, resp.rect.height()), Sense::click());
        if dresp.hovered() {
            ui.painter().rect_filled(dr, 2.0, app.pal.hover);
        }
        dropdown_chevron(ui, dr.center(), app.pal.text);
        if dresp.clicked() {
            app.pending.push(Cmd::CmdHistory);
        }
    });
}

// ---- middle button bar ------------------------------------------------------------------

fn middle_bar(app: &mut App, ui: &mut Ui, rect: Rect, resp: egui::Response) {
    let stacked = app.cfg.stacked_panels;
    if resp.secondary_clicked() {
        let at = resp.interact_pointer_pos().unwrap_or(rect.center());
        crate::bar_ui::vertical_bar_menu(app, at);
    }
    if !app.cfg.show_middle_bar {
        app.bar_areas[1] = Rect::NOTHING;
    } else if stacked {
        crate::bar_ui::draw_middle_horizontal(app, ui, rect);
    } else {
        let top = rect.top() + if app.cfg.show_drive_buttons && app.cfg.two_drive_bars { DRIVEBAR_H } else { 0.0 } + 4.0;
        crate::bar_ui::draw_vertical(app, ui, rect, top);
    }
    // Buttons share the divider's area. Only its free space advertises resizing.
    if resp.dragged() || (resp.hovered() && ui.input(|input| input.pointer.hover_pos())
        .is_some_and(|pos| app.bar_button_at(pos).is_none()))
    {
        ui.ctx().set_cursor_icon(if stacked { CursorIcon::ResizeVertical } else { CursorIcon::ResizeHorizontal });
    }
}

// ---- one panel half ----------------------------------------------------------------------

fn draw_half(app: &mut App, ui: &mut Ui, rect: Rect, side: Side) {
    app.panel_rects[side.index()] = rect;
    let mut y = rect.top();
    if app.cfg.show_drive_buttons && app.cfg.two_drive_bars {
        drive_bar(app, ui, Rect::from_min_size(pos2(rect.left(), y), vec2(rect.width(), DRIVEBAR_H)), side);
        y += DRIVEBAR_H;
    }
    info_line(app, ui, Rect::from_min_size(pos2(rect.left(), y), vec2(rect.width(), INFO_H)), side);
    y += INFO_H;
    let status_h = if app.cfg.show_status { STATUS_H } else { 0.0 };
    if app.cfg.show_folder_tabs && (app.cfg.folder_tabs.show_single || app.panels[side.index()].tabs.len() > 1 || app.tab(side).locked_name.is_some()) {
        let rows = ((rect.bottom() - y - HEADER_H - status_h - 48.0) / TABS_H).floor() as usize;
        y += tab_bar(app, ui, Rect::from_min_size(pos2(rect.left(), y), vec2(rect.width(), TABS_H)), side, rows.max(1));
    }
    if app.cfg.show_path || app.path_edit.as_ref().is_some_and(|edit| edit.side == side) {
        path_header(app, ui, Rect::from_min_size(pos2(rect.left() + 2.0, y), vec2(rect.width() - 4.0, HEADER_H)), side);
        y += HEADER_H + 1.0;
    }
    let mut body = Rect::from_min_max(pos2(rect.left() + 2.0, y), pos2(rect.right() - 2.0, rect.bottom() - status_h - 2.0));
    if app.cfg.separate_tree == 2 {
        // Two separate trees: each panel's tree left of its file list.
        let w = tree_width(app, body.width() * 0.6);
        let tree = Rect::from_min_size(body.min, vec2(w, body.height()));
        crate::septree::draw(app, ui, tree, side.index(), side);
        tree_splitter(app, ui, Rect::from_min_max(pos2(tree.right(), tree.top()), pos2(tree.right() + TREE_SPLIT, tree.bottom())), 1 + side.index());
        body.min.x = tree.right() + TREE_SPLIT;
    }
    let pal = app.pal.clone();
    let panel_bg = app.view_profile(app.tab(side)).and_then(|mode| mode.colors(pal.dark).background)
        .map_or(pal.list_bg, crate::view_modes::color);
    ui.painter().rect_filled(body, 0.0, panel_bg);
    ui.painter().rect_stroke(body, 0.0, Stroke::new(1.0, pal.border), StrokeKind::Outside);
    if app.quick_view && side != app.active {
        quick_view(app, ui, body);
    } else if app.tab(side).view == ViewMode::Tree {
        crate::septree::draw(app, ui, body, 2 + side.index(), side);
    } else {
        file_list(app, ui, body, side);
    }
    if app.cfg.show_status {
        status_line(app, ui, Rect::from_min_max(pos2(rect.left() + 2.0, rect.bottom() - STATUS_H), pos2(rect.right() - 2.0, rect.bottom() - 1.0)), side);
    }
}

/// Width of a separate tree, leaving room for the files.
fn tree_width(app: &App, max: f32) -> f32 {
    app.cfg.tree_width.min(max).max(60.0).round()
}

/// The gap beside a separate tree: drag it to change the tree's width.
fn tree_splitter(app: &mut App, ui: &mut Ui, rect: Rect, id: usize) {
    let resp = ui.interact(rect, egui::Id::unique(("treesplit", id)), Sense::click_and_drag());
    if resp.hovered() || resp.dragged() {
        ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
    }
    if resp.dragged() {
        app.cfg.tree_width = (app.cfg.tree_width + resp.drag_delta().x).clamp(60.0, 800.0);
    }
    if resp.double_clicked() {
        app.cfg.tree_width = 160.0;
    }
}

fn paint_drive_icon(icons: &mut crate::icons::IconCache, painter: &egui::Painter, letter: char, rect: Rect, color: Color32) {
    if let Some(tex) = icons.for_drive(letter) {
        painter.image(tex, rect, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
    } else {
        paint_icons::paint(painter, rect, Icon::File, color);
    }
}

fn drive_context_menu(ui: &Ui, response: &egui::Response, side: Side, letter: char) -> Option<Cmd> {
    if !response.secondary_clicked() {
        return None;
    }
    Some(Cmd::FolderContextMenu {
        side,
        dir: format!("{letter}:\\").into(),
        at: response.interact_pointer_pos()?,
        extended: secondary_shift(ui, false),
    })
}

fn drive_bar(app: &mut App, ui: &mut Ui, rect: Rect, side: Side) {
    let pal = app.pal.clone();
    ui.painter().rect_filled(rect, 0.0, pal.bar);
    let current = app.tab(side).loc.drive_letter();
    let mut x = rect.left() + 2.0;
    let drives = app.drives.clone();
    for d in &drives {
        let label = d.letter.to_ascii_lowercase().to_string();
        let w = 40.0;
        let r = Rect::from_min_size(pos2(x, rect.top() + 2.0), vec2(w, rect.height() - 4.0));
        let resp = ui.interact(r, egui::Id::unique(("drive", side.index(), d.letter)), Sense::click());
        let on = current == Some(d.letter);
        if on {
            ui.painter().rect_filled(r, 2.0, pal.pressed);
        } else if resp.hovered() {
            ui.painter().rect_filled(r, 2.0, pal.hover);
        }
        if !app.cfg.flat_drive_bar {
            ui.painter().rect_stroke(r, 2.0, Stroke::new(1.0, pal.button_border), egui::StrokeKind::Inside);
        }
        let icon_r = Rect::from_min_size(pos2(r.left() + 3.0, r.center().y - DRIVE_ICON_SIZE * 0.5), vec2(DRIVE_ICON_SIZE, DRIVE_ICON_SIZE));
        paint_drive_icon(&mut app.icons, ui.painter(), d.letter, icon_r, pal.text);
        ui.painter().text(pos2(icon_r.right() + 5.0, r.center().y), Align2::LEFT_CENTER, label, font(app), pal.text);
        if resp.clicked() {
            app.pending.push(Cmd::GotoDrive(side, d.letter));
        }
        app.pending.extend(drive_context_menu(ui, &resp, side, d.letter));
        if drop_hover(app, ui, r) {
            let path = app.panels[side.index()].drive_dirs.get(&d.letter).cloned()
                .unwrap_or_else(|| std::path::PathBuf::from(format!("{}:\\", d.letter)));
            app.drop_target = Some(DropTarget::Folder(Location::fs(path)));
        }
        x += w + 1.0;
    }
    // Windows Network.
    let r = Rect::from_min_size(pos2(x, rect.top() + 2.0), vec2(34.0, rect.height() - 4.0));
    let resp = ui.interact(r, egui::Id::unique(("netdrive", side.index())), Sense::click());
    if app.tab(side).loc.is_windows_network() {
        ui.painter().rect_filled(r, 2.0, pal.pressed);
    } else if resp.hovered() {
        ui.painter().rect_filled(r, 2.0, pal.hover);
    }
    paint_icons::paint(ui.painter(), Rect::from_min_size(pos2(r.left() + 2.0, r.center().y - 8.0), vec2(16.0, 16.0)), Icon::Network, pal.text);
    ui.painter().text(pos2(r.left() + 21.0, r.center().y), Align2::LEFT_CENTER, "\\", font(app), pal.text);
    if resp.on_hover_text("Network Neighborhood").clicked() {
        app.pending.push(Cmd::BrowseNetwork(side));
    }
    let remote_id = app.tab(side).loc.remote().map(|(conn, _)| conn.id);
    let button_width = 40.0;
    x = r.right() + 1.0;
    for drive in &app.remote_drives {
        if x + button_width > rect.right() {
            break;
        }
        let r = Rect::from_min_size(pos2(x, rect.top() + 2.0), vec2(button_width, rect.height() - 4.0));
        let resp = ui.interact(r, egui::Id::unique(("remote-drive", side.index(), drive.conn.id)), Sense::click());
        let protocol = drive.conn.params.protocol.short();
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{protocol} {}", drive.conn.name)));
        if remote_id == Some(drive.conn.id) {
            ui.painter().rect_filled(r, 2.0, pal.pressed);
        } else if resp.hovered() {
            ui.painter().rect_filled(r, 2.0, pal.hover);
        }
        let icon_r = Rect::from_min_size(pos2(r.left() + 3.0, r.center().y - 8.0), vec2(16.0, 16.0));
        paint_icons::paint(ui.painter(), icon_r, Icon::Network, pal.text);
        ui.painter().with_clip_rect(r).text(pos2(icon_r.right() + 4.0, r.center().y), Align2::LEFT_CENTER, drive.number, font(app), pal.text);
        if resp.clicked() {
            app.pending.push(Cmd::GotoRemoteDrive(side, drive.conn.id));
        } else if resp.hovered() {
            resp.on_hover_text(format!("{protocol} {}\n{}", drive.conn.name, drive.conn.url_prefix()));
        }
        if drop_hover(app, ui, r) {
            app.drop_target = Some(DropTarget::Folder(Location::Remote {
                conn: drive.conn.clone(), path: drive.dirs[side.index()].clone(),
            }));
        }
        x += button_width + 1.0;
    }
}

fn info_line(app: &mut App, ui: &mut Ui, rect: Rect, side: Side) {
    let pal = app.pal.clone();
    let loc = app.tab(side).loc.clone();
    let letter = loc.drive_letter();
    // Drive combo.
    let combo = Rect::from_min_size(pos2(rect.left() + 2.0, rect.top() + 2.0),
        vec2(if app.cfg.show_drive_combo { 52.0 } else { 0.0 }, rect.height() - 4.0));
    if let Some(letter) = letter { app.request_drive_info(letter); }
    let network = loc.is_windows_network();
    if app.cfg.show_drive_combo {
        let resp = ui.interact(combo, egui::Id::unique(("drivecombo", side.index())), Sense::click());
        ui.painter().rect(combo, 2.0, if resp.hovered() { pal.hover } else { pal.input_bg }, Stroke::new(1.0, pal.border), StrokeKind::Inside);
        if let Some(l) = letter {
            let icon_r = Rect::from_min_size(pos2(combo.left() + 3.0, combo.center().y - 8.0), vec2(16.0, 16.0));
            if let Some(tex) = app.icons.for_drive(l) {
                ui.painter().image(tex, icon_r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            }
            ui.painter().text(pos2(icon_r.right() + 4.0, combo.center().y), Align2::LEFT_CENTER, l.to_ascii_lowercase(), font(app), pal.text);
        }
        dropdown_chevron(ui, pos2(combo.right() - 9.0, combo.center().y), pal.text_dim);
        if resp.clicked() {
            app.pending.push(Cmd::DriveMenu(side));
        }
        if let Some(letter) = letter {
            app.pending.extend(drive_context_menu(ui, &resp, side, letter));
        }
        if drop_hover(app, ui, combo) && writable_drop_location(&loc) {
            app.drop_target = Some(DropTarget::Folder(loc.clone()));
        }
        // Volume label and free space.
        if matches!(loc, Location::Shell { .. }) {
            let icon_r = Rect::from_min_size(pos2(combo.left() + 3.0, combo.center().y - 8.0), vec2(16.0, 16.0));
            paint_icons::paint(ui.painter(), icon_r, Icon::Folder, pal.text);
        }
        if loc.remote().is_some() || network {
            let icon_r = Rect::from_min_size(pos2(combo.left() + 3.0, combo.center().y - 8.0), vec2(16.0, 16.0));
            paint_icons::paint(ui.painter(), icon_r, Icon::Network, pal.text);
            if network {
                ui.painter().text(pos2(icon_r.right() + 4.0, combo.center().y), Align2::LEFT_CENTER, "\\", font(app), pal.text);
            } else if let Some((conn, _)) = loc.remote()
                && let Some(drive) = app.remote_drives.iter().find(|drive| drive.conn.id == conn.id)
            {
                let label_rect = Rect::from_min_max(pos2(icon_r.right() + 4.0, combo.top()), pos2(combo.right() - 15.0, combo.bottom()));
                ui.painter().with_clip_rect(label_rect).text(label_rect.left_center(), Align2::LEFT_CENTER, drive.number, font(app), pal.text);
            }
        }
    }
    let text = match (&loc, letter) {
        (Location::Shell { title, .. }, _) if app.tab(side).loading.is_none() && app.tab(side).entries.iter().all(|e| e.is_parent) => {
            format!("{title} — No items to display")
        }
        (Location::Results { title, .. } | Location::Shell { title, .. }, _) => title.clone(),
        (Location::Network(None), _) if app.tab(side).loading.is_none() && app.tab(side).entries.iter().all(|e| e.is_parent) => {
            "No network computers found".into()
        }
        (Location::Network(_), _) => loc.caption(),
        (Location::Wfx { title, .. }, _) => format!("{title} [WFX]"),
        (Location::Remote { conn, .. }, _) => {
            let who = if conn.params.user.is_empty() { "anonymous".to_string() } else { conn.params.user.clone() };
            let name = if conn.name == conn.params.host { String::new() } else { format!("  -  {}", conn.name) };
            format!("[{}]  {who}@{}{name}", conn.params.protocol.short(), conn.params.host)
        }
        (Location::Archive { archive, .. }, _) => {
            let size = std::fs::metadata(archive).map(|m| m.len()).unwrap_or(0);
            let kind = crate::archive::format_of(&archive.to_string_lossy()).unwrap_or(crate::archive::Format::Zip).label();
            format!("[{kind} archive]  {} packed", format::human(size))
        }
        (_, Some(l)) => match app.drive_extra.get(&l) {
            Some(x) => {
                let label = x.label.clone().unwrap_or_default();
                let label = if label.is_empty() { "_none_".into() } else { label };
                match x.space {
                    Some((free, total)) => format!("[{label}]  {} of {} free", app.cfg.panel_formats.size(free, true), app.cfg.panel_formats.size(total, true)),
                    None => format!("[{label}]"),
                }
            }
            None => String::new(),
        },
        _ => loc.display(),
    };
    let text_rect = Rect::from_min_max(pos2(combo.right() + 6.0, rect.top()), pos2(rect.right() - 60.0, rect.bottom()));
    ui.painter().with_clip_rect(text_rect).text(pos2(text_rect.left(), rect.center().y), Align2::LEFT_CENTER, text, font(app), pal.text);
    // Root and parent buttons.
    for (i, (label, cmd)) in [("\\", Cmd::Root), ("..", Cmd::Parent)].into_iter().enumerate() {
        let r = Rect::from_min_size(pos2(rect.right() - 54.0 + i as f32 * 26.0, rect.top() + 2.0), vec2(24.0, rect.height() - 4.0));
        let b = ui.interact(r, egui::Id::unique(("rootparent", side.index(), i)), Sense::click());
        if b.hovered() {
            ui.painter().rect(r, 2.0, pal.hover, Stroke::new(1.0, pal.button_border), StrokeKind::Inside);
        }
        ui.painter().text(r.center(), Align2::CENTER_CENTER, label, font(app), pal.text);
        if b.clicked() {
            app.active = side;
            app.pending.push(cmd);
        }
    }
    if i32::from(rect.width() > 0.0) > 0 {
        ui.painter().vline(rect.right() - 58.0, rect.y_range().shrink(4.0), Stroke::new(1.0, pal.col_sep));
    }
}

fn tab_bar(app: &mut App, ui: &mut Ui, rect: Rect, side: Side, max_rows: usize) -> f32 {
    let pal = app.pal.clone();
    let panel = &app.panels[side.index()];
    let panel_active = panel.active;
    let count = panel.tabs.len();
    let settings = &app.cfg.folder_tabs;
    // Keep the active tab visible even when selected from the full list.
    let available = (rect.width() - 3.0).max(1.0);
    let visible = count.min((available / 41.0).floor() as usize).max(1);
    let start = (panel_active + 1).saturating_sub(visible);
    let indices = if settings.wrap { 0..count } else { start..start + visible };
    let max_width = if settings.wrap { available.min(180.0) } else { (available / visible as f32 - 1.0).clamp(1.0, 180.0) };
    let mut labels: Vec<_> = indices.map(|index| {
        let tab = &panel.tabs[index];
        let mut title = tab.caption();
        if settings.limit_titles {
            if let Some((end, _)) = title.char_indices().nth(settings.max_chars) {
                title.truncate(end);
                title.push('…');
            }
        }
        if tab.locked_name.is_some() {
            title.insert(0, '\u{1F512}');
        }
        let mode = app.view_profile(tab);
        let fill = mode.and_then(|mode| mode.colors(pal.dark).tab).map(crate::view_modes::color);
        let icon = mode.and_then(|mode| mode.icon().map(|icon| {
            if mode.prefer_icon {
                icon
            } else {
                match &tab.loc {
                    Location::Remote { .. } | Location::Network(_) | Location::Wfx { .. } => Icon::Network,
                    Location::Archive { .. } => Icon::Pack,
                    _ => icon,
                }
            }
        }));
        let text = fill.map_or(pal.text, |fill| {
            let luma = (u32::from(fill.r()) * 299 + u32::from(fill.g()) * 587 + u32::from(fill.b()) * 114) / 1000;
            if luma >= 150 { Color32::BLACK } else { Color32::WHITE }
        });
        let galley = ui.painter().layout_no_wrap(title, font(app), text);
        let width = (galley.size().x + if icon.is_some() { 32.0 } else { 16.0 }).max(40.0).min(max_width);
        (index, galley, width, fill, icon, text)
    }).collect();
    if settings.equal_width {
        let width = if settings.wrap { labels.iter().map(|label| label.2).fold(0.0, f32::max) } else { max_width };
        for label in &mut labels {
            label.2 = width;
        }
    }
    let mut row = 0;
    let mut x = 0.0;
    let mut active_row = 0;
    let layout: Vec<_> = labels.into_iter().map(|(index, galley, width, fill, icon, text)| {
        if settings.wrap && x > 0.0 && x + width > available {
            row += 1;
            x = 0.0;
        }
        if index == panel_active {
            active_row = row;
        }
        let slot = (index, galley, width, row, x, fill, icon, text);
        x += width + 1.0;
        slot
    }).collect();
    let rows = (row + 1).min(max_rows);
    let first = (active_row + 1_usize).saturating_sub(rows);
    for (i, galley, width, row, x, fill, icon, text) in layout {
        if !(first..first + rows).contains(&row) {
            continue;
        }
        let tab = &app.panels[side.index()].tabs[i];
        let y = rect.top() + (row - first) as f32 * TABS_H + 2.0;
        let r = Rect::from_min_size(pos2(rect.left() + 2.0 + x, y), vec2(width, TABS_H - 2.0));
        let resp = ui.interact(r, egui::Id::unique(("tab", side.index(), i)), Sense::click());
        if drop_hover(app, ui, r) {
            app.drop_target = Some(DropTarget::Folder(tab.loc.clone()));
        }
        let border = if i == panel_active && fill.is_some() { pal.accent } else { pal.border };
        let fill = fill.unwrap_or_else(|| {
            if i == panel_active { pal.tab_active } else if resp.hovered() { pal.hover } else { pal.tab_inactive }
        });
        ui.painter().rect(r, egui::CornerRadius { nw: 3, ne: 3, sw: 0, se: 0 }, fill, Stroke::new(1.0, border), StrokeKind::Inside);
        let painter = ui.painter().with_clip_rect(r.shrink(2.0));
        if let Some(icon) = icon {
            let image = Rect::from_min_size(pos2(r.left() + 5.0, r.center().y - 6.0), vec2(12.0, 12.0));
            paint_icons::paint(&painter, image, icon, text);
        }
        let left = r.left() + if icon.is_some() { 22.0 } else { 8.0 };
        painter.galley(pos2(left, r.center().y - galley.size().y / 2.0), galley, text);
        if resp.middle_clicked() || resp.double_clicked() {
            app.pending.push(Cmd::TabAt(side, tab.id, TabAction::Close));
        } else if resp.clicked() {
            app.pending.push(Cmd::TabAt(side, tab.id, TabAction::Activate));
        } else if resp.secondary_clicked() {
            app.open_tab_menu(side, i, resp.interact_pointer_pos().unwrap_or(r.left_bottom()));
        } else if resp.hovered() && app.popup.is_none() {
            resp.on_hover_text(tab.loc.display());
        }
    }
    rows as f32 * TABS_H
}

fn path_header(app: &mut App, ui: &mut Ui, rect: Rect, side: Side) {
    let pal = app.pal.clone();
    let preview_focus=app.quick_view && crate::quick_preview::WindowState::focused(ui.ctx());
    let active = (app.active == side) != preview_focus;
    ui.painter().rect_filled(rect, 0.0, if active { pal.header_active } else { pal.header_inactive });
    if !app.cfg.flat_interface {
        ui.painter().hline(rect.x_range(), rect.top(), Stroke::new(1.0, pal.button_border));
        ui.painter().hline(rect.x_range(), rect.bottom(), Stroke::new(1.0, pal.border));
    }
    let tab = app.tab(side);
    let mut suffix = match &tab.filter {
        FileFilter::Programs => "*.exe *.com *.bat *.cmd ...".to_string(),
        filter => filter.mask().to_owned(),
    };
    if tab.branch {
        suffix.push_str(if tab.loading.is_some() {
            "  [scanning subfolders… Esc to cancel]"
        } else if tab.branch_incomplete {
            "  [branch view incomplete]"
        } else {
            "  [branch view]"
        });
    }
    if !tab.search_text.is_empty() {
        suffix.push_str(&format!("  [search: {}]", tab.search_text));
    }
    // Left: Explorer locations for this panel.
    let tri = Rect::from_min_size(rect.min, vec2(14.0, rect.height()));
    let tri_resp = ui.interact(tri, egui::Id::unique(("hdrplaces", side.index())), Sense::click());
    let places_open = matches!(app.popup.as_ref().map(|p| p.placement), Some(PopupPlacement::Places(s)) if s == side);
    if places_open || tri_resp.hovered() {
        ui.painter().rect_filled(tri, 0.0, pal.hover.gamma_multiply(0.6));
    }
    ui.painter().text(tri.center(), Align2::CENTER_CENTER, "\u{25BC}", FontId::proportional(app.cfg.font_size - 3.5), pal.header_text);
    if places_open && tri_resp.clicked() {
        app.popup = None;
    } else if !places_open && tri_resp.on_hover_text("Explorer locations").clicked() {
        app.pending.push(Cmd::PlacesMenu(side));
    }
    let text_rect = Rect::from_min_max(pos2(tri.right(), rect.top()),
        pos2(rect.right() - if app.cfg.show_path_buttons { 40.0 } else { 2.0 }, rect.bottom()));
    if app.path_edit.as_ref().is_some_and(|e| e.side == side) {
        path_edit_field(app, ui, text_rect, side);
    } else {
        path_text(app, ui, rect, text_rect, side, suffix);
    }
    // Right: hotlist (*) and history (down arrow).
    let show_path_buttons = app.cfg.show_path_buttons;
    for (i, (label, cmd, tip)) in [("*", Cmd::Hotlist, "Directory hotlist (Ctrl+D)"), ("\u{25BC}", Cmd::HistoryMenu, "History (Alt+Down)")].into_iter().enumerate().filter(|_| show_path_buttons) {
        let r = Rect::from_min_size(pos2(rect.right() - 38.0 + i as f32 * 19.0, rect.top()), vec2(18.0, rect.height()));
        let b = ui.interact(r, egui::Id::unique(("hdrbtn", side.index(), i)), Sense::click());
        if b.hovered() {
            ui.painter().rect_filled(r, 0.0, pal.hover.gamma_multiply(0.6));
        }
        ui.painter().text(r.center(), Align2::CENTER_CENTER, label, FontId::proportional(app.cfg.font_size - 1.0), pal.header_text);
        if b.on_hover_text(tip).clicked() {
            app.active = side;
            app.pending.push(cmd);
        }
    }
}

pub(crate) struct PathClick {
    side: Side,
    tab_id: u64,
    location: Location,
    deadline: f64,
}

/// A click on a folder jumps there. The space after the text also accepts a
/// double click for the hotlist. Right clicks open the folder background menu.
fn path_text(app: &mut App, ui: &mut Ui, rect: Rect, text_rect: Rect, side: Side, suffix: String) {
    let pal = app.pal.clone();
    let fnt = font(app);
    let resp = ui.interact(text_rect, egui::Id::unique(("hdrpath", side.index())), Sense::click());
    let disp = app.tab(side).loc.display();
    let mut parts = path_parts(&disp, app.cfg.clickable_path && app.tab(side).loc.fs_path().is_some());
    parts.push((suffix, None));
    let width = |s: &str| ui.painter().layout_no_wrap(s.to_string(), fnt.clone(), pal.header_text).size().x;
    let comparison = app.tab(side).comparison_active();
    let prefix = if comparison { width("Comparison: ") } else { 0.0 };
    elide_path_parts(&mut parts, text_rect.width() - prefix, width);
    if comparison {
        parts.insert(0, ("Comparison: ".to_owned(), None));
    }
    let painter = ui.painter().with_clip_rect(text_rect);
    let secondary_pos = resp.interact_pointer_pos().filter(|_| resp.secondary_clicked());
    let primary_pos = resp.interact_pointer_pos().filter(|_| resp.clicked_by(egui::PointerButton::Primary));
    let pointer = secondary_pos.or(primary_pos).or_else(|| resp.hover_pos());
    let mut target = None;
    let mut x = text_rect.left();
    let suffix_index = parts.len() - 1;
    let mut edit_mask = false;
    let drop_at = drop_position(app, ui).filter(|at| text_rect.contains(*at));
    let current = app.tab(side).loc.clone();
    let mut drop_location = current.clone();
    for (index, (shown, jump)) in parts.into_iter().enumerate() {
        let galley = painter.layout_no_wrap(shown, fnt.clone(), pal.header_text);
        let w = galley.size().x;
        if drop_at.is_some_and(|p| p.x >= x && p.x < x + w)
            && let Some(part) = jump.as_ref()
        {
            let path = normalize_dir(std::path::Path::new(part));
            drop_location = current.fs_alias_at(&path).cloned().unwrap_or_else(|| Location::fs(path));
            let anchor = Rect::from_min_max(pos2(x, rect.top()), pos2(x + w, rect.bottom())).intersect(text_rect);
            drop_folders::arm(ui, &drop_location, anchor);
        }
        if pointer.is_some_and(|p| p.x >= x && p.x < x + w) {
            if index == suffix_index {
                edit_mask = true;
            } else if let Some(t) = jump.filter(|t| *t != disp) {
                painter.hline(x..=(x + w - 4.0), rect.bottom() - 2.0, Stroke::new(1.0, pal.header_text));
                target = Some(t);
            }
        }
        painter.galley(pos2(x, rect.center().y - galley.size().y / 2.0), galley, pal.header_text);
        x += w;
    }
    if drop_at.is_some() && writable_drop_location(&drop_location) {
        app.drop_target = Some(DropTarget::Folder(drop_location));
    }
    if let Some(at) = secondary_pos
        && let Some(current_dir) = app.tab(side).loc.fs_path()
    {
        let dir = target.as_deref().map_or_else(|| current_dir.to_path_buf(), |path| {
            let path = normalize_dir(std::path::Path::new(path));
            app.tab(side).loc.fs_alias_at(&path).and_then(Location::fs_path).map_or(path, std::path::Path::to_path_buf)
        });
        app.active = side;
        app.quick = None;
        app.pending.push(Cmd::FolderContextMenu { side, dir, at, extended: secondary_shift(ui, false) });
    }
    let blank = Rect::from_min_max(pos2(x.min(text_rect.right()), text_rect.top()), text_rect.max);
    if path_blank_click(app, &resp, side, blank, primary_pos) || !resp.clicked() || !app.main_input_available() {
        return;
    }
    app.active = side;
    app.focus = MainFocus::Panel;
    if let Some(target) = target {
        app.pending.push(Cmd::GotoPath(target));
    } else {
        start_path_edit(app, side, edit_mask);
    }
}

fn path_blank_click(app: &mut App, resp: &egui::Response, side: Side, blank: Rect, at: Option<Pos2>) -> bool {
    let at = at.filter(|p| blank.is_positive() && blank.contains(*p));
    let pending = app.path_click.take_if(|click| click.side == side);
    if (pending.is_none() && at.is_none()) || !blank.is_positive() || !app.main_input_available() {
        return false;
    }
    let tab = app.tab(side);
    let (now, interrupted) = resp.ctx.input(|i| {
        let interrupted = i.raw.events.iter().any(|event| match event {
            egui::Event::PointerButton { pos, button, pressed: true, .. } => {
                *button != egui::PointerButton::Primary || !blank.contains(*pos)
            }
            egui::Event::WindowFocused(false) | egui::Event::Key { pressed: true, .. } | egui::Event::MouseWheel { .. } => true,
            _ => false,
        });
        (i.time, interrupted)
    });
    let pending = pending.filter(|click| !interrupted && app.active == side && click.tab_id == tab.id && click.location == tab.loc);
    if let Some(at) = at {
        app.active = side;
        app.focus = MainFocus::Panel;
        // A frame can contain both clicks after the event loop was busy.
        if (resp.double_clicked() || resp.triple_clicked()) && (pending.is_some() || resp.ctx.input(|i| {
            i.raw.events.iter().filter(|event| matches!(event,
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, .. }
                    if blank.contains(*pos))).take(2).count() == 2
        })) {
            app.pending.push(Cmd::HotlistAt { side, at });
        } else {
            // Only a click in the blank area waits before opening the editor.
            let delay = resp.ctx.options(|options| options.input_options.max_double_click_delay);
            let tab = app.tab(side);
            app.path_click = Some(PathClick { side, tab_id: tab.id, location: tab.loc.clone(), deadline: now + delay });
            resp.ctx.request_repaint_after_secs(delay as f32);
        }
        return true;
    }
    if !resp.clicked()
        && let Some(click) = pending
    {
        if now < click.deadline {
            resp.ctx.request_repaint_after_secs((click.deadline - now) as f32);
            app.path_click = Some(click);
        } else {
            start_path_edit(app, side, false);
        }
    }
    false
}

pub(crate) fn start_path_edit(app: &mut App, side: Side, edit_mask: bool) {
    app.quick = None;
    let mut text = app.tab(side).loc.display();
    if edit_mask {
        text.push_str(app.tab(side).filter.mask());
    }
    app.path_edit = Some(PathEdit { side, text, edit_mask, init: true });
}

/// The pieces of a displayed path with the folder each one jumps to
/// (`c:\`, `Users\`, ...; a UNC share stays one piece). Only local folders
/// get jump targets.
fn path_parts(disp: &str, local: bool) -> Vec<(String, Option<String>)> {
    if !local {
        return vec![(disp.to_string(), None)];
    }
    let root = if disp.starts_with("\\\\") { disp.match_indices('\\').nth(3).map_or(disp.len(), |(i, _)| i + 1) } else { 0 };
    let mut acc = disp[..root].to_string();
    let mut parts = if root > 0 { vec![(acc.clone(), Some(acc.clone()))] } else { Vec::new() };
    for part in disp[root..].split_inclusive('\\') {
        acc.push_str(part);
        parts.push((part.to_string(), Some(acc.clone())));
    }
    parts
}

/// Shortens a path that doesn't fit in `max` by replacing folders after the
/// root with an ellipsis (`c:\…\ui\local\*.*`), so the current folder and
/// the file mask (the last piece) stay visible.
fn elide_path_parts(parts: &mut Vec<(String, Option<String>)>, max: f32, width: impl Fn(&str) -> f32) {
    let total = |p: &[(String, Option<String>)]| p.iter().map(|(s, _)| width(s)).sum::<f32>();
    if parts.len() > 3 && total(parts) > max {
        parts.insert(1, ("\u{2026}\\".to_string(), None));
        while parts.len() > 4 && total(parts) > max {
            parts.remove(2);
        }
    }
}

/// The path line as an edit field: Enter (or the check mark) opens the typed
/// or pasted path, Escape or a click elsewhere closes it.
fn path_edit_field(app: &mut App, ui: &mut Ui, text_rect: Rect, side: Side) {
    let pal = app.pal.clone();
    let fnt = font(app);
    let ok_rect = Rect::from_min_size(pos2(text_rect.right() - 19.0, text_rect.top()), vec2(18.0, text_rect.height()));
    let edit_rect = Rect::from_min_max(text_rect.min, pos2(ok_rect.left() - 2.0, text_rect.bottom())).shrink2(vec2(0.0, 1.0));
    let id = egui::Id::unique(("path-edit", side.index()));
    // After a failed attempt the error dialog has the keyboard first.
    let blocked = app.dialog.is_some();
    let completion = app.popup.as_ref().is_some_and(|popup| {
        matches!(popup.placement, PopupPlacement::PathCompletion(Some(target)) if target == side)
    });
    let Some(pe) = app.path_edit.as_mut() else { return };
    if !blocked {
        // Requested on two frames: egui refuses focus on the frame a dialog closes.
        let from = if pe.edit_mask {
            pe.text.rfind(['\\', '/']).map_or(0, |i| pe.text[..=i].chars().count())
        } else {
            0
        };
        crate::dialogs::focus_select_modal(ui, id, std::mem::take(&mut pe.init), from, pe.text.chars().count());
    }
    let manual = !blocked && !completion && ui.memory(|m| m.has_focus(id))
        && ui.input_mut(|input| input.consume_key(egui::Modifiers::CTRL, Key::Space));
    let events = completion.then(|| ui.input_mut(|input| std::mem::take(&mut input.events)));
    let edit = egui::TextEdit::singleline(&mut pe.text).font(fnt.clone()).margin(egui::Margin::symmetric(3, 0));
    let resp = ui.put(edit_rect, crate::text_edit::custom(edit).id(id).menu_enabled(!blocked && !completion));
    if let Some(events) = events {
        ui.input_mut(|input| input.events = events);
    }
    let ok = ui.interact(ok_rect, id.with("ok"), Sense::click()).on_hover_text("Go to this path (Enter)");
    if ok.hovered() {
        ui.painter().rect_filled(ok_rect, 0.0, pal.hover.gamma_multiply(0.6));
    }
    ui.painter().text(ok_rect.center(), Align2::CENTER_CENTER, "\u{2714}", fnt, pal.header_text);
    if blocked || completion { return; }
    let lost = resp.lost_focus() && !crate::text_edit::menu_open(ui.ctx(), id);
    // Consumed, so the same Enter doesn't also close the error dialog a bad path opens.
    let enter = lost && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter));
    if enter || ok.clicked() {
        let text = pe.text.clone();
        let suffix = if pe.edit_mask { text.strip_prefix(&app.tab(side).loc.display()) } else { None };
        let input = match suffix {
            Some("") => "*.*",
            Some(s) if s == "~" || s.starts_with("~\\") || s.starts_with("~/") => s,
            _ => &text,
        };
        if app.goto_typed_path(side, input) {
            app.path_edit = None;
        } else if let Some(pe) = app.path_edit.as_mut() {
            pe.init = true;
        }
    } else if lost {
        let (esc, tab, mouse, on_ok) = ui.input(|i| {
            let mouse = i.pointer.any_pressed() || i.pointer.any_released();
            (i.key_pressed(Key::Escape), i.key_pressed(Key::Tab), mouse, i.pointer.interact_pos().is_some_and(|p| ok_rect.contains(p)))
        });
        if esc || tab || (mouse && !on_ok) {
            app.path_edit = None;
        } else if !on_ok {
            // Focus taken by a closing dialog or another window: keep editing.
            pe.init = true;
        }
    } else if manual || resp.changed() {
        app.complete_directory(ui.ctx(), Some(side), !manual);
    }
}

/// Column widths: [name, ext, size, date, attr]. With the extension shown
/// as part of the name (TC's default look) the Ext column stays empty.
fn columns(app: &App, width: f32, side: Side) -> [f32; 5] {
    let [ext, size, date, mut attr] = app.cfg.columns;
    if app.tab(side).loc.remote().is_some() {
        // Unix permissions ("rwxr-xr-x") need more room than Windows attributes.
        attr = attr.max(app.cfg.font_size * 6.2);
    }
    let name = (width - ext - size - date - attr).max(60.0);
    [name, ext, size, date, attr]
}

fn header_sort_command(ui: &Ui, column: SortColumn) -> Cmd {
    let modifiers = ui.input(|input| input.raw.events.iter().rev().find_map(|event| match event {
        egui::Event::PointerButton { button: egui::PointerButton::Primary, pressed: false, modifiers, .. } => Some(*modifiers),
        _ => None,
    }).unwrap_or(input.modifiers));
    if modifiers.ctrl || modifiers.shift {
        Cmd::SortSecondary { column, remove_if_present: modifiers.shift }
    } else {
        Cmd::SortBy(column)
    }
}

fn column_header(app: &mut App, ui: &mut Ui, rect: Rect, side: Side, list_width: f32) {
    let pal = app.pal.clone();
    if app.tab(side).view == ViewMode::Comments {
        let name_width = comments_name_width(list_width);
        let (name, comments) = rect.split_left_right_at_x(rect.left() + name_width);
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(rect, 0.0, pal.col_header_bg);
        painter.vline(name.right() - 0.5, rect.y_range(), Stroke::new(1.0, pal.col_sep));
        painter.hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, pal.border));
        for (index, (area, title)) in [(name, "Name"), (comments, "Comment")].into_iter().enumerate() {
            painter.with_clip_rect(area).text(area.left_center() + vec2(4.0, 0.0), Align2::LEFT_CENTER, title, font(app), pal.text);
            let response = ui.interact(area, egui::Id::unique(("comments-header", side.index(), index)), Sense::click());
            if response.secondary_clicked() {
                app.open_view_mode_menu(side, response.interact_pointer_pos().unwrap_or(area.center()));
            } else if index == 0 && response.clicked() {
                app.active = side;
                app.pending.push(header_sort_command(ui, SortColumn::Name));
            }
        }
        return;
    }
    let full = app.tab(side).view == ViewMode::Full;
    let headers = [
        (SortColumn::Name, "Name"),
        (SortColumn::Ext, "Ext"),
        (SortColumn::Size, "Size"),
        (SortColumn::Date, "Date"),
        (SortColumn::Attr, "Attr"),
    ];
    let (widths, count) = if full {
        (columns(app, list_width, side), headers.len())
    } else {
        let width = rect.width() / 4.0;
        ([width, width, width, width, 0.0], 4)
    };
    let sort = app.tab(side).sort;
    let fnt = font(app);
    let arrow_size = fnt.size.min(rect.height() - 4.0);
    // Columns that don't fit a narrow panel are cut off at its edge.
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, 0.0, pal.col_header_bg);
    let mut x = rect.left();
    for (i, ((column, title), width)) in headers.into_iter().zip(widths).take(count).enumerate() {
        let r = Rect::from_min_size(pos2(x, rect.top()), vec2(width, rect.height()));
        let hit_rect = if full { r.shrink2(vec2(3.0, 0.0)) } else { r };
        let resp = ui.interact(hit_rect.intersect(rect), egui::Id::unique(("colhdr", side.index(), i)), Sense::click());
        let key = if sort.column == column { Some(sort) } else { app.tab(side).secondary.iter().find(|key| key.column == column).copied() };
        let sorted = key.is_some();
        if sorted {
            painter.rect_filled(r, 0.0, pal.col_header_sorted);
        } else if resp.hovered() {
            painter.rect_filled(r, 0.0, pal.hover);
        }
        let content = painter.with_clip_rect(r.intersect(rect));
        let label = content.layout_no_wrap(title.to_owned(), fnt.clone(), pal.text);
        let arrow_space = if sorted { arrow_size + 2.0 } else { 0.0 };
        let left = r.left() + 4.0 + arrow_space;
        let right = r.right() - 4.0 - label.size().x;
        let tx = match (full && column == SortColumn::Size, sorted) {
            (true, true) => right.max(left),
            (true, false) => right,
            _ => left,
        };
        if let Some(key) = key {
            let descending = column.descending() != key.reverse;
            let center = pos2(tx - arrow_space + arrow_size * 0.5, r.center().y);
            let arrow_rect = Rect::from_center_size(center, vec2(arrow_size, arrow_size));
            paint_icons::paint(&content, arrow_rect, Icon::SortArrow { descending }, pal.text);
        }
        let label_pos = Align2::LEFT_CENTER.anchor_size(pos2(tx, r.center().y), label.size()).min;
        content.galley(label_pos, label, pal.text);
        painter.vline(r.right() - 0.5, r.y_range(), Stroke::new(1.0, pal.col_sep));
        if resp.secondary_clicked() {
            app.open_view_mode_menu(side, resp.interact_pointer_pos().unwrap_or(r.center()));
        } else if resp.clicked() {
            app.active = side;
            app.pending.push(header_sort_command(ui, column));
        }
        // Full view can resize the metadata columns.
        if full && i > 0 {
            let handle = Rect::from_center_size(pos2(r.left(), r.center().y), vec2(6.0, r.height()));
            let h = ui.interact(handle, egui::Id::unique(("colsize", side.index(), i)), Sense::drag());
            if h.hovered() || h.dragged() {
                ui.ctx().set_cursor_icon(CursorIcon::ResizeColumn);
            }
            if h.dragged() {
                let d = h.drag_delta().x;
                // Moving the boundary right grows the left column and shrinks this one.
                let ci = i - 1;
                if ci == 0 {
                    app.cfg.columns[0] = (app.cfg.columns[0] - d).clamp(20.0, 400.0);
                } else {
                    app.cfg.columns[ci - 1] = (app.cfg.columns[ci - 1] + d).clamp(20.0, 400.0);
                    app.cfg.columns[ci] = (app.cfg.columns[ci] - d).clamp(20.0, 400.0);
                }
            }
        }
        x += width;
    }
    ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, pal.border));
}

fn comments_name_width(width: f32) -> f32 {
    (width * 0.4).min(360.0)
}

fn entry_text_color(app: &mut App, ui: &Ui, loc: &Location, entry: &FileEntry, pal: &crate::theme::Palette, cursor: bool) -> Color32 {
    if entry.selected.get() { return pal.marked; }
    if app.cfg.file_colors_enabled && let Some(color) = crate::file_colors::color(&app.cfg.file_colors, pal.dark, |filter|
        app.rule_cache.matches(filter, entry, || loc.child_path(entry), ui.ctx()))
    {
        let background = if cursor { pal.cursor_fill } else { pal.list_bg };
        return crate::file_colors::readable(color, background, pal.text);
    }
    if entry.is_hidden() { pal.text_dim } else { pal.text }
}

fn entry_name(e: &FileEntry, dir_brackets: bool) -> String {
    let name = e.name_shown();
    if e.is_dir && dir_brackets { format!("[{name}]") } else { name.to_string() }
}

fn entry_name_parts(e: &FileEntry, dir_brackets: bool, aligned: bool) -> (std::borrow::Cow<'_, str>, &str) {
    if e.is_dir && dir_brackets {
        return (entry_name(e, dir_brackets).into(), "");
    }
    if aligned {
        let (stem, extension) = format::split_ext(e.name_shown(), e.is_dir);
        if !extension.is_empty() {
            return (stem.into(), extension);
        }
    }
    (e.name_shown().into(), "")
}

fn entry_size_text(entry: &FileEntry, formats: &crate::panel_format::Settings) -> String {
    if entry.is_link() && entry.mode.is_some_and(|mode| mode & 0xf000 == 0xa000) { "<LNK>".into() }
    else { entry.size_text(|n| formats.size(n, false)) }
}

#[derive(Clone, Copy)]
struct BriefColumnWidth {
    key: egui::Id,
    name: f32,
    extension: f32,
    measured: usize,
}

impl BriefColumnWidth {
    fn fit(self, available: f32) -> (f32, f32) {
        // Even a very long suffix must leave room for the name.
        let extension = self.extension.min(((available - FILE_NAME_INSET) * 0.5).max(0.0));
        let width = (self.name + extension).max(BRIEF_MIN_COLUMN_W).min(available.max(1.0));
        (width, extension)
    }
}

fn truncated_single_line(text: String, font: &FontId, width: f32) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::simple_singleline(text, font.clone(), Color32::PLACEHOLDER);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width);
    job
}

fn brief_column_width(app: &App, ui: &Ui, side: Side, font: &FontId, available: f32) -> (f32, f32) {
    let aligned = app.cfg.panel_formats.separate_extension;
    if !aligned && available <= BRIEF_MIN_COLUMN_W {
        return (available.max(1.0), 0.0);
    }
    let tab = app.tab(side);
    let dir_brackets = app.cfg.dir_brackets;
    let id = ui.scope_id().with(("brief-column-width", side.index()));
    let key = id.with((tab.id, tab.loaded_at, &app.cfg.font_family, font.size.to_bits(), ui.pixels_per_point().to_bits(), dir_brackets, aligned));
    let mut widths = ui.data_mut(|d| d.get_temp::<BriefColumnWidth>(id))
        .filter(|cached| cached.key == key)
        .unwrap_or(BriefColumnWidth { key, name: 0.0, extension: 0.0, measured: 0 });
    let rows = tab.all_entries();
    if widths.measured >= rows.len() { return widths.fit(available); }
    // The longest stem and the widest extension can belong to different files.
    // Avoid extra full-window paints for lists that fit in a single short pass.
    let incremental = rows.len() >= crate::vfs::LARGE_LIST;
    let start = std::time::Instant::now();
    ui.fonts_mut(|fonts| {
        // A galley holds shaped glyphs and meshes. Only lay out visible rows
        // in large folders, and cache character advances for the width pass.
        let large = rows.len() > 512;
        let mut ascii = [None; 128];
        let mut other = std::collections::HashMap::new();
        let mut measure = |text: &str| {
            if !large {
                return fonts.layout_job(truncated_single_line(text.to_owned(), font, f32::INFINITY)).size().x.ceil();
            }
            let width = text.chars().map(|c| {
                if c.is_ascii() {
                    *ascii[c as usize].get_or_insert_with(|| fonts.glyph_width(font, c))
                } else {
                    *other.entry(c).or_insert_with(|| fonts.glyph_width(font, c))
                }
            }).sum::<f32>();
            width.ceil() + 1.0
        };
        for entry in &rows.as_slice()[widths.measured..] {
            let (name, extension) = entry_name_parts(entry, dir_brackets && !large, aligned);
            let brackets = if large && dir_brackets && entry.is_dir { measure("[]") } else { 0.0 };
            widths.name = widths.name.max(measure(&name) + brackets + FILE_NAME_INSET + FILE_NAME_PAD);
            if !extension.is_empty() {
                widths.extension = widths.extension.max(measure(extension) + 2.0 * FILE_NAME_PAD);
            }
            widths.measured += 1;
            if incremental && widths.measured % 128 == 0 && start.elapsed() >= std::time::Duration::from_millis(1) { break; }
        }
    });
    if widths.measured < rows.len() { ui.ctx().request_repaint(); }
    ui.data_mut(|d| d.insert_temp(id, widths));
    widths.fit(available)
}

fn draw_icon(app: &mut App, ui: &Ui, r: Rect, e: &FileEntry, full: Option<std::path::PathBuf>, loc: &Location) {
    if e.is_parent {
        paint_icons::paint(ui.painter(), r, Icon::ParentDir, app.pal.text);
        return;
    }
    if !app.cfg.show_file_icons { return; }
    let plugin_icon = match loc {
        Location::Wfx { module, dir, .. } => app.wfx.icon(module, dir, e, ui.ctx()),
        Location::Network(None) => e.navigation().and_then(|target| match target {
            Location::Wfx { module, .. } => app.icons.for_resource(module, 0, 16),
            _ => None,
        }),
        _ => None,
    };
    if matches!(loc, Location::Network(None)) && plugin_icon.is_none() {
        paint_icons::paint(ui.painter(), r, Icon::Network, app.pal.text);
        return;
    }
    if let Some(letter) = e.navigation().and_then(Location::drive_letter) {
        paint_drive_icon(&mut app.icons, ui.painter(), letter, r, app.pal.text);
        return;
    }
    let custom = (!e.is_dir).then(|| crate::associations::icon(&app.cfg.associations, e, |filter|
        app.rule_cache.matches(filter, e, || full.clone(), ui.ctx()))).flatten()
        .and_then(|path| app.icons.for_resource(std::path::Path::new(path), 0, 16));
    match plugin_icon.or(custom).or_else(|| app.icons.for_entry(e, full)) {
        Some(tex) => {
            let tint = if e.is_hidden() { Color32::from_white_alpha(140) } else { Color32::WHITE };
            ui.painter().image(tex, r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), tint);
        }
        None => paint_icons::paint(ui.painter(), r, if e.is_dir { Icon::Folder } else { Icon::File }, app.pal.text),
    }
    if app.cfg.show_overlay_icons && (e.wsl_link.is_some()
        || matches!(loc, Location::Wfx { .. }) && e.is_link() && plugin_icon.is_none()) {
        paint_icons::paint(ui.painter(), r, Icon::LinkBadge, app.pal.text);
    }
}

fn draw_entry_badge(app: &App, painter: &egui::Painter, icon: Rect, entry: &FileEntry, side: Side) {
    let badge = if app.counting_folder(side, entry) {
        Icon::FolderSizeBadge
    } else if app.cfg.show_file_icons && !entry.is_dir && entry.attrs & format::ATTR_SYSTEM != 0 {
        Icon::SystemFileBadge
    } else {
        return;
    };
    let size = icon.width().min(icon.height()).min(24.0);
    let rect = Rect::from_min_size(icon.right_top() - vec2(size, 0.0), egui::Vec2::splat(size));
    paint_icons::paint(painter, rect, badge, Color32::WHITE);
}

#[derive(Clone, Copy)]
pub(crate) struct MouseRename {
    side: Side,
    tab_id: u64,
    loaded_at: std::time::Instant,
    index: usize,
    deadline: Option<f64>,
}

fn mouse_rename(app: &mut App, ui: &Ui, resp: &egui::Response, side: Side, name: Option<Rect>, press: Option<Pos2>) {
    let press_on_name = press.is_some_and(|p| name.is_some_and(|r| r.contains(p)));
    if !press_on_name && !app.mouse_rename.is_some_and(|click| click.side == side) {
        return;
    }
    let tab = app.tab(side);
    let target = (tab.id, tab.loaded_at, tab.cursor);
    let valid_target = name.is_some()
        && app.active == side
        && app.main_input_available()
        && app.pending.is_empty()
        && app.drag.is_none()
        && app.right_sel.is_none()
        && tab.loading.is_none()
        && tab.cursor_entry().is_some_and(|e| !e.is_parent && e.full_path.is_none());
    if !valid_target {
        app.mouse_rename = None;
        return;
    }
    if press_on_name {
        app.mouse_rename = Some(MouseRename { side, tab_id: target.0, loaded_at: target.1, index: target.2, deadline: None });
    }
    let Some(mut click) = app.mouse_rename.take().filter(|click| (click.tab_id, click.loaded_at, click.index) == target) else { return };
    let now = ui.input(|i| i.time);
    if let Some(deadline) = click.deadline {
        if !ui.input(|i| i.pointer.hover_pos().is_some_and(|p| name.is_some_and(|r| r.contains(p)))) {
            return;
        }
        if now >= deadline {
            app.start_mouse_rename();
            ui.ctx().request_repaint();
            return;
        }
    } else if ui.input(|i| !i.pointer.primary_down()) {
        if !resp.clicked_by(egui::PointerButton::Primary) || resp.double_clicked()
            || !resp.interact_pointer_pos().is_some_and(|p| name.is_some_and(|r| r.contains(p)))
        {
            return;
        }
        // Give a second click time to open the entry before showing the editor.
        let delay = ui.ctx().options(|options| options.input_options.max_double_click_delay);
        click.deadline = Some(now + delay);
    }
    if let Some(deadline) = click.deadline {
        ui.ctx().request_repaint_after_secs((deadline - now) as f32);
    }
    app.mouse_rename = Some(click);
}

fn file_list(app: &mut App, ui: &mut Ui, body: Rect, side: Side) {
    app.poll_field_sort(side);
    let header = Rect::from_min_size(body.min, vec2(body.width(), if app.cfg.show_column_headers { COLHDR_H } else { 0.0 }));
    let rect = Rect::from_min_max(header.left_bottom(), body.max);
    app.list_rects[side.index()] = rect;
    let pal = app.pal.clone();
    let rh = file_row_height(app);
    let view = app.tab(side).view;
    if view == ViewMode::Comments {
        let tab = app.tab_mut(side);
        if let Some(dir) = tab.loc.fs_path().filter(|_| !tab.branch) {
            crate::comments::View::update(&mut tab.comments, ui.ctx(), dir, tab.loaded_at);
        } else {
            tab.comments = None;
        }
    }
    let wfx_view=match &app.tab(side).loc {
        Location::Wfx{module,..} if view==ViewMode::Full =>app.wfx.info(module).and_then(|info|info.view),
        _=>None,
    };
    let custom = match view {
        _ if wfx_view.is_some()=>Some(usize::MAX),
        ViewMode::Custom(index) if index < app.cfg.column_sets.len() => Some(index),
        _ => None,
    };
    let n = app.tab(side).entries.len();
    let fnt = font(app);
    let cells_in = |span: f32, cell: f32| (span / cell).floor().max(1.0) as usize;
    // Brief view lays entries out in columns of `rows` entries.
    let (col_w, brief_ext_w, ncols_vis) = if view == ViewMode::Brief {
        let (width, extension) = brief_column_width(app, ui, side, &fnt, rect.width());
        (width, extension, cells_in(rect.width(), width))
    } else {
        (0.0, 0.0, 1)
    };
    // Test the full area first so a scrollbar cannot create its own overflow.
    let mut rows = cells_in(rect.height(), rh);
    let (preview, cell) = if view == ViewMode::Thumbs {
        if ui.is_enabled() && ui.rect_contains_pointer(rect) && app.main_input_available() {
            thumbnail_wheel(app, ui, side, rh);
        }
        thumbnail_layout(&app.cfg.thumbnails, rect.size(), rh)
    } else {
        (egui::Vec2::ZERO, rect.size().max(egui::Vec2::splat(1.0)))
    };
    let trows = cells_in(rect.height(), cell.y);
    let mut tcols = cells_in(rect.width(), cell.x);
    let vscroll = match view {
        ViewMode::Full | ViewMode::Custom(_) | ViewMode::Tree | ViewMode::Comments => n > rows,
        ViewMode::Thumbs => n.div_ceil(tcols) > trows,
        ViewMode::Brief => false,
    };
    let available = rect.width() - if vscroll { SCROLL_W } else { 0.0 };
    let custom_scroll = custom.is_some_and(|index| {
        let set = wfx_view.as_deref().unwrap_or_else(||&app.cfg.column_sets[index]);
        set.scroll && set.width(available).1.ceil() > available.ceil()
    });
    let hscroll = custom_scroll || view == ViewMode::Brief && n.div_ceil(rows) > ncols_vis;
    let mut list_rect = rect;
    if hscroll {
        list_rect.max.y = (rect.bottom() - SCROLL_W).max(rect.top());
        rows = cells_in(list_rect.height(), rh);
    }
    let vscroll = vscroll || view.detailed() && n > rows;
    if vscroll {
        list_rect.max.x = (rect.right() - SCROLL_W).max(rect.left());
        tcols = cells_in(list_rect.width(), cell.x);
    }
    let custom_scroll_id = egui::Id::unique(("custom-column-scroll", app.tab(side).id, custom));
    let (custom_name_width, custom_width, offset) = if let Some(index) = custom {
        let set = wfx_view.as_deref().unwrap_or_else(||&app.cfg.column_sets[index]);
        let (name_width, width) = set.width(list_rect.width());
        let max_offset = if custom_scroll { (width.ceil() - list_rect.width().ceil()).max(0.0) as usize } else { 0 };
        let offset = ui.data_mut(|data| data.get_temp::<usize>(custom_scroll_id)).unwrap_or(0).min(max_offset);
        let sort = app.tab(side).sort;
        if app.cfg.show_column_headers
            && let Some((column, menu, point)) = set.header(ui, &pal, header.with_max_x(list_rect.right()), header.left() - offset as f32, name_width, side, &fnt, sort,app.tab(side).plugin_sort.as_ref().map(|s|(s.column,s.descending)))
        {
            if menu {
                app.open_view_mode_menu(side, point);
            } else if let Some(field)=set.reference(column) {
                app.active=side;
                app.sort_field(side,column,field,3);
            } else if let Some(column)=set.sort_column(column){
                app.active = side;
                app.pending.push(header_sort_command(ui, column));
            }
        }
        (name_width, width, offset)
    } else {
        if app.cfg.show_column_headers { column_header(app, ui, header, side, list_rect.width()); }
        (0.0, 0.0, 0)
    };
    let max_top = match view {
        ViewMode::Full | ViewMode::Custom(_) | ViewMode::Tree | ViewMode::Comments => n.saturating_sub(rows),
        ViewMode::Brief => n.div_ceil(rows).saturating_sub(ncols_vis) * rows,
        ViewMode::Thumbs => n.div_ceil(tcols).saturating_sub(trows) * tcols,
    };
    {
        let tab = app.tab_mut(side);
        let (page_rows, grid_cols) = if view == ViewMode::Thumbs { (trows, tcols) } else { (rows, ncols_vis) };
        if matches!(view, ViewMode::Brief | ViewMode::Thumbs) {
            if tab.page_rows != page_rows || tab.grid_cols != grid_cols {
                tab.follow_cursor |= (tab.top..tab.top + tab.page_rows * tab.grid_cols).contains(&tab.cursor);
            }
            let unit = if view == ViewMode::Brief { rows } else { tcols };
            tab.top = tab.top / unit * unit;
        }
        tab.page_rows = page_rows;
        tab.grid_cols = grid_cols;
        if tab.follow_cursor {
            tab.wheel_remainder = 0.0;
            match view {
                ViewMode::Full | ViewMode::Custom(_) | ViewMode::Tree | ViewMode::Comments => {
                    if tab.cursor < tab.top {
                        tab.top = tab.cursor;
                    } else if tab.cursor >= tab.top + rows {
                        tab.top = tab.cursor + 1 - rows;
                    }
                }
                ViewMode::Brief => {
                    let col = tab.cursor / rows;
                    let first = tab.top / rows;
                    if col < first {
                        tab.top = col * rows;
                    } else if col >= first + ncols_vis {
                        tab.top = (col + 1 - ncols_vis) * rows;
                    }
                }
                ViewMode::Thumbs => {
                    let row = tab.cursor / tcols;
                    let first = tab.top / tcols;
                    if row < first {
                        tab.top = row * tcols;
                    } else if row >= first + trows {
                        tab.top = (row + 1 - trows) * tcols;
                    }
                }
            }
            tab.follow_cursor = false;
        }
        tab.top = tab.top.min(max_top);
    }

    let resp = ui.interact(list_rect, egui::Id::unique(("list", side.index())), Sense::click_and_drag());
    // A notch advances one column in Brief, one grid row in Thumbs, or three text rows.
    if max_top > 0 && ui.is_enabled() && ui.rect_contains_pointer(rect) {
        let (unit, page, notch) = match view {
            ViewMode::Brief => (rows, ncols_vis, 1.0),
            ViewMode::Thumbs => (tcols, trows, 1.0),
            _ => (1, rows, 3.0),
        };
        let dy = f64::from(wheel_delta(ui, rh, page, notch));
        if dy != 0.0 && app.main_input_available() {
            let tab = app.tab_mut(side);
            if dy.signum() != tab.wheel_remainder.signum() {
                tab.wheel_remainder = 0.0;
            }
            let movement = tab.wheel_remainder + dy;
            let step = (movement.abs() as usize).saturating_mul(unit);
            tab.top = if dy > 0.0 { tab.top.saturating_sub(step) } else { tab.top.saturating_add(step).min(max_top) };
            tab.wheel_remainder = if (dy > 0.0 && tab.top == 0) || (dy < 0.0 && tab.top == max_top) {
                0.0
            } else {
                movement.fract()
            };
        }
    }

    let index_at = |p: Pos2, top: usize| -> Option<usize> {
        if !list_rect.contains(p) {
            return None;
        }
        let row = ((p.y - list_rect.top()) / rh).floor() as usize;
        let i = match view {
            ViewMode::Full | ViewMode::Custom(_) | ViewMode::Tree | ViewMode::Comments => top + row,
            ViewMode::Brief => {
                let col = ((p.x - list_rect.left()) / col_w).floor() as usize;
                if row >= rows || col >= ncols_vis {
                    return None;
                }
                top + col * rows + row
            }
            ViewMode::Thumbs => {
                let col = ((p.x - list_rect.left()) / cell.x).floor() as usize;
                let row = ((p.y - list_rect.top()) / cell.y).floor() as usize;
                if col >= tcols {
                    return None;
                }
                top + row * tcols + col
            }
        };
        (i < n).then_some(i)
    };

    if app.cfg.right_button_select {
        right_button_select(app, ui, side, list_rect, &index_at, max_top);
    }
    let primary = egui::PointerButton::Primary;
    // egui reports a click instead of a held button if both events arrived in one frame.
    let primary_press = if resp.is_pointer_button_down_on() || resp.clicked_by(primary) {
        ui.input(|input| {
            input.events.iter().rev().find_map(|event| match event {
                egui::Event::PointerButton { pos, button, pressed: true, modifiers }
                    if *button == primary && resp.interact_rect.contains(*pos) => Some((*pos, *modifiers)),
                _ => None,
            })
        })
    } else {
        None
    };
    let press_on_current = primary_press.filter(|_| !app.cfg.single_click_open).and_then(|(pos, mods)| {
        let tab = app.tab(side);
        (mods.is_none() && side == app.active && app.focus == MainFocus::Panel && app.main_input_available()
            && index_at(pos, tab.top) == Some(tab.cursor) && ui.input(|i| i.focused)).then_some(pos)
    });
    let double_click = resp.double_clicked();
    let secondary_click = resp.secondary_clicked();
    if primary_press.is_some() || secondary_click || double_click || resp.drag_started() {
        app.close_quick();
        app.active = side;
        app.focus = MainFocus::Panel;
        if app.rename.as_ref().is_some_and(|r| r.side == side) {
            app.finish_rename(false);
        }
    }
    let top = app.tab(side).top;
    let n = app.tab(side).entries.len();
    let hit_at = |p| index_at(p, top).filter(|&i| i < n);
    if let Some((pos, mods)) = primary_press
        && let Some(i) = hit_at(pos)
    {
        let tab = app.tab_mut(side);
        if mods.ctrl {
            tab.toggle(i);
            tab.anchor = Some(i);
        } else if mods.shift {
            let a = tab.anchor.unwrap_or(tab.cursor);
            tab.select_range(a, i, true);
        } else {
            tab.anchor = Some(i);
        }
        tab.cursor = i;
    }
    if let Some(p) = resp.interact_pointer_pos() {
        let hit = hit_at(p);
        let open = if app.cfg.single_click_open {
            resp.clicked_by(primary) && ui.input(|input| input.modifiers.is_none())
        } else {
            double_click
        };
        if open && hit == Some(app.tab(side).cursor) {
            app.pending.push(Cmd::Open);
        }
        if secondary_click && !app.cfg.right_button_select {
            if let Some(i) = hit {
                app.tab_mut(side).cursor = i;
            }
            let background = hit.is_none_or(|i| app.tab(side).entries[i].is_parent);
            app.pending.push(Cmd::PointerContextMenu { at: p, background, extended: secondary_shift(ui, false) });
        }
        // In the right button mode only the left button drags files.
        let secondary = egui::PointerButton::Secondary;
        let right_drag = resp.drag_started_by(secondary)
            && (!app.cfg.right_button_select || app.right_sel.as_ref().is_some_and(|select| select.side == side && select.extended));
        if resp.drag_started_by(primary) || right_drag {
            // The entry where the button went down, not where the pointer
            // is once it has moved far enough to count as a drag.
            let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(p);
            if let Some(i) = hit_at(origin) {
                let tab = app.tab(side);
                let e = &tab.entries[i];
                if !e.is_parent {
                    let names = if e.selected.get() {
                        tab.entries.iter().filter(|e| e.selected.get()).map(|e| e.name.clone()).collect()
                    } else {
                        vec![e.name.clone()]
                    };
                    let file = if !e.is_dir {
                        Some(i)
                    } else if e.selected.get() {
                        tab.entries.iter().position(|entry| entry.selected.get() && !entry.is_dir && !entry.is_parent)
                    } else {
                        None
                    }.and_then(|index| app.source_at(side, index));
                    if right_drag { app.right_sel = None; }
                    app.drag = Some(DragState { side, names, file, start: origin, active: p.distance(origin) > DRAG_DISTANCE,
                        button: if right_drag { secondary } else { primary }, paths: Vec::new() });
                    ui.ctx().request_repaint();
                }
            }
        }
    }

    let drop_row = drop_position(app, ui).and_then(hit_at).filter(|&index| {
        let tab = app.tab(side);
        let entry = &tab.entries[index];
        if app.drag.as_ref().is_some_and(|drag| drag.side == side && drag.names.contains(&entry.name)) {
            return false;
        }
        if let Some(target) = entry_drop_location(&tab.loc, entry) {
            app.drop_target = Some(DropTarget::Folder(target));
            return true;
        }
        if entry.is_parent {
            // A navigation-only parent must not fall through to the current directory.
            app.drop_target = Some(DropTarget::Unavailable);
        }
        false
    });
    let alternate = app.view_profile(app.tab(side)).and_then(|mode| mode.colors(pal.dark).alternate)
        .map(crate::view_modes::color);
    // Rows.
    let painter = ui.painter().with_clip_rect(list_rect);
    let outline_drop = |rect: Rect| painter.rect_stroke(rect.shrink(1.0), 0.0, Stroke::new(1.0, pal.accent), StrokeKind::Inside);
    // While its separate tree has the keyboard, the list shows no cursor.
    let active_panel = app.active == side && app.focus == MainFocus::Panel;
    let renaming = app.rename.as_ref().filter(|rename| rename.side == side).and_then(|rename| {
        let tab = app.tab(side);
        if rename.tab_id != tab.id || rename.location != tab.loc { return None; }
        tab.index_of(&rename.original)
    });
    let cols = columns(app, list_rect.width(), side);
    let extension_width = match view {
        ViewMode::Brief => brief_ext_w,
        ViewMode::Full if custom.is_none() && app.cfg.panel_formats.separate_extension => cols[1],
        _ => 0.0,
    };
    let loc = app.tab(side).loc.clone();
    let visible_count = match view {
        ViewMode::Full | ViewMode::Custom(_) | ViewMode::Tree | ViewMode::Comments => rows + 1,
        ViewMode::Brief => rows * ncols_vis,
        ViewMode::Thumbs => tcols * (trows + 1),
    };
    let brief_cell_rect = |rel: usize| {
        let origin = list_rect.min + vec2((rel / rows) as f32 * col_w, (rel % rows) as f32 * rh);
        Rect::from_min_size(origin, vec2(col_w, rh))
    };
    let thumb_cell_rect = |rel: usize| {
        let origin = list_rect.min + vec2((rel % tcols) as f32 * cell.x, (rel / tcols) as f32 * cell.y);
        Rect::from_min_size(origin, cell)
    };
    let cursor = app.tab(side).cursor;
    let short_names = !app.cfg.show_long_names && loc.fs_path().is_some() && !app.is_slow(&loc);
    app.cursor_rects[side.index()] = None;
    let mut active_name = None;
    for i in top..(top + visible_count).min(n) {
        let mut e = app.tab(side).entries[i].clone();
        if short_names && !e.is_parent && e.display.is_none() && let Some(path) = loc.child_path(&e) {
            if app.short_names.len() >= 8192 { app.short_names.clear(); }
            let short = app.short_names.entry(path).or_insert_with_key(|path| {
                let short = crate::params::short_path(&path.to_string_lossy());
                let name = std::path::Path::new(&short).file_name()?.to_str()?;
                let (stem, extension) = format::split_ext(name, e.is_dir);
                (name.is_ascii() && stem.len() <= 8 && extension.len() <= 3 && !name.contains(' ')).then(|| name.to_owned())
            });
            if let Some(short) = short.as_ref() {
                e.display = Some(if app.cfg.lowercase_short_names { short.to_ascii_lowercase() } else { short.clone() });
            }
        }
        let is_current = i == cursor && active_panel;
        if view == ViewMode::Thumbs {
            let r = thumb_cell_rect(i - top);
            if i == cursor {
                app.cursor_rects[side.index()] = Some(r.intersect(list_rect));
            }
            if !is_current && i % 2 == 1 && let Some(color) = alternate {
                painter.rect_filled(r, 0.0, color);
            }
            let name = draw_thumb_cell(app, ui, &painter, r, preview, &e, &loc, is_current, renaming == Some(i), side);
            if drop_row == Some(i) {
                outline_drop(r);
            }
            if is_current {
                active_name = name;
            }
            continue;
        }
        let (row_rect, mut name_w) = match view {
            ViewMode::Full | ViewMode::Custom(_) | ViewMode::Tree | ViewMode::Comments => {
                let y = list_rect.top() + (i - top) as f32 * rh;
                let name_width = if view == ViewMode::Comments {
                    comments_name_width(list_rect.width())
                } else if custom.is_some() { custom_name_width } else { cols[0] + cols[1] };
                (Rect::from_min_size(pos2(list_rect.left(), y), vec2(list_rect.width(), rh)), name_width)
            }
            ViewMode::Brief => (brief_cell_rect(i - top), col_w),
            ViewMode::Thumbs => unreachable!("drawn above"),
        };
        if i == cursor {
            app.cursor_rects[side.index()] = Some(row_rect.intersect(list_rect));
        }
        if is_current {
            painter.rect_filled(row_rect.shrink2(vec2(1.0, 0.0)), 0.0, pal.cursor_fill);
            painter.rect_stroke(row_rect.shrink2(vec2(1.0, 0.0)), 0.0, Stroke::new(1.0, pal.cursor_border), StrokeKind::Inside);
        } else if i % 2 == 1 && let Some(color) = alternate {
            painter.rect_filled(row_rect, 0.0, color);
        }
        if drop_row == Some(i) {
            outline_drop(row_rect);
        }
        let color = entry_text_color(app, ui, &loc, &e, &pal, is_current);
        let name_left = row_rect.left() - offset as f32;
        let icon_r = Rect::from_min_size(pos2(name_left + FILE_ICON_INSET, row_rect.center().y - FILE_ICON_W / 2.0), vec2(FILE_ICON_W, FILE_ICON_W));
        if icon_r.intersects(list_rect) {
            draw_icon(app, ui, icon_r, &e, loc.child_path(&e), &loc);
            draw_entry_badge(app, &painter, icon_r, &e, side);
        }
        if view.detailed() && custom.is_none() {
            let formats = &app.cfg.panel_formats;
            let mut x = list_rect.left() + cols[0] + cols[1];
            let size = painter.layout_no_wrap(entry_size_text(&e, formats), fnt.clone(), color);
            let pos = pos2(x + cols[2] - 4.0 - size.size().x, row_rect.center().y - size.size().y / 2.0);
            // Folders have no extension. Let long totals use that space without overlapping the name.
            if e.dir_size.is_some() {
                name_w = name_w.min((pos.x - list_rect.left() - 4.0).max(cols[0]));
            }
            let size_clip = row_rect.with_min_x(list_rect.left() + name_w).with_max_x(x + cols[2]).intersect(list_rect);
            painter.with_clip_rect(size_clip).galley(pos, size, color);
            x += cols[2];
            if let Some(t) = e.modified {
                painter.with_clip_rect(Rect::from_min_size(pos2(x, row_rect.top()), vec2(cols[3], rh))).text(pos2(x + 4.0, row_rect.center().y), Align2::LEFT_CENTER, formats.date(t), fnt.clone(), color);
            }
            x += cols[3];
            painter.text(pos2(x + 4.0, row_rect.center().y), Align2::LEFT_CENTER, e.attr_text(), fnt.clone(), color);
        }
        if renaming == Some(i) {
            continue;
        }
        let name_x = name_left + FILE_NAME_INSET;
        let (name, extension) = entry_name_parts(&e, app.cfg.dir_brackets, extension_width > 0.0);
        let name = name.into_owned();
        let label_rect = Rect::from_min_max(pos2(name_x, row_rect.top()), pos2(name_left + name_w - FILE_NAME_PAD, row_rect.bottom())).intersect(list_rect);
        let mut name_rect = label_rect;
        let mut extension_elided = false;
        if !extension.is_empty() {
            let ext_left = name_left + name_w - extension_width;
            name_rect.max.x = name_rect.right().min(ext_left - FILE_NAME_PAD);
            let clip = label_rect.with_min_x(ext_left + FILE_NAME_PAD);
            if clip.is_positive() {
                let ext = painter.layout_job(truncated_single_line(extension.to_owned(), &fnt, clip.width()));
                extension_elided = ext.elided;
                painter.with_clip_rect(clip).galley(pos2(clip.left(), clip.center().y - ext.size().y / 2.0), ext, color);
            } else {
                extension_elided = true;
            }
        }
        let name_painter = painter.with_clip_rect(name_rect);
        let galley = if view == ViewMode::Brief && name_rect.is_positive() {
            name_painter.layout_job(truncated_single_line(name, &fnt, name_rect.width()))
        } else {
            name_painter.layout_no_wrap(name, fnt.clone(), color)
        };
        if app.cfg.show_file_tooltips && let Some(original) = e.shell.as_ref().and_then(|s| s.original_path.as_ref()) {
            ui.interact(label_rect, resp.id.with(("original-path", i)), Sense::hover()).on_hover_ui(|ui| {
                ui.add(egui::Label::new(original.display().to_string()).wrap());
            });
        } else if app.cfg.show_file_tooltips && label_rect.is_positive()
            && (extension_elided || galley.elided || galley.size().x > name_rect.width()) {
            ui.interact(label_rect, resp.id.with(("file-name", i)), Sense::hover()).on_hover_ui(|ui| {
                if let Some(path)=loc.child_path(&e) && loc.fs_path().is_some() {
                    let id=ui.scope_id().with("wdx-hint");
                    let frame=ui.ctx().cumulative_frame_nr();
                    let previous=ui.data_mut(|data|data.get_temp::<u64>(id));
                    if previous.is_none_or(|last|last+1<frame){app.content_cache.state(4,&path);}
                    ui.data_mut(|data|data.insert_temp(id,frame));
                }
                ui.add(egui::Label::new(entry_name(&e, app.cfg.dir_brackets)).wrap());
            });
        }
        if is_current {
            active_name = Some(Rect::from_min_size(name_rect.min, vec2(galley.size().x, name_rect.height())).intersect(name_rect));
        }
        name_painter.galley(pos2(name_x, row_rect.center().y - galley.size().y / 2.0), galley, color);
        if view == ViewMode::Comments {
            if !e.is_parent && let Some(comment) = app.tab(side).comments.as_ref()
                .and_then(|view| view.entries.get(&e.name.to_lowercase()))
            {
                let clip = Rect::from_min_max(pos2(name_left + name_w, row_rect.top()), row_rect.right_bottom())
                    .intersect(list_rect);
                painter.with_clip_rect(clip).text(clip.left_center() + vec2(4.0, 0.0), Align2::LEFT_CENTER,
                    comment.lines().next().unwrap_or_default(), fnt.clone(), color);
                ui.interact(clip, resp.id.with(("comment", i)), Sense::hover()).on_hover_text(comment);
            }
        } else if let Some(index) = custom {
            let path = (!e.is_parent).then(|| loc.child_path(&e)).flatten();
            let cache = &mut app.content_cache;
            let plugins = &app.cfg.plugins;
            wfx_view.as_deref().unwrap_or_else(||&app.cfg.column_sets[index]).draw_row(&painter, list_rect, pos2(name_left + name_w, row_rect.top()), rh, &e, &fnt, color, |field| {
                if e.is_parent{return None;}
                if let Location::Wfx{module,dir,..}=&loc && !field.builtin() && field.resolve(plugins).is_none(){
                    return app.wfx.value(module,dir,&e,field,ui.ctx());
                }
                if let Some(path)=path.as_deref(){cache.value(ui.ctx(),plugins,path,&e,field)?.ok().flatten()}
                else{cache.lookup(ui.ctx(),plugins,&std::path::Path::new(&loc.display()).join(&e.name),&e,field,true)?.ok().flatten()}
            });
        }
    }
    if let Some(err) = app.tab(side).error.clone() {
        painter.text(list_rect.center(), Align2::CENTER_CENTER, err, fnt.clone(), pal.error);
    } else if view == ViewMode::Comments && let Some(error) = app.tab(side).comments.as_ref().and_then(|view| view.error.as_ref()) {
        painter.text(list_rect.center_top() + vec2(0.0, 30.0), Align2::CENTER_CENTER, error, fnt.clone(), pal.error);
    } else if n == 0 && app.tab(side).loading.is_none() {
        painter.text(list_rect.center_top() + vec2(0.0, 30.0), Align2::CENTER_CENTER, "(empty)", fnt.clone(), pal.text_dim);
    }
    if let Some(loading) = app.tab(side).loading.clone() {
        let text = format!("Reading {} ...   (Esc cancels)", loading.display());
        let galley = painter.layout_no_wrap(text, fnt.clone(), pal.text);
        let r = Rect::from_center_size(list_rect.center(), galley.size() + vec2(28.0, 16.0)).intersect(list_rect);
        painter.rect(r, 4.0, pal.bar, Stroke::new(1.0, pal.accent), StrokeKind::Inside);
        painter.galley(r.min + vec2(14.0, 8.0), galley, pal.text);
    }

    // Inline rename editor.
    if let Some(r) = app.rename.as_mut().filter(|r| r.side == side)
        && let Some(index) = renaming
    {
        let page_size = match view {
            ViewMode::Full | ViewMode::Custom(_) | ViewMode::Tree | ViewMode::Comments => rows,
            ViewMode::Brief => rows * ncols_vis,
            ViewMode::Thumbs => trows * tcols,
        };
        if (top..top + page_size).contains(&index) {
            let row_rect = match view {
                ViewMode::Full | ViewMode::Custom(_) | ViewMode::Tree | ViewMode::Comments => {
                    let width = if custom.is_some() { custom_name_width } else { cols[0] + cols[1] };
                    Rect::from_min_size(pos2(list_rect.left() + 21.0, list_rect.top() + (index - top) as f32 * rh - 1.0), vec2(width.min(list_rect.width()) - 22.0, rh + 2.0))
                }
                ViewMode::Brief => {
                    let cell = brief_cell_rect(index - top);
                    let left = cell.left() + FILE_NAME_INSET - 2.0;
                    Rect::from_min_max(pos2(left, cell.top() - 1.0), pos2(cell.right() - 1.0, cell.bottom() + 1.0))
                }
                ViewMode::Thumbs => {
                    let cell = thumb_cell_rect(index - top);
                    let center = pos2(cell.center().x, thumb_name_rect(cell, preview.y, rh).center().y);
                    Rect::from_center_size(center, vec2(cell.width() - 4.0, rh + 2.0))
                }
            };
            let id = egui::Id::unique("inline-rename");
            if std::mem::take(&mut r.init) {
                let selected = if app.cfg.rename_select_only_name {
                    format::split_ext(&r.text, r.is_dir).0
                } else {
                    &r.text
                };
                crate::dialogs::focus_select(ui, id, 0, selected.chars().count());
            }
            let edit = egui::TextEdit::singleline(&mut r.text)
                .font(fnt.clone())
                .margin(egui::Margin::symmetric(2, 0))
                .align(Align2::LEFT_CENTER);
            let (enter, cancel) = ui.input(|i| (i.modifiers.is_none() && i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
            let menu_open = crate::text_edit::menu_open(ui.ctx(), id);
            let was_focused = ui.memory(|m| m.has_focus(id));
            let mut field = row_rect;
            let mut confirmed = false;
            let mut pressing = false;
            if matches!(view, ViewMode::Brief | ViewMode::Full) && row_rect.width() >= 3.0 * row_rect.height() {
                let width = row_rect.height();
                let mut right = row_rect.right();
                if view == ViewMode::Brief && index + rows >= n {
                    right = (right + width).min(list_rect.right() - 1.0);
                }
                field.max.x = right - width;
                let button = Rect::from_min_size(field.right_top(), vec2(width, width));
                // Claim both click and drag so the file list cannot handle the same press.
                let confirm = ui.put(button, egui::Button::new("✔").sense(Sense::click_and_drag()))
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text("Confirm rename (Enter)");
                confirmed = confirm.clicked();
                pressing = confirm.is_pointer_button_down_on();
            }
            let resp = ui.put(field, crate::text_edit::custom(edit).id(id));
            if !menu_open && !crate::text_edit::menu_open(ui.ctx(), id) {
                let accept = confirmed || (enter && was_focused);
                if cancel || accept {
                    app.finish_rename(accept && !cancel);
                } else if pressing {
                    // Keep the editor alive until the mouse is released on the button.
                    resp.request_focus();
                } else if resp.lost_focus() {
                    app.finish_rename(false);
                }
            }
        } else {
            app.finish_rename(false);
        }
    } else if app.rename.as_ref().is_some_and(|rename| rename.side == side) {
        app.finish_rename(false);
    }
    mouse_rename(app, ui, &resp, side, active_name, press_on_current);

    // Quick search box, with TC's filter button (Ctrl+S) at its right end.
    if active_panel && let Some(q) = &app.quick {
        let label = format!("Search: {}{}", q.text, if q.searching() { " …" } else { "" });
        let width = (list_rect.width() - 12.0).clamp(rh + 4.0, 240.0);
        let r = Rect::from_min_size(pos2(list_rect.left() + 6.0, list_rect.bottom() - rh - 8.0), vec2(width, rh + 4.0));
        ui.painter().rect(r, 2.0, pal.input_bg, Stroke::new(1.0, pal.accent), StrokeKind::Inside);
        let button = Rect::from_min_max(pos2(r.right() - r.height(), r.top()), r.max).shrink(2.0);
        ui.painter().with_clip_rect(r.shrink(1.0).with_max_x(button.left() - 2.0)).text(
            pos2(r.left() + 6.0, r.center().y),
            Align2::LEFT_CENTER,
            label,
            fnt.clone(),
            pal.text,
        );
        let on = app.cfg.filter_while_searching;
        // Capture the press too, or the file list underneath closes the box before release.
        let resp = ui.interact(button, egui::Id::unique(("quickfilter", side.index())), Sense::click_and_drag())
            .on_hover_text("Hide non-matching names (Ctrl+S)");
        let fill = if on { pal.pressed } else if resp.hovered() { pal.hover } else { pal.input_bg };
        ui.painter().rect(button, 2.0, fill, Stroke::new(1.0, if on { pal.accent } else { pal.button_border }), StrokeKind::Inside);
        paint_funnel(ui.painter(), button.shrink(3.0), if on { pal.marked } else { pal.text_dim });
        if resp.clicked() {
            app.pending.push(Cmd::QuickFilterToggle);
        }
    }

    // Scroll bar (full and thumbnails view: vertical; brief view: horizontal).
    // `unit` = entries per scroll step (a row, a column or a grid row).
    let vtrack = Rect::from_min_max(pos2(list_rect.right(), rect.top()), pos2(rect.right(), list_rect.bottom()));
    if view == ViewMode::Thumbs && let Some(at) = app.thumbnail_zoom_at {
        let remaining = std::time::Duration::from_millis(900).saturating_sub(at.elapsed());
        if remaining.is_zero() {
            app.thumbnail_zoom_at = None;
        } else {
            let text = painter.layout_no_wrap(format!("{}%", app.cfg.thumbnails.zoom_percent), font(app), pal.text);
            let size = text.size() + vec2(16.0, 8.0);
            let badge = Rect::from_center_size(list_rect.center_top() + vec2(0.0, 4.0 + size.y * 0.5), size);
            painter.rect(badge, 4.0, pal.bar, Stroke::new(1.0, pal.border), StrokeKind::Inside);
            painter.galley(badge.min + vec2(8.0, 4.0), text, pal.text);
            ui.ctx().request_repaint_after(remaining);
        }
    }
    match view {
        ViewMode::Full | ViewMode::Custom(_) | ViewMode::Tree | ViewMode::Comments if vscroll => scrollbar(app, ui, vtrack, side, n, rows, true, 1),
        ViewMode::Thumbs if vscroll => scrollbar(app, ui, vtrack, side, n.div_ceil(tcols), trows, true, tcols),
        ViewMode::Brief if hscroll => {
            let track = Rect::from_min_max(pos2(rect.left(), list_rect.bottom()), rect.max);
            scrollbar(app, ui, track, side, n.div_ceil(rows), ncols_vis, false, rows);
        }
        _ => {}
    }
    if custom_scroll {
        let track = Rect::from_min_max(pos2(rect.left(), list_rect.bottom()), pos2(list_rect.right(), rect.bottom()));
        if let Some(next) = scroll_track_with_step(ui, &pal, custom_scroll_id, track, custom_width.ceil() as usize,
            list_rect.width().ceil() as usize, false, offset, 24)
        {
            ui.data_mut(|data| data.insert_temp(custom_scroll_id, next));
        }
    }
}

/// A click toggles an item's mark. A hold opens the selected group or the current folder menu.
/// Shift-click opens the extended menu.
fn right_button_select(app: &mut App, ui: &Ui, side: Side, list_rect: Rect, index_at: &impl Fn(Pos2, usize) -> Option<usize>, max_top: usize) {
    use egui::Event;
    use egui::PointerButton::Secondary;
    let press = ui.input(|input| {
        if !input.pointer.button_pressed(Secondary) { return None }
        input.events.iter().enumerate().rev().find_map(|(index, event)| match *event {
            Event::PointerButton { pos, button: Secondary, pressed: true, modifiers } => Some((index, pos, modifiers)),
            _ => None,
        })
    });
    if let Some((_, pos, modifiers)) = press
        && ui.clip_rect().intersect(list_rect).contains(pos)
        && ui.ctx().layer_id_at(pos) == Some(ui.layer_id())
    {
        if app.rename.as_ref().is_some_and(|r| r.side == side)
            && ui.ctx().read_response(egui::Id::unique("inline-rename")).is_some_and(|edit| edit.rect.contains(pos))
        {
            return;
        }
        app.close_quick();
        app.active = side;
        app.focus = MainFocus::Panel;
        if app.rename.as_ref().is_some_and(|r| r.side == side) {
            app.finish_rename(false);
        }
        let tab = app.tab_mut(side);
        let hit = index_at(pos, tab.top);
        let start = hit.filter(|&i| tab.entries.get(i).is_some_and(|entry| !entry.is_parent));
        let marked = start.is_some_and(|i| tab.entries[i].selected.get());
        let extended = modifiers.shift;
        if let Some(i) = hit {
            tab.cursor = i;
        }
        if !extended && let Some(i) = start {
            // Keep the mark visible during a hold, before the native menu blocks painting.
            tab.entries.set_selected(i, true);
            tab.anchor = Some(i);
        }
        app.right_sel = Some(crate::app::RightSelect {
            side,
            tab_id: tab.id,
            loaded_at: tab.loaded_at,
            start: hit,
            last: start,
            state: !marked,
            hold_at: (!extended).then(|| ui.input(|i| i.time)),
            pos,
            dragged: false,
            extended,
        });
    }
    if app.right_sel.as_ref().is_none_or(|r| r.side != side) {
        return;
    }
    let mut rs = app.right_sel.take().unwrap();
    let inner = list_rect.shrink(1.0);
    if app.active != side || app.focus != MainFocus::Panel || inner.is_negative() { return }
    let row_height = file_row_height(app);
    let delay = f64::from(app.cfg.popup_delay_ms) / 1000.0;
    let tab = app.tab_mut(side);
    if (rs.tab_id, rs.loaded_at) != (tab.id, tab.loaded_at) || !ui.input(|i| i.focused) {
        return;
    }
    let click_dist = ui.ctx().options(|options| options.input_options.max_click_dist);
    let drag_at = |p: Pos2, top: usize| {
        // Brief may leave a gutter after the last column, and that column can be short.
        if tab.view == ViewMode::Brief && (p.x < list_rect.left() || p.x > list_rect.right()) {
            let col = if p.x < list_rect.left() { 0 } else { tab.grid_cols - 1 };
            let row = ((p.y - list_rect.top()) / row_height) as usize;
            let i = top + col * tab.page_rows + row.min(tab.page_rows - 1);
            return Some(i.min(tab.entries.len().checked_sub(1)?));
        }
        index_at(p, top)
    };
    let mut range = rs.last.map(|last| (last, last, last));
    let (released, down, pos) = ui.input(|input| {
        // Movement and release can arrive together. Keep the whole sweep in that frame.
        let first = press.map_or(0, |(index, ..)| index + 1);
        for event in &input.events[first..] {
            let (pos, released) = match *event {
                Event::PointerMoved(pos) => (pos, false),
                Event::PointerButton { pos, button: Secondary, pressed: false, .. } => (pos, true),
                _ => continue,
            };
            rs.dragged |= !list_rect.contains(pos) || pos.distance_sq(rs.pos) > click_dist * click_dist;
            if let Some((low, high, last)) = &mut range && let Some(i) = drag_at(pos, tab.top) {
                *low = (*low).min(i);
                *high = (*high).max(i);
                *last = i;
            }
            if released {
                return (true, false, Some(pos));
            }
        }
        (false, input.pointer.button_down(Secondary), input.pointer.interact_pos())
    });
    // PointerGone can clear egui's position while Windows still captures the drag.
    let p = match pos {
        Some(p) => p,
        None if down && rs.dragged && crate::win::right_button_down() => rs.pos,
        None => return,
    };
    if down && !rs.extended && let Some((low, high, last)) = &mut range {
        // Scroll while the pointer is beyond the list's edge.
        let (before, after) = match tab.view {
            ViewMode::Brief => (p.x < list_rect.left(), p.x > list_rect.right()),
            _ => (p.y < list_rect.top(), p.y > list_rect.bottom()),
        };
        let step = match tab.view {
            ViewMode::Full | ViewMode::Custom(_) | ViewMode::Tree | ViewMode::Comments => 1,
            ViewMode::Brief => tab.page_rows.max(1),
            ViewMode::Thumbs => tab.grid_cols.max(1),
        };
        if before {
            tab.top = tab.top.saturating_sub(step);
        } else if after {
            tab.top = (tab.top + step).min(max_top);
        }
        if (before && tab.top > 0) || (after && tab.top < max_top) {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(40));
        }
        let edge = if tab.view == ViewMode::Brief && (before || after) { p } else { inner.clamp(p) };
        if let Some(i) = drag_at(edge, tab.top) {
            *low = (*low).min(i);
            *high = (*high).max(i);
            *last = i;
        }
    }
    if let Some((low, high, last)) = range {
        rs.dragged |= low != high;
        if rs.dragged && !rs.extended {
            tab.select_range(low, high, rs.state);
            tab.anchor = rs.start;
            tab.cursor = last;
            rs.last = Some(last);
            rs.pos = p;
        }
    }
    let hit = index_at(p, tab.top);
    let item = hit.filter(|&i| tab.entries.get(i).is_some_and(|entry| !entry.is_parent));
    let same_target = list_rect.contains(p) && hit == rs.start;
    if released {
        if tab.only_selected && !rs.extended {
            ui.ctx().request_repaint();
        }
        if !rs.dragged && same_target {
            if rs.extended {
                if let Some(i) = hit {
                    tab.cursor = i;
                }
                app.pending.push(Cmd::PointerContextMenu { at: p, background: item.is_none(), extended: true });
            } else if let Some(i) = item {
                tab.entries.set_selected(i, rs.state);
            }
        }
        return;
    }
    if !down { return }
    let held = rs.hold_at.filter(|_| !rs.dragged && same_target).map(|start| ui.input(|i| i.time) - start);
    if held.is_some_and(|seconds| seconds >= delay) {
        if let Some(i) = item {
            // A hold keeps the pressed entry in the context menu's selection.
            tab.entries.set_selected(i, true);
            tab.cursor = i;
        }
        let extended = ui.input(|i| i.modifiers.shift);
        app.defer_held_context_menu(ui.ctx(), &rs, item, extended);
        return;
    }
    app.right_sel = Some(rs);
    let Some(held) = held else { return };
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(30));
    if held > 0.12 {
        // Progress towards the context menu, like TC's ContextProgress.
        let pal = &app.pal;
        let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("context-progress")));
        let r = Rect::from_min_size(p + vec2(12.0, 14.0), vec2(36.0, 5.0));
        painter.rect(r, 1.0, pal.input_bg, Stroke::new(1.0, pal.border), StrokeKind::Outside);
        let frac = (held / delay) as f32;
        painter.rect_filled(Rect::from_min_size(r.min, vec2(r.width() * frac.min(1.0), r.height())), 1.0, pal.accent);
    }
}

/// Read Shift from the mouse event, even if a later event in the same frame released it.
pub(crate) fn secondary_shift(ui: &Ui, pressed: bool) -> bool {
    ui.input(|input| input.events.iter().rev().find_map(|event| match event {
        egui::Event::PointerButton { button: egui::PointerButton::Secondary, pressed: down, modifiers, .. }
            if *down == pressed => Some(modifiers.shift),
        _ => None,
    }).unwrap_or(input.modifiers.shift))
}

/// Edge of a thumbnails-view cell (the name line comes on top of this).
#[cfg(test)]
const THUMB_CELL: f32 = crate::thumbs::DEFAULT_EDGE as f32;

const THUMB_PADDING: f32 = 9.0;

fn thumbnail_layout(settings: &crate::thumbs::Settings, area: egui::Vec2, rh: f32) -> (egui::Vec2, egui::Vec2) {
    // Scale only the preview. Keep the text readable even at minimum zoom.
    let labels = rh * (1 + settings.lines().count()) as f32;
    let padding = egui::Vec2::splat(2.0 * THUMB_PADDING);
    let base = vec2(settings.width as f32, settings.height as f32) - padding;
    let limit = (area - vec2(SCROLL_W, labels) - padding).max(egui::Vec2::splat(1.0));
    let preview = (base * (f32::from(settings.zoom_percent) / 100.0)).round().min(limit);
    let cell = preview + padding;
    (preview, vec2(cell.x.max(48.0), cell.y + labels))
}

fn thumb_name_rect(cell: Rect, preview_height: f32, row_h: f32) -> Rect {
    let inner = cell.shrink(3.0);
    let top = cell.top() + THUMB_PADDING + preview_height + 2.0;
    Rect::from_min_max(pos2(inner.left() + 2.0, top), pos2(inner.right() - 2.0, (top + row_h + 4.0).min(inner.bottom())))
}

#[allow(clippy::too_many_arguments)]
fn draw_thumb_cell(app: &mut App, ui: &Ui, painter: &egui::Painter, r: Rect, preview: egui::Vec2, e: &FileEntry, loc: &Location, is_cursor: bool, renaming: bool, side: Side) -> Option<Rect> {
    let pal = app.pal.clone();
    let inner = r.shrink(3.0);
    if is_cursor {
        painter.rect(inner, 3.0, pal.cursor_fill, Stroke::new(1.0, pal.cursor_border), StrokeKind::Inside);
    } else if e.selected.get() {
        painter.rect_stroke(inner, 3.0, Stroke::new(1.5, pal.marked), StrokeKind::Inside);
    }
    let rh = file_row_height(app);
    let name_rect = thumb_name_rect(r, preview.y, rh);
    let image_box = Rect::from_center_size(r.center_top() + vec2(0.0, THUMB_PADDING + preview.y * 0.5), preview);
    let full = loc.child_path(e);
    let resolution = ((image_box.width().max(image_box.height()) * app.ppp / 16.0).ceil() as i32 * 16).clamp(48, 768);
    let thumb = match (&full, e.is_parent) {
        (Some(p), false) => app.thumbs.get(p, e.modified, resolution),
        (_,false) if matches!(loc,Location::Wfx{..}) => {
            let Location::Wfx{module,dir,..}=loc else {unreachable!()};
            app.wfx.image(module,dir,e,ui.ctx(),resolution)
        }
        _ => None,
    };
    let icon = match thumb {
        Some((tex, px)) => {
            // Fit the image (physical pixels) into the box without upscaling.
            let size = px / app.ppp.max(0.5);
            let scale = (image_box.width() / size.x).min(image_box.height() / size.y).min(1.0);
            let dst = Rect::from_center_size(image_box.center(), size * scale);
            painter.image(tex, dst, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            if app.cfg.show_overlay_icons && e.wsl_link.is_some() {
                let side = dst.width().min(dst.height()).min(32.0);
                let icon = Rect::from_min_size(dst.left_bottom() - vec2(0.0, side), vec2(side, side));
                paint_icons::paint(painter, icon, Icon::LinkBadge, pal.text);
            }
            dst
        }
        None => {
            // Still loading (or no preview): the small icon, centred.
            let icon = Rect::from_center_size(image_box.center(), egui::Vec2::splat(32.0_f32.min(preview.x).min(preview.y)));
            draw_icon(app, ui, icon, e, full.clone(), loc);
            icon
        }
    };
    draw_entry_badge(app, painter, icon, e, side);
    if renaming {
        return None;
    }
    let color = entry_text_color(app, ui, loc, e, &pal, is_cursor);
    let galley = painter.layout_no_wrap(entry_name(e, app.cfg.dir_brackets), font(app), color);
    let width = galley.size().x;
    let x = if width <= name_rect.width() { name_rect.center().x - width / 2.0 } else { name_rect.left() };
    painter.with_clip_rect(name_rect).galley(pos2(x, name_rect.center().y - galley.size().y / 2.0), galley, color);
    if !e.is_parent {
        let label_font = font(app);
        for (index, line) in app.cfg.thumbnails.lines().enumerate() {
            let text = crate::custom_columns::evaluate_fields(line, |field| {
                if field.builtin() {
                    crate::thumbs::caption_field(e, full.as_deref(), &field, &app.cfg.panel_formats)
                } else {
                    if let Location::Wfx{module,dir,..}=loc && field.resolve(&app.cfg.plugins).is_none(){
                        return app.wfx.value(module,dir,e,field,ui.ctx());
                    }
                    app.content_cache.lookup(ui.ctx(), &app.cfg.plugins, &full.clone().unwrap_or_else(||std::path::Path::new(&loc.display()).join(&e.name)), e, field,full.is_none())?.ok().flatten()
                }
            });
            let top = name_rect.bottom() + index as f32 * rh;
            let caption = Rect::from_min_size(pos2(name_rect.left(), top), vec2(name_rect.width(), rh)).intersect(inner);
            painter.with_clip_rect(caption).text(caption.center(), Align2::CENTER_CENTER, text, label_font.clone(), color);
        }
    }
    is_cursor.then(|| Rect::from_min_size(pos2(x, name_rect.top()), vec2(width, name_rect.height())).intersect(name_rect).intersect(painter.clip_rect()))
}

#[allow(clippy::too_many_arguments)]
fn scrollbar(app: &mut App, ui: &mut Ui, track: Rect, side: Side, total: usize, visible: usize, vertical: bool, unit: usize) {
    let pal = app.pal.clone();
    let unit = unit.max(1);
    let pos = app.tab(side).top / unit;
    if let Some(new_pos) = scroll_track(ui, &pal, egui::Id::unique(("scroll", side.index(), vertical)), track, total, visible, vertical, pos) {
        let tab = app.tab_mut(side);
        tab.top = new_pos * unit;
        tab.wheel_remainder = 0.0;
    }
}

/// A scroll bar in `track` for `total` steps of which `visible` fit, at
/// `pos`; returns the new position on a click, drag, or arrow repeat.
#[allow(clippy::too_many_arguments)]
pub fn scroll_track(ui: &mut Ui, pal: &crate::theme::Palette, id: egui::Id, track: Rect, total: usize, visible: usize, vertical: bool, pos: usize) -> Option<usize> {
    scroll_track_with_step(ui, pal, id, track, total, visible, vertical, pos, 1)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn scroll_track_with_step(ui: &mut Ui, pal: &crate::theme::Palette, id: egui::Id, track: Rect, total: usize, visible: usize, vertical: bool, pos: usize, step: usize) -> Option<usize> {
    ui.painter().rect_filled(track, 0.0, pal.scrollbar_track);
    if total <= visible || !track.is_positive() {
        return None;
    }
    let len = if vertical { track.height() } else { track.width() };
    let breadth = if vertical { track.width() } else { track.height() };
    // Keep the thumb's travel fixed when the arrows appear on hover.
    let arrow_len = if len > 20.0 + 2.0 * breadth { breadth } else { 0.0 };
    let axis = if vertical { vec2(0.0, 1.0) } else { vec2(1.0, 0.0) };
    let rail = Rect::from_min_max(track.min + axis * arrow_len, track.max - axis * arrow_len);
    let rail_len = len - 2.0 * arrow_len;
    let arrows = (arrow_len > 0.0).then(|| [
        ui.interact(Rect::from_min_max(track.min, rail.max - axis * rail_len), id.with("back"), Sense::click()),
        ui.interact(Rect::from_min_max(rail.min + axis * rail_len, track.max), id.with("forward"), Sense::click()),
    ]);
    let thumb_len = (rail_len * visible as f32 / total as f32).max(20.0).min(rail_len);
    let travel = rail_len - thumb_len;
    let max_pos = total - visible;
    let thumb_offset = |pos: usize| travel * pos.min(max_pos) as f32 / max_pos as f32;
    let along = |p: Pos2| (p - rail.min).dot(axis);
    let resp = ui.interact(rail, id, Sense::click_and_drag());
    let primary = egui::PointerButton::Primary;
    let mut new_pos = resp.interact_pointer_pos().filter(|_| travel > 0.0).and_then(|pointer| {
        let grab = if resp.dragged_by(primary) || resp.drag_stopped_by(primary) {
            let grab_id = id.with("thumb-grab");
            if resp.drag_started_by(primary) {
                let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(pointer);
                let offset = along(origin) - thumb_offset(pos);
                let grab = if (0.0..=thumb_len).contains(&offset) { offset } else { thumb_len / 2.0 };
                ui.data_mut(|data| data.insert_temp(grab_id, grab));
            }
            ui.data(|data| data.get_temp(grab_id)).unwrap_or(thumb_len / 2.0)
        } else if resp.clicked_by(primary) && !(0.0..=thumb_len).contains(&(along(pointer) - thumb_offset(pos))) {
            thumb_len / 2.0
        } else {
            return None;
        };
        let fraction = ((along(pointer) - grab) / travel).clamp(0.0, 1.0);
        Some((fraction * max_pos as f32).round() as usize)
    });
    let is_active = |response: &egui::Response| response.hovered() || response.is_pointer_button_down_on();
    let expanded = is_active(&resp) || arrows.as_ref().is_some_and(|arrows| arrows.iter().any(is_active));
    if let Some([back, forward]) = arrows {
        for (response, direction, next) in [
            (back, -axis, pos.min(max_pos).saturating_sub(step)),
            (forward, axis, pos.saturating_add(step).min(max_pos)),
        ] {
            if scroll_arrow_step(ui, &response, next != pos) {
                new_pos = Some(next);
            }
            if expanded {
                let center = response.rect.center();
                let across = vec2(-direction.y, direction.x) * (breadth * 0.23);
                let base = center - direction * (breadth * 0.13);
                let tip = center + direction * (breadth * 0.18);
                ui.painter().add(egui::Shape::convex_polygon(vec![tip, base + across, base - across], pal.text_dim, Stroke::NONE));
            }
        }
    }
    let offset = thumb_offset(new_pos.unwrap_or(pos));
    let width = if expanded { breadth * 0.65 } else { breadth * 0.28 };
    let center = rail.min + axis * (offset + thumb_len / 2.0)
        + vec2(axis.y, axis.x) * (breadth / 2.0);
    let size = if vertical { vec2(width, thumb_len) } else { vec2(thumb_len, width) };
    let thumb = Rect::from_center_size(center, size);
    ui.painter().rect_filled(thumb, 3.0, if expanded { pal.text_dim } else { pal.scrollbar_thumb });
    if new_pos.is_some_and(|next| next != pos) {
        ui.ctx().request_repaint();
    }
    new_pos
}

fn scroll_arrow_step(ui: &Ui, response: &egui::Response, can_step: bool) -> bool {
    const REPEAT_DELAY: f64 = 0.4;
    const REPEAT_INTERVAL: f64 = 0.06;

    let primary = egui::PointerButton::Primary;
    let (now, pressed, down) = ui.input(|i| (i.time, i.pointer.button_pressed(primary), i.pointer.button_down(primary)));
    let held = down && response.is_pointer_button_down_on();
    let first = pressed && (held || response.clicked_by(primary));
    let repeat_id = response.id.with("repeat");
    let mut next = ui.data_mut(|data| {
        if first && held {
            data.insert_temp(repeat_id, now + REPEAT_DELAY);
        }
        if !held {
            data.remove::<f64>(repeat_id);
        }
        data.get_temp::<f64>(repeat_id)
    });
    let mut step = first;
    if let Some(deadline) = next.as_mut().filter(|_| can_step && response.contains_pointer()) {
        if now >= *deadline {
            *deadline = now + REPEAT_INTERVAL;
            ui.data_mut(|data| data.insert_temp(repeat_id, *deadline));
            step = true;
        }
        ui.ctx().request_repaint_after_secs((*deadline - now) as f32);
    }
    step && can_step
}

fn status_line(app: &App, ui: &Ui, rect: Rect, side: Side) {
    let pal = &app.pal;
    let tab = app.tab(side);
    let s = tab.stats();
    let totals = tab.watched_totals.filter(|_| !app.cfg.refresh.update_footer).unwrap_or(s);
    let entry = tab.cursor_entry().filter(|_| {
        tab.view == ViewMode::Brief && (!app.quick_view || side == app.active)
            && s.sel_files == 0 && s.sel_dirs == 0
    });
    let (name, mut text) = if let Some(entry) = entry {
        let (stem, ext) = format::split_ext(&entry.name, entry.is_dir);
        let name = if entry.is_dir { entry_name(entry, app.cfg.dir_brackets) } else { stem.to_owned() };
        let size = entry_size_text(entry, &app.cfg.panel_formats);
        let date = entry.modified.map(|time| app.cfg.panel_formats.date(time)).unwrap_or_default();
        let attrs = entry.attr_text();
        let mut details = String::new();
        for field in [ext, &size, &date, &attrs].into_iter().filter(|field| !field.is_empty()) {
            if !details.is_empty() {
                details.push_str("   ");
            }
            details.push_str(field);
        }
        (Some(name), details)
    } else {
        let formats = &app.cfg.panel_formats;
        let size = |bytes, incomplete| {
            if incomplete == 0 { formats.size(bytes, true) }
            else if bytes == 0 { "?".into() }
            else { formats.size(bytes, true) + "+" }
        };
        let mut text = format!(
            "{} / {} in {} / {} file(s)",
            size(s.sel_bytes, s.sel_incomplete),
            size(totals.total_bytes, totals.total_incomplete),
            s.sel_files,
            totals.total_files
        );
        if formats.show_directory_count {
            use std::fmt::Write as _;
            let _ = write!(text, ", {} / {} dir(s)", s.sel_dirs, totals.total_dirs);
        }
        (None, text)
    };
    if s.sel_incomplete != 0 || (s.sel_files == 0 && s.sel_dirs == 0 && tab.cursor_entry().is_some_and(FileEntry::incomplete_size)) {
        text.push_str("   Incomplete (Ctrl+L)");
    }
    if side == Side::Right {
        let bg_jobs = app.jobs.iter().filter(|j| j.background).count();
        if bg_jobs > 0 {
            text.push_str(&format!("   [{bg_jobs} background job(s)]"));
        }
    }
    ui.painter().rect_filled(rect, 0.0, pal.face);
    let search = &tab.search_text;
    let text_rect = if search.is_empty() { rect } else { rect.with_max_x(rect.right() - 22.0) };
    let painter = ui.painter().with_clip_rect(text_rect.shrink(1.0));
    let font = font(app);
    let left = rect.left() + 4.0;
    let y = rect.center().y;
    if let Some(name) = name {
        let details = painter.layout_no_wrap(text, font.clone(), pal.text);
        let details_x = (text_rect.right() - 4.0 - details.size().x).max(left);
        let name_width = details_x - left - 8.0;
        if name_width > 0.0 {
            let galley = painter.layout_job(truncated_single_line(name, &font, name_width));
            painter.galley(pos2(left, y - galley.size().y / 2.0), galley, pal.text);
        }
        painter.galley(pos2(details_x, y - details.size().y / 2.0), details, pal.text);
    } else {
        painter.text(pos2(left, y), Align2::LEFT_CENTER, text, font, pal.text);
    }
    // A quick search filter is active (Esc removes it), as TC shows it.
    if !search.is_empty() {
        let icon = Rect::from_center_size(pos2(rect.right() - 12.0, rect.center().y), vec2(12.0, 12.0));
        paint_funnel(ui.painter(), icon, pal.marked);
        let hover = Rect::from_center_size(icon.center(), vec2(20.0, rect.height()));
        ui.interact(hover, egui::Id::unique(("filtericon", side.index())), Sense::hover())
            .on_hover_text(format!("Quick search filter: {search} (Esc removes it)"));
    }
}

/// A filter funnel inside `r`.
fn paint_funnel(painter: &egui::Painter, r: Rect, color: Color32) {
    let top = r.top() + r.height() * 0.1;
    let neck = r.top() + r.height() * 0.55;
    let stem = r.width() * 0.14;
    let cx = r.center().x;
    let points = vec![
        pos2(r.left(), top),
        pos2(r.right(), top),
        pos2(cx + stem, neck),
        pos2(cx + stem, r.bottom() - r.height() * 0.05),
        pos2(cx - stem, r.bottom() - r.height() * 0.2),
        pos2(cx - stem, neck),
    ];
    painter.add(egui::Shape::convex_polygon(points, color, Stroke::NONE));
}

// ---- quick view ---------------------------------------------------------------------------

pub(crate) fn refresh_quick_preview(app: &mut App, ctx: &egui::Context) -> Option<String> {
    let side = app.active;
    let tab = app.tab(side);
    let entry = tab.cursor_entry().cloned();
    let source = app.source_at(side, tab.cursor);
    let Some((mut source, entry)) = source.zip(entry) else {
        app.preview = None;
        app.panel_preview.reset();
        return None;
    };
    if let Some(crate::win::wsl::WslLink::File(path) | crate::win::wsl::WslLink::Directory(path)) = entry.wsl_link.as_deref() {
        source = crate::ops::Source::Fs(path.clone());
    }
    let name = entry.name.clone();
    if app.preview.as_ref().is_none_or(|preview| !preview.is_current(&source, entry.modified)) {
        let native = crate::plugins::lister::enabled(&app.cfg.plugins).next().is_some();
        app.preview = Some(crate::quick_preview::QuickPreview::start(
            ctx, source, entry, tab.ignored.clone(), native, app.zips.packers.clone(),
        ));
        app.panel_preview.advance();
    }
    Some(name)
}

fn quick_view(app: &mut App, ui: &mut Ui, rect: Rect) {
    let pal = app.pal.clone();
    if refresh_quick_preview(app, ui.ctx()).is_none() {
        ui.painter().text(rect.center(), Align2::CENTER_CENTER, "Quick view: no item under cursor", font(app), pal.text_dim);
        return;
    }
    let inner = rect.shrink(6.0);
    if !app.quick_view_builtin && app.main_input_available() && app.drag.is_none() && !egui::Popup::is_any_open(ui.ctx()) && let Some(hwnd) = app.hwnd
        && let Some(document) = app.preview.as_mut().and_then(crate::quick_preview::QuickPreview::native_document)
    {
        let host = &mut app.panel_preview.wlx;
        host.configure(&app.cfg.plugins, &app.cfg.file);
        if host.update(hwnd, inner, None, ui.ctx(), document, true, true) {
            let (body,_) = crate::quick_preview::WindowState::ids(ui.ctx().viewport_id());
            let response = ui.interact(inner,body,egui::Sense::focusable_noninteractive());
            if host.host().is_some_and(|h|h.take_updates().focus) {
                response.request_focus();
            }
            return;
        }
    } else {
        app.panel_preview.wlx.hide();
    }
    let font = font(app);
    match app.preview.as_mut().map(crate::quick_preview::QuickPreview::get) {
        Some(Preview::Text(t)) => {
            ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
                ui.set_clip_rect(inner);
                app.panel_preview.text(ui, t);
            });
        }
        Some(Preview::Image(tex, [w, h])) => {
            let scale = (inner.width() / *w as f32).min(inner.height() / *h as f32).min(1.0);
            let size = vec2(*w as f32 * scale, *h as f32 * scale);
            let r = Rect::from_center_size(inner.center(), size);
            ui.painter().image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        Some(Preview::Info(t)) => {
            let galley = ui.painter().layout(t.clone(), font, pal.text, inner.width());
            ui.painter().galley(inner.min, galley, pal.text);
        }
        None => {}
    }
}

// ---- drag & drop ---------------------------------------------------------------------------

pub(crate) enum DropTarget {
    Key(Cmd),
    Folder(Location),
    Unavailable,
}

fn drag_release(input: &egui::InputState, button: egui::PointerButton) -> Option<(Pos2, egui::Modifiers)> {
    if !input.pointer.button_released(button) {
        return None;
    }
    input.events.iter().rev().find_map(|event| match *event {
        egui::Event::PointerButton { pos, button: released, pressed: false, modifiers } if released == button => Some((pos, modifiers)),
        _ => None,
    })
}

fn drop_position(app: &App, ui: &Ui) -> Option<Pos2> {
    ui.input(|input| {
        if let Some(drag) = &app.drag {
            drag_release(input, drag.button).map(|(pos, _)| pos).or_else(|| input.pointer.latest_pos())
        } else if let Some(position) = app.external_drop.as_ref().and_then(|drop| drop.position(app.ppp)) {
            Some(position)
        } else if !input.raw.dropped_files.is_empty() || !input.raw.hovered_files.is_empty() {
            input.pointer.latest_pos()
        } else {
            None
        }
    })
}

fn drop_hover(app: &App, ui: &Ui, rect: Rect) -> bool {
    drop_position(app, ui).is_some_and(|p| rect.contains(p))
}

fn writable_drop_location(location: &Location) -> bool {
    match location {
        Location::Archive { archive, .. } => crate::archive::format_of(&archive.to_string_lossy()).is_some_and(|format| format.writable()),
        Location::Remote { .. } => true,
        _ => location.fs_path().is_some(),
    }
}

fn finish_drop(app: &mut App, drag: &DragState, target: DropTarget, point: Pos2, modifiers: egui::Modifiers) {
    if matches!(target, DropTarget::Unavailable) {
        return;
    }
    app.active = drag.side;
    if let DropTarget::Key(key @ (Cmd::View | Cmd::Edit)) = target {
        let sources = if key == Cmd::View && !app.cfg.view_external_by_default && app.cfg.view_selected && drag.names.len() > 1 {
            app.sources(drag.side)
        } else {
            Vec::new()
        };
        app.drop_on_file_action(key, drag.file.clone(), sources);
        return;
    }
    let sources = app.drag_sources(drag);
    if drag.button == egui::PointerButton::Secondary && let DropTarget::Folder(location) = &target {
        let action = |name, modifiers| crate::app::PopupItem::new(name, "", Cmd::DropFolder {
            sources: sources.clone(), location: location.clone(), modifiers,
        });
        let mut actions = vec![action("Copy here", egui::Modifiers::NONE), action("Move here", egui::Modifiers::SHIFT)];
        if location.fs_path().is_some() && sources.iter().all(|source| matches!(source, crate::ops::Source::Fs(_))) {
            actions.push(action("Create shortcuts here", egui::Modifiers::CTRL | egui::Modifiers::SHIFT));
        }
        app.open_popup_at(actions, point);
    } else {
        app.drop_at_target(sources, target, modifiers);
    }
}

fn entry_drop_location(loc: &Location, entry: &FileEntry) -> Option<Location> {
    if entry.is_parent {
        return loc.parent().map(|(parent, _)| parent).filter(writable_drop_location);
    }
    if let Some(directory) = loc.entry_dir(entry) {
        return (!matches!(directory, Location::Wfx { .. })).then_some(directory);
    }
    let path = loc.child_path(entry)?;
    crate::archive::format_of(&entry.name).filter(|format| format.writable())
        .map(|_| Location::Archive { archive: path, inner: String::new() })
}

fn draw_drag_overlay(app: &mut App, ui: &mut Ui) {
    let Some(drag) = &mut app.drag else { return };
    let (release, pointer, modifiers) = ui.input(|input| {
        let release = drag_release(input, drag.button);
        let (pointer, modifiers) = release.map_or((input.pointer.latest_pos(), input.modifiers), |(pos, mods)| (Some(pos), mods));
        (release, pointer, modifiers)
    });
    if let Some(p) = pointer {
        if !drag.active && p.distance(drag.start) > DRAG_DISTANCE {
            drag.active = true;
        }
        if drag.active && matches!(app.drop_target, Some(DropTarget::Unavailable)) {
            ui.ctx().set_cursor_icon(CursorIcon::NotAllowed);
        } else if drag.active {
            let label = match (&app.drop_target, &drag.file) {
                (Some(DropTarget::Key(Cmd::View)), _) if !app.cfg.view_external_by_default && app.cfg.view_selected && drag.names.len() > 1 => "View selected files".into(),
                (Some(DropTarget::Key(Cmd::View)), Some(file)) => format!("View {}", file.name()),
                (Some(DropTarget::Key(Cmd::Edit)), Some(file)) => format!("Edit {}", file.name()),
                _ => {
                    let text = match (drag.paths.first(), drag.names.as_slice()) {
                        (Some(path), _) => path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned()),
                        (None, [name]) => name.clone(),
                        (None, names) => format!("{} items", names.len()),
                    };
                    let verb = if modifiers.ctrl && modifiers.shift { "Create shortcut" }
                        else if modifiers.shift || modifiers.alt { "Move" } else { "Copy" };
                    format!("{verb} {text}")
                }
            };
            draw_drag_hint(app, ui, p, label);
        }
    }
    // Leaving the window hands the drag over to Windows (Explorer, browsers...).
    let active = app.drag.as_ref().is_some_and(|d| d.active);
    // (Not during scripted tests: their pointer is not the real cursor.)
    if let (true, None, Some(hwnd), true) = (active, release, app.hwnd,
        app.steps.is_empty()) {
        if crate::win::cursor_outside(hwnd) {
            let drag = app.drag.take().unwrap();
            let result = app.drag_out(hwnd, &drag);
            app.release_pointer = Some(drag.button);
            match result {
                Ok(0) => {}
                Ok(_) => app.refresh_all(),
                Err(e) => app.toast(format!("Drag & drop: {e}")),
            }
            return;
        }
    }
    let Some((p, modifiers)) = release else { return };
    let drag = app.drag.take().unwrap();
    if !drag.active { return; }
    if app.bar_areas.iter().any(|r| r.contains(p)) {
        // On a button bar: start the button's program with the files.
        let files = app.dragged_paths(&drag);
        let ctx = ui.ctx().clone();
        app.drop_on_bar(&ctx, p, files, modifiers.shift);
        return;
    }
    if let Some(target) = app.drop_target.take() {
        finish_drop(app, &drag, target, p, modifiers);
        return;
    }
    if let Some(dest) = app.tree_folder_at(p) {
        // On a separate tree: into the folder under the pointer.
        finish_drop(app, &drag, DropTarget::Folder(Location::fs(dest)), p, modifiers);
        return;
    }
    // Drop on the panel's directory when no more specific target was hit.
    let target_side = [Side::Left, Side::Right].into_iter().find(|s| app.list_rects[s.index()].contains(p));
    let Some(ts) = target_side else { return };
    let tab = app.tab(ts);
    if ts == drag.side && drag.paths.is_empty() { return; }
    let dest_loc = tab.loc.clone();
    finish_drop(app, &drag, DropTarget::Folder(dest_loc), p, modifiers);
}

fn draw_drag_hint(app: &App, ui: &Ui, at: Pos2, label: String) {
    let ctx = ui.ctx();
    let bounds = ctx.content_rect().shrink(4.0);
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("dragtip")));
    let padding = vec2(5.0, 3.0);
    let galley = painter.layout(label, font(app), app.pal.text, (bounds.width() - 2.0 * padding.x).max(1.0));
    let size = galley.size() + 2.0 * padding;
    let offset = vec2(14.0, 10.0);
    let mut pos = at + offset;
    if pos.x + size.x > bounds.right() {
        pos.x = at.x - offset.x - size.x;
    }
    if pos.y + size.y > bounds.bottom() {
        pos.y = at.y - offset.y - size.y;
    }
    let last = (bounds.max - size).max(bounds.min);
    let rect = Rect::from_min_size(pos.clamp(bounds.min, last), size);
    painter.rect(rect, 3.0, app.pal.bar, Stroke::new(1.0, app.pal.border), StrokeKind::Inside);
    painter.galley(rect.min + padding, galley, app.pal.text);
}

fn handle_external_drop(app: &mut App, ui: &mut Ui) {
    use crate::win::drop_target::{Payload, Receiver};
    if let Some(event) = app.external_drop.as_ref().and_then(Receiver::take) {
        let point = event.position(app.ppp);
        if app.external_drop.as_ref().and_then(|drop| drop.position(app.ppp)).is_some() {
            ui.ctx().request_repaint();
        }
        if !app.main_input_available() { return; }
        match event.payload {
            Payload::Files(paths) => handle_dropped_files(app, ui.ctx(), paths, Some(point), event.modifiers),
            Payload::Shortcut(shortcut) => handle_web_shortcut(app, ui.ctx(), point, shortcut),
        }
        return;
    }
    let dropped: Vec<std::path::PathBuf> = ui.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect());
    if dropped.is_empty() {
        return;
    }
    let (point, modifiers) = ui.input(|i| (i.pointer.latest_pos(), i.modifiers));
    handle_dropped_files(app, ui.ctx(), dropped, point, modifiers);
}

pub(crate) fn link_drop_area(app: &App, side: Side) -> Rect {
    let tab = app.tab(side);
    if tab.loc.fs_path().is_none() || tab.view == ViewMode::Tree || (app.quick_view && side != app.active) {
        Rect::NOTHING
    } else {
        app.list_rects[side.index()]
    }
}

fn handle_web_shortcut(app: &mut App, ctx: &egui::Context, point: Pos2, shortcut: crate::internet_shortcut::InternetShortcut) {
    let side = [Side::Left, Side::Right].into_iter().find(|&side| link_drop_area(app, side).contains(point));
    let Some(directory) = side.and_then(|side| app.tab(side).loc.fs_path()).map(std::path::Path::to_path_buf) else { return };
    let directory = match app.drop_target.take() {
        Some(DropTarget::Unavailable) => return,
        Some(DropTarget::Folder(loc)) => loc.fs_path().map_or(directory, std::path::Path::to_path_buf),
        _ => directory,
    };
    app.drop_web_shortcut(shortcut, directory, ctx);
}

fn handle_dropped_files(app: &mut App, ctx: &egui::Context, dropped: Vec<std::path::PathBuf>, p: Option<Pos2>, modifiers: egui::Modifiers) {
    if let Some(at) = p.filter(|at| app.bar_areas.iter().any(|r| r.contains(*at))) {
        app.drop_on_bar(ctx, at, dropped, modifiers.shift);
        return;
    }
    if let Some(target) = app.drop_target.take() {
        app.drop_at_target(dropped.into_iter().map(crate::ops::Source::Fs).collect(), target, modifiers);
        return;
    }
    if let Some(dest) = p.and_then(|at| app.tree_folder_at(at)) {
        app.drop_into_folder(dropped.into_iter().map(crate::ops::Source::Fs).collect(), &dest, false);
        return;
    }
    let side = p
        .and_then(|p| [Side::Left, Side::Right].into_iter().find(|s| app.panel_rects[s.index()].contains(p)))
        .unwrap_or(app.active);
    let loc = app.tab(side).loc.clone();
    if loc.fs_path().is_none() && !matches!(loc, Location::Archive { .. } | Location::Remote { .. }) {
        return;
    }
    let src_dir = dropped[0].parent().map(|p| p.to_path_buf());
    app.dialog = Some(crate::dialogs::Dialog::Transfer {
        mv: false,
        label: format!("Copy {} dropped item(s) to:", dropped.len()),
        sources: dropped.into_iter().map(crate::ops::Source::Fs).collect(),
        target: format!("{}*.*", loc.transfer_path()),
        src_dir,
        verify: app.cfg.verify_copy && loc.fs_path().is_some(),
        extra: Default::default(),
        init: true,
    });
}

// ---- popup menu (hotlist, history, drives, context) --------------------------------------

const PRINT_SUBMENU_AREA: &str = "mc-print-submenu";

pub fn draw_popup(app: &mut App, ctx: &egui::Context) {
    if app.popup.as_ref().is_some_and(|popup| popup.start_route.is_some() || app.custom_menu.is_some() && popup.menu.is_some()) {
        let command = ctx.input(|input| input.events.iter().find_map(|event| match event {
            egui::Event::Key { key, modifiers, pressed: true, repeat: false, .. } if modifiers.is_none() => app.custom_menu_mnemonic(*key),
            _ => None,
        }));
        if let Some(command) = command {
            app.popup = None;
            app.menu_focus = None;
            app.pending.push(command);
            return;
        }
    }
    let menu_count = app.menu_count();
    let Some(popup) = &mut app.popup else { return };
    let mut layout = crate::menu::Layout::new(ctx);
    let n = popup.items.len();
    let was_history = matches!(popup.placement, PopupPlacement::CommandHistory);
    let path_completion = matches!(popup.placement, PopupPlacement::PathCompletion(_));
    let header_completion = if let PopupPlacement::PathCompletion(side) = popup.placement { side } else { None };
    let tab_completion = path_completion && app.cfg.complete_tab != 0;
    let previous_selection = popup.sel;
    // Keyboard navigation.
    let (up, down, enter, esc, left, right) = ctx.input_mut(|i| {
        (
            i.consume_key(egui::Modifiers::NONE, Key::ArrowUp) || was_history && i.consume_key(egui::Modifiers::CTRL, Key::ArrowUp),
            i.consume_key(egui::Modifiers::NONE, Key::ArrowDown) || was_history && i.consume_key(egui::Modifiers::CTRL, Key::ArrowDown)
                || tab_completion && i.consume_key(egui::Modifiers::NONE, Key::Tab),
            i.consume_key(egui::Modifiers::NONE, Key::Enter),
            i.consume_key(egui::Modifiers::NONE, Key::Escape) || i.consume_key(egui::Modifiers::NONE, Key::F10),
            i.consume_key(egui::Modifiers::NONE, Key::ArrowLeft),
            i.consume_key(egui::Modifiers::NONE, Key::ArrowRight),
        )
    });
    let print_was_open = popup.print_submenu.is_some();
    let dismiss_print = print_was_open && (left || esc);
    if dismiss_print {
        popup.print_submenu = None;
    }
    let mut open_print = !print_was_open && (right || enter)
        && popup.items.get(popup.sel).is_some_and(|item| item.cmd == Some(Cmd::PrintMenu));
    if let Some(route) = &popup.start_route {
        let next = if (left || esc) && !route.is_empty() {
            Some(route[..route.len() - 1].to_vec())
        } else if right && let Some(Cmd::StartSubmenu(next)) = popup.items.get(popup.sel).and_then(|row| row.cmd.as_ref())
            && next.len() > route.len() && next.starts_with(route) {
            Some(next.clone())
        } else { None };
        if let Some(next) = next {
            app.popup = None;
            app.pending.push(Cmd::StartSubmenu(next));
            return;
        }
    }
    // Main menus: Left/Right move to the neighbouring menu.
    if let (Some(m), true) = (popup.menu, left || right)
        && !print_was_open && !open_print && popup.start_route.as_ref().is_none_or(Vec::is_empty)
    {
        let command = if left && !popup.menu_route.is_empty() {
            let mut up = popup.menu_route.clone();
            up.pop();
            Cmd::CustomMenuBranch(m, up)
        } else if right && let Some(command @ (Cmd::CustomMenuBranch(..) | Cmd::CustomViewMenu(_))) = popup.items.get(popup.sel).and_then(|row| row.cmd.clone()) {
            command
        } else {
            let next = if right { (m + 1) % menu_count } else { (m + menu_count - 1) % menu_count };
            Cmd::MenuOpen(next)
        };
        app.popup = None;
        app.pending.push(command);
        return;
    }
    let selectable = |i: usize, items: &[crate::app::PopupItem]| items[i].cmd.is_some();
    if let Some(submenu) = &mut popup.print_submenu {
        let count = submenu.items.len();
        if up {
            submenu.sel = (submenu.sel + count - 1) % count;
        } else if down {
            submenu.sel = (submenu.sel + 1) % count;
        }
    } else if up || down {
        for _ in 0..n {
            popup.sel = if up { (popup.sel + n - 1) % n } else { (popup.sel + 1) % n };
            if selectable(popup.sel, &popup.items) {
                break;
            }
        }
    }
    // A disabled row under the mouse is an anchor for arrows, never a command.
    if popup.reveal_selection && !selectable(popup.sel, &popup.items)
        && let Some(i) = (0..n).find(|&i| selectable(i, &popup.items))
    {
        popup.sel = i;
    }
    let mut chosen: Option<Cmd> = None;
    let mut close = esc && !dismiss_print;
    let mut print_row = None;
    let screen = ctx.content_rect();
    let style = ctx.global_style();
    let frame = layout.frame(ctx);
    let margin = frame.total_margin().sum();
    let main_menu = popup.menu.is_some();
    let start_menu = popup.start_route.is_some();
    let drive_menu = matches!(popup.placement, PopupPlacement::Drive(_));
    let places_menu = matches!(popup.placement, PopupPlacement::Places(_));
    let directory_history = matches!(popup.placement, PopupPlacement::DirectoryHistory(_));
    let history_icons = directory_history && app.cfg.history_settings.icons;
    if directory_history {
        match app.cfg.history_settings.font.as_str() {
            "" | "0" => layout.font = FontId::proportional(app.cfg.font_size),
            "1" => {}
            _ => {
                let family = egui::FontFamily::Name(crate::fonts::HISTORY_FAMILY.into());
                if ctx.fonts(|fonts| fonts.definitions().families.contains_key(&family)) {
                    layout.font.family = family;
                }
            }
        }
        if history_icons { layout.column += 22.0; }
    }
    if drive_menu {
        layout.column = DRIVE_MENU_ICON_COLUMN;
    } else if places_menu {
        layout.column = PLACE_MENU_ICON_SIZE + 6.0;
    } else if was_history || path_completion {
        layout.column = 0.0;
    }
    let row_h = if places_menu { layout.height().max(PLACE_MENU_ICON_SIZE + 4.0) } else { layout.height() };
    let anchor = match popup.placement {
        PopupPlacement::Drive(side) => ctx.read_response(egui::Id::unique(("drivecombo", side.index()))),
        PopupPlacement::Places(side) => ctx.read_response(egui::Id::unique(("hdrplaces", side.index()))),
        PopupPlacement::CommandHistory if app.cfg.show_cmdline => ctx.read_response(egui::Id::unique("cmdline-preview")),
        PopupPlacement::PathCompletion(None) => ctx.read_response(egui::Id::unique("cmdline")),
        PopupPlacement::PathCompletion(Some(side)) => ctx.read_response(egui::Id::unique(("path-edit", side.index()))),
        _ => None,
    };
    let width = if let Some(field) = anchor.as_ref().filter(|_| was_history || path_completion) {
        (field.rect.width() - margin.x).max(1.0)
    } else {
        layout.width(ctx, popup.items.iter().map(|i| (i.label.as_str(), i.detail.as_str())))
            .clamp(if places_menu { 112.0 } else { 200.0 }, (screen.width() - 20.0).max(200.0))
    }.min((screen.width() - margin.x).max(1.0));

    // Let diagonal pointer movement reach the child before selecting another parent row.
    let towards_print = popup.print_submenu.is_some()
        && ctx.memory(|m| m.area_rect(egui::Id::unique(PRINT_SUBMENU_AREA)))
            .is_some_and(|rect| ctx.input(|i| i.pointer.is_moving_towards_rect(&rect)));
    let mut render_items = |ui: &mut Ui, max_h: f32| {
        let previous_height = ui.available_height();
        // An Area uses its last measured size as the starting layout bound.
        // Give the scroll area the current space so a shorter popup cannot cap it.
        ui.set_max_height(max_h);
        ui.set_width(width);
        let scroll_id = "popup-items";
        if popup.reveal_selection {
            let state_id = ui.make_persistent_id(egui::IdSalt::new(scroll_id));
            egui::scroll_area::State::default().store(ctx, state_id);
        }
        egui::ScrollArea::vertical().id_salt(scroll_id).min_scrolled_height(0.0).animated(false).show(ui, |ui| {
            let row_width = ui.available_width();
            let tracking = !popup.reveal_selection && !up && !down && !left && !right && !enter && !esc && !towards_print
                && ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO);
            // Reserve one background behind all rows. A later hover can supersede an earlier row.
            let background = ui.painter().add(egui::Shape::Noop);
            let mut highlight = None;
            for (i, item) in popup.items.iter().enumerate() {
                if item.cmd.is_none() && item.label.is_empty() {
                    if ui.separator().hovered() && tracking {
                        popup.sel = i;
                        popup.print_submenu = None;
                    }
                    continue;
                }
                let sense = if item.cmd.is_some() { Sense::click() } else { Sense::hover() };
                let (r, resp) = ui.allocate_exact_size(vec2(row_width, row_h), sense);
                let is_print = item.cmd == Some(Cmd::PrintMenu);
                if is_print && r.intersects(ui.clip_rect()) {
                    print_row = Some(r);
                }
                if tracking && resp.hovered() {
                    popup.sel = i;
                    if is_print {
                        open_print = popup.print_submenu.is_none();
                    } else {
                        popup.print_submenu = None;
                    }
                }
                if i == popup.sel && item.cmd.is_some() {
                    highlight = Some((i, r));
                    if popup.reveal_selection || up || down {
                        ui.scroll_to_rect(r, None);
                    }
                }
                let row = crate::menu::Row {
                    label: &item.label, detail: &item.detail, enabled: item.cmd.is_some(), checked: item.checked,
                };
                layout.paint_with_mnemonic(ui, r, &row, item.mnemonic);
                if places_menu
                    && let Some(Cmd::OpenPlace(_, place)) = item.cmd
                    && let Some(icon) = app.icons.for_place(place)
                {
                    let center = pos2(r.left() + crate::menu::INSET + PLACE_MENU_ICON_SIZE * 0.5, r.center().y);
                    let rect = Rect::from_center_size(center, egui::Vec2::splat(PLACE_MENU_ICON_SIZE));
                    ui.painter().image(icon, rect, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
                }
                if history_icons {
                    let icon = match &item.cmd {
                        Some(Cmd::FrequentFolder(_)) => Some(Icon::Folder),
                        Some(Cmd::HistoryGoto(index)) => app.panels[app.active.index()].tab().history.get(*index).map(|location| {
                            match location {
                                Location::Remote { .. } | Location::Network(_) | Location::Wfx { .. } => Icon::Network,
                                Location::Archive { .. } => Icon::Pack,
                                _ => Icon::Folder,
                            }
                        }),
                        _ => None,
                    };
                    if let Some(icon) = icon {
                        let at = pos2(r.left() + crate::menu::INSET, r.center().y - 7.0);
                        paint_icons::paint(ui.painter(), Rect::from_min_size(at, vec2(14.0, 14.0)), icon, layout.palette.text);
                    }
                }
                if drive_menu {
                    let color = layout.palette.text;
                    let left = r.left() + crate::menu::INSET;
                    let icon_r = Rect::from_min_size(pos2(left, r.center().y - DRIVE_ICON_SIZE * 0.5), vec2(DRIVE_ICON_SIZE, DRIVE_ICON_SIZE));
                    match item.cmd {
                        Some(Cmd::GotoDrive(side, letter)) => {
                            paint_drive_icon(&mut app.icons, ui.painter(), letter, icon_r, color);
                            if let Some(cmd) = drive_context_menu(ui, &resp, side, letter) {
                                chosen = Some(cmd);
                                close = true;
                            }
                        }
                        Some(Cmd::BrowseNetwork(_) | Cmd::GotoRemoteDrive(_, _)) => paint_icons::paint(ui.painter(), icon_r, Icon::Network, color),
                        _ => {}
                    }
                }
                if start_menu {
                    let size = 16.0;
                    let icon = Rect::from_min_size(pos2(r.left() + crate::menu::INSET, r.center().y - size * 0.5), vec2(size, size));
                    let color = layout.palette.text;
                    match &item.cmd {
                        Some(Cmd::RunButton { button, .. }) => {
                            let source = crate::bar_ui::cached_icon_source(&mut app.bar_icons, button);
                            crate::bar_ui::paint_icon_source(&mut app.icons, ui.painter(), icon, source, color, app.ppp);
                        }
                        Some(Cmd::StartSubmenu(_)) if item.detail == "›" => paint_icons::paint(ui.painter(), icon, Icon::Folder, color),
                        _ => {}
                    }
                }
                if is_print && resp.clicked() {
                    open_print = popup.print_submenu.is_none();
                } else if resp.clicked() && item.cmd.is_some() {
                    chosen = item.cmd.clone();
                    close = true;
                }
            }
            if let Some((i, rect)) = highlight && i == popup.sel {
                ui.painter().set(background, layout.highlight(rect));
            }
        });
        if !ui.is_sizing_pass() {
            popup.reveal_selection = false;
            if (previous_height - ui.min_size().y).abs() > 1.0 {
                ui.ctx().request_repaint();
            }
        }
    };
    let area = if let Some(anchor) = &anchor {
        const GAP: f32 = 2.0;
        let above = anchor.rect.top() - screen.top() - GAP;
        let below = screen.bottom() - anchor.rect.bottom() - GAP;
        let wanted = n as f32 * row_h + (n - 1) as f32 * style.spacing.item_spacing.y + margin.y;
        let open_above = if was_history || path_completion { above >= wanted || above >= below } else { below < wanted && above > below };
        let (align, height) = if open_above { (egui::RectAlign::TOP_START, above) } else { (egui::RectAlign::BOTTOM_START, below) };
        egui::Popup::from_response(anchor)
            .align(align)
            .align_alternatives(&[])
            .gap(GAP)
            .width(width + margin.x)
            .frame(frame)
            .close_behavior(egui::PopupCloseBehavior::IgnoreClicks)
            .show(|ui| render_items(ui, (height - margin.y).max(1.0)))
    } else {
        let pos = popup.menu.and_then(|index| app.menu_rects.get(index)).map(|r| r.left_bottom()).unwrap_or_else(|| match popup.placement {
            PopupPlacement::Point(pos) | PopupPlacement::DirectoryHistory(pos) => pos,
            PopupPlacement::Drive(side) | PopupPlacement::Places(side) => app.panel_rects[side.index()].left_top() + vec2(4.0, 40.0),
            PopupPlacement::PathCompletion(Some(side)) => app.list_rects[side.index()].left_top(),
            PopupPlacement::CommandHistory | PopupPlacement::PathCompletion(None) => app.list_rects[app.active.index()].left_bottom() + vec2(20.0, -(20.0 * n.min(15) as f32 + 30.0)),
        });
        let bounds = if main_menu { screen.with_min_y(pos.y.clamp(screen.top(), screen.bottom())) } else { screen };
        Some(egui::Area::new(egui::Id::unique("mc-popup"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .constrain_to(bounds)
            .show(ctx, |ui| frame.show(ui, |ui| render_items(ui, (bounds.height() - margin.y).max(1.0))).inner))
    };
    let submenu_area = if !close
        && let (Some(submenu), Some(row), Some(parent)) = (&mut popup.print_submenu, print_row, area.as_ref())
    {
        let child = draw_print_submenu(ctx, &layout, submenu, row, parent.response.rect, enter);
        if let Some(cmd) = child.inner {
            chosen = Some(cmd);
            close = true;
        }
        Some(child.response.rect)
    } else {
        None
    };
    if !close && !open_print && !print_was_open && (enter || was_history && (left || right)) {
        chosen = popup.items[popup.sel].cmd.clone();
        close = chosen.is_some();
    }
    // Click outside closes (ignore the click that opened the popup).
    let clicked_outside = ctx.input(|i| i.pointer.any_pressed())
        && popup.opened.elapsed() > std::time::Duration::from_millis(150)
        && ctx.pointer_interact_pos().is_some_and(|p| {
            area.as_ref().is_some_and(|a| !a.response.rect.contains(p))
                && submenu_area.is_none_or(|rect| !rect.contains(p))
                && !(places_menu && anchor.as_ref().is_some_and(|button| button.rect.contains(p)))
                && !(main_menu && app.menu_rects.iter().any(|rect| rect.contains(p)))
        });
    if clicked_outside {
        close = true;
    }
    if close {
        app.popup = None;
        if main_menu {
            app.menu_focus = None;
        }
        if (was_history || path_completion && !clicked_outside) && chosen.is_none() {
            if let Some(side) = header_completion {
                ctx.memory_mut(|m| m.request_focus(egui::Id::unique(("path-edit", side.index()))));
            } else {
                app.focus_command_line(ctx);
            }
        } else if clicked_outside && header_completion.is_some()
            && anchor.as_ref().is_none_or(|field| ctx.pointer_interact_pos().is_none_or(|pos| !field.rect.contains(pos)))
        {
            app.path_edit = None;
        }
    } else if was_history && popup.sel != previous_selection {
        // The command field was drawn before the popup changed its selection.
        ctx.request_repaint();
    }
    if !close && open_print {
        app.pending.push(Cmd::PrintMenu);
        ctx.request_repaint();
    }
    if let Some(c) = chosen {
        // Command history entries go back to the command line for editing.
        if was_history && let Cmd::Run(line) = c {
            app.accept_history_entry(ctx, line);
            return;
        }
        app.pending.push(c);
    }
}

fn draw_print_submenu(
    ctx: &egui::Context, layout: &crate::menu::Layout, submenu: &mut crate::app::PrintSubmenu,
    row: Rect, parent: Rect, enter: bool,
) -> egui::InnerResponse<Option<Cmd>> {
    let screen = ctx.content_rect();
    let frame = layout.frame(ctx);
    let margin = frame.total_margin().sum();
    let width = layout.width(ctx, submenu.items.iter().map(|item| (item.label.as_str(), item.detail.as_str())))
        .min((screen.width() - margin.x).max(1.0));
    let total_width = width + margin.x;
    let right_space = screen.right() - parent.right();
    let left_space = parent.left() - screen.left();
    let x = if total_width <= right_space || right_space >= left_space {
        parent.right()
    } else {
        parent.left() - total_width
    };
    let pos = pos2(x, row.top() - margin.y * 0.5);
    egui::Area::new(egui::Id::unique(PRINT_SUBMENU_AREA))
        .order(egui::Order::Foreground)
        .fixed_pos(pos)
        .constrain_to(screen)
        .show(ctx, |ui| frame.show(ui, |ui| {
            ui.set_width(width);
            let tracking = ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO) && !enter;
            let mut selected = None;
            let background = ui.painter().add(egui::Shape::Noop);
            let mut highlight = None;
            for (i, item) in submenu.items.iter().enumerate() {
                let (rect, response) = ui.allocate_exact_size(vec2(width, layout.height()), Sense::click());
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::MenuItem, true, &item.label));
                if tracking && response.hovered() {
                    submenu.sel = i;
                }
                if response.clicked() {
                    selected = item.cmd.clone();
                }
                if i == submenu.sel {
                    highlight = Some(rect);
                }
                layout.paint(ui, rect, &crate::menu::Row {
                    label: &item.label, detail: &item.detail, enabled: true, checked: false,
                });
            }
            if let Some(rect) = highlight {
                ui.painter().set(background, layout.highlight(rect));
            }
            if enter {
                selected = submenu.items[submenu.sel].cmd.clone();
            }
            selected
        }).inner)
}

/// Mouse wheel movement this frame in list rows (positive = up), using the
/// Windows default of three lines per notch.
pub fn wheel_lines(ui: &Ui, row_h: f32, page: usize) -> isize {
    let dy = wheel_delta(ui, row_h, page, 3.0);
    if dy == 0.0 { 0 } else { (dy.abs().ceil() as isize).max(1) * dy.signum() as isize }
}

fn thumbnail_wheel(app: &mut App, ui: &Ui, side: Side, row_h: f32) {
    let mut delta = 0.0;
    ui.input_mut(|input| input.events.retain(|event| {
        if let egui::Event::MouseWheel { unit, delta: motion, modifiers, .. } = event
            && modifiers.ctrl && !modifiers.alt && !modifiers.shift && motion.y != 0.0
        {
            delta += match unit {
                egui::MouseWheelUnit::Point => motion.y / (3.0 * row_h),
                _ => motion.y,
            };
            return false;
        }
        true
    }));
    if delta == 0.0 { return; }
    let remainder = &mut app.tab_mut(side).zoom_remainder;
    if remainder.signum() == delta.signum() { delta += *remainder; }
    *remainder = delta.fract();
    let steps = delta as i32;
    if steps != 0 {
        let percent = app.cfg.thumbnails.stepped_zoom(steps);
        app.exec(ui.ctx(), Cmd::ThumbnailZoom { increase: steps > 0, percent: Some(percent) });
    }
}

fn wheel_delta(ui: &Ui, row_h: f32, page: usize, notch: f32) -> f32 {
    ui.input(|i| {
        i.events
            .iter()
            .map(|e| match e {
                egui::Event::MouseWheel { unit, delta, .. } => match unit {
                    egui::MouseWheelUnit::Line => delta.y * notch,
                    egui::MouseWheelUnit::Point => delta.y / row_h * (notch / 3.0),
                    egui::MouseWheelUnit::Page => delta.y * page as f32,
                },
                _ => 0.0,
            })
            .sum()
    })
}

#[cfg(test)]
pub(crate) mod tests {
    mod panel_performance;
    pub(crate) mod parameter_chains;

    #[test]
    fn browser_shortcut_drop_uses_the_folder_under_the_inactive_panel_pointer() {
        let root = tempfile::tempdir().unwrap();
        let left = root.path().join("left");
        let right = root.path().join("right");
        let folder = right.join("links");
        std::fs::create_dir(&left).unwrap();
        std::fs::create_dir(&right).unwrap();
        std::fs::create_dir(&folder).unwrap();
        let (mut app, ctx) = test_app(&left, ViewMode::Full);
        app.go(Side::Right, Location::fs(&right), None);
        app.active = Side::Left;
        draw_frame(&mut app, &ctx, vec![]);
        let point = link_drop_area(&app, Side::Right).center();
        app.drop_target = Some(DropTarget::Folder(Location::fs(&folder)));
        let shortcut = crate::internet_shortcut::InternetShortcut::new("https://example.test/", "Закладка").unwrap();
        handle_web_shortcut(&mut app, &ctx, point, shortcut);
        let file = folder.join("Закладка.url");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !file.exists() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(std::fs::read_to_string(file).unwrap(), "[InternetShortcut]\r\nURL=https://example.test/\r\n");
        assert_eq!(app.active, Side::Left);
        assert!(!left.join("Закладка.url").exists());
        assert!(!right.join("Закладка.url").exists());
        app.quick_view = true;
        assert_eq!(link_drop_area(&app, Side::Right), Rect::NOTHING);
    }

    use super::*;

    #[test]
    fn new_folder_dialog_creates_zip_tar_and_ftp_subfolders_and_preserves_a_file_collision() {
        use crate::remote::live_tests::servers;
        use std::{io::Write, time::{Duration, Instant}};

        let root = tempfile::tempdir().unwrap();
        let zip_path = root.path().join("archive.zip");
        let mut archive = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
        archive.start_file("file.txt", zip::write::SimpleFileOptions::default()).unwrap();
        archive.write_all(b"preserve").unwrap();
        drop(archive.finish().unwrap());
        let (mut app, ctx) = test_app(root.path(), ViewMode::Full);
        app.active = Side::Left;
        app.go(Side::Left, Location::Archive { archive: zip_path.clone(), inner: String::new() }, None);
        let mkdir = |app: &mut App, name: &str| {
            app.exec(&ctx, Cmd::MkDir);
            let Some(crate::dialogs::Dialog::Input { text, .. }) = &mut app.dialog else { panic!("Expected F7 dialog") };
            *text = name.into();
            draw_frame(app, &ctx, vec![]);
            draw_frame(app, &ctx, dialog_key(Key::Enter));
        };
        let wait = |app: &mut App, ready: &dyn Fn(&App) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(8);
            while !ready(app) {
                draw_frame(app, &ctx, vec![]);
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let finished = |app: &App| matches!(app.dialog, Some(crate::dialogs::Dialog::Message { .. }));
        mkdir(&mut app, "Резервная папка");
        wait(&mut app, &finished);
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::Message { error: false, .. })));
        assert!(crate::archive::ArchiveIndex::open(&zip_path).unwrap().items.iter()
            .any(|entry| entry.path == "Резервная папка" && entry.is_dir));
        app.dialog = None;
        let original = std::fs::read(&zip_path).unwrap();
        mkdir(&mut app, "file.txt/child");
        wait(&mut app, &finished);
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::Message { error: true, .. })));
        assert_eq!(std::fs::read(&zip_path).unwrap(), original);

        app.dialog = None;
        let tar_path = root.path().join("archive.tar");
        let mut tar = tar::Builder::new(std::fs::File::create(&tar_path).unwrap());
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o640);
        header.set_mtime(1_234_567);
        header.set_size(8);
        let long_name = format!("existing/{}/file.txt", "a".repeat(150));
        tar.append_data(&mut header, &long_name, b"preserve".as_slice()).unwrap();
        drop(tar.into_inner().unwrap());
        app.go(Side::Left, Location::Archive { archive: tar_path.clone(), inner: String::new() }, None);
        mkdir(&mut app, "Резервная папка");
        wait(&mut app, &finished);
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::Message { error: false, .. })));
        let mut tar = tar::Archive::new(std::fs::File::open(tar_path).unwrap());
        let mut entries = tar.entries().unwrap();
        let mut original = entries.next().unwrap().unwrap();
        assert_eq!(original.path().unwrap().to_string_lossy(), long_name);
        assert_eq!(original.header().mode().unwrap(), 0o640);
        assert_eq!(original.header().mtime().unwrap(), 1_234_567);
        let mut body = Vec::new();
        std::io::Read::read_to_end(&mut original, &mut body).unwrap();
        assert_eq!(body, b"preserve");
        let directory = entries.next().unwrap().unwrap();
        assert_eq!(directory.path().unwrap().to_string_lossy().trim_end_matches('/'), "Резервная папка");
        assert!(directory.header().entry_type().is_dir());
        assert!(entries.next().is_none());
        app.dialog = None;
        let remote_root = tempfile::tempdir().unwrap();
        let port = servers::ftp(remote_root.path(), None);
        app.startup_paths.push_back((Side::Left, format!("ftp://127.0.0.1:{port}"), false, false, crate::win::instance::TabOpen::Current));
        wait(&mut app, &|app| app.atab().loc.remote().is_some() && app.atab().loading.is_none());
        mkdir(&mut app, "<1-2>Folder [C]");
        wait(&mut app, &|app| app.atab().index_of("Folder 2").is_some());
        assert!(remote_root.path().join("Folder 1").is_dir());
        assert!(remote_root.path().join("Folder 2").is_dir());
    }

    #[test]
    fn shift_f4_downloads_existing_remote_file_and_preserves_a_late_name_collision() {
        use crate::dialogs::{ConfirmAction, Dialog};
        use crate::remote::live_tests::servers;
        use std::time::{Duration, Instant};

        let local = tempfile::tempdir().unwrap();
        let server = tempfile::tempdir().unwrap();
        let existing = server.path().join("existing.txt");
        std::fs::write(&existing, b"server original").unwrap();
        let port = servers::ftp(server.path(), None);
        let (mut app, ctx) = test_app(local.path(), ViewMode::Full);
        app.cfg.editor = "cmd.exe /d /c rem".into();
        app.active = Side::Left;
        app.startup_paths.push_back((Side::Left, format!("ftp://127.0.0.1:{port}"), false, false, crate::win::instance::TabOpen::Current));
        let wait = |app: &mut App, ready: &dyn Fn(&App) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(8);
            while !ready(app) {
                draw_frame(app, &ctx, vec![]);
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        wait(&mut app, &|app| app.atab().loc.remote().is_some() && app.atab().loading.is_none());
        let edit = |app: &mut App, name: &str| {
            let count = app.remote_edits.len();
            app.exec(&ctx, Cmd::EditNew);
            let Some(Dialog::Input { text, .. }) = &mut app.dialog else { panic!("Expected Shift+F4 dialog") };
            *text = name.into();
            draw_frame(app, &ctx, vec![]);
            draw_frame(app, &ctx, dialog_key(Key::Enter));
            wait(app, &|app| app.remote_edits.len() > count);
            app.remote_edits.last().unwrap().local.clone()
        };
        let downloaded = edit(&mut app, "existing.txt");
        assert_eq!(std::fs::read(&downloaded).unwrap(), b"server original");
        let fresh = edit(&mut app, "new.txt");
        assert_eq!(std::fs::metadata(&fresh).unwrap().len(), 0);
        let remote_new = server.path().join("new.txt");
        assert!(!remote_new.exists());
        std::fs::write(&remote_new, b"a concurrent addition").unwrap();
        std::fs::write(&fresh, b"edited").unwrap();
        let modification = std::fs::FileTimes::new().set_modified(std::time::SystemTime::now() + Duration::from_secs(2));
        std::fs::File::options().write(true).open(&fresh).unwrap().set_times(modification).unwrap();
        app.edits_checked = Instant::now() - Duration::from_secs(2);
        app.check_remote_edits();
        assert!(matches!(&app.dialog, Some(Dialog::Confirm { action: ConfirmAction::Upload(path, _, _, true), .. }) if path == &fresh));
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        let job = &app.jobs[0];
        wait_for_job(job, |progress| progress.conflict.is_some());
        job.decide(crate::ops::Decision::Skip);
        wait_for_job(job, |progress| progress.finished);
        assert_eq!(std::fs::read(remote_new).unwrap(), b"a concurrent addition");
        assert_eq!(std::fs::read(&fresh).unwrap(), b"edited");
        for path in [downloaded, fresh] {
            std::fs::remove_file(&path).unwrap();
            let _ = std::fs::remove_dir(path.parent().unwrap());
        }
    }

    #[test]
    fn archive_test_logs_failure_and_success_without_file_names() {
        use std::time::{Duration, Instant};
        let root = tempfile::tempdir().unwrap();
        let good = root.path().join("good.zip");
        let bad = root.path().join("bad.zip");
        let archive = zip::ZipWriter::new(std::fs::File::create(good).unwrap());
        drop(archive.finish().unwrap());
        std::fs::write(bad, b"broken zip").unwrap();
        let log = root.path().join("operations.log");
        let (mut app, ctx) = test_app(root.path(), ViewMode::Full);
        app.cfg.operation_log.enabled = true;
        app.cfg.operation_log.path = log.to_string_lossy().into_owned();
        app.cfg.operation_log.flags = crate::operation_log::ARCHIVES;
        for entry in &mut app.atab_mut().entries {
            entry.selected = matches!(entry.name.as_str(), "good.zip" | "bad.zip").into();
        }
        app.exec(&ctx, Cmd::TestArchive);
        let deadline = Instant::now() + Duration::from_secs(8);
        while app.dialog.is_none() {
            draw_frame(&mut app, &ctx, vec![]);
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::Message { error: true, .. })));
        let text = std::fs::read_to_string(log).unwrap();
        assert!(text.contains("Test archives: partial failure processed=1/2 bytes=0 errors=1"));
        assert!(!text.contains(".zip"));
    }

    #[test]
    fn checksum_verifier_logs_once_without_file_names() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("sensitive.txt"), b"").unwrap();
        std::fs::write(root.join("secret.sha256"), b"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  sensitive.txt\n").unwrap();
        let log = root.join("operations.log");
        let (mut app, ctx) = test_app(root, ViewMode::Full);
        app.cfg.operation_log.enabled = true;
        app.cfg.operation_log.path = log.to_string_lossy().into_owned();
        app.cfg.operation_log.flags = crate::operation_log::ARCHIVES;
        app.atab_mut().entries.iter_mut().find(|e| e.name == "secret.sha256").unwrap().selected = true.into();
        app.exec(&ctx, Cmd::VerifyChecksums);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while !log.exists() {
            draw_frame(&mut app, &ctx, vec![]);
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        draw_frame(&mut app, &ctx, vec![]);
        let recorded = std::fs::read_to_string(log).unwrap();
        assert_eq!(recorded.matches("Verify checksums: finished processed=1/1").count(), 1, "{recorded}");
        assert!(!recorded.contains("sensitive.txt") && !recorded.contains("secret.sha256"));
    }

    #[test]
    fn permanent_delete_warns_about_ignored_children_even_with_standard_confirmation_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("folder");
        std::fs::create_dir(&source).unwrap();
        let private = source.join("ignore.bak");
        std::fs::write(&private, "preserve").unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
        app.cfg.confirm_delete = false;
        app.ignored = std::sync::Arc::new(crate::ignore_list::IgnoreList::parse("*.bak"));
        app.delete_confirmed(vec![crate::ops::Source::Fs(source.clone())], false);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            draw_frame(&mut app, &ctx, vec![]);
            if matches!(app.dialog, Some(crate::dialogs::Dialog::Confirm {
                action: crate::dialogs::ConfirmAction::DeleteIncludingIgnored(_), ..
            })) { break; }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        assert!(app.jobs.is_empty() && private.is_file());
    }

    #[test]
    fn command_line_alias_keeps_argument_ranges_and_quoting_until_the_run_dialog() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
        app.cfg.file = dir.path().join("mcommander.ini");
        std::fs::write(app.user_command_file(),
            "[em_sample]\ncmd=notepad.exe\nparam=? /first=%A1 /last=%A-1 /range=%A2-3 /tail=%A3+ /rest=%A\n").unwrap();
        app.cfg.import_tc(&crate::ini::Ini::parse("[Alias]\nreport=em_sample\n"));
        app.cfg.save().unwrap();
        app.cfg = crate::config::Config::load(app.cfg.file.clone());
        app.run_command_line(r#"REPORT "Мои файлы.txt" two three four"#, false);
        let Some(crate::dialogs::Dialog::RunParams(run)) = app.dialog.take() else {
            panic!("alias should open the parameter confirmation before starting the program");
        };
        assert_eq!(run.args, r#"/first="Мои файлы.txt" /last=four /range=two three /tail=three four /rest="Мои файлы.txt" two three four"#);
        draw_frame(&mut app, &ctx, vec![]);
    }

    #[test]
    fn numbered_sort_parameters_keep_secondary_columns_and_restore_direction() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.log"), b"larger").unwrap();
        std::fs::write(root.path().join("z.log"), b"x").unwrap();
        let (mut app, ctx) = test_app(root.path(), ViewMode::Full);
        app.active = Side::Left;
        for command in ["cm_RightByExt 1", "cm_RightBySize 5", "cm_RightNegOrder 8", "cm_RightByName 1", "cm_RightNegOrder 9"] {
            app.exec(&ctx, crate::buttonbar::parameterized(command).unwrap());
        }
        let tab = app.tab(Side::Right);
        assert_eq!(tab.sort.column, SortColumn::Ext);
        assert_eq!(tab.secondary.len(), 1);
        assert!(tab.index_of("z.log") < tab.index_of("a.log"));
        assert_eq!(app.active, Side::Left);
        app.exec(&ctx, crate::buttonbar::parameterized("6303 4").unwrap());
        let tab = app.tab(Side::Right);
        assert!(tab.index_of("a.log") < tab.index_of("z.log"));
    }

    #[test]
    fn custom_columns_persist_and_numbered_commands_sort_the_intended_panel() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.txt"), b"a").unwrap();
        std::fs::write(root.path().join("z.txt"), b"larger").unwrap();
        let (mut app, ctx) = test_app(root.path(), ViewMode::Full);
        let ini = crate::ini::Ini::parse(concat!(
            "[ColumnSet0]\nName=File details\nNameWidth=128\nStretch=0\nScroll=1\n",
            "Field0=2\nTitle0=Bytes on disk\nWidth0=112\nRight0=1\n",
            "Field1=6\nTitle1=Creation time\nWidth1=128\n",
        ));
        app.cfg.column_sets = crate::custom_columns::read(&ini);
        app.active = Side::Left;
        app.exec(&ctx, crate::commands::tc_command("cm_RightCustomView1").unwrap().cmd.clone());
        assert_eq!(app.active, Side::Left);
        assert_eq!(app.tab(Side::Right).view, ViewMode::Custom(0));
        app.exec(&ctx, crate::commands::tc_command("6302").unwrap().cmd.clone());
        let tab = app.tab(Side::Right);
        assert_eq!(tab.sort.column, SortColumn::Size);
        assert!(tab.index_of("z.txt") < tab.index_of("a.txt"));
        assert!(tab.entries[tab.index_of("a.txt").unwrap()].created.is_some());
        let frame = render_frame(&mut app, &ctx, egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 620.0))),
            ..Default::default()
        });
        assert!(popup_label_visible(&frame, "Creation time"));
        app.save_config();
        let saved = crate::config::Config::load(app.cfg.file.clone());
        assert_eq!(saved.column_sets, app.cfg.column_sets);
        assert_eq!(saved.right.view, ViewMode::Custom(0));
        app.cfg.column_sets.clear();
        app.save_config();
        assert!(crate::config::Config::load(app.cfg.file.clone()).column_sets.is_empty());
    }

    #[test]
    fn drop_targets_keep_the_selected_folder_archive_and_files() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("sub dir");
        let archive = root.path().join("archive.zip");
        let file = root.path().join("selected.txt");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(&archive, b"").unwrap();
        std::fs::write(&file, b"selected").unwrap();
        let (mut app, _) = test_app(root.path(), ViewMode::Full);
        let tab = app.tab(Side::Right);
        let target = |name| entry_drop_location(&tab.loc, &tab.entries[tab.index_of(name).unwrap()]);
        let Some(Location::Archive { archive: candidate, inner }) = target("archive.zip") else {
            panic!("expected a writable archive destination");
        };
        assert_eq!(candidate, archive);
        assert!(inner.is_empty());
        assert!(target("selected.txt").is_none());
        let dest = target("sub dir").unwrap();
        assert_eq!(dest.fs_path(), Some(folder.as_path()));
        app.drop_at_target(vec![crate::ops::Source::Fs(file.clone())], DropTarget::Folder(dest), egui::Modifiers::ALT);
        let Some(crate::dialogs::Dialog::Transfer { mv, sources, target, .. }) = app.dialog.take() else {
            panic!("expected the drop to open the transfer dialog");
        };
        assert!(mv);
        assert!(matches!(sources.as_slice(), [crate::ops::Source::Fs(path)] if path == &file));
        assert!(target.contains("sub dir"));
        app.drop_at_target(vec![crate::ops::Source::Fs(file.clone())], DropTarget::Key(Cmd::View), egui::Modifiers::NONE);
        assert_eq!(app.viewers.len(), 1);
        assert!(file.is_file());

        let parent = FileEntry::parent_entry(None, crate::format::ATTR_DIRECTORY);
        let share = Location::fs(r"\\server\share\");
        assert_eq!(entry_drop_location(&share.child_dir("sub dir"), &parent), Some(share.clone()));
        assert!(entry_drop_location(&share, &parent).is_none());
        let nested = |archive| Location::Archive { archive, inner: "one/two".into() };
        assert_eq!(entry_drop_location(&nested(archive.clone()), &parent), Some(Location::Archive { archive, inner: "one".into() }));
        assert!(entry_drop_location(&nested(root.path().join("read-only.rar")), &parent).is_none());
    }

    #[test]
    fn dropping_on_the_parent_row_applies_the_action_to_all_dragged_entries() {
        use egui::{Event, Modifiers};

        for (view, side, modifiers) in [
            (ViewMode::Full, Side::Left, Modifiers::NONE),
            (ViewMode::Brief, Side::Right, Modifiers::SHIFT),
            (ViewMode::Full, Side::Left, Modifiers::ALT),
            (ViewMode::Thumbs, Side::Left, Modifiers::CTRL | Modifiers::SHIFT),
        ] {
            let root = tempfile::tempdir().unwrap();
            let source = root.path().join("Исходная папка").join("inner");
            let other = root.path().join("Другая панель").join("inner");
            std::fs::create_dir_all(source.join("folder")).unwrap();
            std::fs::create_dir_all(&other).unwrap();
            std::fs::write(source.join("folder").join("nested.txt"), b"nested").unwrap();
            std::fs::write(source.join("report.txt"), b"report").unwrap();
            std::fs::write(source.join("unmarked.txt"), b"unmarked").unwrap();
            let dest = if side == Side::Left { source.parent() } else { other.parent() }.unwrap();
            if modifiers.ctrl {
                std::fs::write(dest.join("folder(1).lnk"), b"existing link").unwrap();
            }

            let (mut app, ctx) = test_app(&source, view);
            app.go(Side::Right, Location::fs(&other), None);
            app.tab_mut(Side::Right).view = view;
            let tab = app.tab_mut(Side::Left);
            for name in ["folder", "report.txt"] {
                tab.toggle(tab.index_of(name).unwrap());
            }
            let frame = draw_frame(&mut app, &ctx, vec![]);
            let start = filename_pos(&app, &frame, Side::Left, "report.txt");
            let target = filename_pos(&app, &frame, side, "[..]");
            draw_frame(&mut app, &ctx, pointer_button(start, true, Modifiers::NONE));
            let frame = draw_frame(&mut app, &ctx, vec![Event::PointerMoved(target)]);
            assert!(app.drag.as_ref().is_some_and(|drag| drag.active), "One movement to [..] should start the drag in {view:?}");
            assert!(frame.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(rect)
                if rect.stroke.color == app.pal.accent && rect.rect.contains(target))), "Expected a drop outline in {view:?}");

            let mut release = pointer_button(target, false, modifiers);
            release.push(Event::ModifiersChanged(Modifiers::NONE));
            release.push(Event::PointerMoved(app.list_rects[side.index()].center()));
            draw_frame(&mut app, &ctx, release);
            assert!(app.drag.is_none());
            assert_eq!(app.tab(Side::Left).loc.fs_path(), Some(source.as_path()));
            assert_eq!(app.tab(Side::Right).loc.fs_path(), Some(other.as_path()));
            assert!(!dest.join("unmarked.txt").exists());
            if modifiers.ctrl {
                assert!(app.dialog.is_none());
                for name in ["folder(2).lnk", "report.txt(1).lnk"] {
                    assert!(std::fs::read(dest.join(name)).unwrap().starts_with(&[0x4c, 0, 0, 0]));
                }
                assert_eq!(std::fs::read(dest.join("folder(1).lnk")).unwrap(), b"existing link");
                assert!(source.join("report.txt").is_file());
                assert!(!dest.join("report.txt").exists());
            } else {
                let moving = modifiers.shift || modifiers.alt;
                assert!(matches!(&app.dialog, Some(crate::dialogs::Dialog::Transfer { mv, target, sources, .. })
                    if *mv == moving && target == &format!("{}*.*", Location::fs(dest).display()) && sources.len() == 2));
                assert!(!dest.join("report.txt").exists());
                draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
                wait_for_job(&app.jobs[0], |progress| progress.finished);
                assert_eq!(std::fs::read(dest.join("report.txt")).unwrap(), b"report");
                assert_eq!(std::fs::read(dest.join("folder").join("nested.txt")).unwrap(), b"nested");
                assert_eq!(source.join("report.txt").is_file(), !moving);
                assert_eq!(source.join("folder").is_dir(), !moving);
            }
        }
    }

    #[test]
    fn dropping_on_f3_views_the_dragged_file_and_keeps_the_hint_inside_the_window() {
        use egui::{Event, Modifiers, RawInput};

        let root = tempfile::tempdir().unwrap();
        let name = format!("z{}.txt", "Ш".repeat(96));
        std::fs::write(root.path().join(&name), b"dragged").unwrap();
        std::fs::write(root.path().join("a.txt"), b"other").unwrap();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 420.0));
        let render = |app: &mut App, ctx: &egui::Context, events| {
            render_frame(app, ctx, RawInput { screen_rect: Some(screen), events, ..Default::default() })
        };
        for selected in [false, true] {
            let (mut app, ctx) = test_app(root.path(), ViewMode::Full);
            ctx.set_embed_viewports(false);
            app.cfg.view_selected = selected;
            let tab = app.tab_mut(Side::Right);
            let index = tab.index_of(&name).unwrap();
            tab.toggle(tab.index_of("a.txt").unwrap());
            tab.toggle(index);
            let frame = render(&mut app, &ctx, vec![]);
            let list = app.list_rects[Side::Right.index()];
            let start = pos2(list.left() + 40.0, list.top() + (index as f32 + 0.5) * file_row_height(&app));
            let button = dialog_label(&frame, "F3 View");
            render(&mut app, &ctx, pointer_button(start, true, Modifiers::NONE));
            render(&mut app, &ctx, vec![Event::PointerMoved(button)]);
            let frame = render(&mut app, &ctx, vec![]);
            let label = if selected { "View selected files".into() } else { format!("View {name}") };
            let (hint, clip) = painted_text(&frame, screen).find(|(text, _)| text.galley.text() == label).unwrap();
            let hint_rect = Rect::from_min_size(hint.pos, hint.galley.size());
            assert!(!hint.galley.elided && screen.contains_rect(hint_rect) && clip.contains_rect(hint_rect));
            assert!(hint_rect.bottom() < button.y);
            if !selected {
                assert!(hint.galley.rows.len() > 1, "The full long name should wrap");
            }

            let frame = render(&mut app, &ctx, pointer_button(button, false, Modifiers::NONE));
            assert_eq!(app.viewers.len(), 1);
            assert!(app.dialog.is_none());
            let title = frame.viewport_output[&app.viewers[0].viewport_id()].builder.title.as_deref().unwrap();
            let expected = if selected { "a.txt" } else { name.as_str() };
            assert!(title.ends_with(&format!("{expected}]")), "Unexpected viewer title {title:?}");
            assert_eq!(app.tab(Side::Right).targets().len(), 2);
        }
    }

    #[test]
    fn dropping_on_f4_launches_the_configured_editor_for_the_dragged_file() {
        use egui::{Event, Modifiers};

        let root = tempfile::tempdir().unwrap();
        let name = "z Отчет с пробелами.txt";
        let input = root.path().join(name);
        let probe = root.path().join("editor-probe.bin");
        std::fs::write(&input, b"dragged file").unwrap();
        std::fs::write(root.path().join("a.txt"), b"other marked file").unwrap();
        let (mut app, ctx) = test_app(root.path(), ViewMode::Full);
        app.cfg.editor = "cmd.exe /d /c copy /b /y %1 editor-probe.bin".into();
        let tab = app.tab_mut(Side::Left);
        for file in ["a.txt", name] {
            tab.toggle(tab.index_of(file).unwrap());
        }
        let frame = draw_frame(&mut app, &ctx, vec![]);
        let start = filename_pos(&app, &frame, Side::Left, name);
        let button = dialog_label(&frame, "F4 Edit");
        draw_frame(&mut app, &ctx, pointer_button(start, true, Modifiers::NONE));
        draw_frame(&mut app, &ctx, vec![Event::PointerMoved(button)]);
        let frame = draw_frame(&mut app, &ctx, vec![Event::ModifiersChanged(Modifiers::SHIFT)]);
        assert!(popup_label_visible(&frame, "F4 Edit"));
        assert!(popup_label_visible(&frame, &format!("Edit {name}")));
        draw_frame(&mut app, &ctx, pointer_button(button, false, Modifiers::SHIFT));
        assert!(app.viewers.is_empty() && app.dialog.is_none());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !std::fs::read(&probe).is_ok_and(|bytes| bytes == b"dragged file") {
            assert!(std::time::Instant::now() < deadline, "Unexpected editor input: {:?}", std::fs::read(&probe));
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(std::fs::read(input).unwrap(), b"dragged file");
        assert_eq!(app.tab(Side::Left).targets().len(), 2);
    }

    #[test]
    fn custom_columns_pick_a_wdx_property_preview_it_and_persist_the_selected_unit() {
        let files = tempfile::tempdir().unwrap();
        let modules = tempfile::tempdir().unwrap();
        let plugin = crate::plugins::tests::build_fixture(modules.path());
        std::fs::write(files.path().join("Имя файла.txt"), b"content").unwrap();
        let (mut app, ctx) = test_app(files.path(), ViewMode::Full);
        app.cfg.plugins.push(crate::plugins::Plugin::new(plugin, crate::plugins::Kind::Content, true));
        let file = app.atab().index_of("Имя файла.txt").unwrap();
        app.atab_mut().set_cursor(file);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let render = |app: &mut App, events| render_frame(app, &ctx, egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 700.0))),
            events, ..Default::default()
        });
        let settle = |app: &mut App| {
            render(app, vec![]);
            render(app, vec![])
        };
        let click = |app: &mut App, label| {
            let pos = dialog_label(&settle(app), label);
            for pressed in [true, false] {
                render(app, pointer_button(pos, pressed, egui::Modifiers::NONE));
            }
        };
        let wait_for = |app: &mut App, label| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
            loop {
                if popup_label_visible(&settle(app), label) { break; }
                assert!(std::time::Instant::now() < deadline, "Missing label: {label}");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        app.exec(&ctx, Cmd::ConfigureColumns);
        click(&mut app, "New set");
        click(&mut app, "Add from property…");
        settle(&mut app);
        render(&mut app, vec![egui::Event::Text("FIXTURE LABEL".into())]);
        wait_for(&mut app, "Label");
        click(&mut app, "short");
        click(&mut app, "long");
        wait_for(&mut app, "Preview · Имя файла.txt");
        wait_for(&mut app, "Пример");
        click(&mut app, "Add column");
        wait_for(&mut app, "Пример");
        assert!(app.cfg.column_sets.is_empty());
        click(&mut app, "Add from property…");
        settle(&mut app);
        render(&mut app, dialog_key(Key::Escape));
        assert!(popup_label_visible(&settle(&mut app), "Custom columns"));
        click(&mut app, "OK");
        let saved = crate::config::Config::load(app.cfg.file.clone());
        let expected = crate::plugins::content::Reference::parse("[=fixture.Label.long]");
        assert_eq!(saved.column_sets[0].reference(5), expected);
        assert!(saved.column_sets[0].reference(6).is_none());
        app.exec(&ctx, Cmd::ColumnSet(0));
        wait_for(&mut app, "Пример");
    }

    #[test]
    fn custom_columns_show_built_in_property_preview_and_keep_actions_visible_on_small_windows() {
        let files = tempfile::tempdir().unwrap();
        std::fs::write(files.path().join("sample.bin"), vec![0; 2048]).unwrap();
        let (mut app, ctx) = test_app(files.path(), ViewMode::Full);
        let sample = app.atab().index_of("sample.bin").unwrap();
        app.atab_mut().set_cursor(sample);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let render = |app: &mut App, events| {
            let mut input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 520.0))),
                events, ..Default::default()
            };
            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(1.5);
            render_frame(app, &ctx, input)
        };
        let click = |app: &mut App, label| {
            render(app, vec![]);
            let pos = dialog_label(&render(app, vec![]), label);
            for pressed in [true, false] {
                render(app, pointer_button(pos, pressed, egui::Modifiers::NONE));
            }
        };
        app.exec(&ctx, Cmd::ConfigureColumns);
        click(&mut app, "New set");
        click(&mut app, "Add from property…");
        render(&mut app, vec![]);
        render(&mut app, vec![]);
        render(&mut app, vec![egui::Event::Text("size".into())]);
        let frame = render(&mut app, vec![]);
        assert!(popup_label_visible(&frame, "size") && popup_label_visible(&frame, "Number"));
        assert!(!popup_label_visible(&frame, "name"));
        for label in ["Add column", "Back"] {
            assert!(ctx.content_rect().contains(dialog_label(&frame, label)), "{label}");
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        while !popup_label_visible(&render(&mut app, vec![]), "2048") {
            assert!(std::time::Instant::now() < deadline, "Missing built-in preview");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        render(&mut app, dialog_key(Key::Enter));
        render(&mut app, vec![]);
        let frame = render(&mut app, vec![]);
        for label in ["OK", "Cancel"] {
            assert!(popup_label_visible(&frame, label), "{label} must be visible after Enter");
            assert!(ctx.content_rect().contains(dialog_label(&frame, label)), "{label}");
        }
        click(&mut app, "OK");
        assert_eq!(app.cfg.column_sets[0].reference(5), crate::plugins::content::Reference::parse("[=tc.size.bytes]"));
        app.exec(&ctx, Cmd::ColumnSet(0));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        loop {
            let frame = render_frame(&mut app, &ctx, egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 620.0))),
                ..Default::default()
            });
            if popup_label_visible(&frame, "2048") { break; }
            assert!(std::time::Instant::now() < deadline, "Missing built-in value");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    fn column_dialog_frame(app: &mut App, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
        let draw = |app: &mut App, events| render_frame(app, ctx, egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1240.0, 720.0))),
            events, ..Default::default()
        });
        draw(app, events);
        draw(app, vec![])
    }

    fn click_column_control(app: &mut App, ctx: &egui::Context, label: &str) {
        let frame = column_dialog_frame(app, ctx, vec![]);
        let (text, _) = painted_text(&frame, Rect::EVERYTHING)
            .skip_while(|(t, _)| !matches!(t.galley.text(), "Custom columns" | "Choose a file property"))
            .find(|(t, _)| t.galley.text() == label)
            .unwrap_or_else(|| panic!("Missing {label}"));
        let pos = text.pos + text.galley.size() * 0.5;
        for pressed in [true, false] {
            column_dialog_frame(app, ctx, pointer_button(pos, pressed, egui::Modifiers::NONE));
        }
    }

    #[test]
    fn custom_columns_scroll_to_the_reordered_row_in_a_full_set() {
        let files = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(files.path(), ViewMode::Full);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        app.cfg.theme = crate::config::ThemeMode::Dark;
        app.reapply_theme();
        let mut ini = String::from("[ColumnSet0]\nName=Photos\n");
        for i in 0..30 {
            ini.push_str(&format!("Field{i}=2\nTitle{i}=Property {i}\n"));
        }
        app.cfg.column_sets = crate::custom_columns::read(&crate::ini::Ini::parse(&ini));
        app.exec(&ctx, Cmd::ConfigureColumns);
        column_dialog_frame(&mut app, &ctx, vec![]);
        for _ in 0..30 {
            column_dialog_frame(&mut app, &ctx, modified_key(Key::PageDown, egui::Modifiers::CTRL));
        }
        let frame = column_dialog_frame(&mut app, &ctx, vec![]);
        let pane = dialog_label(&frame, "Column settings").x;
        let row_y = |name| painted_text(&frame, Rect::EVERYTHING).find(|(t, clip)|
            t.pos.x < pane - 64.0 && t.galley.text() == name && clip.contains(t.pos)
        ).unwrap_or_else(|| panic!("Row not visible: {name}")).0.pos.y;
        assert!(row_y("Property 29") < row_y("Property 0"));
        click_column_control(&mut app, &ctx, "OK");
        let mut saved = crate::ini::Ini::default();
        crate::custom_columns::write(&mut saved, &app.cfg.column_sets);
        assert_eq!(saved.get("ColumnSet0", "Title29"), Some("Property 0"));
    }
    #[test]
    fn custom_columns_keep_rows_aligned_and_edit_only_the_selected_draft() {
        let files = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(files.path(), ViewMode::Full);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        app.cfg.column_sets.push(crate::custom_columns::Set::default());
        app.exec(&ctx, Cmd::ConfigureColumns);
        let render = |app: &mut App, events| column_dialog_frame(app, &ctx, events);
        let settle = |app: &mut App| column_dialog_frame(app, &ctx, vec![]);
        let click = |app: &mut App, label| click_column_control(app, &ctx, label);
        let frame = settle(&mut app);
        assert_eq!(dialog_label(&frame, "Columns").y, dialog_label(&frame, "Column settings").y);
        click(&mut app, "Rename");
        settle(&mut app);
        render(&mut app, vec![egui::Event::Text("Фото".into())]);
        render(&mut app, dialog_key(Key::Enter));
        assert!(popup_label_visible(&settle(&mut app), "1. Фото"));
        click(&mut app, "Name");
        click(&mut app, "Remove");
        click(&mut app, "Fit name to available space");
        assert!(popup_label_visible(&settle(&mut app), "160 px"));
        click(&mut app, "Modified");
        render(&mut app, modified_key(Key::PageUp, egui::Modifiers::CTRL));
        let frame = settle(&mut app);
        assert!(dialog_label(&frame, "Modified").y < dialog_label(&frame, "100 px").y);
        click(&mut app, "Add column");
        click(&mut app, "Created");
        let frame = settle(&mut app);
        assert!(popup_label_visible(&frame, "Created"));
        click(&mut app, "Cancel");
        assert_eq!(app.cfg.column_sets, vec![crate::custom_columns::Set::default()]);
    }

    #[test]
    fn custom_columns_picker_keeps_the_table_and_actions_stable_while_filtering() {
        let files = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(files.path(), ViewMode::Full);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        app.cfg.column_sets.push(crate::custom_columns::Set::default());
        app.exec(&ctx, Cmd::ConfigureColumns);
        let render = |app: &mut App, events| column_dialog_frame(app, &ctx, events);
        let settle = |app: &mut App| column_dialog_frame(app, &ctx, vec![]);
        let click = |app: &mut App, label| click_column_control(app, &ctx, label);
        click(&mut app, "Add from property…");
        let frame = settle(&mut app);
        let back = dialog_label(&frame, "Back");
        for (header, value) in [("Property", "name"), ("Source", "Built-in (tc)"), ("Type", "Text")] {
            let left = |label: &str| painted_text(&frame, Rect::EVERYTHING).find(|(t, _)| t.galley.text() == label).unwrap().0.pos.x;
            assert!((left(header) - left(value)).abs() <= 1.0, "{header}");
        }
        render(&mut app, vec![egui::Event::Text("size".into())]);
        let frame = settle(&mut app);
        assert_eq!(dialog_label(&frame, "Back"), back);
        assert!(popup_label_visible(&frame, "bytes"));
        render(&mut app, vec![egui::Event::Text("zzz".into())]);
        let frame = settle(&mut app);
        assert_eq!(dialog_label(&frame, "Back"), back);
        assert!(popup_label_visible(&frame, "No properties match. Try another source or search term."));
        render(&mut app, dialog_key(Key::Enter));
        click(&mut app, "Back");
        click(&mut app, "Choose property…");
        click(&mut app, "Number");
        assert!(popup_label_visible(&settle(&mut app), "bytes"));
        click(&mut app, "Insert");
        assert!(popup_label_visible(&settle(&mut app), "[=tc.size.bytes]"));
        click(&mut app, "OK");
        assert_eq!(app.cfg.column_sets[0].reference(1), crate::plugins::content::Reference::parse("[=tc.size.bytes]"));
    }

    #[test]
    fn wdx_commands_load_selected_and_all_on_demand_values() {
        let files = tempfile::tempdir().unwrap();
        let modules = tempfile::tempdir().unwrap();
        let plugin = modules.path().join("fixture.wdx64");
        std::fs::copy(crate::plugins::tests::build_fixture(modules.path()), &plugin).unwrap();
        for name in ["first-demand.txt", "second-demand.txt"] { std::fs::write(files.path().join(name), b"").unwrap(); }
        let (mut app, ctx) = test_app(files.path(), ViewMode::Full);
        let ini = crate::ini::Ini::parse(&format!(
            "[ColumnSet0]\nName=Content\nField0={}\nTitle0=Label\nWidth0=150\nExpression0=[=fixture.Label]\n[Plugin0]\nPath={}\n",
            SortColumn::Created.index(), plugin.display(),
        ));
        app.cfg.plugins = crate::plugins::read(&ini);
        app.cfg.column_sets = crate::custom_columns::read(&ini);
        app.atab_mut().view = ViewMode::Custom(0);
        fn count(frame: &egui::FullOutput, text: &str) -> usize {
            frame.shapes.iter().filter(|shape| matches!(&shape.shape, egui::Shape::Text(value) if value.galley.text() == text)).count()
        }
        let wait = |app: &mut App, placeholders, computed| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
            loop {
                let frame = render_frame(app, &ctx, egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 620.0))),
                    ..Default::default()
                });
                if count(&frame, "Load this value") == placeholders && count(&frame, "Calculated value") == computed { break; }
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        wait(&mut app, 2, 0);
        let first = app.atab().index_of("first-demand.txt").unwrap();
        app.atab_mut().entries.set_selected(first, true);
        app.run_command_line("cm_LoadSelOnDemandFields", false);
        wait(&mut app, 1, 1);
        app.run_command_line("5512", false);
        wait(&mut app, 0, 2);
        app.run_command_line("cm_ContentStopLoadFields", false);
        wait(&mut app, 0, 2);
    }

    #[test]
    fn custom_column_renders_wdx_values_from_a_background_reader() {
        let files = tempfile::tempdir().unwrap();
        let modules = tempfile::tempdir().unwrap();
        let source = crate::plugins::tests::build_fixture(modules.path());
        let plugin = modules.path().join("fixture.wdx64");
        std::fs::copy(source, &plugin).unwrap();
        std::fs::write(files.path().join("Имя файла.txt"), b"").unwrap();
        std::fs::write(files.path().join("sort-low.txt"), b"").unwrap();
        let (mut app, ctx) = test_app(files.path(), ViewMode::Full);
        let ini = crate::ini::Ini::parse(&format!(
            "[ColumnSet0]\nName=Content\nField0={}\nTitle0=Label\nWidth0=150\nExpression0=[=fixture.Label.long]\n[Plugin0]\nPath={}\n",
            SortColumn::Created.index(), plugin.display(),
        ));
        app.cfg.plugins = crate::plugins::read(&ini);
        app.thumbs.set_plugins(&app.cfg.plugins, &app.cfg.file);
        app.cfg.column_sets = crate::custom_columns::read(&ini);
        app.atab_mut().view = ViewMode::Custom(0);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            let frame = render_frame(&mut app, &ctx, egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 620.0))),
                ..Default::default()
            });
            if popup_label_visible(&frame, "Пример") {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let index=app.atab().index_of("sort-low.txt").unwrap();
        app.atab_mut().set_cursor(index);
        app.atab_mut().entries.set_selected(index, true);
        for descending in [true,false]{
            app.exec(&ctx,Cmd::SortColumnNumber(1));
            loop{
                app.poll_field_sort(app.active);
                let tab=app.atab();
                let a=tab.index_of("sort-low.txt").unwrap();
                let b=tab.index_of("Имя файла.txt").unwrap();
                if (a>b)==descending && tab.plugin_sort.as_ref().is_some_and(|s|s.descending==descending){
                    assert!(tab.entries[a].selected.get());
                    assert_eq!(a,tab.cursor);
                    break;
                }
                assert!(std::time::Instant::now()<deadline);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }

    #[test]
    fn ctrl_shift_q_toggles_a_separate_preview_that_follows_the_active_cursor() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["first.txt", "second.txt"] {
            std::fs::write(dir.path().join(name), name).unwrap();
        }
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
        ctx.set_embed_viewports(false);
        let command = crate::commands::map_key(Key::Q, egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
            crate::commands::KeyCtx { editing: false, brief: false });
        assert!(matches!(command, Some(Cmd::QuickViewSeparate)));
        let index = app.atab().index_of("first.txt").unwrap();
        app.atab_mut().set_cursor(index);
        app.exec(&ctx, command.unwrap());
        let frame = draw_frame(&mut app, &ctx, vec![]);
        let id = egui::ViewportId::from_hash_of("separate-quick-view");
        assert!(frame.viewport_output[&id].builder.title.as_deref().unwrap().ends_with("[first.txt]"));
        let index = app.atab().index_of("second.txt").unwrap();
        app.atab_mut().set_cursor(index);
        let next = draw_frame(&mut app, &ctx, vec![]);
        assert!(next.viewport_output[&id].builder.title.as_deref().unwrap().ends_with("[second.txt]"));
        assert!(!app.quick_view);
        app.exec(&ctx, Cmd::QuickViewSeparate);
        assert!(!draw_frame(&mut app, &ctx, vec![]).viewport_output.contains_key(&id));
    }

    #[test]
    fn right_drop_menu_keeps_source_and_destination_until_an_action_is_chosen() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("dest");
        let source = dir.path().join("report.txt");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(&source, "original").unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
        let drag = DragState { side: Side::Left, names: vec!["report.txt".into()], file: None,
            start: Pos2::ZERO, active: true, button: egui::PointerButton::Secondary, paths: vec![] };
        finish_drop(&mut app, &drag, DropTarget::Folder(Location::fs(target.clone())), Pos2::ZERO, egui::Modifiers::NONE);
        assert!(app.dialog.is_none() && source.is_file());
        let popup = app.popup.take().unwrap();
        assert_eq!(popup.items.iter().map(|item| item.label.as_str()).collect::<Vec<_>>(),
            ["Copy here", "Move here", "Create shortcuts here"]);
        app.exec(&ctx, popup.items[1].cmd.clone().unwrap());
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::Transfer { mv: true, .. })));
        assert!(!target.join("report.txt").exists());
    }

    #[test]
    fn selectfiles_b_includes_files_and_folders_on_the_requested_panel() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("item.txt"), b"file").unwrap();
        std::fs::create_dir(root.path().join("item-dir")).unwrap();
        let (mut app, _) = test_app(root.path(), ViewMode::Brief);
        app.cfg.num_plus_selects_dirs = false;
        app.active = Side::Left;
        let selected = |app: &App, side| -> Vec<String> {
            app.tab(side).entries.iter().filter(|row| row.selected.get()).map(|row| row.name.clone()).collect()
        };
        app.run_command_line("SELECTFILESB item*", false);
        assert_eq!(selected(&app, Side::Left), ["item-dir", "item.txt"]);
        assert!(selected(&app, Side::Right).is_empty());
        app.run_command_line("SELECTFILESDU item*,SELECTFILESBR item*", false);
        assert_eq!(selected(&app, Side::Left), ["item.txt"]);
        assert_eq!(selected(&app, Side::Right), ["item-dir", "item.txt"]);
    }

    #[test]
    fn button_chain_waits_between_steps_and_does_not_run_after_a_failed_cd() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("two words.txt"), b"").unwrap();
        std::fs::write(dir.path().join("other.bin"), b"").unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
        let run = |app: &mut App, command| app.run_button(&ctx, crate::buttonbar::BarButton::command(command), Vec::new());
        run(&mut app, r#"cm_wait 20,SELECTFILESR "two words.txt""#);
        assert!(app.tab(Side::Right).entries.iter().all(|entry| !entry.selected.get()));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while !app.button_chains.is_empty() {
            draw_frame(&mut app, &ctx, vec![]);
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let selected: Vec<_> = app.tab(Side::Right).entries.iter().filter(|entry| entry.selected.get()).map(|entry| &entry.name).collect();
        assert_eq!(selected, ["two words.txt"]);
        run(&mut app, r#"cd "folder not present",cm_SelectAll"#);
        assert!(app.tab(Side::Left).entries.iter().all(|entry| !entry.selected.get()));
    }

    #[test]
    fn a_queued_wfx_copy_waits_for_confirmation_and_for_plugin_completion() {
        let files = tempfile::tempdir().unwrap();
        let plugin = tempfile::tempdir().unwrap();
        let module = plugin.path().join("chains.wfx64");
        std::fs::copy(crate::plugins::tests::build_fixture(plugin.path()), &module).unwrap();
        let (mut app, ctx) = test_app(files.path(), ViewMode::Brief);
        app.cfg.plugins = vec![crate::plugins::Plugin::new(module.clone(), crate::plugins::Kind::FileSystem, true)];
        app.go(Side::Right, Location::Wfx { module: std::sync::Arc::new(module), title: std::sync::Arc::from("Chains"),
            dir: "\\".into() }, None);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while app.tab(Side::Right).index_of("данные.txt").is_none() {
            draw_frame(&mut app, &ctx, vec![]);
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        app.active = Side::Right;
        std::fs::write(files.path().join("данные.txt"), b"keep original").unwrap();
        let command = format!(r#"SELECTFILES данные.txt,cm_Copy /O6B2,cd "{}",cm_MkDir /N="finished"G"#, files.path().display());
        app.run_command_line(&command, false);
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::ChainStep { .. })));
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        assert_eq!(std::fs::read(files.path().join("данные.txt")).unwrap(), b"keep original");
        assert!(!files.path().join("finished").exists());
        app.run_command_line(&command, false);
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert!(finish_command_transfers(&mut app, &ctx).is_empty());
        assert_eq!(std::fs::read(files.path().join("данные.txt")).unwrap(), b"fixture");
        assert_eq!(std::fs::read(files.path().join("данные(1).txt")).unwrap(), b"keep original");
        assert!(files.path().join("finished").is_dir());
    }

    #[test]
    fn editor_templates_and_shortcut_chains_keep_existing_files() {
        let files = tempfile::tempdir().unwrap();
        let templates = tempfile::tempdir().unwrap();
        std::fs::write(templates.path().join("first.txt"), "из шаблона").unwrap();
        std::fs::write(files.path().join("existing.txt"), b"keep").unwrap();
        let (mut app, ctx) = test_app(files.path(), ViewMode::Brief);
        let template_op = format!(r#"cm_Edit /T="{}"N="новый.txt|existing.txt|empty.cfg"L0G"#, templates.path().display());
        app.run_command_line(&template_op, false);
        assert_eq!(std::fs::read_to_string(files.path().join("новый.txt")).unwrap(), "из шаблона");
        assert_eq!(std::fs::read(files.path().join("existing.txt")).unwrap(), b"keep");
        assert_eq!(std::fs::read(files.path().join("empty.cfg")).unwrap(), b"");
        let shortcut = files.path().join("selected.lnk");
        let command = format!(r#"SELECTFILES existing.txt,cm_CreateShortcut /T="{}"O6G,cm_MkDir /N="finished"G"#, shortcut.display());
        std::fs::write(&shortcut, b"preserve").unwrap();
        app.run_command_line(&command, false);
        assert!(finish_command_transfers(&mut app, &ctx).is_empty());
        assert!(files.path().join("finished").is_dir());
        assert_eq!(std::fs::read(files.path().join("selected(1).lnk")).unwrap(), b"preserve");
        let target = crate::win::shortcut_path(&shortcut).unwrap();
        assert_eq!(target.canonicalize().unwrap(), files.path().join("existing.txt").canonicalize().unwrap());
    }

    #[test]
    fn parameterized_copy_chain_waits_for_foreground_and_queued_copies() {
        use std::time::{Duration, Instant};
        for background in ["B0", "B2"] {
            let work = tempfile::tempdir().unwrap();
            let source = work.path().join("source");
            let destination = work.path().join("destination");
            std::fs::create_dir(&source).unwrap();
            std::fs::create_dir(&destination).unwrap();
            let name = "данные.txt";
            std::fs::write(source.join(name), b"original").unwrap();
            let (mut app, ctx) = test_app(&source, ViewMode::Full);
            app.go(Side::Left, Location::fs(&destination), None);
            assert_eq!(app.active, Side::Right);
            let command = format!(r#"SELECTFILES *.txt,cm_Copy /{background}G,907 /N="commas, kept"GL0"#);
            app.run_command_line(&command, false);
            assert_eq!(app.button_chains.len(), 1);
            assert!(!source.join("commas, kept").exists());
            let deadline = Instant::now() + Duration::from_secs(8);
            while !app.jobs.is_empty() || !app.button_chains.is_empty() {
                draw_frame(&mut app, &ctx, vec![]);
                if let Some(crate::dialogs::Dialog::Message { text, .. }) = &app.dialog { panic!("{text}"); }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(std::fs::read(destination.join(name)).unwrap(), b"original");
            assert!(source.join("commas, kept").is_dir());
        }
    }

    fn finish_command_transfers(app: &mut App, ctx: &egui::Context) -> Vec<String> {
        use std::time::{Duration, Instant};
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut errors = Vec::new();
        loop {
            draw_frame(app, ctx, vec![]);
            if matches!(app.dialog, Some(crate::dialogs::Dialog::Message { error: true, .. })) {
                if let Some(crate::dialogs::Dialog::Message { text, .. }) = app.dialog.take() {
                    errors.push(text);
                }
            }
            if app.jobs.is_empty() && app.button_chains.is_empty() && app.transfer_queue.active.is_none() {
                break;
            }
            assert!(Instant::now() < deadline, "Operation did not finish");
            std::thread::sleep(Duration::from_millis(5));
        }
        errors
    }

    #[test]
    fn parameterized_overwrite_modes_keep_the_intended_version_and_gate_the_chain() {
        use std::time::{Duration, SystemTime};
        for (mode, source_is_newer, source, expected, backup) in [
            (2, false, "new data", "new data", None),
            (3, true, "new data", "old", None),
            (4, true, "new data", "new data", None),
            (4, false, "new data", "old", None),
            (5, false, "new data", "old", Some("new data")),
            (6, false, "new data", "new data", Some("old")),
            (7, false, "new data", "new data", None),
            (7, true, "n", "old", None),
            (8, false, "n", "n", None),
            (8, true, "new data", "old", None),
            (9, true, "new data", "new data", Some("old")),
            (9, false, "new data", "old", None),
        ] {
            let work = tempfile::tempdir().unwrap();
            let from = work.path().join("from");
            let to = work.path().join("to");
            std::fs::create_dir(&from).unwrap();
            std::fs::create_dir(&to).unwrap();
            let source_file = from.join("данные.txt");
            let target_file = to.join("данные.txt");
            std::fs::write(&source_file, source).unwrap();
            std::fs::write(&target_file, "old").unwrap();
            let earlier = SystemTime::UNIX_EPOCH + Duration::from_secs(2_000_000);
            let later = earlier + Duration::from_secs(60);
            for (file, date) in [
                (&source_file, if source_is_newer { later } else { earlier }),
                (&target_file, if source_is_newer { earlier } else { later }),
            ] { std::fs::File::options().write(true).open(file).unwrap().set_modified(date).unwrap(); }
            let (mut app, ctx) = test_app(&from, ViewMode::Full);
            app.go(Side::Left, Location::fs(&to), None);
            app.run_command_line(&format!(r#"SELECTFILES *.txt,cm_Copy /O{mode}G,cm_MkDir /N="finished"G"#), false);
            assert!(finish_command_transfers(&mut app, &ctx).is_empty(), "/O{mode}");
            assert_eq!(std::fs::read_to_string(&source_file).unwrap(), source);
            assert_eq!(std::fs::read_to_string(&target_file).unwrap(), expected, "/O{mode}");
            assert_eq!(std::fs::read_to_string(to.join("данные(1).txt")).ok().as_deref(), backup, "/O{mode}");
            assert_eq!(from.join("finished").is_dir(), expected == source || backup.is_some(), "/O{mode}");
        }
    }

    #[test]
    fn parameterized_copy_skips_locked_sources_but_reports_write_errors_and_obeys_h0() {
        use std::os::windows::fs::OpenOptionsExt;
        let work = tempfile::tempdir().unwrap();
        let from = work.path().join("from");
        let to = work.path().join("to");
        std::fs::create_dir(&from).unwrap();
        std::fs::create_dir(&to).unwrap();
        let locked = from.join("locked.txt");
        std::fs::write(&locked, b"source locked").unwrap();
        std::fs::write(to.join("locked.txt"), b"keep original").unwrap();
        std::fs::write(from.join("readable.txt"), b"source readable").unwrap();
        std::fs::write(from.join("blocked.txt"), b"another source").unwrap();
        std::fs::create_dir(to.join("blocked.txt")).unwrap();
        let (mut app, ctx) = test_app(&from, ViewMode::Full);
        app.go(Side::Left, Location::fs(&to), None);
        let guard = std::fs::File::options().write(true).share_mode(0).open(&locked).unwrap();
        app.run_command_line(r#"SELECTFILES locked.txt,SELECTFILES readable.txt,cm_Copy /S1O2G,cm_MkDir /N="finished"G"#, false);
        assert!(finish_command_transfers(&mut app, &ctx).is_empty());
        assert_eq!(std::fs::read(to.join("locked.txt")).unwrap(), b"keep original");
        assert_eq!(std::fs::read(to.join("readable.txt")).unwrap(), b"source readable");
        assert!(!from.join("finished").exists());
        drop(guard);
        assert_eq!(std::fs::read(&locked).unwrap(), b"source locked");

        app.run_command_line(&format!(r#"cm_ClearAll,SELECTFILES blocked.txt,cm_Copy /T="{}\"S1O2G,cm_MkDir /N="write succeeded"G"#, to.display()), false);
        let errors = finish_command_transfers(&mut app, &ctx);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("blocked.txt"));
        assert!(!from.join("write succeeded").exists());
        assert_eq!(std::fs::read(from.join("blocked.txt")).unwrap(), b"another source");

        let protected = to.join("locked.txt");
        let mut permissions = protected.metadata().unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&protected, permissions).unwrap();
        app.run_command_line("cm_ClearAll,SELECTFILES locked.txt,cm_Copy /H0O2G", false);
        wait_for_job(&app.jobs[0], |progress| progress.confirmation.is_some());
        app.jobs[0].decide(crate::ops::Decision::Cancel);
        assert!(finish_command_transfers(&mut app, &ctx).is_empty());
        assert_eq!(std::fs::read(&protected).unwrap(), b"keep original");
        assert!(protected.metadata().unwrap().permissions().readonly());
        app.run_command_line("cm_ClearAll,SELECTFILES locked.txt,cm_Copy /H1O2G", false);
        assert!(finish_command_transfers(&mut app, &ctx).is_empty());
        assert_eq!(std::fs::read(&protected).unwrap(), b"source locked");
        std::fs::write(&protected, b"again").unwrap();
        let mut permissions = protected.metadata().unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&protected, permissions).unwrap();
        app.cfg.confirm_protected_overwrite = false;
        app.run_command_line("cm_ClearAll,SELECTFILES locked.txt,cm_Copy /H0O2G", false);
        assert!(finish_command_transfers(&mut app, &ctx).is_empty());
        assert_eq!(std::fs::read(protected).unwrap(), b"source locked");
    }

    #[test]
    fn parameterized_copy_all_targets_runs_only_after_confirmation_and_keeps_captured_targets() {
        let work = tempfile::tempdir().unwrap();
        let from = work.path().join("from");
        let to = work.path().join("to");
        std::fs::create_dir(&from).unwrap();
        for name in ["chosen one", "chosen two", "exclude"] { std::fs::create_dir_all(to.join(name)).unwrap(); }
        std::fs::write(from.join("report.txt"), b"source").unwrap();
        crate::win::create_shortcut(&to.join("chosen two"), &to.join("second.lnk")).unwrap();
        let (mut app, ctx) = test_app(&from, ViewMode::Full);
        app.go(Side::Left, Location::fs(&to), None);
        for entry in &mut app.tab_mut(Side::Left).entries {
            entry.selected = matches!(entry.name.as_str(), "chosen one" | "chosen two" | "second.lnk").into();
        }
        let command = r#"SELECTFILES report.txt,cm_Copy /A1O2,cm_MkDir /N="finished"G"#;
        app.run_command_line(command, false);
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::ChainStep { .. })));
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        assert!(app.dialog.is_none() && app.jobs.is_empty());
        assert!(!to.join("chosen one/report.txt").exists());
        assert!(!from.join("finished").exists());
        app.run_command_line(command, false);
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert!(finish_command_transfers(&mut app, &ctx).is_empty());
        for name in ["chosen one", "chosen two"] {
            assert_eq!(std::fs::read(to.join(name).join("report.txt")).unwrap(), b"source");
            assert_eq!(std::fs::read_dir(to.join(name)).unwrap().count(), 1);
        }
        assert!(!to.join("report.txt").exists() && !to.join("exclude/report.txt").exists());
        assert_eq!(std::fs::read(from.join("report.txt")).unwrap(), b"source");
        assert!(from.join("finished").is_dir());
    }

    #[test]
    fn parameterized_copy_all_targets_cancellation_keeps_the_rest_of_the_batch_untouched() {
        use std::time::{Duration, Instant};
        let work = tempfile::tempdir().unwrap();
        let from = work.path().join("from");
        let to = work.path().join("to");
        std::fs::create_dir(&from).unwrap();
        for dir in ["one", "two"] {
            std::fs::create_dir_all(to.join(dir)).unwrap();
            std::fs::write(to.join(dir).join("report.txt"), dir).unwrap();
        }
        std::fs::write(from.join("report.txt"), b"keep source").unwrap();
        let (mut app, ctx) = test_app(&from, ViewMode::Full);
        app.go(Side::Left, Location::fs(&to), None);
        app.run_command_line(r#"SELECTFILESDL *,SELECTFILES report.txt,cm_Copy /AO1G,cm_MkDir /N="completed"G"#, false);
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            draw_frame(&mut app, &ctx, vec![]);
            if let Some(job) = app.jobs.iter().find(|job| job.progress().conflict.is_some()) {
                job.cancel();
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(finish_command_transfers(&mut app, &ctx).is_empty());
        for dir in ["one", "two"] {
            assert_eq!(std::fs::read_to_string(to.join(dir).join("report.txt")).unwrap(), dir);
        }
        assert_eq!(std::fs::read(from.join("report.txt")).unwrap(), b"keep source");
        assert!(!from.join("completed").exists());
    }

    #[test]
    fn parameterized_confirmed_folder_chain_continues_in_the_new_directory() {
        let work = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(work.path(), ViewMode::Full);
        app.run_command_line(r#"cm_MkDir /N="entered"L2,cm_MkDir /N="child"G"#, false);
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::ChainStep { .. })));
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert!(finish_command_transfers(&mut app, &ctx).is_empty());
        assert_eq!(app.atab().loc, Location::fs(work.path().join("entered")));
        assert!(work.path().join("entered/child").is_dir());
    }

    #[test]
    fn parameterized_chain_does_not_continue_after_copy_skip_or_cancellation() {
        use std::time::{Duration, Instant};
        for decision in [crate::ops::Decision::Skip, crate::ops::Decision::Cancel] {
            let work = tempfile::tempdir().unwrap();
            let source = work.path().join("source");
            let destination = work.path().join("destination");
            std::fs::create_dir(&source).unwrap();
            std::fs::create_dir(&destination).unwrap();
            std::fs::write(source.join("file.txt"), b"new").unwrap();
            std::fs::write(destination.join("file.txt"), b"existing").unwrap();
            let (mut app, ctx) = test_app(&source, ViewMode::Full);
            app.go(Side::Left, Location::fs(&destination), None);
            app.run_command_line(r#"SELECTFILES file.txt,cm_Copy /G,cm_MkDir /N="must not run"G"#, false);
            assert_eq!(app.button_chains.len(), 1);
            let deadline = Instant::now() + Duration::from_secs(8);
            let mut answered = false;
            while !app.jobs.is_empty() || !app.button_chains.is_empty() {
                for job in &app.jobs {
                    if !answered && job.progress().conflict.is_some() {
                        assert!(!source.join("must not run").exists());
                        job.decide(decision.clone());
                        answered = true;
                    }
                }
                draw_frame(&mut app, &ctx, vec![]);
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(answered);
            assert_eq!(std::fs::read(source.join("file.txt")).unwrap(), b"new");
            assert_eq!(std::fs::read(destination.join("file.txt")).unwrap(), b"existing");
            assert!(!source.join("must not run").exists());
        }
    }

    #[test]
    fn parameterized_nested_commands_wait_and_an_empty_flagged_selection_stops_the_chain() {
        use std::time::{Duration, Instant};
        let work = tempfile::tempdir().unwrap();
        let root = work.path();
        std::fs::write(root.join("file.txt"), b"keep").unwrap();
        let (mut app, ctx) = test_app(root, ViewMode::Full);
        std::fs::write(app.user_command_file(),
            "[em_inner]\ncmd=-12 20,cm_MkDir /N=\"from child\"GL0\n[em_outer]\ncmd=em_inner\n").unwrap();
        app.run_command_line(r#"em_outer,cm_MkDir /N="from caller"s="from child"GL0"#, false);
        assert_eq!(app.button_chains.len(), 1);
        assert!(!root.join("from child").exists());
        let deadline = Instant::now() + Duration::from_secs(8);
        while !app.jobs.is_empty() || !app.button_chains.is_empty() {
            draw_frame(&mut app, &ctx, vec![]);
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(root.join("from child").join("from caller").is_dir());
        app.run_command_line(r#"SELECTFILESBLR missing.*,cm_SelectAll"#, false);
        assert!(matches!(app.dialog.take(), Some(crate::dialogs::Dialog::Message { error: true, .. })));
        app.run_command_line(r#"SELECTFILESDT missing.*,cm_MkDir /N="must not run"G"#, false);
        assert!(!root.join("must not run").exists());
        assert!(app.jobs.is_empty());
        assert!(app.atab().entries.iter().all(|entry| !entry.selected.get()));
        assert_eq!(std::fs::read(root.join("file.txt")).unwrap(), b"keep");
    }

    #[test]
    fn parameterized_folder_command_uses_the_base_and_blocks_escaping_names() {
        use std::time::{Duration, Instant};
        let work = tempfile::tempdir().unwrap();
        let root = work.path();
        let (mut app, ctx) = test_app(root, ViewMode::Full);
        app.run_command_line(r#"cm_MkDir /N=<"Два слова"|"comma, kept">S="base folder"GL2"#, false);
        let deadline = Instant::now() + Duration::from_secs(8);
        while !app.jobs.is_empty() || app.atab().loading.is_some() {
            draw_frame(&mut app, &ctx, vec![]);
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        let base = root.join("base folder");
        assert!(base.join("Два слова").is_dir());
        assert_eq!(app.atab().loc, Location::fs(base.join("comma, kept")));
        app.run_command_line(r#"907 /N="not created" s="missing base" GW"#, false);
        assert!(app.jobs.is_empty() && app.dialog.is_none());
        app.run_command_line(r#"907 /N="valid|..\escape" GL0"#, false);
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::Message { error: true, .. })));
        assert!(!base.join("escape").exists());
        assert!(!base.join("comma, kept").join("valid").exists());
    }

    #[test]
    fn parameterized_directory_compare_marks_the_expected_rows_on_both_panels() {
        use std::time::{Duration, Instant};
        let work = tempfile::tempdir().unwrap();
        let left = work.path().join("left");
        let right = work.path().join("right");
        for dir in [&left, &right] {
            std::fs::create_dir_all(dir.join("sub")).unwrap();
            std::fs::write(dir.join("same.txt"), b"same").unwrap();
        }
        std::fs::write(left.join("different.txt"), b"left size").unwrap();
        std::fs::write(right.join("different.txt"), b"right").unwrap();
        std::fs::write(right.join("sub").join("уникальный.txt"), b"unique").unwrap();
        let (mut app, ctx) = test_app(&right, ViewMode::Full);
        app.go(Side::Left, Location::fs(&left), None);
        let selected = |app: &App, side| app.tab(side).entries.iter().filter(|row| row.selected.get())
            .map(|row| row.name.clone()).collect::<Vec<_>>();
        app.run_command_line("533 2", false);
        assert_eq!(selected(&app, Side::Left), ["different.txt"]);
        assert_eq!(selected(&app, Side::Right), ["different.txt"]);
        app.run_command_line("cm_CompareDirs 1", false);
        assert!(selected(&app, Side::Left).is_empty() && selected(&app, Side::Right).is_empty());
        app.run_command_line(r#"536 1,cm_MkDir /N="compared"GL0"#, false);
        assert_eq!(app.button_chains.len(), 1);
        let deadline = Instant::now() + Duration::from_secs(8);
        while !app.button_chains.is_empty() || !app.jobs.is_empty() {
            draw_frame(&mut app, &ctx, vec![]);
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(right.join("compared").is_dir());
        assert!(selected(&app, Side::Left).is_empty());
        assert_eq!(selected(&app, Side::Right), ["sub"]);
    }

    #[test]
    fn parameterized_display_overrides_affect_layout_and_keep_saved_values() {
        let work = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(work.path(), ViewMode::Full);
        draw_frame(&mut app, &ctx, vec![]);
        let before = app.list_rects[Side::Left.index()].top();
        app.run_command_line("cm_VisTabHeader 6,2907 6,cm_VisDriveCombo 2", false);
        draw_frame(&mut app, &ctx, vec![]);
        assert!(app.list_rects[Side::Left.index()].top() < before);
        assert!(!app.cfg.show_drive_combo && !app.cfg.show_column_headers && !app.cfg.show_path);
        app.save_config();
        let saved = crate::config::Config::load(app.cfg.file.clone());
        assert!(!saved.show_drive_combo && saved.show_column_headers && saved.show_path);
        assert!(!app.cfg.show_column_headers && !app.cfg.show_path);
        app.run_command_line("cm_VisCurDir 2,cm_VisTabHeader 1", false);
        app.save_config();
        let saved = crate::config::Config::load(app.cfg.file.clone());
        assert!(!saved.show_path && saved.show_column_headers);
        app.run_command_line("cm_ZoomOut 150,2012 1", false);
        assert_eq!(app.cfg.thumbnails.zoom_percent, 150);
        assert_eq!((app.cfg.thumbnails.width, app.cfg.thumbnails.height), (128, 128));
        assert!(app.panels.iter().flat_map(|panel| &panel.tabs)
            .all(|tab| tab.directory_sort == crate::vfs::DirectorySort::Name));
    }

    #[test]
    fn parameterized_editor_creates_unicode_files_without_replacing_existing_ones() {
        let work = tempfile::tempdir().unwrap();
        let root = work.path();
        let existing = root.join("existing.txt");
        std::fs::write(&existing, b"preserve").unwrap();
        let (mut app, _ctx) = test_app(root, ViewMode::Full);
        app.cfg.editor = "this editor must not run.exe".into();
        app.run_command_line(r#"904 /CN=<"existing.txt" "новый, файл.txt">GL0"#, false);
        assert_eq!(std::fs::read(root.join("новый, файл.txt")).unwrap(), b"");
        assert_eq!(std::fs::read(&existing).unwrap(), b"preserve");
        assert!(app.dialog.is_none());
        app.run_command_line(r#"cm_Edit /CN="should-not-exist.txt|NUL.txt"GL0,cm_SelectAll"#, false);
        assert!(!root.join("should-not-exist.txt").exists());
        assert!(app.atab().entries.iter().all(|row| !row.selected.get()));
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::Message { error: true, .. })));
    }

    #[test]
    fn parameterized_lister_and_panel_view_commands_use_the_requested_mode() {
        let work = tempfile::tempdir().unwrap();
        let root = work.path();
        let file = root.join("данные, отчет.txt");
        std::fs::write(&file, b"example").unwrap();
        let (mut app, _ctx) = test_app(root, ViewMode::Full);
        app.run_command_line(r#"1006 /T1VC1251 "данные, отчет.txt""#, false);
        assert_eq!(app.viewers.last().unwrap().display_state(), (file, crate::viewer::Mode::Text,
            crate::viewer::TextFont::Variable, Some(1251)));
        let html = root.join("отчет.html");
        std::fs::write(&html, "<p>Кириллица &amp; UTF-8</p>").unwrap();
        app.run_command_line(r#"cm_List /T5C65001 "отчет.html""#, false);
        assert_eq!(app.viewers.last().unwrap().display_state(), (html, crate::viewer::Mode::Html,
            crate::viewer::TextFont::Auto, Some(65001)));
        app.run_command_line("cm_LeftThumbs 1,cm_RightComments 1", false);
        assert_eq!(app.tab(Side::Left).view, ViewMode::Thumbs);
        assert_eq!(app.tab(Side::Right).view, ViewMode::Comments);
        app.run_command_line("cm_LeftThumbs 2,cm_RightComments 2,cm_SrcQuickInternalOnly 1", false);
        assert_eq!(app.tab(Side::Left).view, ViewMode::Full);
        assert_eq!(app.tab(Side::Right).view, ViewMode::Full);
        assert!(app.quick_view && app.quick_view_builtin);
        app.run_command_line("cm_SrcQuickInternalOnly 2", false);
        assert!(!app.quick_view);
    }

    #[test]
    fn selected_branch_and_filter_commands_target_the_intended_panel() {
        use std::time::{Duration, Instant};
        let work = tempfile::tempdir().unwrap();
        let root = work.path();
        for name in ["chosen", "other"] { std::fs::create_dir(root.join(name)).unwrap(); }
        std::fs::write(root.join("chosen").join("branch.txt"), b"branch").unwrap();
        std::fs::write(root.join("other").join("exclude.txt"), b"exclude").unwrap();
        std::fs::write(root.join("selected.bin"), b"file").unwrap();
        std::fs::write(root.join("exclude.bin"), b"exclude").unwrap();
        let (mut app, ctx) = test_app(root, ViewMode::Full);
        app.run_command_line("cm_LeftUserSpec 8,cm_LeftDirBranchSel 1", false);
        assert_eq!(app.tab(Side::Left).stored_filter, Some(crate::panel::FileFilter::All));
        assert!(!app.tab(Side::Left).branch);
        for entry in &mut app.tab_mut(Side::Left).entries {
            entry.selected = matches!(entry.name.as_str(), "chosen" | "selected.bin").into();
        }
        app.run_command_line("2047 1", false);
        assert_eq!(app.active, Side::Right);
        let deadline = Instant::now() + Duration::from_secs(8);
        while app.tab(Side::Left).loading.is_some() {
            draw_frame(&mut app, &ctx, vec![]);
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut names: Vec<_> = app.tab(Side::Left).entries.iter().filter(|row| !row.is_parent).map(|row| row.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["branch.txt", "selected.bin"]);
        assert!(!app.tab(Side::Right).branch);
        app.run_command_line("cm_LeftDirBranchSel 2", false);
        assert!(!app.tab(Side::Left).branch);
    }

    #[test]
    fn startup_loads_two_servers_in_separate_tabs_without_stealing_panel_focus() {
        use crate::remote::live_tests::servers;
        use std::time::{Duration, Instant};

        let root = tempfile::tempdir().unwrap();
        let left = tempfile::tempdir().unwrap();
        let right = tempfile::tempdir().unwrap();
        std::fs::write(left.path().join("left.txt"), b"left").unwrap();
        std::fs::write(right.path().join("right.txt"), b"right").unwrap();
        let left_port = servers::ftp(left.path(), None);
        let right_port = servers::ftp(right.path(), None);
        let (mut app, ctx) = test_app(root.path(), ViewMode::Full);
        app.active = Side::Left;
        app.startup_paths.extend([
            (Side::Left, format!("ftp://anonymous:sample-password@127.0.0.1:{left_port}"), false, false, crate::win::instance::TabOpen::New),
            (Side::Right, format!("ftp://127.0.0.1:{right_port}"), false, false, crate::win::instance::TabOpen::New),
        ]);
        let deadline = Instant::now() + Duration::from_secs(8);
        while app.tab(Side::Left).index_of("left.txt").is_none() || app.tab(Side::Right).index_of("right.txt").is_none() {
            draw_frame(&mut app, &ctx, vec![]);
            if let Some(crate::dialogs::Dialog::Message { text, .. }) = &app.dialog {
                panic!("{text}");
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(app.active, Side::Left);
        assert_eq!(app.panels[0].tabs.len(), 2);
        assert_eq!(app.panels[1].tabs.len(), 2);
        assert_eq!(app.remote_drives.len(), 2);
        assert!(app.cfg.ftp_history.iter().all(|url| !url.contains("sample-password")));
    }

    #[test]
    fn startup_file_list_can_open_in_a_new_tab() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("файл.txt");
        let list = root.path().join("list.txt");
        std::fs::write(&file, b"").unwrap();
        std::fs::write(&list, file.to_str().unwrap()).unwrap();
        let (mut app, ctx) = test_app(root.path(), ViewMode::Full);
        app.startup_paths.push_back((Side::Right, format!("LOADLIST:{}", list.display()), false, false, crate::win::instance::TabOpen::New));
        draw_frame(&mut app, &ctx, vec![]);
        assert!(matches!(app.tab(Side::Right).loc, Location::Results { .. }));
        assert_eq!(app.panels[1].tabs.len(), 2);
        assert_eq!(app.tab(Side::Right).entries.len(), 1);
        assert_eq!(app.tab(Side::Right).entries[0].name, "файл.txt");
    }

    #[test]
    fn forwarded_source_target_paths_open_in_background_tabs() {
        use crate::win::instance::{Navigation, TabOpen};
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("источник");
        let target = root.path().join("한글 Ⅳ");
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(&target).unwrap();
        let (mut app, ctx) = test_app(root.path(), ViewMode::Full);
        app.active = Side::Right;
        app.queue_startup_paths(Navigation {
            paths: [Some(source.to_string_lossy().into_owned()), Some(target.to_string_lossy().into_owned())],
            source_target: true, tab: TabOpen::Background, ..Navigation::default()
        });
        draw_frame(&mut app, &ctx, vec![]);
        assert_eq!(app.active, Side::Right);
        for (index, expected) in [(0, target), (1, source)] {
            let panel = &app.panels[index];
            assert_eq!(panel.active, 0);
            assert_eq!(panel.tabs.len(), 2);
            assert_eq!(panel.tabs[1].loc.host_dir().unwrap(), expected);
        }
    }

    #[test]
    fn multi_rename_from_search_results_updates_both_paths_in_the_panel() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        let a = first.join("same.txt");
        let b = second.join("same.txt");
        std::fs::write(&a, b"left").unwrap();
        std::fs::write(&b, b"right").unwrap();
        let (mut app, ctx) = test_app(root.path(), ViewMode::Full);
        app.go(Side::Right, Location::Results {
            items: std::sync::Arc::new(vec![a, b]), title: "Search results".into(), origin: None,
        }, None);
        app.active = Side::Right;
        for entry in &mut app.tab_mut(Side::Right).entries { entry.selected = true.into(); }
        app.cfg.tool_profiles.set("RenameProfile:SearchResults", "Name", "[N]_renamed");
        app.exec(&ctx, Cmd::MultiRenamePreset("==SearchResults".into()));
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::MultiRename(_))));
        draw_frame(&mut app, &ctx, vec![]);
        assert!(app.dialog.is_none());
        let results = &app.tab(Side::Right).loc;
        let Location::Results { items, .. } = results else { panic!("expected a search list") };
        let a = first.join("same_renamed.txt");
        let b = second.join("same_renamed.txt");
        assert_eq!(items.as_slice(), [a.clone(), b.clone()]);
        assert_eq!(std::fs::read(a).unwrap(), b"left");
        assert_eq!(std::fs::read(b).unwrap(), b"right");
    }

    #[test]
    fn ctrl_l_reports_occupied_space_and_both_volumes() {
        use crate::dialogs::Dialog;

        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Данные");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("large.bin"), [0; 8193]).unwrap();
        std::fs::write(folder.join("small.txt"), b"x").unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.active = Side::Left;
        let tab = app.atab_mut();
        tab.set_cursor(tab.index_of("Данные").unwrap());

        draw_frame(&mut app, &ctx, modified_key(Key::L, egui::Modifiers::CTRL));
        assert!(matches!(app.dialog, Some(Dialog::Occupied { .. })));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !matches!(app.dialog, Some(Dialog::Occupied { result: Some(_), .. })) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
            draw_frame(&mut app, &ctx, vec![]);
        }
        let frame = draw_frame(&mut app, &ctx, vec![]);
        let Dialog::Occupied { result: Some(report), .. } = app.dialog.as_ref().unwrap() else { unreachable!() };
        assert_eq!((report.space.bytes, report.space.files, report.space.dirs), (8194, 2, 1));
        let cluster = crate::win::cluster_size(dir.path()).unwrap();
        let allocated = (8193u64.div_ceil(cluster) + 1) * cluster;
        assert_eq!((report.space.source, report.space.target), (Some(allocated), Some(allocated)));

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 500.0));
        let labels: Vec<_> = painted_text(&frame, screen).map(|(text, _)| text.galley.text()).collect();
        let summary = "8 194 bytes\nFiles: 2  ·  Folders: 1\n(8 KiB, 0 MiB, 0 GiB)";
        assert!(labels.contains(&summary), "{labels:?}");
        let title = painted_text(&frame, screen).find(|(text, _)| text.galley.text() == "Occupied space").unwrap().0;
        assert!(app.panel_rects[Side::Left.index()].contains(title.pos));
        for (role, volume) in ["Source", "Target"].into_iter().zip(&report.volumes) {
            let volume = volume.as_ref().unwrap();
            assert!(volume.total > 0 && volume.free <= volume.total);
            let line = format!("{role} ({})  ·  {} of {} free", crate::vfs::display_path(&volume.root),
                format::kilo(volume.free), format::kilo(volume.total));
            assert!(labels.contains(&line.as_str()), "{labels:?}");
        }

        let Some(Dialog::Occupied { result: Some(report), .. }) = &mut app.dialog else { unreachable!() };
        report.space.denied = 2;
        report.space.links = 3;
        let frame = draw_frame(&mut app, &ctx, vec![]);
        let labels: Vec<_> = painted_text(&frame, screen).map(|(text, _)| text.galley.text()).collect();
        assert!(labels.contains(&"Partial total") && labels.contains(&summary));
        assert!(labels.contains(&"Access denied: 2") && labels.contains(&"Links or mounts skipped: 3"));
        let Some(Dialog::Occupied { result: Some(report), .. }) = &mut app.dialog else { unreachable!() };
        report.space = crate::vfs::OccupiedSpace { errors: 1, source: Some(0), target: Some(0), ..Default::default() };
        let frame = draw_frame(&mut app, &ctx, vec![]);
        let labels: Vec<_> = painted_text(&frame, screen).map(|(text, _)| text.galley.text()).collect();
        assert!(labels.contains(&"Size unavailable") && labels.contains(&"Read errors: 1"));
        assert!(labels.contains(&"Used on source: Unavailable") && labels.contains(&"Required on target: Unavailable"));

        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert!(app.dialog.is_none());
        assert_eq!(app.atab().cursor_entry().unwrap().name, "Данные");

        draw_frame(&mut app, &ctx, modified_key(Key::P, egui::Modifiers::CTRL | egui::Modifiers::SHIFT));
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, vec![egui::Event::Text("calculate occupied space".into())]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert!(matches!(app.dialog, Some(Dialog::Occupied { .. })));
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        assert!(app.dialog.is_none());
        assert!(app.size_cancel.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[test]
    fn panel_size_keys_mark_partial_results_and_space_retries_after_a_skip() {
        use crate::vfs::DirectorySize;
        use std::{fs, time::{Duration, Instant}};

        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("Program Files");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("data"), [1; 2048]).unwrap();
        let link = folder.join("cycle");
        assert!(std::process::Command::new("cmd.exe").args(["/C", "mklink", "/J"])
            .arg(&link).arg(&folder).output().unwrap().status.success());

        let (mut app, ctx) = test_app(root.path(), ViewMode::Brief);
        app.active = Side::Left;
        let index = app.atab().index_of("Program Files").unwrap();
        app.atab_mut().set_cursor(index);
        let scan = |app: &mut App, keys, expected| {
            draw_frame(app, &ctx, keys);
            let deadline = Instant::now() + Duration::from_secs(5);
            while app.counting_folder(Side::Left, &app.atab().entries[index]) {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
                draw_frame(app, &ctx, vec![]);
            }
            let frame = draw_frame(app, &ctx, vec![]);
            assert_eq!(app.atab().cursor_entry().unwrap().dir_size, Some(expected));
            assert!(app.toast.is_none());
            painted_text(&frame, app.panel_rects[0]).map(|(t, _)| t.galley.text().to_owned()).collect::<Vec<_>>()
        };
        let labels = scan(&mut app, dialog_key(Key::Space), DirectorySize::Partial(2048));
        assert!(labels.iter().any(|t| t.starts_with("2 k+ / 2 k+") && t.contains("Ctrl+L")), "{labels:?}");
        draw_frame(&mut app, &ctx, dialog_key(Key::Space));
        let labels = scan(&mut app, dialog_key(Key::F3), DirectorySize::Partial(2048));
        assert!(labels.iter().any(|t| t.contains("2 048+") && t.contains("Ctrl+L")), "{labels:?}");
        app.atab_mut().view = ViewMode::Full;
        let labels = scan(&mut app, modified_key(Key::Enter, egui::Modifiers::ALT | egui::Modifiers::SHIFT), DirectorySize::Partial(2048));
        assert!(labels.iter().any(|t| t == "2 048+"));
        app.atab_mut().set_directory_size(index, "Program Files", Some(DirectorySize::Partial(228_493_139_580)));
        let frame = draw_frame(&mut app, &ctx, vec![]);
        let (text, clip) = painted_text(&frame, app.panel_rects[0]).find(|(t, _)| t.galley.text() == "228 493 139 580+").unwrap();
        assert!(clip.contains_rect(Rect::from_min_size(text.pos, text.galley.size())));
        fs::remove_dir(link).unwrap();
        let labels = scan(&mut app, dialog_key(Key::Space), DirectorySize::Complete(2048));
        assert!(labels.iter().any(|t| t == "2 048") && !labels.iter().any(|t| t.contains("Incomplete")));
        assert_eq!(app.atab().stats().sel_incomplete, 0);
    }

    #[test]
    fn alt_shift_enter_counts_local_and_remote_folders_in_the_active_panel() {
        use crate::remote::{self, ConnParams, Connection, Protocol, Secret, live_tests};
        use std::time::{Duration, Instant};

        let root = live_tests::fixture();
        std::fs::create_dir(root.path().join("empty")).unwrap();
        let nested = root.path().join("sub dir").join("deep");
        std::fs::create_dir(&nested).unwrap();
        std::fs::write(nested.join("nested.txt"), b"content").unwrap();

        let (mut app, ctx) = test_app(root.path(), ViewMode::Full);
        app.active = Side::Left;
        let check_sizes = |app: &mut App| {
            let tab = app.atab_mut();
            tab.sort.column = SortColumn::Size;
            tab.sort.reverse = false;
            tab.set_cursor(tab.index_of("empty").unwrap());
            draw_frame(app, &ctx, modified_key(Key::Enter, egui::Modifiers::ALT | egui::Modifiers::SHIFT));
            let deadline = Instant::now() + Duration::from_secs(40);
            loop {
                draw_frame(app, &ctx, vec![]);
                if let Some(toast) = app.toast.as_ref().filter(|toast| toast.text.starts_with("Could not calculate some folder sizes")) {
                    panic!("{}", toast.text);
                }
                let tab = app.atab();
                if tab.entries[tab.index_of("sub dir").unwrap()].dir_size == Some(crate::vfs::DirectorySize::Complete(12))
                    && tab.entries[tab.index_of("empty").unwrap()].dir_size == Some(crate::vfs::DirectorySize::Complete(0))
                    && tab.index_of("sub dir").unwrap() < tab.index_of("empty").unwrap()
                {
                    assert_eq!(tab.cursor_entry().unwrap().name, "empty");
                    assert!(tab.entries.iter().filter(|entry| entry.is_parent || !entry.is_dir).all(|entry| entry.dir_size.is_none()));
                    assert!(tab.entries.iter().all(|entry| !app.counting_folder(Side::Left, entry)));
                    return;
                }
                assert!(Instant::now() < deadline, "Folder sizes or ordering are incorrect in {:?}: {:?}. Status: {:?}", tab.loc,
                    tab.entries.iter().map(|entry| (&entry.name, entry.dir_size)).collect::<Vec<_>>(),
                    app.toast.as_ref().map(|toast| &toast.text));
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        check_sizes(&mut app);
        assert!(app.tab(Side::Right).entries.iter().all(|entry| entry.dir_size.is_none()));

        let state = tempfile::tempdir().unwrap();
        let trust = live_tests::trust_in(state.path());
        let tls = live_tests::servers::self_signed(state.path());
        let sftp = live_tests::servers::sftp(root.path(), "u", "p");
        let ftp_port = live_tests::servers::ftp(root.path(), None);
        let ftps_port = live_tests::servers::ftp(root.path(), Some(&tls));
        trust.store.save_host_key("127.0.0.1", sftp.port, &sftp.host_key.to_openssh().unwrap()).unwrap();
        trust.store.save_cert("127.0.0.1", ftps_port, &remote::trust::cert_fingerprint(&tls.der)).unwrap();
        for (protocol, port) in [(Protocol::Ftp, ftp_port), (Protocol::Ftps, ftps_port), (Protocol::Sftp, sftp.port)] {
            let mut params = ConnParams::new(protocol, "127.0.0.1");
            params.port = port;
            if protocol != Protocol::Ftp {
                params.user = "u".into();
                params.password = Some(Secret("p".into()));
            }
            if protocol == Protocol::Sftp {
                params.key_file = Some(state.path().join("no-key"));
            }
            let session = remote::connect(&params, &trust).unwrap();
            let conn = Connection::new(params, protocol.short().into(), trust.clone(), session);
            let remote = Location::Remote { conn, path: "/".into() };
            app.go(Side::Left, remote.clone(), None);
            let deadline = Instant::now() + Duration::from_secs(40);
            while app.atab().loc != remote {
                draw_frame(&mut app, &ctx, vec![]);
                assert!(Instant::now() < deadline, "Could not open {remote:?}");
                std::thread::sleep(Duration::from_millis(5));
            }
            check_sizes(&mut app);
        }
    }

    #[test]
    fn sftp_attributes_refresh_the_listing_and_alt_enter_shows_properties() {
        use crate::remote::{self, ConnParams, Connection, Protocol, Secret, live_tests};
        use std::time::{Duration, Instant};

        let root = live_tests::fixture();
        let server = live_tests::servers::sftp(root.path(), "u", "p");
        let state = tempfile::tempdir().unwrap();
        let trust = live_tests::trust_in(state.path());
        trust.store.save_host_key("127.0.0.1", server.port, &server.host_key.to_openssh().unwrap()).unwrap();
        let mut params = ConnParams::new(Protocol::Sftp, "127.0.0.1");
        params.port = server.port;
        params.user = "u".into();
        params.password = Some(Secret("p".into()));
        params.key_file = Some(state.path().join("no-key"));
        let session = remote::connect(&params, &trust).unwrap();
        let conn = Connection::new(params, "SFTP test".into(), trust, session);
        conn.with(|fs| fs.set_permissions("/hello.txt", 0o644)).unwrap();

        let (mut app, ctx) = test_app(state.path(), ViewMode::Brief);
        let entries = conn.with(|fs| fs.list("/")).unwrap();
        let tab = app.atab_mut();
        tab.loc = Location::Remote { conn: conn.clone(), path: "/".into() };
        tab.entries = remote::to_file_entries(entries, true).into();
        tab.cursor = tab.index_of("hello.txt").unwrap();
        app.exec(&ctx, Cmd::Attributes);
        draw_frame(&mut app, &ctx, vec![]);
        let frame = draw_frame(&mut app, &ctx, vec![]);
        for label in ["Owner", "Group", "Others", "644"] {
            dialog_label(&frame, label);
        }
        draw_frame(&mut app, &ctx, vec![egui::Event::Text("4750".into())]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));

        let until = Instant::now() + Duration::from_secs(8);
        loop {
            draw_frame(&mut app, &ctx, vec![]);
            let tab = app.atab();
            if app.dialog.is_none() && tab.cursor_entry().is_some_and(|entry| entry.mode == Some(0o4750)) {
                break;
            }
            assert!(Instant::now() < until, "Remote mode was not applied and refreshed");
            std::thread::sleep(Duration::from_millis(10));
        }

        draw_frame(&mut app, &ctx, modified_key(Key::Enter, egui::Modifiers::ALT));
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::RemoteProperties(_))));
        let until = Instant::now() + Duration::from_secs(8);
        loop {
            let frame = draw_frame(&mut app, &ctx, vec![]);
            if painted_text(&frame, Rect::EVERYTHING).any(|(text, _)| text.galley.text() == "SSH stat output") {
                for label in ["/hello.txt", "1000 / anna", "1001 / staff", "4750 / -rwsr-x---", "11 bytes"] {
                    dialog_label(&frame, label);
                }
                break;
            }
            assert!(Instant::now() < until, "Remote properties were not shown");
            std::thread::sleep(Duration::from_millis(10));
        }
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        assert!(app.dialog.is_none());
    }

    pub(crate) fn test_app(dir: &std::path::Path, left_view: ViewMode) -> (App, egui::Context) {
        let dir_name = dir.to_string_lossy().into_owned();
        let mut cfg = crate::config::Config {
            file: dir.join("mcommander.ini"),
            active_right: true,
            show_toolbar: false,
            show_drive_buttons: false,
            ..Default::default()
        };
        cfg.left.tabs = vec![dir_name.clone()];
        cfg.right.tabs = vec![dir_name];
        cfg.left.view = left_view;
        let opts = crate::app::Options { config: cfg.file.clone(), left: None, right: None, steps: Default::default() };
        let ctx = egui::Context::default();
        let app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), cfg, opts);
        (app, ctx)
    }

    fn draw_frame(app: &mut App, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
        render_frame(app, ctx, egui::RawInput { events, ..Default::default() })
    }

    #[test]
    fn compare_command_opens_an_independent_window_for_each_pair() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["alpha.txt", "beta.txt", "gamma.txt"] {
            std::fs::write(dir.path().join(name), name).unwrap();
        }
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        ctx.set_embed_viewports(false);
        draw_frame(&mut app, &ctx, vec![]);
        for entry in &mut app.atab_mut().entries {
            entry.selected = matches!(entry.name.as_str(), "alpha.txt" | "beta.txt").into();
        }
        app.exec(&ctx, Cmd::CompareContent);
        let first = draw_frame(&mut app, &ctx, vec![]);
        let first_id = *first.viewport_output.keys().find(|&&id| id != egui::ViewportId::ROOT).unwrap();
        assert!(first.viewport_output[&first_id].builder.title.as_deref().unwrap().ends_with("alpha.txt ↔ beta.txt"));
        assert!(app.dialog.is_none());

        draw_frame(&mut app, &ctx, dialog_key(Key::Tab));
        assert_eq!(app.active, Side::Left);
        for entry in &mut app.atab_mut().entries {
            entry.selected = matches!(entry.name.as_str(), "beta.txt" | "gamma.txt").into();
        }
        app.exec(&ctx, Cmd::CompareContent);
        let both = draw_frame(&mut app, &ctx, vec![]);
        assert_eq!(both.viewport_output.len(), 3);
        assert_eq!(both.viewport_output[&first_id].builder.title, first.viewport_output[&first_id].builder.title);
        assert!(both.viewport_output.values().any(|output| {
            output.builder.title.as_deref().is_some_and(|title| title.ends_with("beta.txt ↔ gamma.txt"))
        }));
        assert!(app.dialog.is_none());
    }

    #[test]
    fn command_palette_opens_filters_and_routes_current_input_once() {
        use crate::dialogs::{Dialog, GeneralSection, OptionsPage};
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let keys = egui::Modifiers::CTRL | egui::Modifiers::SHIFT;
        app.cmdline = "cd draft".into();
        for side in [Side::Left, Side::Right] {
            app.active = side;
            draw_frame(&mut app, &ctx, modified_key(Key::P, keys));
            draw_frame(&mut app, &ctx, vec![]);
            assert!(matches!(app.dialog, Some(Dialog::Palette(_))));
            let mut events = vec![egui::Event::Text("settings:ShowHidden".into())];
            events.extend(dialog_key(Key::Enter));
            draw_frame(&mut app, &ctx, events);
            assert!(matches!(
                app.dialog,
                Some(Dialog::Options {
                    page: OptionsPage::GeneralAt(GeneralSection::Display),
                    ..
                })
            ));
            draw_frame(&mut app, &ctx, vec![]);
            draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
            assert!(app.dialog.is_none());
            assert_eq!(app.active, side);
            assert_eq!(app.cmdline, "cd draft");
        }
        let mut events = modified_key(Key::Comma, egui::Modifiers::CTRL);
        events.push(egui::Event::Text(",".into()));
        draw_frame(&mut app, &ctx, events);
        assert!(matches!(app.dialog, Some(Dialog::Options { .. })));
        assert_eq!(app.cmdline, "cd draft");
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, vec![egui::Event::Text("VerifyCopy".into())]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert!(matches!(app.dialog, Some(Dialog::Options {
            page: OptionsPage::GeneralAt(GeneralSection::Copy), ..
        })));
    }

    #[test]
    fn command_palette_recent_shows_only_on_empty_search_and_reopens_the_setting() {
        use crate::dialogs::Dialog;
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let show = |app: &mut App| {
            app.exec(&ctx, Cmd::CommandPalette);
            draw_frame(app, &ctx, vec![]);
            draw_frame(app, &ctx, vec![])
        };
        let recent_count = |frame: &egui::FullOutput| {
            painted_text(frame, Rect::EVERYTHING).filter(|(t, _)| t.galley.text() == "Recent").count()
        };
        for (i, query) in ["cm_DisableDarkMode", "cm_EnableDarkMode", "InterfaceScale"].into_iter().enumerate() {
            assert_eq!(recent_count(&show(&mut app)), i);
            let filtered = draw_frame(&mut app, &ctx, vec![egui::Event::Text(query.into())]);
            assert_eq!(recent_count(&filtered), 0);
            // A directory refresh must not block a theme change.
            app.atab_mut().listing_generation += 1;
            draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
            if i < 2 {
                assert!(app.dialog.is_none());
                assert_eq!(app.cfg.theme == crate::config::ThemeMode::Dark, i == 1);
            }
        }
        assert!(matches!(app.dialog, Some(Dialog::Options { .. })));
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        let frame = show(&mut app);
        assert_eq!(recent_count(&frame), 3);
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert!(matches!(app.dialog, Some(Dialog::Options { .. })));
        let (mut fresh, fresh_ctx) = test_app(dir.path(), ViewMode::Brief);
        fresh.exec(&fresh_ctx, Cmd::CommandPalette);
        draw_frame(&mut fresh, &fresh_ctx, vec![]);
        assert_eq!(recent_count(&draw_frame(&mut fresh, &fresh_ctx, vec![])), 0);
    }

    #[test]
    fn command_palette_finds_protected_transfer_confirmation_without_changing_it() {
        use crate::dialogs::{Dialog, GeneralSection, OptionsPage};
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        ctx.all_styles_mut(|style| style.animation_time = 0.);
        app.cfg.confirm_protected_overwrite = false;
        draw_frame(&mut app, &ctx, modified_key(Key::P, egui::Modifiers::CTRL | egui::Modifiers::SHIFT));
        draw_frame(&mut app, &ctx, vec![]);
        let frame = draw_frame(&mut app, &ctx, vec![egui::Event::Text("Confirm protected overwrites".into())]);
        assert!(painted_text(&frame, Rect::EVERYTHING).any(|(t, _)| t.galley.text().contains("Confirm protected overwrites")));
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert!(matches!(&app.dialog, Some(Dialog::Options {
            page: OptionsPage::GeneralAt(GeneralSection::Confirmation), config, ..
        }) if !config.confirm_protected_overwrite));
        assert!(!app.cfg.confirm_protected_overwrite);
    }

    #[test]
    fn command_palette_opens_and_saves_the_rename_selection_setting() {
        use crate::dialogs::{Dialog, GeneralSection, OptionsPage};

        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let render = |app: &mut App, events| render_frame(app, &ctx, egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200., 960.))),
            events,
            ..Default::default()
        });
        let title = "Select only the name when renaming";
        render(&mut app, modified_key(Key::P, egui::Modifiers::CTRL | egui::Modifiers::SHIFT));
        render(&mut app, vec![]);
        let result = render(&mut app, vec![egui::Event::Text(title.into())]);
        assert!(painted_text(&result, Rect::EVERYTHING).any(|(text, _)| text.galley.text().contains(title)));
        render(&mut app, dialog_key(Key::Enter));
        assert!(matches!(&app.dialog, Some(Dialog::Options {
            page: OptionsPage::GeneralAt(GeneralSection::Operation), config, ..
        }) if !config.rename_select_only_name));
        render(&mut app, vec![]);
        let frame = render(&mut app, vec![]);
        let field = dialog_label(&frame, title);
        for pressed in [true, false] {
            render(&mut app, pointer_button(field, pressed, egui::Modifiers::NONE));
        }
        assert!(matches!(&app.dialog, Some(Dialog::Options { config, .. }) if config.rename_select_only_name));
        assert!(!app.cfg.rename_select_only_name);
        let frame = render(&mut app, vec![]);
        let ok = dialog_label(&frame, "OK");
        for pressed in [true, false] {
            render(&mut app, pointer_button(ok, pressed, egui::Modifiers::NONE));
        }
        assert!(app.cfg.rename_select_only_name && app.dialog.is_none());
        assert!(crate::config::Config::load(app.cfg.file.clone()).rename_select_only_name);
    }

    #[test]
    fn command_palette_import_requires_confirmation_and_cancel_keeps_profile() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.cfg.save().unwrap();
        let before = std::fs::read(&app.cfg.file).unwrap();
        app.exec(&ctx, Cmd::CommandPalette);
        for _ in 0..2 {
            draw_frame(&mut app, &ctx, vec![]);
        }
        draw_frame(&mut app, &ctx, vec![egui::Event::Text("Import Total Commander Settings".into())]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        let frame = draw_frame(&mut app, &ctx, vec![]);
        dialog_label(&frame, "Importing replaces current settings, shortcuts and button bars.");
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        assert!(app.dialog.is_none());
        assert_eq!(std::fs::read(&app.cfg.file).unwrap(), before);
    }

    #[test]
    fn command_palette_focus_guards_and_shortcut_editor() {
        use crate::app::MainFocus;
        use crate::dialogs::Dialog;
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let keys = egui::Modifiers::CTRL | egui::Modifiers::SHIFT;
        app.cmdline = "cd draft".into();
        app.focus_command_line(&ctx);
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, modified_key(Key::P, keys));
        draw_frame(&mut app, &ctx, vec![]);
        assert!(matches!(app.dialog, Some(Dialog::Palette(_))));
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        draw_frame(&mut app, &ctx, vec![]);
        assert!(app.dialog.is_none());
        assert_eq!(app.focus, MainFocus::CommandLine);
        assert_eq!(app.cmdline, "cd draft");
        app.exec(&ctx, Cmd::FocusPanel);
        app.set_separate_tree(1);
        app.exec(&ctx, Cmd::ToggleTreeFocus);
        assert_eq!(app.focus, MainFocus::Tree);
        draw_frame(&mut app, &ctx, modified_key(Key::P, keys));
        draw_frame(&mut app, &ctx, vec![]);
        assert!(matches!(app.dialog, Some(Dialog::Palette(_))));
        draw_frame(&mut app, &ctx, vec![egui::Event::Text("2022".into())]);
        draw_frame(&mut app, &ctx, modified_key(Key::Enter, egui::Modifiers::CTRL));
        assert!(matches!(app.dialog, Some(Dialog::Shortcuts(_))));
        draw_frame(&mut app, &ctx, vec![]);
        let frame = draw_frame(&mut app, &ctx, vec![]);
        dialog_label(&frame, "cm_CompareFilesByContent");
    }

    #[test]
    fn options_search_preserves_draft_and_never_toggles_a_result() {
        use crate::dialogs::{Dialog, GeneralSection, OptionsPage};
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.exec(&ctx, Cmd::Options);
        let default = app.cfg.verify_copy;
        let Some(Dialog::Options { config, .. }) = &mut app.dialog else {
            panic!()
        };
        config.show_hidden = !app.cfg.show_hidden;
        for _ in 0..2 {
            draw_frame(&mut app, &ctx, vec![]);
        }
        draw_frame(&mut app, &ctx, modified_key(Key::F, egui::Modifiers::CTRL));
        draw_frame(&mut app, &ctx, vec![egui::Event::Text("VerifyCopy".into())]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert!(
            matches!(&app.dialog,Some(Dialog::Options{page:OptionsPage::GeneralAt(GeneralSection::Copy),config,..}) if config.verify_copy==default && config.show_hidden!=app.cfg.show_hidden)
        );
        draw_frame(&mut app, &ctx, dialog_key(Key::F1));
        assert!(matches!(app.dialog, Some(Dialog::Help { .. })));
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        assert!(matches!(&app.dialog,Some(Dialog::Options{config,..}) if config.show_hidden!=app.cfg.show_hidden));
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        assert!(app.dialog.is_none());
        assert!(!app.cfg.file.exists());
    }

    #[test]
    fn command_palette_stale_selection_never_deletes_the_replacement() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.txt", "b.txt"] {
            std::fs::write(dir.path().join(name), name).unwrap();
        }
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.cfg.confirm_delete = false;
        app.cfg.use_recycle_bin = false;
        app.atab_mut()
            .entries
            .iter_mut()
            .for_each(|e| e.selected = (e.name == "a.txt").into());
        app.exec(&ctx, Cmd::CommandPalette);
        for _ in 0..3 {
            draw_frame(&mut app, &ctx, vec![]);
        }
        app.atab_mut()
            .entries
            .iter_mut()
            .for_each(|e| e.selected = (e.name == "b.txt").into());
        draw_frame(&mut app, &ctx, vec![egui::Event::Text("cm_Delete".into())]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        let frame = draw_frame(&mut app, &ctx, vec![]);
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::Palette(_))));
        dialog_label(&frame, "Panel changed. Close the palette and select files again.");
        for name in ["a.txt", "b.txt"] {
            assert_eq!(std::fs::read_to_string(dir.path().join(name)).unwrap(), name);
        }
    }

    #[test]
    fn command_palette_legacy_binding_and_comma_survive_profile_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let mut ini = crate::ini::Ini::default();
        ini.set("Shortcuts", "Ctrl+Shift+P", "cm_AddTargetPathToCmdLine");
        ini.set("Shortcuts", "Ctrl+,", "cm_CommandPalette");
        app.cfg.shortcuts = crate::shortcuts::read(&ini);
        app.cfg.save().unwrap();
        app.cfg.shortcuts = crate::config::Config::load(app.cfg.file.clone()).shortcuts;
        assert_eq!(
            crate::shortcuts::effective(&app, &Cmd::CommandPalette, "Ctrl+Shift+P"),
            "Ctrl+,"
        );
        assert_eq!(crate::shortcuts::effective(&app, &Cmd::Options, "Ctrl+,"), "");
        let keys = egui::Modifiers::CTRL | egui::Modifiers::SHIFT;
        draw_frame(&mut app, &ctx, modified_key(Key::P, keys));
        assert_eq!(app.cmdline, app.tab(Side::Left).loc.display());
        draw_frame(&mut app, &ctx, modified_key(Key::Comma, egui::Modifiers::CTRL));
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::Palette(_))));
    }

    #[test]
    fn options_external_change_keeps_draft_and_site_file() {
        use crate::dialogs::Dialog;
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let sites = dir.path().join("sites.ini");
        std::fs::write(&sites, b"preserve").unwrap();
        app.cfg.site_file = Some(sites.clone());
        let original = app.cfg.verify_copy;
        app.exec(&ctx, Cmd::Options);
        let Some(Dialog::Options { config, .. }) = &mut app.dialog else {
            panic!()
        };
        config.verify_copy = !original;
        app.cfg.cmd_history.push("live".into());
        std::fs::write(&app.cfg.file, b"[Foreign]\nValue=outside\n").unwrap();
        for _ in 0..2 {
            draw_frame(&mut app, &ctx, vec![]);
        }
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert!(
            matches!(&app.dialog,Some(Dialog::Options{font_error:Some(_),config,..}) if config.verify_copy!=original)
        );
        assert_eq!(app.cfg.verify_copy, original);
        assert_eq!(std::fs::read(&app.cfg.file).unwrap(), b"[Foreign]\nValue=outside\n");
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        app.exec(&ctx, Cmd::Options);
        let Some(Dialog::Options { config, .. }) = &mut app.dialog else {
            panic!()
        };
        config.verify_copy = !original;
        app.cfg.cmd_history.push("newer".into());
        for _ in 0..2 {
            draw_frame(&mut app, &ctx, vec![]);
        }
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert!(app.dialog.is_none());
        assert_eq!(app.cfg.verify_copy, !original);
        assert_eq!(app.cfg.cmd_history.last().unwrap(), "newer");
        assert_eq!(std::fs::read(sites).unwrap(), b"preserve");
        assert_eq!(
            crate::ini::Ini::load(&app.cfg.file).unwrap().get("Foreign", "Value"),
            Some("outside")
        );
    }
    #[test]
    fn command_palette_cancel_implicit_delete_keeps_the_file_and_selection() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("keep.txt");
        std::fs::write(&file, b"original").unwrap();
        let (mut app, ctx) = test_app(root.path(), ViewMode::Brief);
        app.cfg.confirm_delete = false;
        app.cfg.use_recycle_bin = false;
        app.atab_mut()
            .entries
            .iter_mut()
            .for_each(|e| e.selected = (e.name == "keep.txt").into());
        app.exec(&ctx, Cmd::CommandPalette);
        for _ in 0..2 {
            draw_frame(&mut app, &ctx, vec![]);
        }
        draw_frame(&mut app, &ctx, vec![egui::Event::Text("cm_Delete".into())]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        let frame = draw_frame(&mut app, &ctx, vec![]);
        dialog_label(&frame, "Run this action with the current selection?");
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::Palette(_))));
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        assert!(app.dialog.is_none());
        assert_eq!(std::fs::read(&file).unwrap(), b"original");
        assert!(app.atab().entries.iter().any(|e| e.name == "keep.txt" && e.selected.get()));
    }

    #[test]
    fn comment_keyboard_shortcuts_edit_and_display_the_active_panels_file() {
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("report.txt"), b"report").unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
        draw_frame(&mut app, &ctx, vec![]);
        let row = app.atab().index_of("report.txt").unwrap();
        app.atab_mut().set_cursor(row);
        let ctrl = egui::Modifiers { ctrl: true, command: true, ..Default::default() };
        draw_frame(&mut app, &ctx, modified_key(Key::Z, ctrl));
        let deadline = Instant::now() + Duration::from_secs(8);
        while !matches!(app.dialog, Some(crate::dialogs::Dialog::FileComment(crate::comments::Dialog::Editing { .. }))) {
            assert!(Instant::now() < deadline, "Ctrl+Z did not open the comment editor");
            draw_frame(&mut app, &ctx, vec![]);
            std::thread::sleep(Duration::from_millis(5));
        }
        draw_frame(&mut app, &ctx, vec![egui::Event::Text("First line".into())]);
        draw_frame(&mut app, &ctx, dialog_key(Key::F2));
        while app.dialog.is_some() {
            assert!(Instant::now() < deadline, "F2 did not save the comment");
            draw_frame(&mut app, &ctx, vec![]);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(std::fs::read(dir.path().join("descript.ion")).unwrap(), b"report.txt First line\r\n");
        draw_frame(&mut app, &ctx, modified_key(Key::F2, egui::Modifiers { shift: true, ..ctrl }));
        assert_eq!(app.atab().view, ViewMode::Comments);
        loop {
            let frame = draw_frame(&mut app, &ctx, vec![]);
            if painted_text(&frame, app.list_rects[app.active.index()]).any(|(text, _)| text.galley.text() == "First line") {
                break;
            }
            assert!(Instant::now() < deadline, "The active panel did not display the saved comment");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn plugins_dialog_filters_types_and_keeps_changes_pending_until_ok() {
        use crate::plugins::{Kind, Plugin};
        use egui::Modifiers;

        let temp = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        let packer = temp.path().join("archive.wcx64");
        let wfx = temp.path().join("remote.wfx64");
        let lister = temp.path().join("viewer.wlx64");
        let content = temp.path().join("tags.wdx64");
        let original = vec![
            Plugin::new(packer, Kind::Packer, true),
            Plugin::new(wfx.clone(), Kind::FileSystem, true),
            Plugin::new(lister, Kind::Lister, true),
            Plugin::new(content, Kind::Content, true),
        ];
        std::fs::write(&wfx, b"example").unwrap();
        app.cfg.plugins = original.clone();
        let click = |app: &mut App, label| {
            let frame = draw_frame(app, &ctx, vec![]);
            let at = dialog_label(&frame, label);
            draw_frame(app, &ctx, pointer_button(at, true, Modifiers::NONE));
            draw_frame(app, &ctx, pointer_button(at, false, Modifiers::NONE))
        };
        let has_label = |frame: &egui::FullOutput, label| {
            painted_text(frame, Rect::EVERYTHING).any(|(text, _)| text.galley.text() == label)
        };

        app.exec(&ctx, Cmd::ConfigurePlugins);
        draw_frame(&mut app, &ctx, vec![]);
        let frame = draw_frame(&mut app, &ctx, vec![]);
        for label in ["All plugins", "WCX (1)", "WFX (1)", "WLX (1)", "WDX (1)", "Archive extension"] {
            assert!(has_label(&frame, label), "Missing {label}. Painted: {:?}", painted_text(&frame, Rect::EVERYTHING)
                .map(|(text, _)| text.galley.text()).collect::<Vec<_>>());
        }
        click(&mut app, "WFX (1)");
        let frame = draw_frame(&mut app, &ctx, vec![]);
        assert!(has_label(&frame, "Browse files"));
        assert!(!has_label(&frame, "Archive extension"));
        let copied = click(&mut app, "Copy path");
        assert!(copied.platform_output.commands.contains(&egui::OutputCommand::CopyText(wfx.display().to_string())));
        click(&mut app, "Remove");
        let frame = draw_frame(&mut app, &ctx, vec![]);
        assert!(has_label(&frame, "No plugins of this type."));
        assert!(wfx.is_file());
        assert_eq!(app.cfg.plugins, original);
        click(&mut app, "Cancel");
        assert_eq!(app.cfg.plugins, original);

        app.exec(&ctx, Cmd::ConfigurePlugins);
        draw_frame(&mut app, &ctx, vec![]);
        click(&mut app, "WLX (1)");
        let frame = draw_frame(&mut app, &ctx, vec![]);
        assert!(has_label(&frame, "Use F3 or Ctrl+Q on a supported file after saving."));
        click(&mut app, "Enabled");
        click(&mut app, "OK");
        assert!(app.dialog.is_none());
        assert!(!app.cfg.plugins[2].enabled);
        assert!(app.cfg.plugins[1].enabled);
    }

    #[test]
    fn plugins_dialog_aligns_the_path_and_add_buttons() {
        let temp = tempfile::tempdir().unwrap();
        for width in [900.0, 376.0] {
            let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
            app.exec(&ctx, Cmd::ConfigurePlugins);
            let render = |app: &mut App| {
                render_frame(app, &ctx, egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 500.0))),
                    ..Default::default()
                })
            };
            render(&mut app);
            let frame = render(&mut app);
            let field = dialog_label(&frame, "Full path to an x64 plugin or ZIP package");
            let choose = dialog_label(&frame, "Choose file…");
            let add = dialog_label(&frame, "Add");
            assert!(field.x < choose.x && choose.x < add.x);
            let outline = |at| frame.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect) if rect.rect.contains(at) && (16.0..36.0).contains(&rect.rect.height()) => Some(rect.rect),
                _ => None,
            }).min_by(|a, b| a.area().total_cmp(&b.area())).expect("control frame");
            let field = outline(field);
            for button in [outline(choose), outline(add)] {
                assert!((field.top() - button.top()).abs() <= 1.0 && (field.bottom() - button.bottom()).abs() <= 1.0,
                    "Controls misaligned at width {width}: {field:?}, {button:?}");
            }
        }
    }

    #[test]
    fn plugins_dialog_adds_unicode_path_with_enter_and_fits_a_small_window() {
        use crate::config::ThemeMode;
        use crate::plugins::{Kind, tests::build_fixture};
        use egui::Modifiers;

        let temp = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        let folder = temp.path().join("папка с пробелами".repeat(4));
        std::fs::create_dir(&folder).unwrap();
        let plugin = folder.join("보기 Ⅳ.wdx64");
        std::fs::copy(build_fixture(temp.path()), &plugin).unwrap();
        app.cfg.theme = ThemeMode::Dark;
        app.exec(&ctx, Cmd::ConfigurePlugins);
        let bounds = Rect::from_min_size(Pos2::ZERO, vec2(376.0, 330.0));
        let render = |app: &mut App, events| {
            render_frame(app, &ctx, egui::RawInput { screen_rect: Some(bounds), events, ..Default::default() })
        };
        render(&mut app, vec![]);
        let frame = render(&mut app, vec![]);
        let field = dialog_label(&frame, "Full path to an x64 plugin or ZIP package");
        render(&mut app, pointer_button(field, true, Modifiers::NONE));
        render(&mut app, pointer_button(field, false, Modifiers::NONE));
        render(&mut app, vec![egui::Event::Text(plugin.display().to_string())]);
        render(&mut app, dialog_key(Key::Enter));
        let Some(crate::dialogs::Dialog::Plugins(editor)) = &app.dialog else {
            panic!("Enter in the path field must keep the dialog open");
        };
        assert_eq!(editor.pending.len(), 1);
        assert_eq!(editor.pending[0].kind, Kind::Content);
        assert_eq!(editor.pending[0].path, plugin);
        assert!(app.cfg.plugins.is_empty());
        let frame = render(&mut app, vec![]);
        for label in ["Choose file…", "Add", "OK", "Cancel"] {
            let at = dialog_label(&frame, label);
            let (_, clip) = painted_text(&frame, bounds).find(|(text, _)| text.galley.text() == label).unwrap();
            assert!(bounds.shrink(8.0).contains(at) && clip.contains(at), "{label} is clipped at {at:?}");
        }
    }

    #[test]
    fn plugin_package_enter_browses_or_installs_and_rolls_back_until_saved() {
        let files = tempfile::tempdir().unwrap();
        let modules = tempfile::tempdir().unwrap();
        let dll = crate::plugins::tests::build_fixture(modules.path());
        let zip = files.path().join("Модуль.zip");
        crate::plugins::write_package(&zip, &std::fs::read(dll).unwrap(), None);
        let (mut app, ctx) = test_app(files.path(), ViewMode::Brief);
        let other_settings = modules.path().join("wcx_ftp_settings.ini");
        let original = b"[General]\r\nLastSelected=fixture\r\n";
        std::fs::write(&other_settings, original).unwrap();
        app.cfg.use_site_file(other_settings.clone()).unwrap();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let index = app.atab().index_of("Модуль.zip").unwrap();
        let side = app.active;
        app.atab_mut().set_cursor(index);
        let frame = |app: &mut App, events| column_dialog_frame(app, &ctx, events);
        let click = |app: &mut App, name: &str| {
            let at = dialog_label(&frame(app, vec![]), name);
            for pressed in [true, false] {
                frame(app, pointer_button(at, pressed, egui::Modifiers::NONE));
            }
        };
        let wait_for = |app: &mut App, condition: fn(&App) -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
            while !condition(app) {
                frame(app, vec![]);
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        let prepared = |app: &App| matches!(&app.dialog,
            Some(crate::dialogs::Dialog::Plugins(editor)) if editor.pending.len() == 1
                && !editor.has_installation_prompt());
        let module = |app: &App| match &app.dialog {
            Some(crate::dialogs::Dialog::Plugins(editor)) => editor.pending[0].path.clone(),
            _ => panic!("missing pending plugin"),
        };

        app.exec(&ctx, Cmd::Open);
        assert!(popup_label_visible(&frame(&mut app, vec![]), "Install plugin package"));
        assert!(!app.cfg.file.with_extension("plugins").exists());
        click(&mut app, "Browse ZIP");
        wait_for(&mut app, |app| matches!(app.atab().loc, crate::vfs::Location::Archive { .. })
            && app.atab().loading.is_none());
        assert!(app.cfg.plugins.is_empty());
        app.go_parent(side);
        wait_for(&mut app, |app| app.atab().index_of("Модуль.zip").is_some());
        let index = app.atab().index_of("Модуль.zip").unwrap();
        app.atab_mut().set_cursor(index);
        app.exec(&ctx, Cmd::Open);
        click(&mut app, "Prepare install");
        wait_for(&mut app, prepared);
        let discarded = module(&app);
        assert!(discarded.is_file() && app.cfg.plugins.is_empty());
        click(&mut app, "Cancel");
        assert!(!discarded.exists());

        app.exec(&ctx, Cmd::Open);
        click(&mut app, "Prepare install");
        wait_for(&mut app, prepared);
        let installed = module(&app);
        let blocked = app.cfg.file.with_file_name("blocked.ini");
        let config = std::mem::replace(&mut app.cfg.file, blocked.clone());
        std::fs::create_dir(&blocked).unwrap();
        click(&mut app, "OK");
        assert!(app.cfg.plugins.is_empty() && prepared(&app));
        app.cfg.file = config;
        click(&mut app, "OK");
        assert_eq!(app.cfg.plugins[0].path, installed);
        assert!(installed.exists());
        assert_eq!(std::fs::read(other_settings).unwrap(), original);
        assert_eq!(crate::config::Config::load(app.cfg.file.clone()).plugins, app.cfg.plugins);

        app.cfg.plugins[0].archive_extension = "custom".into();
        app.cfg.plugins[0].enabled = false;
        app.exec(&ctx, Cmd::Open);
        click(&mut app, "Prepare install");
        wait_for(&mut app, prepared);
        let upgraded = module(&app);
        assert_ne!(installed, upgraded);
        assert_eq!(app.cfg.plugins[0].path, installed);
        click(&mut app, "OK");
        assert_eq!(app.cfg.plugins[0].path, upgraded);
        assert!(!app.cfg.plugins[0].enabled);
        assert_eq!(app.cfg.plugins[0].archive_extension, "custom");
        assert!(installed.is_file() && upgraded.is_file());
    }

    #[test]
    fn wfx_password_uses_dialog_width_and_esc_cancels() {
        let temp = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        let (reply, result) = std::sync::mpsc::sync_channel(1);
        app.wfx_requests.push_back(crate::plugins::filesystem::Request {
            kind: 2, title: "SFTP password".into(), message: String::new(),
            text: String::new(), limit: 64, reply,
        });
        draw_frame(&mut app, &ctx, vec![]);
        let frame = draw_frame(&mut app, &ctx, vec![egui::Event::Text("hidden-value".into())]);
        let field = ctx.read_response(egui::Id::unique("wfx-request-text")).unwrap();
        assert!(field.has_focus());
        // The text response excludes the frame and horizontal padding.
        assert!(field.rect.width() >= 440.0, "{:?}", field.rect);
        dialog_label(&frame, "Password:");
        assert!(!painted_text(&frame, Rect::EVERYTHING).any(|(text, _)| text.galley.text().contains("hidden-value")));
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        assert_eq!(result.try_recv().unwrap(), None);
    }

    #[test]
    fn named_view_rules_switch_one_panel_and_restore_its_layout() {
        use crate::view_modes::{Condition, Profile, Rule, Settings};
        use crate::vfs::{SortColumn, SortSpec};
        let temp = tempfile::tempdir().unwrap();
        let photos = temp.path().join("Фото Ⅳ");
        std::fs::create_dir(&photos).unwrap();
        std::fs::write(photos.join("한.jpg"), b"image").unwrap();
        std::fs::write(photos.join("notes.txt"), b"text").unwrap();
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        let mut profile = Profile::new(8, "Фото".into());
        profile.view = ViewMode::Thumbs;
        profile.sort = SortSpec { column: SortColumn::Size, reverse: true };
        profile.light.background = Some(0xe0edf8);
        profile.dark.tab = Some(0x125683);
        profile.icon = 4;
        profile.commands = "cm_SwitchHidSys | cm_SwitchHidSys".into();
        let manual = Profile::new(11, "Project".into());
        let matches_location = Condition { scope: 2, path: Location::fs(&photos).display(), ..Default::default() };
        let half_images = Condition { files: "*.jpg | hidden*".into(), test: 2, ..Default::default() };
        let settings = Settings {
            enabled: true,
            profiles: vec![profile.clone(), manual.clone()],
            rules: vec![
                Rule { profile: profile.id, groups: vec![vec![matches_location.clone(), half_images], vec![Condition { scope: 7, ..Default::default() }]] },
                Rule { profile: manual.id, groups: vec![vec![matches_location]] },
            ],
            fallback: None,
        };
        app.replace_view_modes(settings.clone());
        assert_eq!(crate::config::Config::load(app.cfg.file.clone()).view_modes, settings);
        let original = app.tab(Side::Right).sort;
        let before_hidden = app.cfg.show_hidden;
        app.go(Side::Right, Location::fs(&photos), None);
        draw_frame(&mut app, &ctx, vec![]);
        assert_eq!(app.view_profile(app.tab(Side::Right)), Some(&profile));
        assert_eq!(app.tab(Side::Right).sort, profile.sort);
        assert_eq!(app.tab(Side::Right).view, ViewMode::Thumbs);
        assert_eq!(app.tab(Side::Left).view, ViewMode::Brief);
        assert_ne!(app.cfg.show_hidden, before_hidden);
        app.exec(&ctx, Cmd::Parent);
        draw_frame(&mut app, &ctx, vec![]);
        assert!(app.view_profile(app.tab(Side::Right)).is_none());
        assert_eq!(app.tab(Side::Right).sort, original);
        assert_eq!(app.tab(Side::Right).view, ViewMode::Full);
        assert_eq!(app.cfg.show_hidden, before_hidden);
        assert!(matches!(crate::commands::tc_command("cm_TrgViewMode2").map(|entry| &entry.cmd),
            Some(Cmd::NumberedViewMode(crate::commands::PanelRef::Target, 2))));
        app.exec(&ctx, crate::commands::tc_command("cm_TrgViewMode2").unwrap().cmd.clone());
        draw_frame(&mut app, &ctx, vec![]);
        assert_eq!(app.view_profile(app.tab(Side::Left)), Some(&manual));
        assert!(app.view_profile(app.tab(Side::Right)).is_none());
        app.save_config();
        let config = crate::config::Config::load(app.cfg.file.clone());
        assert_eq!(config.left.tab_modes.get(&0), Some(&manual.id));
        assert_eq!(config.left.view, ViewMode::Brief);
    }

    #[test]
    fn save_on_exit_preferences_preserve_previous_state_until_manual_save() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("новая папка");
        std::fs::create_dir(&folder).unwrap();
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        app.cfg.cmd_history.push("echo previous".into());
        app.save_config();

        app.go(Side::Right, Location::fs(&folder), None);
        app.tab_mut(Side::Right).view = ViewMode::Thumbs;
        app.cfg.cmd_history = vec!["echo current".into()];
        app.cfg.save_directories = false;
        app.cfg.save_panels = false;
        app.cfg.save_command_lines = false;
        app.save_config();
        let before = crate::config::Config::load(app.cfg.file.clone());
        assert_eq!(before.right.tabs, [temp.path().to_string_lossy()]);
        assert_eq!(before.right.view, ViewMode::Full);
        assert_eq!(before.cmd_history, ["echo previous"]);
        assert!(!before.save_directories && !before.save_panels && !before.save_command_lines);

        app.cfg.save_panels = true;
        app.save_config();
        let updated = crate::config::Config::load(app.cfg.file.clone());
        assert_eq!(updated.right.tabs, before.right.tabs);
        assert_eq!(updated.right.view, ViewMode::Thumbs);
        assert_eq!(updated.cmd_history, before.cmd_history);

        app.exec(&ctx, Cmd::SaveSettings);
        let manual = crate::config::Config::load(app.cfg.file.clone());
        assert!(crate::septree::same(std::path::Path::new(&manual.right.tabs[0]), &folder));
        assert_eq!(manual.cmd_history, ["echo current"]);
    }

    #[test]
    fn open_folder_tabs_restore_their_directories_and_individual_views_on_restart() {
        let temp = tempfile::tempdir().unwrap();
        let directories = ["프로젝트 Ⅳ", "left project", "right project", "архив"].map(|name| temp.path().join(name));
        for path in &directories { std::fs::create_dir(path).unwrap(); }
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        for (side, base) in [(Side::Left, 0), (Side::Right, 2)] {
            app.active = side;
            app.go(side, Location::fs(&directories[base]), None);
            app.atab_mut().view = ViewMode::Brief;
            app.exec(&ctx, Cmd::NewTab);
            app.go(side, Location::fs(&directories[base + 1]), None);
            app.atab_mut().view = ViewMode::Full;
            app.atab_mut().sort = crate::vfs::SortSpec { column: crate::vfs::SortColumn::Date, reverse: true };
        }
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, modified_key(Key::Tab, egui::Modifiers::CTRL));
        assert_eq!(app.atab().loc.fs_path(), Some(directories[2].as_path()));
        assert_eq!(app.tab(Side::Left).loc.fs_path(), Some(directories[1].as_path()));

        let mut closing = egui::RawInput::default();
        closing.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().events.push(egui::ViewportEvent::Close);
        render_frame(&mut app, &ctx, closing);
        let cfg = crate::config::Config::load(app.cfg.file.clone());
        let opts = crate::app::Options { config: cfg.file.clone(), left: None, right: None, steps: Default::default() };
        let restored = App::new(&eframe::CreationContext::_new_kittest(ctx), cfg, opts);
        for (side, base, expected_active) in [(Side::Left, 0, 1), (Side::Right, 2, 0)] {
            let panel = &restored.panels[side.index()];
            assert_eq!(panel.active, expected_active);
            assert_eq!(panel.tabs.len(), 2);
            assert_eq!(panel.tabs[0].loc.fs_path(), Some(directories[base].as_path()));
            assert_eq!(panel.tabs[1].loc.fs_path(), Some(directories[base + 1].as_path()));
            assert_eq!(panel.tabs[0].view, ViewMode::Brief);
            assert_eq!(panel.tabs[1].view, ViewMode::Full);
            assert_eq!(panel.tabs[1].sort, crate::vfs::SortSpec { column: crate::vfs::SortColumn::Date, reverse: true });
        }
    }

    #[test]
    fn project_tab_returns_to_its_saved_folder_on_root_click_and_tab_switch() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("Проект Ⅳ");
        let child = project.join("src");
        std::fs::create_dir_all(&child).unwrap();
        let (mut app, ctx) = test_app(&project, ViewMode::Brief);
        app.exec(&ctx, Cmd::CurrentTab(TabAction::LockWithNavigation));
        app.go(Side::Right, Location::fs(&child), None);
        assert_eq!(app.panels[1].tabs.len(), 1);
        assert_eq!(app.atab().loc.fs_path(), Some(child.as_path()));

        app.exec(&ctx, Cmd::Root);
        assert_eq!(app.atab().loc.fs_path(), Some(project.as_path()));
        app.go(Side::Right, Location::fs(&child), None);
        app.exec(&ctx, Cmd::CurrentTab(TabAction::Activate));
        assert_eq!(app.atab().loc.fs_path(), Some(project.as_path()));

        app.exec(&ctx, Cmd::NewTab);
        let project_id = app.panels[1].tabs[0].id;
        app.exec(&ctx, Cmd::TabAt(Side::Right, project_id, TabAction::Activate));
        app.go(Side::Right, Location::fs(&child), None);
        app.exec(&ctx, Cmd::NextTab);
        app.exec(&ctx, Cmd::PrevTab);
        assert_eq!(app.atab().loc.fs_path(), Some(project.as_path()));

        app.cfg.folder_tabs.return_on_switch = false;
        app.go(Side::Right, Location::fs(&child), None);
        app.exec(&ctx, Cmd::NextTab);
        app.exec(&ctx, Cmd::PrevTab);
        assert_eq!(app.atab().loc.fs_path(), Some(child.as_path()));
        app.save_config();
        let cfg = crate::config::Config::load(app.cfg.file.clone());
        assert!(!cfg.folder_tabs.return_on_switch);
        let opts = crate::app::Options { config: cfg.file.clone(), left: None, right: None, steps: Default::default() };
        let mut restored = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), cfg, opts);
        assert_eq!(restored.atab().loc.fs_path(), Some(child.as_path()));
        restored.exec(&ctx, Cmd::Root);
        assert_eq!(restored.atab().loc.fs_path(), Some(project.as_path()));
        restored.exec(&ctx, Cmd::CurrentTab(TabAction::ToggleLock));
        restored.save_config();
        assert!(crate::config::Config::load(restored.cfg.file.clone()).right.tab_roots.is_empty());
    }

    #[test]
    fn thumbnail_view_uses_saved_dimensions_and_custom_fields_under_the_filename() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("photo.txt"), b"abcd").unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.atab_mut().view = ViewMode::Thumbs;
        app.cfg.thumbnails.width = 160;
        app.cfg.thumbnails.height = 84;
        app.cfg.thumbnails.labels_enabled = true;
        app.cfg.thumbnails.labels = r"File size [=tc.size] bytes\nType [=tc.ext]".into();
        draw_frame(&mut app, &ctx, vec![]);
        let index = app.atab().index_of("photo.txt").unwrap();
        app.atab_mut().set_cursor(index);
        let frame = draw_frame(&mut app, &ctx, vec![]);
        let cell = app.cursor_rects[Side::Right.index()].unwrap();
        assert_eq!(cell.width(), 160.0);
        let label_y = |value| painted_text(&frame, cell).find(|(text, _)| text.galley.text() == value).unwrap().0.pos.y;
        assert!(label_y("photo.txt") < label_y("File size 4 bytes"));
        assert!(label_y("File size 4 bytes") < label_y("Type txt"));
        app.save_config();
        let settings = crate::config::Config::load(app.cfg.file.clone()).thumbnails;
        assert_eq!((settings.width, settings.height), (160, 84));
        assert_eq!(settings.lines().count(), 2);
    }

    #[test]
    fn folder_tabs_wrap_with_equal_width_and_keep_the_active_tab_visible() {
        let temp = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        for i in 0..6 {
            let folder = temp.path().join(format!("프로젝트 Ⅳ {i}"));
            std::fs::create_dir(&folder).unwrap();
            if i > 0 { app.exec(&ctx, Cmd::NewTab); }
            app.go(Side::Right, Location::fs(folder), None);
        }
        app.cfg.folder_tabs.wrap = true;
        app.cfg.folder_tabs.equal_width = true;
        app.cfg.folder_tabs.limit_titles = true;
        app.cfg.folder_tabs.max_chars = 8;
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(430.0, 600.0))), ..Default::default() };
        render_frame(&mut app, &ctx, input);
        let tab = |i: usize| ctx.read_response(egui::Id::unique(("tab", Side::Right.index(), i))).unwrap().rect;
        assert!(tab(5).top() > tab(0).top());
        assert_eq!(tab(5).width(), tab(0).width());
        assert!(app.panel_rects[1].contains_rect(tab(5)));
    }

    #[test]
    fn watcher_appends_new_rows_and_manual_reread_reapplies_the_sort() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("z-old.txt"), b"abc").unwrap();
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        let mut settings = app.cfg.refresh.clone();
        settings.append_new = true;
        settings.update_footer = false;
        let old_index = app.atab().index_of("z-old.txt").unwrap();
        app.atab_mut().set_cursor(old_index);
        app.atab_mut().toggle(old_index);

        std::fs::write(temp.path().join("a-new.txt"), b"defgh").unwrap();
        let opts = app.list_opts();
        let mut cache = crate::panel::ArchiveCache::default();
        app.atab_mut().refresh_watched(opts, &mut cache, &settings);
        let tab = app.atab();
        assert!(tab.index_of("z-old.txt").unwrap() < tab.index_of("a-new.txt").unwrap());
        assert!(tab.cursor_entry().unwrap().selected.get());
        assert_eq!(tab.watched_totals.unwrap().total_files, 1);
        assert_eq!(tab.stats().total_files, 2);

        app.exec(&ctx, Cmd::Reread);
        assert!(app.atab().index_of("a-new.txt").unwrap() < app.atab().index_of("z-old.txt").unwrap());
        assert!(app.atab().watched_totals.is_none());
    }

    #[test]
    fn excluded_unc_tab_saves_its_last_local_directory_and_no_locked_root() {
        let temp = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        let unc = Location::fs(r"\\unreachable.invalid\share\folder");
        let tab = app.atab_mut();
        tab.loc = unc.clone();
        tab.history.push(unc);
        tab.hist_pos += 1;
        app.exec(&ctx, Cmd::CurrentTab(TabAction::LockWithNavigation));
        app.cfg.refresh.restart_excluded = "\\".into();
        app.save_config();
        let cfg = crate::config::Config::load(app.cfg.file.clone());
        assert_eq!(cfg.right.tabs, [temp.path().to_string_lossy()]);
        assert_eq!(cfg.refresh.restart_excluded, "\\");
        assert!(cfg.right.locked_tabs.is_empty() && cfg.right.tab_roots.is_empty());
    }

    #[test]
    fn file_panel_renders_hangul_and_roman_numerals_with_system_fonts() {
        let temp = tempfile::tempdir().unwrap();
        let folder = "프로젝트 Ⅻ";
        let filename = "한글 Ⅳ.txt";
        std::fs::create_dir(temp.path().join(folder)).unwrap();
        std::fs::write(temp.path().join(filename), b"test").unwrap();
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        // The native eframe integration installs this provider before App::new.
        ctx.add_font_provider(std::sync::Arc::new(egui_system_font_provider::SystemFontProvider::new()));
        let output = draw_frame(&mut app, &ctx, vec![]);
        let text: Vec<_> = painted_text(&output, Rect::EVERYTHING).map(|(shape, _)| shape.galley.text()).collect();
        assert!(text.contains(&"한글 Ⅳ"));
        assert!(text.contains(&"txt"));
        assert!(text.iter().any(|label| label.contains(folder)));
        ctx.fonts_mut(|fonts| {
            for ch in ['한', '글', '프', 'Ⅳ', 'Ⅻ'] {
                assert!(fonts.has_glyph(&font(&app), ch), "Missing glyph for {ch}");
            }
        });
    }

    #[test]
    fn standalone_tools_draw_in_the_root_window_without_the_main_menu() {
        use crate::app::Standalone;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().to_string_lossy().into_owned();
        let left = dir.path().join("left.txt");
        let right = dir.path().join("right.txt");
        std::fs::write(&left, "left").unwrap();
        std::fs::write(&right, "right").unwrap();
        let one = Some(left.to_string_lossy().into_owned());
        let two = Some(right.to_string_lossy().into_owned());
        for (tool, paths, label) in [
            (Standalone::Compare, [one.clone(), two], "Compare"),
            (Standalone::Find, [Some(folder.clone()), None], "Start search"),
            (Standalone::Lister, [one, None], "1 Text"),
            (Standalone::Sync, [Some(folder.clone()), Some(folder.clone())], "Compare"),
        ] {
            let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
            app.start_standalone(&ctx, tool, paths, "");
            draw_frame(&mut app, &ctx, vec![]);
            let frame = draw_frame(&mut app, &ctx, vec![]);
            assert!(app.menu_rects.is_empty());
            dialog_label(&frame, label);
            assert_eq!(frame.viewport_output.len(), 1);
        }
    }

    #[test]
    fn custom_main_menu_opens_nested_commands_with_alt_and_arrow_keys() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.atab_mut().view = ViewMode::Brief;
        let path = dir.path().join("custom.mnu");
        let source = b"POPUP \"&Tools\"\nPOPUP \"&View\"\nMENUITEM \"&Full\", 302\nMENUITEM \"Unknown\", cm_UnknownFutureCommand\nEND_POPUP\nEND_POPUP\nHELP_BREAK\nPOPUP \"&Help\"\nEND_POPUP\n";
        std::fs::write(&path, source).unwrap();
        app.cfg.main_menu_file = "custom.mnu".into();
        app.custom_menu = crate::main_menu_file::Layout::from_setting(&app.cfg.main_menu_file, &app.cfg.file).unwrap();
        let frame = draw_frame(&mut app, &ctx, vec![]);
        dialog_label(&frame, "Tools");
        let alt_t = egui::Event::Key { key: Key::T, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::ALT };
        draw_frame(&mut app, &ctx, vec![alt_t]);
        assert_eq!(app.popup.as_ref().unwrap().menu, Some(0));
        draw_frame(&mut app, &ctx, dialog_key(Key::ArrowRight));
        let popup = app.popup.as_ref().unwrap();
        assert_eq!(popup.menu_route, [0]);
        assert!(popup.items[1].cmd.is_none());
        draw_frame(&mut app, &ctx, dialog_key(Key::F));
        assert_eq!(app.atab().view, ViewMode::Full);
        app.save_config();
        let restored = crate::config::Config::load(app.cfg.file.clone());
        assert_eq!(restored.main_menu_file, "custom.mnu");
        assert_eq!(std::fs::read(&path).unwrap(), source);
    }

    #[test]
    fn panel_tree_follows_the_other_drive_and_enter_opens_only_the_other_panel() {
        use crate::commands::PanelRef;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.active = Side::Left;
        app.exec(&ctx, Cmd::PanelTree(PanelRef::Source));
        draw_frame(&mut app, &ctx, vec![]);
        let index = 2 + Side::Left.index();
        assert_eq!(app.focused_tree(), Some((index, Side::Left)));
        assert!(app.tree_rects[index].is_positive());
        assert!(app.trees[index].current.as_deref().is_some_and(|path| crate::septree::same(path, dir.path())));
        app.trees[index].cursor = Some(folder.clone());
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert_eq!(app.tab(Side::Right).loc.fs_path(), Some(folder.as_path()));
        assert_eq!(app.tab(Side::Left).loc.fs_path(), Some(dir.path()));
        assert_eq!(app.active, Side::Left);
        app.exec(&ctx, Cmd::Full);
        assert!(app.focused_tree().is_none());
    }

    #[test]
    fn directory_history_keeps_brief_visits_for_the_full_list_and_restores_them_from_ini() {
        let dir = tempfile::tempdir().unwrap();
        let brief = dir.path().join("brief");
        let used = dir.path().join("used");
        std::fs::create_dir(&brief).unwrap();
        std::fs::create_dir(&used).unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.cfg.history_settings.thin = true;
        app.cfg.history_settings.milliseconds = 0;
        app.go(Side::Right, Location::fs(&brief), None);
        app.go(Side::Right, Location::fs(&used), None);
        app.atab_mut().history_used();
        app.go(Side::Right, Location::fs(dir.path()), None);

        app.exec(&ctx, Cmd::HistoryMenu);
        let visible = |app: &App, suffix: &str| app.popup.as_ref().unwrap().items.iter().any(|row| row.label.ends_with(suffix));
        assert!(visible(&app, "used\\"));
        assert!(!visible(&app, "brief\\"));
        app.exec(&ctx, Cmd::HistoryMenuAll);
        assert!(visible(&app, "brief\\"));

        app.cfg.directory_history = app.snapshot_directory_history(&app.cfg.history_settings);
        app.save_config();
        let restored = crate::config::Config::load(app.cfg.file.clone());
        assert_eq!(restored.directory_history, app.cfg.directory_history);
        let opts = crate::app::Options { config: restored.file.clone(), left: None, right: None, steps: Default::default() };
        let mut restored = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), restored, opts);
        restored.exec(&ctx, Cmd::HistoryMenu);
        assert!(visible(&restored, "used\\") && !visible(&restored, "brief\\"));
        restored.exec(&ctx, Cmd::HistoryMenuAll);
        assert!(visible(&restored, "brief\\"));
    }

    #[test]
    fn directory_history_ranks_frequent_folders_across_tabs_and_restores_them() {
        let dir = tempfile::tempdir().unwrap();
        let frequent = dir.path().join("Проект Ⅳ");
        let other = dir.path().join("Другой");
        std::fs::create_dir(&frequent).unwrap();
        std::fs::create_dir(&other).unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.cfg.history_settings.show_frequent = true;
        app.cfg.history_settings.frequent_shown = 1;
        app.cfg.history_settings.font = "Segoe UI".into();
        app.cfg.history_settings.icons = true;
        for folder in [&frequent, &other, &frequent, &other, &frequent] {
            app.go(Side::Right, Location::fs(folder), None);
        }
        app.exec(&ctx, Cmd::NewTab);
        app.exec(&ctx, Cmd::HistoryMenu);
        let items = |app: &App| app.popup.as_ref().unwrap().items.iter().filter_map(|item| {
            if let Some(Cmd::FrequentFolder(path)) = &item.cmd {
                Some((path.clone(), item.detail.clone()))
            } else { None }
        }).collect::<Vec<_>>();
        assert_eq!(items(&app).len(), 1);
        assert!(crate::septree::same(&items(&app)[0].0, &frequent));
        assert_eq!(items(&app)[0].1, "3");
        app.exec(&ctx, Cmd::HistoryMenuAll);
        assert_eq!(items(&app).len(), 3);

        app.cfg.frequent_folders = app.snapshot_frequent_folders(2);
        app.save_config();
        let cfg = crate::config::Config::load(app.cfg.file.clone());
        assert_eq!(cfg.frequent_folders.len(), 2);
        assert_eq!(cfg.history_settings.font, "Segoe UI");
        let opts = crate::app::Options { config: cfg.file.clone(), left: None, right: None, steps: Default::default() };
        let mut restored = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), cfg, opts);
        restored.exec(&ctx, Cmd::HistoryMenu);
        draw_frame(&mut restored, &ctx, vec![]);
        let command = restored.popup.as_ref().unwrap().items.iter().find_map(|item| match &item.cmd {
            Some(cmd @ Cmd::FrequentFolder(path)) if crate::septree::same(path, &frequent) => Some(cmd.clone()),
            _ => None,
        }).unwrap();
        restored.go(Side::Right, Location::fs(&other), None);
        restored.exec(&ctx, command);
        assert_eq!(restored.atab().loc.fs_path(), Some(frequent.as_path()));
    }

    #[test]
    fn main_menu_dismisses_on_native_title_bar_press() {
        use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
        use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HTCAPTION, HTLEFT, SendMessageW, WM_NCLBUTTONDOWN, WS_OVERLAPPEDWINDOW,
        };
        use windows::core::w;

        unsafe extern "system" fn test_window(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
            if msg == WM_NCLBUTTONDOWN {
                // Acknowledge the forwarded message without entering a modal move loop.
                return LRESULT(37);
            }
            unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
        }

        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let hwnd = unsafe {
            let hwnd = CreateWindowExW(Default::default(), w!("STATIC"), w!("Menu test"), WS_OVERLAPPEDWINDOW,
                0, 0, 400, 300, None, None, None, None).unwrap();
            assert!(SetWindowSubclass(hwnd, Some(test_window), 1, 0).as_bool());
            hwnd
        };
        crate::win::install_key_hook(hwnd, &ctx);
        let press = |hit| {
            let result = unsafe { SendMessageW(hwnd, WM_NCLBUTTONDOWN, Some(WPARAM(hit as usize)), None) };
            assert_eq!(result, LRESULT(37));
        };
        draw_frame(&mut app, &ctx, vec![]);
        app.menu_focus = Some(6);
        app.open_main_menu(6);
        draw_frame(&mut app, &ctx, vec![]);
        assert_eq!(app.popup.as_ref().unwrap().menu, Some(6));

        press(HTLEFT);
        draw_frame(&mut app, &ctx, vec![]);
        assert_eq!(app.popup.as_ref().unwrap().menu, Some(6));
        press(HTCAPTION);
        draw_frame(&mut app, &ctx, vec![]);
        assert!(app.popup.is_none());
        assert!(app.menu_focus.is_none());

        app.exec(&ctx, Cmd::DriveMenu(Side::Right));
        press(HTCAPTION);
        draw_frame(&mut app, &ctx, vec![]);
        assert!(matches!(app.popup.as_ref().unwrap().placement, PopupPlacement::Drive(Side::Right)));
        unsafe { DestroyWindow(hwnd).unwrap(); }
    }

    #[test]
    fn function_bar_matches_the_keyboard_in_all_modifier_states() {
        use egui::{Event, Modifiers};

        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 24.0));
        let base = ["F3 View", "F4 Edit", "F5 Copy", "F6 Move", "F7 NewFolder", "F8 Delete"];
        let states: &[(Modifiers, Modifiers, &[&str])] = &[
            (Modifiers::NONE, Modifiers::NONE, &base),
            (Modifiers::ALT, Modifiers::ALT, &[
                "Alt+F1 Left drive", "Alt+F2 Right drive", "Alt+F3 Other viewer",
                "Alt+F5 Pack", "Alt+F7 Search", "Alt+F8 History", "Alt+F9 Unpack",
            ]),
            (Modifiers::ALT | Modifiers::SHIFT, Modifiers::ALT | Modifiers::SHIFT, &[
                "Alt+Shift+F3 Internal viewer", "Alt+Shift+F5 Move to archive",
                "Alt+Shift+F7 Separate search", "Alt+Shift+F9 Test archive",
            ]),
            (Modifiers::SHIFT, Modifiers::SHIFT, &[
                "Shift+F2 Compare", "Shift+F3 View alternate", "Shift+F4 New file",
                "Shift+F5 Copy here", "Shift+F6 Rename", "Shift+F7 New folder there", "Shift+F8 Delete!",
            ]),
            (Modifiers::CTRL | Modifiers::SHIFT, Modifiers::CTRL | Modifiers::SHIFT, &[
                "Ctrl+Shift+F1 Thumbnails", "Ctrl+Shift+F2 Comments",
                "Ctrl+Shift+F5 Create shortcuts", "Ctrl+Shift+F8 Separate tree",
            ]),
            (Modifiers::CTRL, Modifiers::CTRL, &[
                "Ctrl+F1 Brief", "Ctrl+F2 Full", "Ctrl+F3 Name", "Ctrl+F4 Ext",
                "Ctrl+F5 Date", "Ctrl+F6 Size", "Ctrl+F7 Unsorted", "Ctrl+F8 Tree",
            ]),
            (Modifiers::CTRL | Modifiers::ALT, Modifiers::NONE, &base),
            (Modifiers::CTRL | Modifiers::ALT | Modifiers::SHIFT, Modifiers::NONE, &base),
        ];
        for &(held, mapped, labels) in states {
            let frame = render_function_bar(&mut app, &ctx, screen, vec![Event::ModifiersChanged(held)]);
            let expected = labels.iter().copied().chain(["Alt+F4 Exit"]).collect::<Vec<_>>();
            assert_eq!(function_bar_labels(&frame, screen), expected, "{held:?}");
            for label in expected {
                let shortcut = label.split_once(' ').unwrap().0;
                let key = Key::from_name(shortcut.rsplit('+').next().unwrap()).unwrap();
                let command = if label == "Alt+F4 Exit" {
                    Cmd::Exit
                } else {
                    commands::map_key(key, mapped, commands::KeyCtx { editing: false, brief: false }).unwrap()
                };
                let pos = dialog_label(&frame, label);
                for pressed in [true, false] {
                    render_function_bar(&mut app, &ctx, screen, pointer_button(pos, pressed, held));
                }
                assert_eq!(std::mem::take(&mut app.pending), [command], "{held:?} {label}");
            }
        }
        let frame = render_function_bar(&mut app, &ctx, screen, vec![Event::ModifiersChanged(Modifiers::NONE)]);
        assert_eq!(function_bar_labels(&frame, screen), base.into_iter().chain(["Alt+F4 Exit"]).collect::<Vec<_>>());

        // Changing modifiers during a mouse click must not run a different button.
        let pos = dialog_label(&frame, "F8 Delete");
        render_function_bar(&mut app, &ctx, screen, pointer_button(pos, true, Modifiers::NONE));
        render_function_bar(&mut app, &ctx, screen, vec![Event::ModifiersChanged(Modifiers::SHIFT)]);
        render_function_bar(&mut app, &ctx, screen, pointer_button(pos, false, Modifiers::SHIFT));
        assert!(app.pending.is_empty());

        let narrow = Rect::from_min_size(Pos2::ZERO, vec2(460.0, 24.0));
        let frame = render_function_bar(&mut app, &ctx, narrow, vec![Event::ModifiersChanged(Modifiers::CTRL)]);
        assert_eq!(function_bar_labels(&frame, narrow), ["Brief", "Full", "Name", "Ext", "Date", "Size", "Unsorted", "Tree", "Exit"]);
    }

    #[test]
    fn function_bar_keeps_its_actions_when_hotkeys_are_reassigned() {
        use egui::{Event, Modifiers};

        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 24.0));
        app.cfg.shortcuts = crate::shortcuts::read(&crate::ini::Ini::parse(
            "[Shortcuts]\nCtrl+F1=cm_RereadSource\nShift+F8=cm_RereadSource\nAlt+F3=cm_RereadSource\n",
        ));
        for (held, caption, original) in [
            (Modifiers::CTRL, "Brief", Cmd::Brief),
            (Modifiers::SHIFT, "Delete!", Cmd::DeleteNow),
            (Modifiers::ALT, "Other viewer", Cmd::ViewOtherViewer),
        ] {
            let frame = render_function_bar(&mut app, &ctx, screen, vec![Event::ModifiersChanged(held)]);
            let pos = dialog_label(&frame, caption);
            assert!(!function_bar_labels(&frame, screen).iter().any(|label| *label != caption && label.ends_with(caption)));
            for pressed in [true, false] {
                render_function_bar(&mut app, &ctx, screen, pointer_button(pos, pressed, held));
            }
            assert_eq!(std::mem::take(&mut app.pending), [original]);
        }
    }

    #[test]
    fn function_bar_preserves_the_three_drop_targets_in_all_modifier_states() {
        use egui::{Event, Modifiers, PointerButton};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file.txt");
        std::fs::write(&path, "text").unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1080.0, 24.0));
        let frame = render_function_bar(&mut app, &ctx, screen, vec![]);
        let view = dialog_label(&frame, "F3 View");
        let edit = dialog_label(&frame, "F4 Edit");
        let delete = dialog_label(&frame, "F8 Delete");
        for bits in 0..8 {
            let held = Modifiers { ctrl: bits & 1 != 0, alt: bits & 2 != 0, shift: bits & 4 != 0, ..Modifiers::NONE };
            let (delete_label, delete_command) = if held.shift { ("Shift+F8 Delete!", Cmd::DeleteNow) } else { ("F8 Delete", Cmd::Delete) };
            for (pos, expected_label, cmd) in [(view, "F3 View", Cmd::View), (edit, "F4 Edit", Cmd::Edit), (delete, delete_label, delete_command)] {
                app.drop_target = None;
                app.drag = Some(DragState {
                    side: Side::Left, names: vec!["file.txt".into()], file: Some(crate::ops::Source::Fs(path.clone())),
                    start: Pos2::ZERO, active: true, button: PointerButton::Primary, paths: vec![],
                });
                let frame = render_function_bar(&mut app, &ctx, screen, vec![
                    Event::ModifiersChanged(held), Event::PointerMoved(pos),
                ]);
                assert!((dialog_label(&frame, expected_label).x - pos.x).abs() < 1.);
                assert!(matches!(&app.drop_target, Some(DropTarget::Key(action)) if *action == cmd));
                assert!(app.pending.is_empty());
            }
        }
        // Shift released in the same frame as the drop is still recorded on the mouse event.
        render_function_bar(&mut app, &ctx, screen, pointer_button(delete, true, Modifiers::SHIFT));
        let mut release = pointer_button(delete, false, Modifiers::SHIFT);
        release.push(Event::ModifiersChanged(Modifiers::NONE));
        render_function_bar(&mut app, &ctx, screen, release);
        assert!(matches!(app.drop_target, Some(DropTarget::Key(Cmd::DeleteNow))));
    }

    fn function_bar_labels(frame: &egui::FullOutput, screen: Rect) -> Vec<&str> {
        painted_text(frame, screen).map(|(text, _)| text.galley.text()).collect()
    }

    fn render_function_bar(app: &mut App, ctx: &egui::Context, screen: Rect, events: Vec<egui::Event>) -> egui::FullOutput {
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| fkey_bar(app, ui));
        output.textures_delta.clear();
        output
    }

    #[test]
    fn delete_button_routes_right_click_to_the_recycle_bin_menu() {
        use egui::{Event, Modifiers, PointerButton};

        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let render = |app: &mut App, modifiers, events| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 24.0))),
                events: std::iter::once(Event::ModifiersChanged(modifiers)).chain(events).collect(),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| fkey_bar(app, ui));
            output.textures_delta.clear();
            output
        };

        for (modifiers, label, delete) in [
            (Modifiers::NONE, "F8 Delete", Cmd::Delete),
            (Modifiers::SHIFT, "Shift+F8 Delete!", Cmd::DeleteNow),
        ] {
            let frame = render(&mut app, modifiers, vec![]);
            let pos = dialog_label(&frame, label);
            let click = |app: &mut App, button| {
                for pressed in [true, false] {
                    render(app, modifiers, vec![Event::PointerMoved(pos), Event::PointerButton { pos, button, pressed, modifiers }]);
                }
                std::mem::take(&mut app.pending)
            };
            assert!(matches!(click(&mut app, PointerButton::Secondary).as_slice(), [Cmd::RecycleBinMenu(at)] if at.x < pos.x && at.y < pos.y));
            assert_eq!(click(&mut app, PointerButton::Primary), [delete]);
        }
    }

    fn timed_frame(app: &mut App, ctx: &egui::Context, time: f64, events: Vec<egui::Event>) -> egui::FullOutput {
        render_frame(app, ctx, egui::RawInput { time: Some(time), events, ..Default::default() })
    }

    fn render_frame(app: &mut App, ctx: &egui::Context, mut input: egui::RawInput) -> egui::FullOutput {
        let mut frame = eframe::Frame::_new_kittest();
        input.screen_rect.get_or_insert(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 500.0)));
        let mut output = ctx.run_ui(input, |ui| eframe::App::ui(app, ui, &mut frame));
        output.textures_delta.clear();
        output
    }

    fn painted_text(frame: &egui::FullOutput, region: Rect) -> impl Iterator<Item = (&egui::epaint::TextShape, Rect)> {
        frame.shapes.iter().filter_map(move |clipped| match &clipped.shape {
            egui::Shape::Text(text) if region.contains(text.pos) => Some((text, clipped.clip_rect)),
            _ => None,
        })
    }

    fn pointer_button(pos: Pos2, pressed: bool, modifiers: egui::Modifiers) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers },
        ]
    }

    #[test]
    fn menu_underlines_only_the_accelerator_when_cues_are_visible() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        for (modifiers, visible) in [(egui::Modifiers::NONE, false), (egui::Modifiers::ALT, true), (egui::Modifiers::NONE, false)] {
            let frame = draw_frame(&mut app, &ctx, vec![egui::Event::ModifiersChanged(modifiers)]);
            let (show, _) = painted_text(&frame, app.menu_rects[4]).find(|(text, _)| text.galley.text() == "Show").unwrap();
            let underlined: Vec<_> = show.galley.job.sections.iter().filter(|section| !section.format.underline.is_empty())
                .map(|section| &show.galley.text()[section.byte_range.start.0..section.byte_range.end.0]).collect();
            assert_eq!(underlined, if visible { &["w"][..] } else { &[] });
        }
    }

    #[test]
    fn main_menu_highlights_only_the_popup_row_after_opening() {
        use crate::config::ThemeMode;

        for theme in [ThemeMode::Light, ThemeMode::Dark] {
            let dir = tempfile::tempdir().unwrap();
            let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
            app.cfg.theme = theme;
            timed_frame(&mut app, &ctx, 0.0, vec![]);
            timed_frame(&mut app, &ctx, 0.2, dialog_key(Key::F10));
            assert_eq!(app.menu_focus, Some(0));
            assert!(app.popup.is_none());

            timed_frame(&mut app, &ctx, 0.4, dialog_key(Key::ArrowDown));
            timed_frame(&mut app, &ctx, 0.6, vec![]);
            timed_frame(&mut app, &ctx, 0.8, dialog_key(Key::ArrowDown));
            let frame = timed_frame(&mut app, &ctx, 1.0, vec![]);
            let popup = app.popup.as_ref().unwrap();
            assert_eq!(popup.menu, Some(0));
            let heading = app.menu_rects[0];
            let heading_fill = frame.shapes.iter().any(|clip| {
                matches!(&clip.shape, egui::Shape::Rect(rect)
                    if rect.fill != Color32::TRANSPARENT
                        && heading.expand(2.0).contains_rect(rect.rect)
                        && rect.rect.contains(heading.center()))
            });
            assert!(!heading_fill, "{theme:?}: open menu heading");
            let (files, _) = painted_text(&frame, heading).find(|(text, _)| text.galley.text() == "Files").unwrap();
            assert!(files.galley.job.sections.iter().any(|section| !section.format.underline.is_empty()));
            let (item, _) = painted_text(&frame, ctx.content_rect())
                .find(|(text, _)| text.pos.y >= heading.bottom() && text.galley.text() == popup.items[popup.sel].label)
                .unwrap();
            let item_center = item.pos + item.galley.size() * 0.5;
            assert!(frame.shapes.iter().any(|clip| {
                matches!(&clip.shape, egui::Shape::Rect(rect) if rect.fill == app.pal.cursor_fill && rect.rect.contains(item_center))
            }));
        }
    }

    #[test]
    fn popup_height_grows_after_switching_from_short_to_long_menus() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let draw = |app: &mut App, events| render_frame(app, &ctx, egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 720.0))),
            events,
            ..Default::default()
        });
        draw(&mut app, vec![]);
        app.open_main_menu(6);
        for _ in 0..3 {
            draw(&mut app, vec![]);
        }
        for (index, first, last) in [(7, "Keyboard", "About MCommander..."), (0, "Change Attributes...", "Quit")] {
            draw(&mut app, dialog_key(Key::ArrowRight));
            draw(&mut app, vec![]);
            let frame = draw(&mut app, vec![]);
            assert_eq!(app.popup.as_ref().unwrap().menu, Some(index));
            assert!(popup_label_visible(&frame, first), "Missing first menu item {first}");
            assert!(popup_label_visible(&frame, last), "Clipped last menu item {last}");
        }

        draw(&mut app, dialog_key(Key::Escape));
        crate::bar_ui::vertical_bar_menu(&mut app, pos2(450.0, 660.0));
        draw(&mut app, vec![]);
        let frame = draw(&mut app, vec![]);
        assert!(popup_label_visible(&frame, "20/80"));
        assert!(popup_label_visible(&frame, "Hide vertical button bar"));
    }

    fn popup_label_visible(frame: &egui::FullOutput, label: &str) -> bool {
        painted_text(frame, Rect::EVERYTHING).any(|(text, clip)| {
            text.galley.text().trim() == label && clip.expand(1.0).contains_rect(text.galley.rect.translate(text.pos.to_vec2()))
        })
    }

    #[test]
    fn main_tab_and_edit_menus_align_labels_and_shortcuts_around_a_check_column() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let settle = |app: &mut App| {
            draw_frame(app, &ctx, vec![]);
            draw_frame(app, &ctx, vec![])
        };
        let offsets = |frame: &egui::FullOutput, id, label: &str, shortcut: &str| {
            let bounds = ctx.read_response(id).unwrap().rect;
            let rect = |name: &str| {
                let (t, _) = painted_text(frame, bounds).find(|(t, _)| t.galley.text() == name).unwrap();
                t.galley.rect.translate(t.pos.to_vec2())
            };
            (rect(label).left() - bounds.left(), bounds.right() - rect(shortcut).right())
        };
        settle(&mut app);
        app.active = Side::Left;
        app.open_main_menu(4);
        let frame = settle(&mut app);
        let menu = egui::Id::unique("mc-popup");
        let expected = offsets(&frame, menu, "Brief", "Ctrl+F1");
        assert!(expected.0 >= 24.0 && expected.1 >= 8.0);
        assert!(dialog_label(&frame, "✔").x < dialog_label(&frame, "Brief").x);
        let aligned = |(left, right): (f32, f32)| {
            assert!((left - expected.0).abs() <= 1.0 && (right - expected.1).abs() <= 1.0,
                "Expected {expected:?}, got ({left}, {right})");
        };
        aligned(offsets(&frame, menu, "Full", "Ctrl+F2"));
        app.open_tab_menu(Side::Left, 0, pos2(100.0, 100.0));
        aligned(offsets(&settle(&mut app), menu, "Duplicate this tab", "Ctrl+Shift+T"));
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        draw_frame(&mut app, &ctx, vec![egui::Event::Text("test".into())]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Menu));
        let frame = settle(&mut app);
        let edit = egui::Id::unique("cmdline").with("context-menu");
        aligned(offsets(&frame, edit, "Undo", "Ctrl+Z"));
        aligned(offsets(&frame, edit, "Select All", "Ctrl+A"));
    }

    #[test]
    fn popup_scrolls_in_a_short_window_and_recalculates_height_after_resize() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let mut time = 0.0;
        let mut draw = |app: &mut App, height, events| {
            time += 1.0;
            render_frame(app, &ctx, egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, height))),
                time: Some(time),
                events,
                ..Default::default()
            })
        };
        draw(&mut app, 210.0, vec![]);
        app.open_main_menu(4);
        draw(&mut app, 210.0, vec![]);
        let frame = draw(&mut app, 210.0, vec![]);
        assert!(popup_label_visible(&frame, "Thumbnails"));
        assert!(!popup_label_visible(&frame, "Reread Source"));
        draw(&mut app, 210.0, dialog_key(Key::ArrowUp));
        let popup = app.popup.as_ref().unwrap();
        assert_eq!(popup.sel, popup.items.len() - 1);
        let frame = draw(&mut app, 210.0, vec![]);
        assert!(popup_label_visible(&frame, "Reread Source"));

        app.open_main_menu(4);
        let frame = draw(&mut app, 210.0, vec![]);
        assert!(popup_label_visible(&frame, "Thumbnails"));
        assert!(!popup_label_visible(&frame, "Reread Source"));
        let frame = draw(&mut app, 900.0, vec![]);
        assert!(popup_label_visible(&frame, "Thumbnails"));
        assert!(popup_label_visible(&frame, "Reread Source"));
    }

    #[test]
    fn scrollbar_expands_and_arrows_step_and_repeat_on_both_axes() {
        for vertical in [true, false] {
            let ctx = egui::Context::default();
            let pal = crate::theme::Palette::light();
            let size = if vertical { vec2(16.0, 160.0) } else { vec2(160.0, 16.0) };
            let track = Rect::from_min_size(pos2(40.0, 40.0), size);
            let back = track.min + vec2(8.0, 8.0);
            let forward = track.max - vec2(8.0, 8.0);
            let mut top = 0;
            let mut frame = |time, events| {
                let input = egui::RawInput { time: Some(time), events, ..Default::default() };
                let mut output = ctx.run_ui(input, |ui| {
                    if let Some(next) = scroll_track(ui, &pal, egui::Id::unique("test-scrollbar"), track, 13, 10, vertical, top) {
                        top = next;
                    }
                });
                output.textures_delta.clear();
                let thumb_width = output.shapes.iter().find_map(|clipped| match &clipped.shape {
                    egui::Shape::Rect(shape) if shape.fill == pal.scrollbar_thumb || shape.fill == pal.text_dim => {
                        Some(if vertical { shape.rect.width() } else { shape.rect.height() })
                    }
                    _ => None,
                }).unwrap();
                let arrows = output.shapes.iter().filter(|clipped| matches!(&clipped.shape, egui::Shape::Path(shape) if shape.fill == pal.text_dim)).count();
                (top, thumb_width, arrows)
            };
            let button = |pos, pressed| pointer_button(pos, pressed, egui::Modifiers::NONE);

            let (_, idle_width, idle_arrows) = frame(0.0, vec![]);
            let (_, hover_width, hover_arrows) = frame(0.05, vec![egui::Event::PointerMoved(forward)]);
            assert!(hover_width > idle_width);
            assert_eq!((idle_arrows, hover_arrows), (0, 2));
            assert_eq!(frame(0.1, button(forward, true)).0, 1);
            assert_eq!(frame(0.2, button(forward, false)).0, 1);

            assert_eq!(frame(0.3, button(forward, true)).0, 2);
            assert_eq!(frame(0.69, vec![]).0, 2);
            assert_eq!(frame(0.71, vec![]).0, 3);
            assert_eq!(frame(0.8, vec![]).0, 3);
            assert_eq!(frame(0.9, button(forward, false)).0, 3);

            assert_eq!(frame(1.0, button(back, true)).0, 2);
            assert_eq!(frame(1.41, vec![]).0, 1);
            assert_eq!(frame(1.49, vec![]).0, 0);
            assert_eq!(frame(1.56, vec![]).0, 0);
            assert_eq!(frame(1.6, button(back, false)).0, 0);

            let quick_click = [button(forward, true), button(forward, false)].concat();
            assert_eq!(frame(1.7, quick_click).0, 1);
            assert_eq!(frame(2.2, vec![egui::Event::PointerMoved(pos2(10.0, 10.0))]), (1, idle_width, 0));
        }
    }

    #[test]
    fn file_panels_show_scrollbars_only_when_entries_do_not_fit() {
        let dir = tempfile::tempdir().unwrap();
        for i in 1..12 {
            std::fs::write(dir.path().join(format!("{i:02}.txt")), b"a").unwrap();
        }

        for (view, width, rows, cols) in [
            (ViewMode::Full, 640.0, 12, 1),
            (ViewMode::Brief, 2.0 * BRIEF_MIN_COLUMN_W + 8.0, 6, 2),
            (ViewMode::Thumbs, 3.0 * THUMB_CELL + 8.0, 4, 3),
        ] {
            let (mut app, ctx) = test_app(dir.path(), view);
            let right = app.tab_mut(Side::Right);
            right.view = view;
            right.entries = vec![right.entries[0].clone()].into();
            let rh = file_row_height(&app);
            let row_step = if view == ViewMode::Thumbs { THUMB_CELL + rh } else { rh };
            let fit = COLHDR_H + rows as f32 * row_step;
            let short = fit - 1.0;
            let render = |app: &mut App, height, events| {
                let left = Rect::from_min_size(pos2(8.0, 8.0), vec2(width, height));
                let right = left.translate(vec2(width + 8.0, 0.0));
                let screen = Rect::from_min_max(Pos2::ZERO, right.max + vec2(8.0, 8.0));
                let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                    file_list(app, ui, left, Side::Left);
                    file_list(app, ui, right, Side::Right);
                });
                frame.textures_delta.clear();
                frame
            };
            let track_color = app.pal.scrollbar_track;
            let tracks = |frame: &egui::FullOutput| {
                frame.shapes.iter().filter_map(|clipped| match &clipped.shape {
                    egui::Shape::Rect(shape) if shape.fill == track_color => Some(shape.rect),
                    _ => None,
                }).collect::<Vec<_>>()
            };
            let frame = render(&mut app, short, vec![]);
            let track = match tracks(&frame).as_slice() {
                [track] => *track,
                other => panic!("Expected a scrollbar only in the left {view:?} panel, got {other:?}"),
            };
            let list = app.list_rects[Side::Left.index()];
            assert_eq!(track.right_bottom(), list.right_bottom());
            if view == ViewMode::Brief {
                assert_eq!(track.height(), SCROLL_W);
            } else {
                assert_eq!(track.width(), SCROLL_W);
            }
            let forward = track.right_bottom() - vec2(SCROLL_W / 2.0, SCROLL_W / 2.0);
            for pressed in [true, false] {
                render(&mut app, short, pointer_button(forward, pressed, egui::Modifiers::NONE));
            }
            assert!(app.tab(Side::Left).top > 0, "{view:?}");

            let frame = render(&mut app, fit, vec![]);
            assert!(tracks(&frame).is_empty(), "{view:?}");
            let left = app.tab(Side::Left);
            assert_eq!((left.entries.len(), left.page_rows, left.grid_cols, left.top), (rows * cols, rows, cols, 0), "{view:?}");
            if view == ViewMode::Full {
                let header = Rect::from_min_size(list.left_top() - vec2(0.0, COLHDR_H), vec2(width, COLHDR_H));
                let (_, clip) = painted_text(&frame, header).find(|(text, _)| text.galley.text() == "Attr").unwrap();
                assert_eq!(clip.right(), list.right());
            }
        }
    }

    fn painted_filename<'a>(app: &App, frame: &'a egui::FullOutput, side: Side, name: &str) -> &'a egui::epaint::TextShape {
        let list = app.list_rects[side.index()];
        let find = |label| painted_text(frame, list)
            .find_map(|(text, _)| (text.galley.text() == label).then_some(text));
        if let Some(text) = find(name) {
            return text;
        }
        if app.cfg.panel_formats.separate_extension
            && matches!(app.tab(side).view, ViewMode::Brief | ViewMode::Full)
            && let Some(text) = find(format::split_ext(name, false).0)
        {
            return text;
        }
        panic!("Missing filename {name:?} on the {side:?} panel");
    }

    fn filename_pos(app: &App, frame: &egui::FullOutput, side: Side, name: &str) -> Pos2 {
        let text = painted_filename(app, frame, side, name);
        text.pos + text.galley.size() * 0.5
    }

    fn dialog_key(key: Key) -> Vec<egui::Event> {
        modified_key(key, egui::Modifiers::NONE)
    }

    fn modified_key(key: Key, modifiers: egui::Modifiers) -> Vec<egui::Event> {
        [true, false].into_iter().map(|pressed| egui::Event::Key {
            key, physical_key: Some(key), pressed, repeat: false, modifiers,
        }).collect()
    }

    fn dialog_label(frame: &egui::FullOutput, label: &str) -> Pos2 {
        let (text, _) = painted_text(frame, Rect::EVERYTHING).find(|(text, _)| text.galley.text() == label).unwrap();
        text.pos + text.galley.size() * 0.5
    }

    fn wait_for_job(job: &crate::ops::Job, ready: impl Fn(&crate::ops::Progress) -> bool) {
        use std::time::{Duration, Instant};

        let deadline = Instant::now() + Duration::from_secs(2);
        while !ready(&job.progress()) {
            if Instant::now() >= deadline {
                job.cancel();
                panic!("File operation did not reach the expected state");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn delete_dialog_defaults_to_yes_and_tab_no_keeps_the_file() {
        use crate::config::ThemeMode;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keep.txt");
        std::fs::write(&path, b"Keep me").unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        app.cfg.confirm_delete = true;
        app.cfg.use_recycle_bin = false;
        app.atab_mut().set_cursor(1);

        for theme in [ThemeMode::Light, ThemeMode::Dark] {
            app.cfg.theme = theme;
            app.reapply_theme();
            draw_frame(&mut app, &ctx, vec![]);
            draw_frame(&mut app, &ctx, dialog_key(Key::Delete));
            assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::Confirm { .. })));
            draw_frame(&mut app, &ctx, vec![]);
            let frame = draw_frame(&mut app, &ctx, vec![]);
            let no = dialog_label(&frame, "No");
            let yes = dialog_label(&frame, "Yes");
            assert!(frame.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                if r.stroke.color == app.pal.accent && r.rect.contains(yes) && !r.rect.contains(no))));

            draw_frame(&mut app, &ctx, dialog_key(Key::Tab));
            let focused = ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id)).unwrap();
            assert!(focused.rect.contains(no));
            let modifiers = if theme == ThemeMode::Dark { egui::Modifiers::SHIFT } else { egui::Modifiers::NONE };
            draw_frame(&mut app, &ctx, modified_key(Key::Enter, modifiers));
            assert!(app.dialog.is_none());
            assert!(app.jobs.is_empty());
            assert_eq!(std::fs::read(&path).unwrap(), b"Keep me");

            draw_frame(&mut app, &ctx, vec![]);
            draw_frame(&mut app, &ctx, dialog_key(Key::Delete));
            draw_frame(&mut app, &ctx, vec![]);
            draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
            assert!(app.dialog.is_none());
            assert!(app.jobs.is_empty());
            assert!(path.exists());
        }

        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Delete));
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert!(app.dialog.is_none());
        assert!(!app.jobs.is_empty());
        wait_for_job(&app.jobs[0], |progress| progress.finished);
        assert!(!path.exists());
    }

    #[test]
    fn delete_dialog_arrows_move_from_the_default_without_tab() {
        use crate::config::ThemeMode;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keep.txt");
        std::fs::write(&path, b"Keep me").unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        app.cfg.confirm_delete = true;
        app.cfg.use_recycle_bin = true;
        app.atab_mut().set_cursor(1);

        for (theme, first_arrow) in [(ThemeMode::Light, Key::ArrowLeft), (ThemeMode::Dark, Key::ArrowRight)] {
            app.cfg.theme = theme;
            app.reapply_theme();
            draw_frame(&mut app, &ctx, vec![]);
            draw_frame(&mut app, &ctx, dialog_key(Key::Delete));
            draw_frame(&mut app, &ctx, vec![]);
            let frame = draw_frame(&mut app, &ctx, vec![]);
            assert!(ctx.memory(|m| m.focused().is_none()));
            let focused = || ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id)).unwrap();

            let yes = dialog_label(&frame, "Yes");
            let no = dialog_label(&frame, "No");
            assert!(frame.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                if r.stroke.color == app.pal.accent && r.rect.contains(yes) && !r.rect.contains(no))));
            draw_frame(&mut app, &ctx, dialog_key(first_arrow));
            assert!(focused().rect.contains(no));
            let focused_frame = draw_frame(&mut app, &ctx, vec![]);
            assert!(focused_frame.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                if r.fill == app.pal.pressed && r.rect.contains(no) && !r.rect.contains(yes))));
            draw_frame(&mut app, &ctx, dialog_key(Key::ArrowLeft));
            assert!(focused().rect.contains(yes));
            draw_frame(&mut app, &ctx, dialog_key(Key::ArrowRight));
            assert!(focused().rect.contains(no));
            draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
            assert!(app.dialog.is_none());
            assert!(app.jobs.is_empty());
            assert!(path.exists());
        }
    }

    #[test]
    fn shift_bypasses_the_recycle_bin_when_opening_or_confirming_delete() {
        use crate::dialogs::{ConfirmAction, Dialog};
        use egui::{Event, Modifiers};

        for (shift_delete, keyboard_confirmation, focus_yes, release_shift) in [
            (true, true, false, false),
            (false, false, false, true),
            (false, true, true, true),
            (false, true, false, true),
            (true, false, false, true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("dispose");
            std::fs::create_dir(&path).unwrap();
            for name in ["one.txt", "two.txt"] {
                std::fs::write(path.join(name), b"Temporary fixture").unwrap();
            }
            let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
            ctx.all_styles_mut(|style| style.animation_time = 0.0);
            app.cfg.confirm_delete = true;
            app.cfg.use_recycle_bin = true;
            let index = app.atab().index_of("dispose").unwrap();
            app.atab_mut().set_cursor(index);
            let start_modifiers = if shift_delete { Modifiers::SHIFT } else { Modifiers::NONE };
            draw_frame(&mut app, &ctx, vec![]);
            draw_frame(&mut app, &ctx, modified_key(Key::Delete, start_modifiers));
            assert!(matches!(&app.dialog, Some(Dialog::Confirm { action: ConfirmAction::Delete(_, recycle), .. }) if *recycle != shift_delete));
            assert!(app.jobs.is_empty());

            draw_frame(&mut app, &ctx, vec![]);
            let expected = if shift_delete { "Permanently delete" } else { "Move to the recycle bin" };
            let normal = draw_frame(&mut app, &ctx, vec![]);
            dialog_label(&normal, expected);

            if focus_yes {
                for _ in 0..2 {
                    draw_frame(&mut app, &ctx, dialog_key(Key::Tab));
                }
                let focus = ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id)).unwrap();
                assert!(focus.rect.contains(dialog_label(&normal, "Yes")));
            } else {
                assert!(ctx.memory(|m| m.focused().is_none()));
            }
            let modifiers = if keyboard_confirmation || !shift_delete { Modifiers::SHIFT } else { Modifiers::NONE };
            let preview = draw_frame(&mut app, &ctx, vec![Event::ModifiersChanged(modifiers)]);
            dialog_label(&preview, "Permanently delete");
            let mut confirmation = if keyboard_confirmation {
                modified_key(Key::Enter, modifiers)
            } else {
                let yes = dialog_label(&preview, "Yes");
                draw_frame(&mut app, &ctx, pointer_button(yes, true, modifiers));
                pointer_button(yes, false, modifiers)
            };
            // The confirmation carries Shift even when the frame already sees it released.
            if release_shift {
                confirmation.push(Event::ModifiersChanged(Modifiers::NONE));
            }
            draw_frame(&mut app, &ctx, confirmation);

            assert!(app.dialog.is_none(), "Delete confirmation stayed open after activating Yes");
            wait_for_job(&app.jobs[0], |progress| progress.confirmation.is_some());
            assert!(matches!(app.jobs[0].progress().confirmation,
                Some((crate::ops::Change::Delete { recycle: false, nonempty: true }, _))));
            draw_frame(&mut app, &ctx, vec![]);
            let guard = draw_frame(&mut app, &ctx, vec![]);
            dialog_label(&guard, "Permanently delete folder?");
            assert!(path.join("one.txt").is_file());
            let delete = dialog_label(&guard, "Delete");
            if shift_delete && keyboard_confirmation {
                assert!(guard.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                    if r.stroke.color == app.pal.accent && r.rect.contains(delete))));
                draw_frame(&mut app, &ctx, modified_key(Key::Enter, Modifiers::SHIFT));
            } else {
                for pressed in [true, false] {
                    draw_frame(&mut app, &ctx, pointer_button(delete, pressed, Modifiers::NONE));
                }
            }
            let job = &app.jobs[0];
            wait_for_job(job, |progress| progress.finished);
            let progress = job.progress();
            assert_eq!(progress.files_total, 2, "Direct deletion counts files inside the folder");
            assert!(progress.errors.is_empty(), "{:?}", progress.errors);
            assert!(!path.exists());
        }
    }

    fn submit_windows_names(app: &mut App, ctx: &egui::Context, command: Cmd, value: &str) {
        app.exec(ctx, command);
        let Some(crate::dialogs::Dialog::Input { text, .. }) = &mut app.dialog else { panic!("Expected new item dialog") };
        *text = value.into();
        draw_frame(app, ctx, vec![]);
        draw_frame(app, ctx, dialog_key(Key::Enter));
    }

    #[test]
    fn windows_names_dialogs_preflight_lists_and_preserve_leading_spaces() {
        use crate::dialogs::Dialog;
        let root = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(root.path(), ViewMode::Brief);
        let side = app.active;
        std::fs::write(root.path().join("plain.txt"), b"keep").unwrap();
        for (command, input) in [
            (Cmd::EditNew, "first.txt|nuL.txt"),
            (Cmd::EditNew, "plain.txt "),
            (Cmd::MkDir, r"first|parent\CoM1\child"),
            (Cmd::MkDir, r#""name ""#),
            (Cmd::MkDir, "<1-2>LPT[C]"),
        ] {
            submit_windows_names(&mut app, &ctx, command, input);
            assert!(matches!(app.dialog.take(), Some(Dialog::Message { error: true, .. })), "{input:?}");
            assert!(app.jobs.is_empty());
        }
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
        submit_windows_names(&mut app, &ctx, Cmd::CreateNewFile, " plain.txt");
        assert_eq!(std::fs::read(root.path().join("plain.txt")).unwrap(), b"keep");
        assert_eq!(std::fs::read(root.path().join(" plain.txt")).unwrap(), b"");
        submit_windows_names(&mut app, &ctx, Cmd::MkDir, "  папка");
        wait_for_job(&app.jobs[0], |p| p.finished);
        draw_frame(&mut app, &ctx, vec![]);
        assert!(!root.path().join("папка").exists());
        app.run_command_line(r#"cd "  папка""#, false);
        assert_eq!(app.atab().loc, Location::fs(root.path().join("  папка")));
        app.go_parent(side);
        assert!(app.goto_typed_path(side, "  папка"));
        assert_eq!(app.atab().loc, Location::fs(root.path().join("  папка")));
    }

    #[test]
    fn windows_names_md_cd_rd_keep_quotes_and_trailing_spaces() {
        let root = tempfile::tempdir().unwrap();
        let exact = root.path().canonicalize().unwrap();
        let (mut app, ctx) = test_app(root.path(), ViewMode::Brief);
        for line in ["md PRN.txt", "mkdir name ", r#"md "name ""#, r"mkdir part\aux\more"] {
            app.run_command_line(line, false);
            assert!(app.jobs.is_empty() && app.dialog.take().is_some(), "{line}");
        }
        assert_eq!(root.path().read_dir().unwrap().count(), 0);
        app.run_command_line(r#"md " name""#, false);
        wait_for_job(&app.jobs[0], |p| p.finished);
        draw_frame(&mut app, &ctx, vec![]);
        assert!(exact.join(" name").is_dir());
        assert!(!exact.join("name").exists());
        std::fs::create_dir(exact.join("name")).unwrap();
        std::fs::create_dir(exact.join("name ")).unwrap();
        app.run_command_line("cd name ", false);
        assert_eq!(app.atab().loc.fs_path().unwrap().file_name().unwrap(), "name ");
        app.run_command_line("cd ..", false);
        app.run_command_line("rd name ", false);
        assert!(!exact.join("name ").exists());
        assert!(exact.join("name").is_dir());
        app.run_command_line("cd name ", false);
        assert!(app.dialog.take().is_some());
        assert_eq!(app.atab().loc, Location::fs(root.path()));
        app.run_command_line(r#"rd " name""#, false);
        assert!(!exact.join(" name").exists() && exact.join("name").is_dir());
    }

    #[test]
    fn windows_names_enter_cd_parent_and_delete_never_select_a_trimmed_neighbor() {
        use crate::dialogs::{ConfirmAction, Dialog};
        let root = tempfile::tempdir().unwrap();
        let exact = root.path().canonicalize().unwrap();
        let normal = root.path().join("folder");
        std::fs::create_dir(&normal).unwrap();
        std::fs::write(normal.join("keep"), b"neighbor").unwrap();
        for name in ["folder ", " folder ", "con", "aux.log", "LPT9", "folder."] {
            let dir = exact.join(name);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("nul.txt"), b"inside").unwrap();
        }
        let (mut app, ctx) = test_app(&exact, ViewMode::Brief);
        let side = app.active;
        app.cfg.use_recycle_bin = true;
        app.cfg.confirm_delete = true;
        for name in ["folder ", " folder ", "con", "aux.log", "LPT9", "folder."] {
            let index = app.atab().index_of(name).unwrap();
            let tree = crate::septree::read_subdirs(root.path(), Default::default());
            assert!(tree.iter().any(|entry| entry.path == crate::vfs::exact_path(root.path().join(name))));
            app.open_entry(side, index, false);
            assert_eq!(app.atab().loc.fs_path().unwrap(), exact.join(name));
            assert!(app.atab().index_of("nul.txt").is_some());
            assert!(app.atab().index_of("keep").is_none());
            app.go_parent(side);
            assert_eq!(app.atab().cursor_entry().unwrap().name, name);
            app.run_command_line(&format!("cd \"{name}\""), false);
            assert_eq!(app.atab().loc.fs_path().unwrap(), exact.join(name));
            app.run_command_line("cd ..", false);
            assert!(app.goto_typed_path(side, name));
            assert_eq!(app.atab().loc.fs_path().unwrap(), exact.join(name));
            app.go_parent(side);
            app.exec(&ctx, Cmd::Delete);
            assert!(matches!(app.dialog.take(), Some(Dialog::Message { error: true, text, .. }) if text.contains("Shift+F8")));
            app.exec(&ctx, Cmd::DeleteNow);
            assert!(matches!(&app.dialog, Some(Dialog::Confirm {
                action: ConfirmAction::Delete(paths, false), ..
            }) if matches!(paths.as_slice(), [crate::ops::Source::Fs(p)] if *p == exact.join(name))));
            draw_frame(&mut app, &ctx, vec![]);
            draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
            assert!(app.jobs.is_empty() && app.dialog.is_none());
            assert_eq!(std::fs::read(exact.join(name).join("nul.txt")).unwrap(), b"inside");
            assert_eq!(std::fs::read(normal.join("keep")).unwrap(), b"neighbor");
        }
    }

    #[test]
    fn new_item_dialog_creates_ranges_in_the_right_panel_and_handles_quoted_local_lists() {
        let dirs = tempfile::tempdir().unwrap();
        let left = dirs.path().join("left");
        let right = dirs.path().join("right");
        std::fs::create_dir(&left).unwrap();
        std::fs::create_dir(&right).unwrap();
        let (mut app, ctx) = test_app(&left, ViewMode::Brief);
        app.go(Side::Right, Location::fs(&right), None);
        app.active = Side::Left;
        app.cfg.editor.clear();
        app.exec(&ctx, Cmd::MkDirOther);
        let Some(crate::dialogs::Dialog::Input { text, .. }) = &mut app.dialog else { panic!("Expected F7 dialog") };
        *text = "<2-3>Folder [C:2]".into();
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        wait_for_job(&app.jobs[0], |progress| progress.finished);
        assert!(right.join("Folder 02").is_dir() && right.join("Folder 03").is_dir());
        assert!(!left.join("Folder 02").exists());
        draw_frame(&mut app, &ctx, vec![]);

        app.exec(&ctx, Cmd::EditNew);
        let Some(crate::dialogs::Dialog::Input { text, .. }) = &mut app.dialog else { panic!("Expected Shift+F4 dialog") };
        *text = "\"Документ 1.txt\" \"Документ 2.txt\"".into();
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert!(left.join("Документ 1.txt").is_file() && left.join("Документ 2.txt").is_file());
    }

    #[test]
    fn saved_search_selects_and_copies_the_same_files_with_an_independent_rename_mask() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("source");
        let dest = dir.path().join("dest");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&dest).unwrap();
        for (name, data) in [("small.txt", "a"), ("large.txt", "large"), ("other.md", "large")] {
            std::fs::write(root.join(name), data).unwrap();
        }
        let (mut app, ctx) = test_app(&root, ViewMode::Brief);
        let mut criteria = crate::search::Criteria { pattern: r"\.txt$".into(), name_regex: true, ..Default::default() };
        criteria.advanced.min_size = "4".into();
        app.cfg.search_presets.push(crate::search::Preset { name: "Text files".into(), criteria, start: None });
        app.select_by_filter(">Text files", true, true);
        let names: Vec<_> = app.atab().entries.iter().filter(|e| e.selected.get()).map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["large.txt"]);
        app.exec(&ctx, Cmd::SelectAll);
        let sources = app.sources(app.active);
        app.start_transfer(false, sources, &format!("{}\\new_**.bak", dest.display()), Some(root), false,
            crate::dialogs::TransferOptions { filter: ">Text files".into(), ..Default::default() });
        wait_for_job(&app.jobs[0], |progress| progress.finished);
        assert!(app.jobs[0].progress().errors.is_empty());
        assert_eq!(std::fs::read(dest.join("new_large.bak")).unwrap(), b"large");
        assert_eq!(std::fs::read_dir(dest).unwrap().count(), 1);
    }

    #[test]
    fn saved_wdx_search_marks_and_copies_the_same_local_files() {
        use crate::plugins::{Kind, Plugin, tests::build_fixture};
        let project = tempfile::tempdir().unwrap();
        let binaries = tempfile::tempdir().unwrap();
        let root = project.path().join("source");
        let target = project.path().join("target");
        std::fs::create_dir_all(root.join("empty")).unwrap();
        std::fs::create_dir(&target).unwrap();
        std::fs::write(root.join("отчет.txt"), b"matched").unwrap();
        std::fs::write(root.join("short.txt"), b"no").unwrap();
        let (mut app, ctx) = test_app(&root, ViewMode::Brief);
        app.cfg.plugins.push(Plugin::new(build_fixture(binaries.path()), Kind::Content, true));
        app.cfg.search_presets = crate::search::Preset::read(&crate::ini::Ini::parse(
            "[FindPreset0]\nName=Documents\nPattern=*.txt\nWdxField=[=fixture.Label.long]\nWdxCompare=2\nWdxValue=пример\nWdxField1=[=tc.size.bytes]\nWdxCompare1=3\nWdxValue1=2",
        ));
        app.select_by_filter(">Documents", true, true);
        let start = std::time::Instant::now();
        loop {
            draw_frame(&mut app, &ctx, vec![]);
            let names: Vec<_> = app.atab().entries.iter().filter(|entry| entry.selected.get()).map(|entry| entry.name.as_str()).collect();
            if !names.is_empty() {
                assert_eq!(names, ["отчет.txt"]);
                break;
            }
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "WDX selection did not finish");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        app.exec(&ctx, Cmd::SelectAll);
        let sources = app.sources(app.active);
        app.start_transfer(false, sources, &format!("{}\\*.*", target.display()), Some(root), false,
            crate::dialogs::TransferOptions { filter: ">Documents".into(), ..Default::default() });
        wait_for_job(&app.jobs[0], |progress| progress.finished);
        assert!(app.jobs[0].progress().errors.is_empty(), "{:?}", app.jobs[0].progress().errors);
        assert_eq!(std::fs::read(target.join("отчет.txt")).unwrap(), b"matched");
        assert_eq!(std::fs::read_dir(target).unwrap().count(), 1);

        app.cfg.plugins[0].enabled = false;
        assert!(crate::search::EntryFilter::parse(">Documents", &app.cfg.search_presets, &app.cfg.plugins).is_err());
    }

    #[test]
    fn p1_imported_wdx_chain_waits_for_selection_before_copy_and_stops_on_error() {
        use crate::plugins::{Kind, Plugin, tests::build_fixture};

        let project = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let root = project.path().join("source");
        let target = project.path().join("target");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&target).unwrap();
        std::fs::write(root.join("alpha.txt"), b"short").unwrap();
        std::fs::write(root.join("отчет.txt"), b"matched").unwrap();
        let profile = project.path().join("wincmd.ini");
        std::fs::write(&profile, concat!(
            "\u{feff}[Searches]\n",
            "Reports_SearchFor=*.txt\nReports_plugin=tc.size.bytes > 5 & fixture.Label.long contains пример\n",
            "Broken_SearchFor=*.txt\nBroken_plugin=fixture.Absent = value\n",
            "Empty_SearchFor=*.txt\nEmpty_plugin=fixture.Label.long contains nonexistent\n",
        )).unwrap();
        let (ini, missing) = crate::ini::Ini::load_tc_profile(&profile).unwrap();
        assert!(missing.is_empty());
        let (mut app, ctx) = test_app(&root, ViewMode::Brief);
        app.cfg.plugins.push(Plugin::new(build_fixture(bin.path()), Kind::Content, true));
        let (skipped, audit) = app.cfg.import_tc_audit(&ini);
        assert!(skipped.is_empty(), "{skipped:?}");
        assert!(audit.contains("Reports_plugin — Recognized saved search setting"));
        let side = app.active;
        app.exec(&ctx, Cmd::GotoPath(target.display().to_string()));
        app.exec(&ctx, Cmd::SwitchPanel);
        assert_eq!(app.active, side.other());

        let wait = |app: &mut App, complete: fn(&App) -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
            while !complete(app) {
                assert!(std::time::Instant::now() < deadline, "selection chain timed out");
                draw_frame(app, &ctx, vec![]);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        app.run_command_line("SELECTFILES >Reports, cm_Copy", false);
        assert!(app.dialog.is_none());
        wait(&mut app, |app| app.dialog.is_some());
        let Some(crate::dialogs::Dialog::Transfer { sources, .. }) = &app.dialog else {
            panic!("The chain must open the copy dialog");
        };
        assert_eq!(sources.len(), 1);
        assert!(app.atab().entries.iter().any(|entry| entry.selected.get() && entry.name == "отчет.txt"));
        assert!(app.atab().entries.iter().all(|entry| !entry.selected.get() || entry.name == "отчет.txt"));

        app.dialog = None;
        app.exec(&ctx, Cmd::UnselectAll);
        app.run_command_line("SELECTFILES >Broken, cm_Copy", false);
        wait(&mut app, |app| app.selection_result.is_some());
        assert_eq!(app.selection_result, Some(false));
        assert!(matches!(&app.dialog, Some(crate::dialogs::Dialog::Message { error: true, .. })));
        assert!(std::fs::read_dir(target).unwrap().next().is_none());
        app.dialog = None;
        app.run_command_line("SELECTFILES >Empty, cm_Copy", false);
        wait(&mut app, |app| app.selection_result.is_some());
        assert_eq!(app.selection_result, Some(false));
        assert!(app.dialog.is_none());

        let alpha = app.atab().index_of("alpha.txt").unwrap();
        app.atab_mut().set_cursor(alpha);
        app.run_command_line("SELECTFILES *.missing, cm_Copy", false);
        assert!(app.dialog.is_none());
        app.run_command_line("SELECTFILES alpha.txt", false);
        app.run_command_line("SELECTFILES alpha.txt, cm_Copy", false);
        assert!(matches!(&app.dialog, Some(crate::dialogs::Dialog::Transfer { sources, .. }) if sources.len() == 1));

        app.dialog = None;
        app.run_command_line("SELECTFILES >Reports, cm_Copy", false);
        assert_eq!(app.button_chains.len(), 1);
        app.exec(&ctx, Cmd::GotoPath(project.path().display().to_string()));
        wait(&mut app, |app| app.button_chains.is_empty());
        assert!(app.dialog.is_none());
    }

    #[test]
    fn p1_wdx_selection_on_wfx_waits_for_matches_and_preserves_selection_on_error() {
        use crate::plugins::{Kind, Plugin};
        use std::{sync::Arc, time::{Duration, Instant}};

        let local = tempfile::tempdir().unwrap();
        let modules = tempfile::tempdir().unwrap();
        let fixture = crate::plugins::tests::build_fixture(modules.path());
        let wfx = modules.path().join("chain.wfx64");
        let wdx = modules.path().join("fixture.wdx64");
        std::fs::copy(&fixture, &wfx).unwrap();
        std::fs::copy(fixture, &wdx).unwrap();
        let (mut app, ctx) = test_app(local.path(), ViewMode::Brief);
        app.cfg.plugins = vec![Plugin::new(wfx.clone(), Kind::FileSystem, true), Plugin::new(wdx, Kind::Content, true)];
        let ini = crate::ini::Ini::parse(concat!(
            "[Searches]\n",
            "Report_SearchFor=данные.txt\nReport_plugin=tc.path = \\ & fixture.Label.long contains пример\n",
            "Broken_SearchFor=*.txt\nBroken_plugin=fixture.Absent = value\n",
        ));
        app.cfg.import_tc_audit(&ini);
        let wait = |app: &mut App, done: fn(&App) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(8);
            while !done(app) {
                draw_frame(app, &ctx, vec![]);
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        app.go(Side::Right, Location::Wfx { module: Arc::new(wfx), title: "Test WFX".into(), dir: "\\".into() }, None);
        wait(&mut app, |app| app.tab(Side::Right).index_of("данные.txt").is_some());
        app.active = Side::Right;
        app.run_command_line("SELECTFILES >Report,cm_Copy", false);
        wait(&mut app, |app| app.dialog.is_some());
        assert!(matches!(&app.dialog, Some(crate::dialogs::Dialog::Confirm {
            action: crate::dialogs::ConfirmAction::WfxTransfer(transfer, _), ..
        }) if transfer.entries.len() == 1 && transfer.entries[0].name == "данные.txt"));
        let index = app.atab().index_of("данные.txt").unwrap();
        assert!(app.atab().entries[index].selected.get());
        app.dialog = None;
        app.run_command_line("SELECTFILESU >Broken,cm_Copy", false);
        wait(&mut app, |app| app.selection_result.is_some());
        assert_eq!(app.selection_result, Some(false));
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::Message { error: true, .. })));
        assert!(app.atab().entries[index].selected.get());
        assert!(!local.path().join("данные.txt").exists());
    }

    #[test]
    fn p1_copy_parameters_preflight_changes_and_copy_only_the_filtered_files() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path().join("source");
        let target = project.path().join("target, folder");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&target).unwrap();
        std::fs::write(root.join("отчет.txt"), b"report").unwrap();
        std::fs::write(root.join("skip.bin"), b"skip").unwrap();
        let (mut app, ctx) = test_app(&root, ViewMode::Brief);
        app.exec(&ctx, Cmd::SelectAll);
        app.run_command_line("cm_ClearAll, 905 /V1Q1G", false);
        assert!(app.atab().entries.iter().any(|entry| entry.selected.get()));
        assert!(app.jobs.is_empty());
        app.dialog = None;
        let source_file = root.join("отчет.txt");
        let _ = crate::win::ntfs_security::test_dacl(&source_file, "D:P(A;;FA;;;OW)(A;;FR;;;BU)").unwrap();
        let original_acl = crate::win::ntfs_security::test_sddl(&source_file).unwrap();
        app.run_command_line(&format!(r#"905 /V1P1B1T="{}\"W="*.txt"G"#, target.display()), false);
        assert!(app.dialog.is_none());
        assert!(app.jobs[0].background);
        wait_for_job(&app.jobs[0], |progress| progress.finished);
        assert!(app.jobs[0].progress().errors.is_empty());
        assert_eq!(std::fs::read(target.join("отчет.txt")).unwrap(), b"report");
        assert_eq!(crate::win::ntfs_security::test_sddl(&target.join("отчет.txt")).unwrap(), original_acl);
        assert!(!target.join("skip.bin").exists());
        assert!(root.join("отчет.txt").is_file());
    }

    #[test]
    fn p1_openattributes_restores_a_saved_wdx_field_and_unit_before_writing() {
        use crate::plugins::{Kind, Plugin, tests::build_fixture};
        let project = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        std::fs::write(project.path().join("отчет.txt"), b"content").unwrap();
        let (mut app, ctx) = test_app(project.path(), ViewMode::Brief);
        app.cfg.plugins.push(Plugin::new(build_fixture(bin.path()), Kind::Content, true));
        app.cfg.tool_profiles = crate::ini::Ini::parse(
            "[AttrProfile:Report]\nPlugin=fixture\nField=Label\nUnit=long\nValue=\"я\"\n",
        );
        app.exec(&ctx, Cmd::SelectAll);
        app.run_command_line("OPENATTRIBUTES <Report>", false);
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::Attributes(_))));
        app.dialog = None;
        app.run_command_line("OPENATTRIBUTES =<Report>", false);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            if let Some(crate::dialogs::Dialog::Message { text, error, .. }) = &app.dialog {
                assert!(!error, "{text}");
                assert_eq!(text, "Changed 1 item(s).");
                break;
            }
            assert!(std::time::Instant::now() < deadline, "WDX write timed out");
            draw_frame(&mut app, &ctx, vec![]);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(std::fs::read(project.path().join("отчет.txt")).unwrap(), b"content");
    }

    #[test]
    fn p1_tc_tab_commands_preserve_tab_identity_and_panel_scope() {
        let temp = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Full);
        let side = app.active;
        let initial = app.atab().id;
        app.run_command_line("cm_OpenNewTab, cm_MoveTabLeft, cm_SetTabOptionPathResets", false);
        let duplicate = app.atab().id;
        assert_ne!(initial, duplicate);
        let panel = &app.panels[side.index()];
        assert_eq!(panel.active, 0);
        assert_eq!(panel.tabs[1].id, initial);
        assert_eq!(panel.tab().locked_root.as_ref(), Some(&panel.tab().loc));

        app.run_command_line("5001 -1", false);
        assert_eq!(app.atab().id, initial);
        app.run_command_line("3028", false);
        assert_eq!(app.panels[side.other().index()].tabs.len(), 2);
        assert_eq!(app.panels[side.other().index()].active, 0);
        app.run_command_line("cm_ExchangeWithTabs", false);
        assert_eq!(app.panels[side.other().index()].tab().id, initial);
        app.exec(&ctx, Cmd::SwitchPanel);
        app.run_command_line("cm_SrcActivateTab1 1, cm_SetTabOptionNormal", false);
        assert_eq!(app.atab().id, duplicate);
        assert!(app.atab().locked_name.is_none());
        assert!(app.atab().locked_root.is_none());
        app.run_command_line("cm_100Percent", false);
        draw_frame(&mut app, &ctx, vec![]);
        assert!(app.panel_rects[app.active.index()].is_positive());
        assert!(!app.panel_rects[app.active.other().index()].is_positive());
        let config = crate::config::Config::load(app.cfg.file.clone());
        assert_eq!(config.divider, if app.active == Side::Left { 1.0 } else { 0.0 });
        app.run_command_line("cm_50Percent", false);
        draw_frame(&mut app, &ctx, vec![]);
        assert!(app.panel_rects.iter().all(|rect| rect.is_positive()));
    }

    #[test]
    fn internal_mark_cursor_and_visibility_commands_dispatch_by_name_and_number() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("folder")).unwrap();
        for name in ["alpha.txt", "beta.txt"] {
            std::fs::write(dir.path().join(name), b"").unwrap();
        }
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.run_command_line("cm_SelectAllFolders, 3302, cm_ExchangeSelFolders, 2049", false);
        assert_eq!(app.atab().cursor_entry().unwrap().name, "folder");
        let listed: Vec<_> = app.atab().entries.iter().filter(|entry| entry.selected.get()).map(|entry| entry.name.as_str()).collect();
        assert_eq!(listed, ["alpha.txt", "beta.txt"]);

        app.exec(&ctx, crate::commands::tc_command("2053").unwrap().cmd.clone());
        assert_eq!(app.atab().cursor_entry().unwrap().name, "alpha.txt");
        app.run_command_line("cm_GoToFirstFile 1", false);
        assert_eq!(app.atab().cursor_entry().unwrap().name, "beta.txt");
        app.exec(&ctx, crate::commands::tc_command("cm_GoToLast").unwrap().cmd.clone());
        assert_eq!(app.atab().cursor_entry().unwrap().name, "beta.txt");
        app.run_command_line("cm_ClearAll, cm_Copy /unsupported", false);
        assert!(app.atab().entries.iter().any(|entry| entry.selected.get()));
        app.cfg.show_hidden = false;
        app.cfg.show_system = true;
        let action = crate::buttonbar::parameterized("3013 1").unwrap();
        app.exec(&ctx, action.clone());
        app.exec(&ctx, action);
        assert!(app.cfg.show_hidden && app.cfg.show_system);
    }

    #[test]
    fn form_enter_uses_focused_cancel_or_submits_from_the_text_field() {
        use crate::dialogs::{Dialog, InputKind};

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.txt");
        let destination = dir.path().join("copy.txt");
        std::fs::write(&source, b"Original").unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        app.atab_mut().set_cursor(1);
        app.exec(&ctx, Cmd::Copy);
        let Some(Dialog::Transfer { target, .. }) = &mut app.dialog else { panic!("Expected copy dialog") };
        *target = destination.to_string_lossy().into_owned();
        draw_frame(&mut app, &ctx, vec![]);
        let frame = draw_frame(&mut app, &ctx, vec![]);
        let cancel = dialog_label(&frame, "Cancel");
        let ok = dialog_label(&frame, "OK");
        assert!(frame.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
            if r.stroke.color == app.pal.accent && r.rect.contains(ok) && !r.rect.contains(cancel))));
        draw_frame(&mut app, &ctx, dialog_key(Key::Tab));
        let focused = ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id)).unwrap();
        assert!(focused.rect.contains(dialog_label(&frame, "Verify after copying")));
        draw_frame(&mut app, &ctx, dialog_key(Key::Tab));
        let focused = ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id)).unwrap();
        assert!(focused.rect.contains(dialog_label(&frame, "Copy NTFS permissions")));
        for _ in 0..3 {
            draw_frame(&mut app, &ctx, dialog_key(Key::Tab));
            if ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id)).is_some_and(|r| r.rect.contains(cancel)) {
                break;
            }
        }
        let focused = ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id)).unwrap();
        assert!(focused.rect.contains(cancel));
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert!(app.dialog.is_none());
        assert!(app.jobs.is_empty());
        assert!(!destination.exists());
        assert!(source.exists());

        app.dialog = Some(Dialog::input(InputKind::MkDir, "Create folder:", "via-enter".to_owned(), vec![]));
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, vec![]);
        assert_eq!(ctx.memory(|m| m.focused()), Some(egui::Id::unique("dlg-input-text")));
        draw_frame(&mut app, &ctx, dialog_key(Key::ArrowLeft));
        draw_frame(&mut app, &ctx, vec![egui::Event::Text("x-".into())]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert!(app.dialog.is_none());
        if let Some(job) = app.jobs.first() {
            wait_for_job(job, |p| p.finished);
            draw_frame(&mut app, &ctx, vec![]);
        }
        assert!(dir.path().join("x-via-enter").is_dir());
        assert_eq!(app.atab().cursor_entry().unwrap().name, "x-via-enter");
    }

    #[test]
    fn zip_from_list_packs_unicode_names_from_both_toolbar_parameter_layouts() {
        let dir = tempfile::tempdir().unwrap();
        let name = "два слова.txt";
        std::fs::write(dir.path().join(name), b"payload").unwrap();
        crate::file_list::save(&dir.path().join("список файлов.txt"), &format!("\"{name}\"\r\n"), false).unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
        for (command, parameters, archive_name) in [
            (r#"ZIPFROMLIST "архив 1.zip""#, r#""список файлов.txt""#, "архив 1.zip"),
            ("ZIPFROMLIST", r#""архив 2.zip" "список файлов.txt""#, "архив 2.zip"),
            (r#"ZIPFROMLIST "архив 3.zip""#, "%F", "архив 3.zip"),
        ] {
            let tab = app.atab_mut();
            tab.cursor = tab.index_of(name).unwrap();
            tab.entries.set_selected(tab.cursor, true);
            let mut button = crate::buttonbar::BarButton::command(command);
            button.params = parameters.into();
            app.run_button(&ctx, button, Vec::new());
            let job = app.jobs.last().expect("expected packing job");
            wait_for_job(job, |progress| progress.finished);
            assert!(job.progress().errors.is_empty(), "{:?}", job.progress().errors);
            let file = dir.path().join(archive_name);
            assert_eq!(crate::archive::ArchiveIndex::open(&file).unwrap().items[0].path, name);
        }
        let jobs = app.jobs.len();
        app.run_button(&ctx, crate::buttonbar::BarButton::command(r#"ZIPFROMLIST "нельзя.zip" "missing.txt""#), Vec::new());
        assert_eq!(app.jobs.len(), jobs);
        assert!(!dir.path().join("нельзя.zip").exists());
    }

    #[test]
    fn p1_parameterized_commands_open_profiles_and_apply_attributes() {
        use crate::dialogs::Dialog;
        use std::os::windows::fs::MetadataExt;
        let temp = tempfile::tempdir().unwrap();
        let original = temp.path().join("start.txt");
        std::fs::write(&original, b"profile data").unwrap();
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        let cursor = app.atab().index_of("start.txt").unwrap();
        app.atab_mut().set_cursor(cursor);
        let run = |app: &mut App, command| {
            app.exec(&ctx, crate::buttonbar::parameterized(command).expect("parsed command"));
        };

        run(&mut app, "OPENATTRIBUTES +h -a +d2026-03-14 +t12:30");
        let Some(Dialog::Attributes(state)) = &app.dialog else { panic!("expected attribute dialog"); };
        assert_eq!(state.flags, [None, Some(false), Some(true), None]);
        assert_eq!(state.time, "2026-03-14 12:30:00");
        assert_eq!(original.metadata().unwrap().file_attributes() & crate::format::ATTR_HIDDEN, 0);
        run(&mut app, "OPENATTRIBUTES =+a");
        assert!(matches!(app.dialog, Some(Dialog::FileChange(_))));

        app.cfg.tool_profiles.set("SyncProfile:С профилем", "Mask", "*.txt");
        app.cfg.tool_profiles.set("SyncProfile:С профилем", "Left", temp.path().display());
        app.cfg.tool_profiles.set("SyncProfile:С профилем", "Right", temp.path().display());
        run(&mut app, r#"SYNCOPEN "=С профилем""#);
        assert!(matches!(app.dialog, Some(Dialog::Sync(_))));

        app.cfg.tool_profiles.set("RenameProfile:My profile", "Name", "renamed");
        run(&mut app, r#"MULTIRENAME "==My profile""#);
        draw_frame(&mut app, &ctx, Vec::new());
        assert_eq!(std::fs::read(temp.path().join("renamed.txt")).unwrap(), b"profile data");
        assert!(!original.exists());
        assert!(app.rename_undo.is_some());
    }

    #[test]
    fn p1_view_commands_resolve_names_and_numbers_independently_of_f3_setting() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("file.txt"), b"text").unwrap();
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        app.cfg.view_external_by_default = true;
        let cursor = app.atab().index_of("file.txt").unwrap();
        app.atab_mut().set_cursor(cursor);
        app.exec(&ctx, commands::tc_command("1006").unwrap().cmd.clone());
        assert_eq!(app.viewers.len(), 1);
        for (command, open) in [("cm_SrcQuickView 1", true), ("304 1", true), ("304 -1", false)] {
            app.exec(&ctx, crate::buttonbar::parameterized(command).unwrap());
            assert_eq!(app.quick_view, open);
        }
        app.exec(&ctx, commands::tc_command("cm_LeftPathFocus").unwrap().cmd.clone());
        assert_eq!(app.path_edit.as_ref().unwrap().side, Side::Left);
    }

    #[test]
    fn archive_commands_set_move_target_compression_and_unpack_options() {
        use crate::dialogs::Dialog;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("sample.txt"), b"keep").unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let sample = app.atab().index_of("sample.txt").unwrap();
        app.atab_mut().set_cursor(sample);
        let key = commands::map_key(Key::F5, egui::Modifiers::ALT | egui::Modifiers::SHIFT,
            commands::KeyCtx { editing: false, brief: true }).unwrap();
        assert_eq!(key, Cmd::MovePack);
        for (name, moving) in [("cm_CopyToArchive", false), ("2955", false), ("cm_MoveToArchive", true), ("2956", true)] {
            app.dialog = None;
            app.exec(&ctx, commands::tc_command(name).unwrap().cmd.clone());
            assert!(matches!(app.dialog, Some(Dialog::Pack { move_files, .. }) if move_files == moving));
        }
        app.dialog = None;
        app.exec(&ctx, crate::buttonbar::parameterized(r#"cm_PackFiles /T="архив 1.zip" /E="7z" /M /Z3"#).unwrap());
        let Some(Dialog::Pack { target, move_files, settings, .. }) = &app.dialog else { panic!() };
        assert_eq!(target, "архив 1.7z");
        assert!(*move_files);
        assert_eq!(settings.level, 3);
        app.dialog = None;
        app.exec(&ctx, crate::buttonbar::parameterized(r#"509 /S /D0 /T=".""#).unwrap());
        assert!(matches!(&app.dialog, Some(Dialog::Unpack { target, separate: true, paths: false, .. }) if target.is_empty()));
        assert!(app.jobs.is_empty());
        assert_eq!(std::fs::read(dir.path().join("sample.txt")).unwrap(), b"keep");
    }

    #[test]
    fn pack_dialog_resolves_the_archive_name_from_the_source_panel() {
        use crate::dialogs::Dialog;
        use std::io::Read;
        use std::path::Path;

        let dir = tempfile::tempdir().unwrap();
        let target_dir = dir.path().join("other panel");
        std::fs::create_dir(&target_dir).unwrap();
        std::fs::write(dir.path().join("sample.txt"), b"Pack contents").unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.go(Side::Right, Location::fs(&target_dir), None);
        app.active = Side::Left;
        let suffix = dir.path().file_name().unwrap().to_string_lossy();
        let name = format!("Новый архив {}", suffix.trim_start_matches('.'));
        let absolute = target_dir.join("explicit archive.zip");
        let cases = [
            (name.clone(), dir.path().join(format!("{name}.zip"))),
            (absolute.to_string_lossy().into_owned(), absolute),
        ];

        for (input, expected) in cases {
            let sample = app.atab().index_of("sample.txt").unwrap();
            app.atab_mut().set_cursor(sample);
            app.exec(&ctx, Cmd::Pack);
            let Some(Dialog::Pack { target, .. }) = &mut app.dialog else { panic!("Expected pack dialog") };
            assert_eq!(Path::new(target.as_str()), target_dir.join("sample.zip"));
            *target = input;

            draw_frame(&mut app, &ctx, vec![]);
            draw_frame(&mut app, &ctx, vec![]);
            draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
            let job = app.jobs.last().unwrap();
            wait_for_job(job, |progress| progress.finished);
            assert!(job.progress().errors.is_empty(), "{:?}", job.progress().errors);
            let mut archive = crate::archive::open_archive(&expected).unwrap_or_else(|e| panic!("{}: {e}", expected.display()));
            let mut data = String::new();
            archive.by_name("sample.txt").unwrap().read_to_string(&mut data).unwrap();
            assert_eq!(data, "Pack contents");
        }
        assert!(!target_dir.join(format!("{name}.zip")).exists());
    }

    #[test]
    fn pack_dialog_starts_a_wcx_volume_job_for_a_registered_7z_packer() {
        pack_dialog_starts_special_wcx_job(crate::archive::WcxOutput::Volumes);
    }

    #[test]
    fn external_packer_prefix_uses_the_configured_profile_from_alt_f5() {
        let dir = tempfile::tempdir().unwrap();
        let source_folder = dir.path().join("source");
        std::fs::create_dir(&source_folder).unwrap();
        let source = source_folder.join("input.txt");
        std::fs::write(&source, b"preserve input").unwrap();
        let archive = dir.path().join("new archive.zip");
        let (mut app, ctx) = test_app(&source_folder, ViewMode::Brief);
        app.cfg.external_packers.seven_zip = dir.path().join("missing 7z.exe").to_string_lossy().into_owned();
        let sample = app.atab().index_of("input.txt").unwrap();
        app.atab_mut().set_cursor(sample);
        app.exec(&ctx, Cmd::Pack);
        let Some(crate::dialogs::Dialog::Pack { target, move_files, .. }) = &mut app.dialog else { panic!("Expected pack dialog") };
        *target = format!("EXT:\"{}\"", archive.display());
        *move_files = true;
        draw_frame(&mut app, &ctx, vec![]);
        let frame = draw_frame(&mut app, &ctx, vec![]);
        let at = dialog_label(&frame, "OK");
        for pressed in [true, false] {
            draw_frame(&mut app, &ctx, pointer_button(at, pressed, egui::Modifiers::NONE));
        }
        let job = app.jobs.last().unwrap();
        wait_for_job(job, |progress| progress.finished);
        assert!(job.progress().errors.iter().any(|e| e.contains("Options > Archive tools")));
        assert!(!archive.exists());
        assert_eq!(std::fs::read(source).unwrap(), b"preserve input");
    }

    #[test]
    fn pack_dialog_starts_a_wcx_sfx_job_for_a_registered_7z_packer() {
        pack_dialog_starts_special_wcx_job(crate::archive::WcxOutput::Sfx);
    }

    #[test]
    fn pack_dialog_prompts_for_each_wcx_media_destination() {
        pack_dialog_starts_special_wcx_job(crate::archive::WcxOutput::Media);
    }

    fn pack_dialog_starts_special_wcx_job(mode: crate::archive::WcxOutput) {
        use crate::archive::WcxOutput;
        use crate::dialogs::Dialog;
        use crate::plugins::{Kind, Plugin, packer::Packers, tests::build_fixture_with};

        let (fixture_cfg, option) = match mode {
            WcxOutput::Volumes => ("wcx_volumes", "Save WCX volumes in a new folder"),
            WcxOutput::Media => ("wcx_volumes", "Volumes on different media"),
            WcxOutput::Sfx => ("wcx_sfx", "Self-extracting (.exe)"),
            WcxOutput::Archive => unreachable!(),
        };
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        std::fs::create_dir(&source).unwrap();
        for name in ["данные.txt", "第二.txt"] {
            std::fs::write(source.join(name), b"sample").unwrap();
        }
        let (mut app, ctx) = test_app(&source, ViewMode::Brief);
        let mut plugin = Plugin::new(
            build_fixture_with(dir.path(), &["--cfg", "extended", "--cfg", fixture_cfg]),
            Kind::Packer,
            true,
        );
        plugin.archive_extension = "7z".into();
        app.zips.packers = Packers::new(&[plugin], &dir.path().join("config.ini"));
        app.exec(&ctx, Cmd::SelectAll);
        app.exec(&ctx, Cmd::Pack);
        let requested = dir.path().join("архив.7z");
        let Some(Dialog::Pack { target, .. }) = &mut app.dialog else { panic!("Expected pack dialog") };
        *target = requested.to_string_lossy().into_owned();
        draw_frame(&mut app, &ctx, vec![]);
        let frame = draw_frame(&mut app, &ctx, vec![]);
        let at = dialog_label(&frame, option);
        for pressed in [true, false] {
            draw_frame(&mut app, &ctx, pointer_button(at, pressed, egui::Modifiers::NONE));
        }
        assert!(matches!(&app.dialog, Some(Dialog::Pack { settings, .. })
            if settings.wcx_output == mode));
        let frame = draw_frame(&mut app, &ctx, vec![]);
        let at = dialog_label(&frame, "OK");
        for pressed in [true, false] {
            draw_frame(&mut app, &ctx, pointer_button(at, pressed, egui::Modifiers::NONE));
        }
        if mode == WcxOutput::Media {
            let second = dir.path().join("второй носитель");
            std::fs::create_dir(&second).unwrap();
            for number in [1_usize, 2] {
                let job = app.jobs.last().expect("The pack dialog should start the job");
                wait_for_job(job, |progress| progress.volume.as_ref().is_some_and(|p| p.number == number));
                if number == 2 {
                    let id = egui::Id::unique(("wcx-media-folder", job.id, number));
                    ctx.data_mut(|data| data.insert_temp(id, second.to_string_lossy().into_owned()));
                }
                draw_frame(&mut app, &ctx, vec![]);
                let frame = draw_frame(&mut app, &ctx, vec![]);
                let save = dialog_label(&frame, "Save volume");
                for pressed in [true, false] {
                    draw_frame(&mut app, &ctx, pointer_button(save, pressed, egui::Modifiers::NONE));
                }
            }
            wait_for_job(app.jobs.last().unwrap(), |p| p.finished);
            assert!(app.jobs.last().unwrap().progress().errors.is_empty());
            assert!(dir.path().join("архив.7z.001").is_file());
            assert!(second.join("архив.7z.002").is_file());
            return;
        }
        let job = app.jobs.last().expect("The pack dialog should start the job");
        wait_for_job(job, |progress| progress.finished);
        let progress = job.progress();
        assert!(progress.errors.is_empty(), "{progress:?}");
        let output = if mode == WcxOutput::Volumes {
            assert!(requested.join("архив.7z.002").exists());
            requested.join("архив.7z.001")
        } else {
            assert!(!requested.exists());
            requested.with_extension("exe")
        };
        assert_eq!(app.zips.packers.test(&output).unwrap(), 2);
    }

    #[test]
    fn recycle_folder_defaults_to_move_and_escape_keeps_the_tree() {
        use crate::ops::{Job, OpKind, OpRequest, Source};
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("file"), b"keep").unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        ctx.all_styles_mut(|style| style.animation_time = 0.);
        app.jobs.push(Job::start(1, OpRequest {
            kind: OpKind::Delete { recycle: true },
            sources: vec![Source::Fs(folder.clone())], dest: None, mask: String::new(),
        }, ctx.clone(), None));
        wait_for_job(&app.jobs[0], |p| p.confirmation.is_some());
        draw_frame(&mut app, &ctx, vec![]);
        let frame = draw_frame(&mut app, &ctx, vec![]);
        for label in ["All", "Skip", "Cancel"] { dialog_label(&frame, label); }
        let primary = dialog_label(&frame, "Move");
        assert!(frame.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
            if r.stroke.color == app.pal.accent && r.rect.contains(primary))));
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        wait_for_job(&app.jobs[0], |p| p.finished);
        assert!(app.jobs[0].progress().cancelled);
        assert_eq!(std::fs::read(folder.join("file")).unwrap(), b"keep");
    }

    #[test]
    fn overwrite_dialog_previews_files_and_applies_more_options_by_size() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.txt");
        let destination = dir.path().join("destination.txt");
        std::fs::write(&source, b"source content").unwrap();
        std::fs::write(&destination, b"old").unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        ctx.all_styles_mut(|style| style.animation_time = 0.);
        app.start_transfer(false, vec![crate::ops::Source::Fs(source.clone())], destination.to_str().unwrap(), None, false, Default::default());
        wait_for_job(&app.jobs[0], |p| p.conflict.is_some());
        let render = |app: &mut App, events| render_frame(app, &ctx, egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200., 960.))), events, ..Default::default()
        });
        let larger = "Copy all larger files (overwrite smaller)";
        for label in ["Thumbnails", "Custom fields", "+", "More Options >>", larger] {
            for _ in 0..3 { render(&mut app, vec![]); }
            let frame = render(&mut app, vec![]);
            if label == "More Options >>" {
                dialog_label(&frame, "Fields");
                assert_eq!(painted_text(&frame, Rect::EVERYTHING).filter(|(t, _)| {
                    let text = t.galley.text();
                    text.starts_with("Attributes ") && !text.contains("[=tc.")
                }).count(), 2);
            }
            if label == larger {
                for item in ["Compare", "Rename existing target file", "Auto-rename copied", "Auto-rename target files",
                    "Rename older target files, skip newer", "Overwrite all older and of the same age",
                    "Copy all smaller files (overwrite larger)"] { dialog_label(&frame, item); }
            }
            let pos = dialog_label(&frame, label);
            for pressed in [true, false] {
                render(&mut app, pointer_button(pos, pressed, egui::Modifiers::NONE));
            }
        }
        wait_for_job(&app.jobs[0], |p| p.finished);
        assert_eq!(std::fs::read(destination).unwrap(), b"source content");
        assert_eq!(std::fs::read(source).unwrap(), b"source content");
    }

    #[test]
    fn overwrite_dialog_defaults_to_skip_and_right_selects_skip_all_without_tab() {
        for use_arrow in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let source = dir.path().join("source.txt");
            let destination = dir.path().join("destination.txt");
            std::fs::write(&source, b"Source content").unwrap();
            std::fs::write(&destination, b"Keep destination content").unwrap();
            let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
            ctx.all_styles_mut(|style| style.animation_time = 0.0);
            app.start_transfer(false, vec![crate::ops::Source::Fs(source)], destination.to_str().unwrap(), None, false, Default::default());
            wait_for_job(&app.jobs[0], |progress| progress.conflict.is_some());

            draw_frame(&mut app, &ctx, vec![]);
            let frame = draw_frame(&mut app, &ctx, vec![]);
            let skip = dialog_label(&frame, "Skip");
            assert!(frame.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                if r.stroke.color == app.pal.accent && r.rect.contains(skip))));
            if use_arrow {
                draw_frame(&mut app, &ctx, dialog_key(Key::ArrowRight));
                let focus = ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id)).unwrap();
                assert!(focus.rect.contains(dialog_label(&frame, "Skip all")));
            }
            draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
            wait_for_job(&app.jobs[0], |progress| progress.finished);
            assert!(!app.jobs[0].progress().cancelled);
            assert_eq!(std::fs::read(&destination).unwrap(), b"Keep destination content");
        }
    }

    #[test]
    fn options_show_hidden_and_system_entries_independently_on_both_panels() {
        use crate::format::{ATTR_HIDDEN, ATTR_SYSTEM};
        use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW};

        let dir = tempfile::tempdir().unwrap();
        for (name, attrs) in [
            ("hidden-only", ATTR_HIDDEN),
            ("system-only.txt", ATTR_SYSTEM),
            ("hidden-system", ATTR_HIDDEN | ATTR_SYSTEM),
        ] {
            let path = dir.path().join(name);
            if name.ends_with(".txt") {
                std::fs::write(&path, "test").unwrap();
            } else {
                std::fs::create_dir(&path).unwrap();
            }
            let wide = crate::win::wide_path(&path);
            unsafe { SetFileAttributesW(windows::core::PCWSTR(wide.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(attrs)).unwrap() };
        }
        std::fs::write(dir.path().join("plain.txt"), "test").unwrap();

        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 900.0));
        let render = |app: &mut App, events| render_frame(app, &ctx, egui::RawInput { screen_rect: Some(screen), events, ..Default::default() });
        for (checkbox, hidden, system) in [
            ("Show hidden files", true, false),
            ("Show system files", true, true),
            ("Show hidden files", false, true),
            ("Show system files", false, false),
        ] {
            app.exec(&ctx, Cmd::ConfigurePage(crate::dialogs::OptionsPage::GeneralAt(crate::dialogs::GeneralSection::Display)));
            render(&mut app, vec![]);
            for label in [checkbox, "OK"] {
                let frame = render(&mut app, vec![]);
                let pos = dialog_label(&frame, label);
                for pressed in [true, false] {
                    render(&mut app, pointer_button(pos, pressed, egui::Modifiers::NONE));
                }
            }
            assert!(app.dialog.is_none());
            for side in [Side::Left, Side::Right] {
                let tab = app.tab(side);
                assert!(tab.index_of("plain.txt").is_some());
                assert_eq!(tab.index_of("hidden-only").is_some(), hidden);
                assert_eq!(tab.index_of("system-only.txt").is_some(), system);
                assert_eq!(tab.index_of("hidden-system").is_some(), system);
            }
        }
    }

    #[test]
    fn lister_reports_open_failure_and_offers_explicit_administrator_retry() {
        use crate::dialogs::Dialog;

        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let path = dir.path().join("protected.txt");
        app.open_viewer(path.clone());
        assert!(matches!(app.dialog.take(), Some(Dialog::Message { error: true, .. })));
        assert!(app.viewers.is_empty());

        std::fs::write(&path, "text").unwrap();
        app.viewer_open_error(path.clone(), std::io::Error::from_raw_os_error(5), None);
        if !crate::win::admin_listing::can_retry(&path) {
            assert!(matches!(app.dialog, Some(Dialog::Message { error: true, .. })));
            return;
        }
        draw_frame(&mut app, &ctx, vec![]);
        let frame = draw_frame(&mut app, &ctx, vec![]);
        dialog_label(&frame, "As Administrator");
        assert!(matches!(app.dialog, Some(Dialog::AdminView { result: None, .. })));
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        assert!(app.dialog.is_none() && app.viewers.is_empty());

        for reply in [
            Ok(None),
            Err(std::io::Error::from_raw_os_error(5)),
            Ok(Some(crate::viewer::ViewerFile::open(&path).unwrap())),
        ] {
            let success = matches!(reply, Ok(Some(_)));
            let failed = reply.is_err();
            let (tx, rx) = std::sync::mpsc::channel();
            tx.send(reply).ok().unwrap();
            app.dialog = Some(Dialog::AdminView { path: path.clone(), target: None, result: Some(rx) });
            draw_frame(&mut app, &ctx, vec![]);
            assert_eq!(app.viewers.len(), usize::from(success));
            assert_eq!(app.dialog.is_some(), failed);
            if failed {
                assert!(matches!(app.dialog.take(), Some(Dialog::Message { error: true, .. })));
            }
        }
    }

    #[test]
    fn lister_title_bar_uses_the_effective_theme_on_open_and_after_changes() {
        use crate::config::ThemeMode;

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("preview.txt"), b"Preview").unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        ctx.set_embed_viewports(false);
        app.cfg.theme = ThemeMode::Light;
        app.atab_mut().set_cursor(1);

        let frame = |app: &mut App, system_theme, events| {
            render_frame(app, &ctx, egui::RawInput { system_theme: Some(system_theme), events, ..Default::default() })
        };
        let f3 = [true, false]
            .into_iter()
            .map(|pressed| egui::Event::Key { key: Key::F3, physical_key: Some(Key::F3), pressed, repeat: false, modifiers: egui::Modifiers::NONE })
            .collect();
        frame(&mut app, egui::Theme::Dark, f3);
        assert_eq!(app.viewers.len(), 1);
        let viewer_id = app.viewers[0].viewport_id();
        let title_themes = |output: egui::FullOutput| -> Vec<_> {
            output.viewport_output[&viewer_id].commands.iter().filter_map(|command| match command {
                egui::ViewportCommand::SetTheme(theme) => Some(*theme),
                _ => None,
            }).collect()
        };

        assert_eq!(title_themes(frame(&mut app, egui::Theme::Dark, vec![])), [egui::SystemTheme::Light]);
        assert!(title_themes(frame(&mut app, egui::Theme::Dark, vec![])).is_empty());

        app.cfg.theme = ThemeMode::Dark;
        app.reapply_theme();
        assert_eq!(title_themes(frame(&mut app, egui::Theme::Light, vec![])), [egui::SystemTheme::Dark]);

        app.cfg.theme = ThemeMode::System;
        app.reapply_theme();
        assert_eq!(title_themes(frame(&mut app, egui::Theme::Light, vec![])), [egui::SystemTheme::Light]);
        assert_eq!(title_themes(frame(&mut app, egui::Theme::Dark, vec![])), [egui::SystemTheme::Dark]);
    }

    #[test]
    fn numpad_selection_commands_include_folders_and_keep_parent_unmarked() {
        use crate::dialogs::Dialog;

        let dir = tempfile::tempdir().unwrap();
        for name in ["docs", "src"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        for name in ["README.md", "src.txt"] {
            std::fs::write(dir.path().join(name), []).unwrap();
        }

        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.cfg.select_history = vec!["*src*".to_owned()];
        let selected = |app: &App| {
            let mut names: Vec<_> = app.atab().entries.iter().filter(|e| e.selected.get()).map(|e| e.name.clone()).collect();
            names.sort_unstable();
            names
        };
        let press = |key, modifiers| {
            [true, false].into_iter().map(|pressed| egui::Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers }).collect()
        };
        let confirm = |app: &mut App| {
            draw_frame(app, &ctx, Vec::new());
            draw_frame(app, &ctx, press(Key::Enter, egui::Modifiers::NONE));
            assert!(app.dialog.is_none());
        };

        app.exec(&ctx, Cmd::SelectGroup);
        assert!(matches!(&app.dialog, Some(Dialog::Input { prompt, .. }) if prompt == "Select files and folders matching:"));
        confirm(&mut app);
        assert_eq!(selected(&app), ["src", "src.txt"]);

        app.exec(&ctx, Cmd::InvertSelection);
        assert_eq!(selected(&app), ["README.md", "docs"]);
        app.exec(&ctx, Cmd::InvertSelection);
        assert_eq!(selected(&app), ["src", "src.txt"]);

        app.cfg.num_plus_selects_dirs = false;
        app.exec(&ctx, Cmd::UnselectGroup);
        confirm(&mut app);
        assert!(selected(&app).is_empty());

        app.exec(&ctx, Cmd::SelectGroup);
        assert!(matches!(&app.dialog, Some(Dialog::Input { prompt, .. }) if prompt == "Select files matching:"));
        confirm(&mut app);
        assert_eq!(selected(&app), ["src.txt"]);

        draw_frame(&mut app, &ctx, press(Key::A, egui::Modifiers { ctrl: true, command: true, ..egui::Modifiers::NONE }));
        assert_eq!(selected(&app), ["README.md", "docs", "src", "src.txt"]);
    }

    #[test]
    fn imported_toolbar_commands_keep_the_executable_path_and_raw_arguments() {
        use crate::buttonbar::{BarKind, ButtonBar};
        use crate::dialogs::Dialog;

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("Total Commander");
        let mut start = source.join("Program files");
        while start.as_os_str().len() < 280 {
            start.push("nested folder with spaces");
        }
        std::fs::create_dir_all(&start).unwrap();
        let exe = start.join("Test application.exe");
        std::fs::write(&exe, []).unwrap();
        let exe = exe.to_str().unwrap();
        let commands = [(format!(r#"""{exe}"" --mode "screen path""#), r#"--mode "screen path" "#), (format!(r#""{exe}""#), ""), (exe.to_owned(), "")];
        let mut source_bar = crate::ini::Ini::parse("[Buttonbar]\nButtoncount=3\n");
        for (i, (command, _)) in commands.iter().enumerate() {
            let i = i + 1;
            source_bar.set("Buttonbar", &format!("cmd{i}"), command);
            source_bar.set("Buttonbar", &format!("param{i}"), r#"? --input "folder file.txt""#);
            source_bar.set("Buttonbar", &format!("path{i}"), format!(r#""{}""#, start.display()));
        }
        source_bar.save(&source.join("default.bar")).unwrap();

        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        assert_eq!(app.import_tc_bars(&source.join("wincmd.ini"), &crate::ini::Ini::default()), ["button bar"]);
        let loaded = ButtonBar::load(&app.bar_file(BarKind::Main)).unwrap();
        for (button, (original, fixed_args)) in loaded.buttons.into_iter().zip(commands) {
            assert_eq!(button.cmd, original);
            app.run_button(&ctx, button, Vec::new());
            let Some(Dialog::RunParams(run)) = app.dialog.take() else { panic!("Expected a program with editable parameters") };
            assert_eq!(run.program, exe);
            assert_eq!(run.args, format!(r#"{fixed_args}--input "folder file.txt""#));
            assert_eq!(run.dir.as_deref(), Some(start.as_path()));
        }
    }

    #[test]
    fn drive_context_menus_target_roots_without_switching_drives() {
        use egui::{Event, Modifiers, PointerButton};

        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.drives = [('C', crate::win::DriveKind::Fixed), ('Z', crate::win::DriveKind::Network)]
            .into_iter().map(|(letter, kind)| crate::win::DriveInfo { letter, kind }).collect();
        let side = Side::Left;
        let current = Location::fs(r"C:\current");
        app.tab_mut(side).loc = current.clone();
        app.panels[side.index()].drive_dirs.insert('Z', r"Z:\previous".into());

        let render = |app: &mut App, events| {
            let mut frame = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                drive_bar(app, ui, Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 28.0)), side);
                info_line(app, ui, Rect::from_min_size(pos2(0.0, 30.0), vec2(400.0, 28.0)), side);
                draw_popup(app, ui.ctx());
            });
            frame.textures_delta.clear();
            frame
        };
        let right_click = |app: &mut App, at, modifiers| {
            for pressed in [true, false] {
                render(app, vec![Event::PointerMoved(at), Event::PointerButton {
                    pos: at, button: PointerButton::Secondary, pressed, modifiers,
                }]);
            }
        };
        render(&mut app, vec![]);
        for (id, root, modifiers) in [
            (egui::Id::unique(("drivecombo", side.index())), r"C:\", Modifiers::NONE),
            (egui::Id::unique(("drive", side.index(), 'Z')), r"Z:\", Modifiers::SHIFT),
        ] {
            let at = ctx.read_response(id).unwrap().rect.center();
            right_click(&mut app, at, modifiers);
            assert_eq!(std::mem::take(&mut app.pending), [Cmd::FolderContextMenu {
                side, dir: root.into(), at, extended: modifiers.shift,
            }]);
            assert_eq!(app.active, Side::Right);
            assert_eq!(app.tab(side).loc, current);
        }

        app.exec(&ctx, Cmd::DriveMenu(side));
        render(&mut app, vec![]);
        let frame = render(&mut app, vec![]);
        let drive_label = &app.popup.as_ref().unwrap().items[1].label;
        let at = dialog_label(&frame, drive_label);
        right_click(&mut app, at, Modifiers::NONE);
        assert_eq!(std::mem::take(&mut app.pending), [Cmd::FolderContextMenu {
            side, dir: r"Z:\".into(), at, extended: false,
        }]);
        assert!(app.popup.is_none());
        assert_eq!(app.tab(side).loc, current);
    }

    #[test]
    fn drive_dropdown_opens_the_other_panels_current_folder_instead_of_drive_history() {
        let temp = tempfile::tempdir().unwrap();
        let remembered = temp.path().join("remembered");
        let peer = temp.path().join("Текущая папка");
        for dir in [&remembered, &peer] {
            std::fs::create_dir(dir).unwrap();
        }
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        let local = Location::fs(&peer);
        let letter = local.drive_letter().unwrap();
        let other_letter = if letter == 'Z' { 'Y' } else { 'Z' };
        app.drives = [letter, other_letter].map(|letter| crate::win::DriveInfo {
            letter, kind: crate::win::DriveKind::Fixed,
        }).into();
        app.go(Side::Right, local.clone(), None);
        app.tab_mut(Side::Left).loc = Location::fs(format!("{other_letter}:\\"));
        app.panels[Side::Left.index()].drive_dirs.insert(letter, remembered);

        draw_frame(&mut app, &ctx, vec![]);
        let combo = egui::Id::unique(("drivecombo", Side::Left.index()));
        let anchor = ctx.read_response(combo).unwrap();
        for pressed in [true, false] {
            draw_frame(&mut app, &ctx, pointer_button(anchor.rect.center(), pressed, egui::Modifiers::NONE));
        }
        draw_frame(&mut app, &ctx, vec![]);
        let frame = draw_frame(&mut app, &ctx, vec![]);
        let bounds = ctx.read_response(egui::Popup::default_response_id(&anchor)).unwrap().rect;
        let prefix = format!("{}:", letter.to_ascii_lowercase());
        let (row, _) = painted_text(&frame, bounds).find(|(text, _)| text.galley.text().starts_with(&prefix)).unwrap();
        let pos = row.pos + row.galley.size() * 0.5;
        for pressed in [true, false] {
            draw_frame(&mut app, &ctx, pointer_button(pos, pressed, egui::Modifiers::NONE));
        }

        assert!(app.popup.is_none());
        assert_eq!(app.active, Side::Left);
        assert_eq!(app.tab(Side::Left).loc, local);
        assert_eq!(app.tab(Side::Right).loc, local);
    }

    #[test]
    fn drive_selection_keeps_the_other_panel_in_place_and_restores_unmatched_drive_history() {
        let temp = tempfile::tempdir().unwrap();
        let child = temp.path().join("child");
        std::fs::create_dir(&child).unwrap();
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        let local = Location::fs(temp.path());
        let letter = local.drive_letter().unwrap();
        app.go(Side::Right, Location::fs(&child), None);
        app.sync_change_dir = true;
        app.exec(&ctx, Cmd::GotoDrive(Side::Right, letter.to_ascii_lowercase()));
        assert_eq!(app.tab(Side::Right).loc, local);
        assert_eq!(app.tab(Side::Left).loc, local);

        app.sync_change_dir = false;
        let other_letter = if letter == 'Z' { 'Y' } else { 'Z' };
        let other = Location::fs(format!("{other_letter}:\\"));
        app.tab_mut(Side::Left).loc = other.clone();
        app.panels[Side::Right.index()].drive_dirs.insert(letter, child.clone());
        app.exec(&ctx, Cmd::GotoDrive(Side::Right, letter));
        assert_eq!(app.tab(Side::Right).loc, Location::fs(child));
        assert_eq!(app.tab(Side::Left).loc, other);
    }

    #[test]
    fn drive_shortcuts_switch_open_lists_and_select_each_panels_current_drive() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.drives = ['C', 'D', 'E'].into_iter().map(|letter| crate::win::DriveInfo { letter, kind: crate::win::DriveKind::Fixed }).collect();
        app.tab_mut(Side::Left).loc = Location::Fs(r"D:\left".into());
        app.tab_mut(Side::Right).loc = Location::Fs(r"E:\right".into());
        let press = |key, modifiers| {
            [true, false].into_iter().map(|pressed| egui::Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers }).collect()
        };

        draw_frame(&mut app, &ctx, Vec::new());
        for (shortcut, panel, letter) in [(Key::F2, Side::Right, 'E'), (Key::F1, Side::Left, 'D'), (Key::F2, Side::Right, 'E')] {
            draw_frame(&mut app, &ctx, press(shortcut, egui::Modifiers::ALT));
            let popup = app.popup.as_ref().unwrap();
            assert!(matches!(popup.placement, PopupPlacement::Drive(side) if side == panel), "Alt+{shortcut:?} should open the {panel:?} drive list");
            assert_eq!(app.active, panel);
            assert!(matches!(popup.items[popup.sel].cmd, Some(Cmd::GotoDrive(side, drive)) if side == panel && drive == letter));
            assert_eq!(popup.items.last().unwrap().cmd, Some(Cmd::BrowseNetwork(panel)));
            for _ in 0..3 {
                draw_frame(&mut app, &ctx, Vec::new());
            }
            draw_frame(&mut app, &ctx, press(Key::ArrowDown, egui::Modifiers::NONE));
            let popup = app.popup.as_ref().unwrap();
            assert!(!matches!(popup.items[popup.sel].cmd, Some(Cmd::GotoDrive(_, drive)) if drive == letter));
        }

        draw_frame(&mut app, &ctx, press(Key::Escape, egui::Modifiers::NONE));
        assert!(app.popup.is_none());
    }

    #[test]
    fn remote_drives_keep_connections_available_and_restore_each_panels_folder() {
        use crate::remote::{ConnParams, Protocol, Secret, live_tests};
        use crate::remote_ui::ConnectRequest;
        use std::time::{Duration, Instant};

        let state = tempfile::tempdir().unwrap();
        let root = live_tests::fixture();
        let (mut app, ctx) = test_app(state.path(), ViewMode::Brief);
        app.cfg.show_drive_buttons = true;
        app.drives = vec![crate::win::DriveInfo { letter: 'C', kind: crate::win::DriveKind::Fixed }];
        let sftp = live_tests::servers::sftp(root.path(), "u", "p");
        app.trust_store().save_host_key("127.0.0.1", sftp.port, &sftp.host_key.to_openssh().unwrap()).unwrap();

        let start = |app: &mut App, protocol, port, name: &str| {
            let mut params = ConnParams::new(protocol, "127.0.0.1");
            params.port = port;
            if protocol != Protocol::Ftp {
                params.user = "u".into();
                params.password = Some(Secret("p".into()));
            }
            if protocol == Protocol::Sftp {
                params.key_file = Some(state.path().join("no-key"));
            }
            app.start_connect(ConnectRequest {
                side: Side::Left, name: name.into(), params, site: None, store_password: false,
                accepted: Vec::new(), adhoc: false, filter: None, startup: None, download_list: None,
            });
        };
        let wait_for = |app: &mut App, action, ready: &dyn Fn(&App) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(8);
            while !ready(app) {
                draw_frame(app, &ctx, vec![]);
                if let Some(crate::dialogs::Dialog::Message { text, .. }) = &app.dialog {
                    panic!("{action}: {text}");
                }
                assert!(Instant::now() < deadline, "{action} did not finish: {:?}", app.atab().loc);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let showing = |app: &App, side, id, path: &str| {
            app.tab(side).loc.remote().is_some_and(|(conn, dir)| conn.id == id && dir == path)
                && app.tab(side).loading.is_none()
        };

        start(&mut app, Protocol::Sftp, sftp.port, "SSH test");
        wait_for(&mut app, "Connect to SFTP", &|app| app.tab(Side::Left).loc.remote().is_some());
        let conn = app.remote_drives[0].conn.clone();
        let ssh_id = conn.id;
        app.go(Side::Left, Location::Remote { conn, path: "/sub dir".into() }, None);
        wait_for(&mut app, "Open SFTP subfolder", &|app| showing(app, Side::Left, ssh_id, "/sub dir"));

        let ftp_port = live_tests::servers::ftp(root.path(), None);
        start(&mut app, Protocol::Ftp, ftp_port, "FTP test");
        wait_for(&mut app, "Connect to FTP", &|app| app.remote_drives.len() == 2 && showing(app, Side::Left, app.remote_drives[1].conn.id, "/"));
        let ftp_id = app.remote_drives[1].conn.id;

        let tls = live_tests::servers::self_signed(state.path());
        let ftps_port = live_tests::servers::ftp(root.path(), Some(&tls));
        app.trust_store().save_cert("127.0.0.1", ftps_port, &crate::remote::trust::cert_fingerprint(&tls.der)).unwrap();
        start(&mut app, Protocol::Ftps, ftps_port, "FTPS test");
        wait_for(&mut app, "Connect to FTPS", &|app| app.remote_drives.len() == 3 && showing(app, Side::Left, app.remote_drives[2].conn.id, "/"));
        let ftps_id = app.remote_drives[2].conn.id;
        app.go(Side::Left, Location::fs(state.path()), None);
        assert!(app.panels.iter().all(|panel| panel.tab().loc.remote().is_none()));

        let frame = draw_frame(&mut app, &ctx, vec![]);
        assert!(!painted_text(&frame, Rect::EVERYTHING).any(|(text, _)| text.galley.text() == "Disconnect"));
        // Let egui update pointer hit testing after the connection row changed the layout.
        draw_frame(&mut app, &ctx, vec![]);
        let ssh_button = egui::Id::unique(("remote-drive", Side::Left.index(), ssh_id));
        let button = ctx.read_response(ssh_button).unwrap().rect.center();
        draw_frame(&mut app, &ctx, pointer_button(button, true, egui::Modifiers::NONE));
        draw_frame(&mut app, &ctx, pointer_button(button, false, egui::Modifiers::NONE));
        wait_for(&mut app, "Return to SFTP", &|app| showing(app, Side::Left, ssh_id, "/sub dir"));

        draw_frame(&mut app, &ctx, modified_key(Key::F1, egui::Modifiers::ALT));
        let popup = app.popup.as_ref().unwrap();
        assert_eq!(popup.items[popup.sel].cmd, Some(Cmd::GotoRemoteDrive(Side::Left, ssh_id)));
        draw_frame(&mut app, &ctx, modified_key(Key::F2, egui::Modifiers::ALT));
        let popup = app.popup.as_mut().unwrap();
        assert!(matches!(popup.placement, PopupPlacement::Drive(Side::Right)));
        popup.sel = popup.items.iter().position(|item| item.cmd == Some(Cmd::GotoRemoteDrive(Side::Right, ftp_id))).unwrap();
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        wait_for(&mut app, "Open FTP in the right panel", &|app| showing(app, Side::Right, ftp_id, "/"));

        app.cfg.show_toolbar = true;
        draw_frame(&mut app, &ctx, vec![]);
        let toolbar = crate::buttonbar::BarKind::Main;
        let connect_index = app.bars[toolbar.index()].buttons.iter().position(|b| b.cmd == "cm_FtpConnect").unwrap();
        let connect_at = app.bar_hits.iter().find(|(kind, index, _)| *kind == toolbar && *index == connect_index).unwrap().2.center();
        for pressed in [true, false] {
            draw_frame(&mut app, &ctx, pointer_button(connect_at, pressed, egui::Modifiers::NONE));
        }
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::Sites { .. })));
        assert_eq!(app.remote_drives.len(), 3);
        assert!(showing(&app, Side::Right, ftp_id, "/"));
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        assert!(app.dialog.is_none());

        let frame = draw_frame(&mut app, &ctx, vec![]);
        let disconnect_at = dialog_label(&frame, "Disconnect");
        let endpoint = app.remote_drives[1].conn.url_prefix();
        dialog_label(&frame, &endpoint);
        for pressed in [true, false] {
            draw_frame(&mut app, &ctx, pointer_button(disconnect_at, pressed, egui::Modifiers::NONE));
        }
        assert_eq!(app.remote_drives.len(), 2);
        assert_eq!(app.remote_drives[0].conn.id, ssh_id);
        assert_eq!(app.remote_drives[1].conn.id, ftps_id);
        assert!(showing(&app, Side::Left, ssh_id, "/sub dir"));
        assert!(app.tab(Side::Right).loc.remote().is_none());
        let frame = draw_frame(&mut app, &ctx, vec![]);
        assert!(!painted_text(&frame, Rect::EVERYTHING).any(|(text, _)| text.galley.text() == "Disconnect"));
        app.exec(&ctx, Cmd::DriveMenu(Side::Right));
        let popup = app.popup.as_ref().unwrap();
        assert!(popup.items.iter().all(|item| item.cmd != Some(Cmd::GotoRemoteDrive(Side::Right, ftp_id))));
    }

    #[test]
    fn access_denied_when_navigating_offers_one_explicit_folder_retry() {
        use crate::app::{BgMsg, ListingTarget};
        use crate::dialogs::Dialog;
        use crate::panel::ListingError;
        use std::io;

        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let before = app.atab().loc.clone();
        let path = dir.path().join("Закрытая папка");
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("файл.txt"), b"text").unwrap();
        let fail = |app: &mut App, path: &std::path::Path, code, target| {
            let loc = Location::fs(path);
            let opts = app.list_opts();
            let tab = app.atab_mut();
            tab.loading = Some(loc.clone());
            let msg = BgMsg::Listed(crate::app::Listed { order: None, branch: None,
                tab_id: tab.id, generation: tab.listing_generation, loc, resolved: None,
                listing: Err(ListingError::filesystem(path, io::Error::from_raw_os_error(code))),
                focus: Some("файл.txt".into()), target, opts,
            });
            app.bg_tx.send(msg).unwrap();
            draw_frame(app, &ctx, vec![]);
            draw_frame(app, &ctx, vec![])
        };
        for (dir, code) in [(path.as_path(), 3), (std::path::Path::new(r"\\server\share\dir"), 5)] {
            fail(&mut app, dir, code, ListingTarget::Navigate(None));
            assert!(matches!(app.dialog, Some(Dialog::Message { error: true, .. })));
            app.dialog = None;
        }
        let frame = fail(&mut app, &path, 5, ListingTarget::Navigate(None));
        if !crate::win::admin_listing::can_retry(&path) {
            assert!(matches!(app.dialog, Some(Dialog::Message { error: true, .. })));
            return;
        }
        dialog_label(&frame, "As Administrator");
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        assert!(app.dialog.is_none());
        assert_eq!(app.atab().loc, before);

        for target in [ListingTarget::Navigate(None), ListingTarget::NewTab { activate: true, filter: None }] {
            fail(&mut app, &path, 5, target);
            let Some(Dialog::AdminFolder { retry, result: None }) = app.dialog.take() else { panic!("Expected folder retry") };
            app.finish_folder_retry(&retry, Ok(None));
            assert!(app.dialog.is_none());
            assert_eq!(app.atab().loc, before);
            app.finish_folder_retry(&retry, Err(io::Error::from_raw_os_error(5)));
            assert!(matches!(app.dialog.take(), Some(Dialog::Message { error: true, .. })));
            assert_eq!(app.atab().loc, before);
        }
        fail(&mut app, &path, 5, ListingTarget::NewTab { activate: true, filter: Some(FileFilter::from_mask("*.txt")) });
        let Some(Dialog::AdminFolder { retry, .. }) = app.dialog.take() else { panic!("Expected folder retry") };
        let entries = crate::vfs::list_fs(&path, app.list_opts()).unwrap();
        app.finish_folder_retry(&retry, Ok(Some(entries)));
        assert_eq!(app.atab().loc, Location::fs(&path));
        assert_eq!(app.atab().filter.mask(), "*.txt");
        assert_eq!(app.atab().cursor_entry().unwrap().name, "файл.txt");
        assert_eq!(app.panels[app.active.index()].tabs[0].loc, before);
    }

    #[test]
    fn network_discovery_shows_mapped_computers_before_it_completes() {
        use crate::app::BgMsg;

        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let loc = Location::Network(None);
        let tab = app.atab_mut();
        tab.loc = loc.clone();
        tab.loading = Some(loc.clone());
        tab.listing_generation = 2;
        tab.entries = crate::panel::network_entries(None, []).into();
        let tab_id = tab.id;

        for (generation, path) in [(1, r"\\Old\Data"), (2, r"\\Office\Data")] {
            let entries = crate::panel::network_entries(None, [path]);
            app.bg_tx.send(BgMsg::NetworkSeed { tab_id, generation, entries, focus: None }).unwrap();
            draw_frame(&mut app, &ctx, vec![]);
        }
        assert!(app.atab().index_of("Old").is_none());
        let office = app.atab().index_of("Office").unwrap();
        assert_eq!(app.atab().loading.as_ref(), Some(&loc));
        app.atab_mut().set_cursor(office);

        let entries = crate::panel::network_entries(None, [r"\\Backup", r"\\Office\Data"]);
        app.bg_tx.send(BgMsg::Listed(crate::app::Listed { order: None, branch: None, tab_id, generation: 2, loc, resolved: None, listing: Ok((entries, None)), focus: None, target: crate::app::ListingTarget::Refresh, opts: app.list_opts() })).unwrap();
        draw_frame(&mut app, &ctx, vec![]);
        assert!(app.atab().loading.is_none());
        assert_eq!(app.atab().cursor_entry().unwrap().name, "Office");
        assert!(app.atab().index_of("Backup").is_some());
    }

    #[test]
    fn drive_list_scrolls_the_current_drive_into_view_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.drives = ['C', 'D', 'E', 'F', 'G', 'H'].into_iter().map(|letter| crate::win::DriveInfo { letter, kind: crate::win::DriveKind::Fixed }).collect();
        app.tab_mut(Side::Right).loc = Location::Fs(r"H:\folder".into());
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 170.0));
        let render = |app: &mut App| render_frame(app, &ctx, egui::RawInput { screen_rect: Some(screen), ..Default::default() });
        app.pending.push(Cmd::DriveMenu(Side::Right));
        for _ in 0..4 {
            render(&mut app);
        }

        let frame = render(&mut app);
        let field = ctx.read_response(egui::Id::unique(("drivecombo", Side::Right.index()))).unwrap();
        let bounds = ctx.read_response(egui::Popup::default_response_id(&field)).unwrap().rect;
        let (text, clip) = painted_text(&frame, bounds).find(|(t, _)| t.galley.text().starts_with("h:")).unwrap();
        assert!(clip.intersect(bounds).contains(text.pos + text.galley.size() * 0.5));
    }

    #[test]
    fn dropdown_chevrons_stay_centered_and_open_their_menus_at_each_dpi() {
        let dir = tempfile::tempdir().unwrap();
        let painted_chevrons = |frame: &egui::FullOutput| -> Vec<Rect> {
            frame.shapes.iter().filter_map(|s| {
                let egui::Shape::Path(path) = &s.shape else { return None };
                let [left, tip, right] = path.points.as_slice() else { return None };
                (!path.closed && left.x < tip.x && tip.x < right.x && left.y == right.y && tip.y > left.y)
                    .then(|| Rect::from_min_max(*left, pos2(right.x, tip.y)))
            }).collect()
        };
        for (scale, font_size) in [(1.0, 12.0), (1.25, 14.5), (1.5, 12.0), (2.0, 18.0)] {
            let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
            app.cfg.font_size = font_size;
            app.cfg.cmd_history.push("echo history".into());
            let render = |app: &mut App, events| {
                let mut input = egui::RawInput { events, ..Default::default() };
                input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                render_frame(app, &ctx, input)
            };

            let frame = render(&mut app, Vec::new());
            assert_eq!(frame.pixels_per_point, scale);
            let mut arrows = painted_chevrons(&frame);
            arrows.sort_by(|a, b| a.top().total_cmp(&b.top()).then_with(|| a.left().total_cmp(&b.left())));
            let [left, right, history] = arrows.as_slice() else { panic!("Expected two drive arrows and a history arrow at {scale}") };
            for arrow in &arrows {
                assert!(((arrow.width() - 6.0) * scale).abs() < 0.01);
                assert!(((arrow.height() - 3.0) * scale).abs() < 0.01);
            }
            for (side, arrow) in [(Side::Left, left), (Side::Right, right)] {
                let combo = ctx.read_response(egui::Id::unique(("drivecombo", side.index()))).unwrap().rect;
                let expected = pos2(combo.right() - 9.0, combo.center().y);
                assert!(arrow.center().distance(expected) < 0.01, "Drive arrow at {scale}");
            }

            let history_at = history.center();
            let cmdline = ctx.read_response(egui::Id::unique("cmdline")).unwrap().rect;
            assert!((history_at.y - cmdline.center().y).abs() < 0.01, "Command history arrow at {scale}");
            let frame = render(&mut app, vec![egui::Event::PointerMoved(history_at)]);
            let button = frame.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.fill == app.pal.hover && r.rect.contains(history_at) => Some(r.rect),
                _ => None,
            }).unwrap();
            let history_arrow = painted_chevrons(&frame).into_iter().find(|r| button.contains(r.center())).unwrap();
            assert!(history_arrow.center().distance(button.center()) < 0.01, "Command history button at {scale}");

            let click = |app: &mut App, at| {
                render(app, pointer_button(at, true, egui::Modifiers::NONE));
                render(app, pointer_button(at, false, egui::Modifiers::NONE));
            };
            click(&mut app, left.center());
            assert_eq!(app.active, Side::Left);
            assert!(app.popup.is_some(), "Drive list at {scale}");
            for _ in 0..3 {
                render(&mut app, Vec::new());
            }
            let drive = ctx.read_response(egui::Id::unique(("drivecombo", Side::Left.index()))).unwrap();
            let drive_popup = ctx.read_response(egui::Popup::default_response_id(&drive)).unwrap().rect;
            assert!((drive_popup.left() - drive.rect.left()).abs() * scale <= 1.0, "Drive list X at {scale}");
            assert!((drive_popup.top() - drive.rect.bottom() - 2.0).abs() * scale <= 1.0, "Drive list Y at {scale}");
            app.popup = None;
            click(&mut app, history_arrow.center());
            assert!(matches!(app.popup.as_ref().map(|p| p.placement), Some(PopupPlacement::CommandHistory)), "Command history at {scale}");
            assert_eq!(app.popup.as_ref().unwrap().items[0].label, "echo history");
            for _ in 0..3 {
                render(&mut app, Vec::new());
            }
            let input = ctx.read_response(egui::Id::unique("cmdline-preview")).unwrap();
            let history_popup = ctx.read_response(egui::Popup::default_response_id(&input)).unwrap().rect;
            assert!((history_popup.left() - input.rect.left()).abs() * scale <= 1.0, "Command history X at {scale}");
            assert!((input.rect.top() - history_popup.bottom() - 2.0).abs() * scale <= 1.0, "Command history Y at {scale}");
        }
    }

    #[test]
    fn long_command_history_stays_above_the_field_when_the_viewport_changes() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.cfg.cmd_history = (1..=30).map(|i| format!("echo {i} {}", "history ".repeat(80))).collect();
        app.pending.push(Cmd::CmdHistory);

        for (physical_width, physical_height, scale) in [(900.0, 620.0, 1.0), (850.0, 620.0, 1.5), (700.0, 500.0, 2.0)] {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(physical_width, physical_height) / scale);
            for _ in 0..4 {
                let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                render_frame(&mut app, &ctx, input);
            }

            let field = ctx.read_response(egui::Id::unique("cmdline-preview")).unwrap();
            let popup = ctx.read_response(egui::Popup::default_response_id(&field)).unwrap().rect;
            let tolerance = 1.0 / scale;
            assert!((popup.left() - field.rect.left()).abs() <= tolerance, "{popup:?} vs {:?} at {scale}", field.rect);
            assert!((popup.right() - field.rect.right()).abs() <= tolerance, "{popup:?} vs {:?} at {scale}", field.rect);
            assert!((field.rect.top() - popup.bottom() - 2.0).abs() <= tolerance, "{popup:?} vs {:?} at {scale}", field.rect);
            assert!(screen.expand(tolerance).contains_rect(popup), "{popup:?} vs {screen:?} at {scale}");
        }

        let key = |key| egui::Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
        draw_frame(&mut app, &ctx, vec![key(Key::ArrowUp)]);
        draw_frame(&mut app, &ctx, vec![key(Key::Enter)]);
        assert!(app.popup.is_none());
        assert_eq!(app.cmdline, app.cfg.cmd_history[29]);
    }

    #[test]
    fn file_lists_dim_hidden_and_system_entries_in_light_mode() {
        use crate::config::ThemeMode;
        use crate::format::{ATTR_HIDDEN, ATTR_SYSTEM};

        let dir = tempfile::tempdir().unwrap();
        for name in ["normal.txt", "hidden.txt", "system.txt", "marked.txt"] {
            std::fs::write(dir.path().join(name), b"a").unwrap();
        }

        for view in [ViewMode::Full, ViewMode::Brief, ViewMode::Thumbs] {
            let (mut app, ctx) = test_app(dir.path(), view);
            let tab = app.tab_mut(Side::Left);
            for (name, attrs, selected) in [("hidden.txt", ATTR_HIDDEN, false), ("system.txt", ATTR_SYSTEM, false), ("marked.txt", ATTR_HIDDEN, true)] {
                let i = tab.index_of(name).unwrap();
                tab.entries[i].attrs |= attrs;
                tab.entries.set_selected(i, selected);
            }
            app.cfg.theme = ThemeMode::Light;
            assert_eq!(app.cfg.font_family, "Segoe UI");
            let frame = draw_frame(&mut app, &ctx, Vec::new());
            let dim = Color32::from_gray(0x6D);
            for (name, color) in [("normal.txt", Color32::BLACK), ("hidden.txt", dim), ("system.txt", dim), ("marked.txt", app.pal.marked)] {
                let text = painted_filename(&app, &frame, Side::Left, name);
                assert_eq!(text.fallback_color, color, "{name} in {view:?}");
                assert_eq!(text.galley.job.sections[0].format.font_id.size, 12.0, "{name} in {view:?}");
            }
        }
    }

    #[test]
    fn file_row_spacing_and_click_targets_scale_with_monitor_dpi() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["alpha.txt", "bravo.txt"] {
            std::fs::write(dir.path().join(name), b"a").unwrap();
        }

        for view in [ViewMode::Full, ViewMode::Brief] {
            for (scale, row_pixels) in [(1.0, 22.0), (1.5, 33.0)] {
                let (mut app, ctx) = test_app(dir.path(), view);
                app.active = Side::Left;
                let render = |app: &mut App, events| {
                    let mut input = egui::RawInput { events, ..Default::default() };
                    input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                    render_frame(app, &ctx, input)
                };
                let frame = render(&mut app, Vec::new());
                assert_eq!(frame.pixels_per_point, scale);
                let a = filename_pos(&app, &frame, Side::Left, "alpha.txt");
                let b = filename_pos(&app, &frame, Side::Left, "bravo.txt");
                assert_eq!((b.y - a.y) * frame.pixels_per_point, row_pixels, "{view:?} at {scale}");

                let list = app.list_rects[Side::Left.index()];
                let bottom_of_first_file = list.top() + (2.0 * row_pixels - 1.0) / scale;
                let click = pos2(a.x, bottom_of_first_file);
                render(&mut app, pointer_button(click, true, egui::Modifiers::NONE));
                assert_eq!(app.atab().cursor_entry().unwrap().name, "alpha.txt", "{view:?} at {scale}");
            }
        }
    }

    #[test]
    fn options_save_the_default_viewer_for_f3_and_its_drop_target() {
        let dir = tempfile::tempdir().unwrap();
        let name = "Документ с пробелами.txt";
        std::fs::write(dir.path().join(name), b"viewer input").unwrap();
        let probe = dir.path().join("viewer-probe.bin");
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
        app.cfg.viewer = "cmd.exe /d /c copy /b /y %1 viewer-probe.bin >nul".into();
        let index = app.atab().index_of(name).unwrap();
        app.atab_mut().set_cursor(index);
        let click_option = |app: &mut App, label| {
            let render = |app: &mut App, events| render_frame(app, &ctx, egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 960.0))), events, ..Default::default()
            });
            render(app, vec![]);
            let pos = dialog_label(&render(app, vec![]), label);
            for pressed in [true, false] {
                render(app, pointer_button(pos, pressed, egui::Modifiers::NONE));
            }
        };
        let check_external = |app: &App| {
            assert!(app.viewers.is_empty() && app.dialog.is_none());
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while !std::fs::read(&probe).is_ok_and(|bytes| bytes == b"viewer input") {
                assert!(std::time::Instant::now() < deadline, "The configured viewer did not receive {name}");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            std::fs::remove_file(&probe).unwrap();
        };

        app.exec(&ctx, Cmd::ConfigurePage(crate::dialogs::OptionsPage::GeneralAt(crate::dialogs::GeneralSection::Editor)));
        click_option(&mut app, "External viewer");
        click_option(&mut app, "OK");
        let saved = crate::config::Config::load(app.cfg.file.clone());
        assert!(saved.view_external_by_default);
        assert_eq!(saved.viewer, app.cfg.viewer);
        app.cfg = saved;

        draw_frame(&mut app, &ctx, dialog_key(Key::F3));
        check_external(&app);
        let frame = draw_frame(&mut app, &ctx, vec![]);
        let start = filename_pos(&app, &frame, app.active, name);
        let button = dialog_label(&frame, "F3 View");
        draw_frame(&mut app, &ctx, pointer_button(start, true, egui::Modifiers::NONE));
        draw_frame(&mut app, &ctx, vec![egui::Event::PointerMoved(button)]);
        draw_frame(&mut app, &ctx, pointer_button(button, false, egui::Modifiers::NONE));
        check_external(&app);

        draw_frame(&mut app, &ctx, modified_key(Key::F3, egui::Modifiers::ALT));
        assert_eq!(app.viewers.len(), 1);
        assert!(!probe.exists());
        app.viewers.clear();
        app.cfg.viewer = "none".into();
        draw_frame(&mut app, &ctx, dialog_key(Key::F3));
        assert_eq!(app.viewers.len(), 1, "A missing external command should fall back to Lister");
    }

    #[test]
    fn default_external_viewer_receives_a_file_from_a_zip_panel() {
        use std::{io::Write, time::{Duration, Instant}};

        let local = tempfile::tempdir().unwrap();
        let archive = local.path().join("files.zip");
        let probe = local.path().join("viewer-probe.bin");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
        zip.start_file("file.txt", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(b"ZIP viewer source").unwrap();
        drop(zip.finish().unwrap());

        let (mut app, ctx) = test_app(local.path(), ViewMode::Full);
        app.active = Side::Left;
        app.cfg.view_external_by_default = true;
        app.cfg.viewer = format!(r#"cmd.exe /d /c copy /b /y %1 "{}" >nul"#, probe.display());
        app.go(Side::Left, Location::Archive { archive, inner: String::new() }, None);
        let index = app.atab().index_of("file.txt").unwrap();
        app.atab_mut().set_cursor(index);
        draw_frame(&mut app, &ctx, dialog_key(Key::F3));
        assert!(app.viewers.is_empty() && app.dialog.is_none());
        let deadline = Instant::now() + Duration::from_secs(3);
        while !std::fs::read(&probe).is_ok_and(|bytes| bytes == b"ZIP viewer source") {
            assert!(Instant::now() < deadline, "The external viewer did not receive the ZIP member");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn options_apply_and_save_the_interface_font() {
        use crate::dialogs::Dialog;
        use crate::fonts::{DEFAULT_UI_FONT, installed_families};

        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 900.0));
        let render = |app: &mut App, events| render_frame(app, &ctx, egui::RawInput { screen_rect: Some(screen), events, ..Default::default() });
        let click = |app: &mut App, label| {
            let frame = render(app, Vec::new());
            let (text, _) = painted_text(&frame, screen).find(|(text, _)| text.galley.text() == label).unwrap();
            let pos = text.pos + text.galley.size() * 0.5;
            for pressed in [true, false] {
                render(app, pointer_button(pos, pressed, egui::Modifiers::NONE));
            }
        };

        let family = "Arial";
        assert!(installed_families().iter().any(|name| name == family));
        app.exec(&ctx, Cmd::Options);
        render(&mut app, Vec::new());
        let frame = render(&mut app, Vec::new());
        assert!(painted_text(&frame, screen).any(|(text, _)| text.galley.text() == "Font family"));
        let Some(Dialog::Options { config, .. }) = &mut app.dialog else { panic!("Options should be open") };
        config.font_family = family.into();
        click(&mut app, "OK");
        render(&mut app, Vec::new());

        let saved = crate::config::Config::load(app.cfg.file.clone());
        assert_eq!(saved.font_family, family);
        let font_key = format!("windows:{family}");
        ctx.fonts(|fonts| {
            let definitions = fonts.definitions();
            assert_eq!(definitions.families[&egui::FontFamily::Proportional][0], font_key);
            assert_ne!(definitions.families[&egui::FontFamily::Monospace][0], font_key);
        });

        app.exec(&ctx, Cmd::Options);
        let Some(Dialog::Options { config, .. }) = &mut app.dialog else { panic!("Options should be open") };
        config.font_family = "MCommander Missing Test Font".into();
        render(&mut app, Vec::new());
        click(&mut app, "OK");
        assert!(matches!(&app.dialog, Some(Dialog::Options { font_error: Some(_), .. })));
        assert_eq!(app.cfg.font_family, family);

        let Some(Dialog::Options { config, .. }) = &mut app.dialog else { panic!("Options should stay open") };
        config.font_family = DEFAULT_UI_FONT.into();
        click(&mut app, "Cancel");
        assert_eq!(app.cfg.font_family, family);

        let saved = crate::config::Config::load(app.cfg.file.clone());
        let opts = crate::app::Options { config: saved.file.clone(), left: None, right: None, steps: Default::default() };
        let restarted_ctx = egui::Context::default();
        let mut restarted = App::new(&eframe::CreationContext::_new_kittest(restarted_ctx.clone()), saved, opts);
        draw_frame(&mut restarted, &restarted_ctx, Vec::new());
        assert_eq!(restarted.cfg.font_family, family);
        restarted_ctx.fonts(|fonts| assert_eq!(fonts.definitions().families[&egui::FontFamily::Proportional][0], font_key));
    }

    #[test]
    fn interface_scale_previews_at_each_step_without_changing_saved_window_size() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let render = |app: &mut App, ctx: &egui::Context, events| {
            let zoom = ctx.zoom_factor();
            let size = vec2(640.0, 420.0) / zoom;
            let bounds = Rect::from_min_size(Pos2::ZERO, size);
            let mut input = egui::RawInput { screen_rect: Some(bounds), events, ..Default::default() };
            let viewport = input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap();
            viewport.native_pixels_per_point = Some(1.5);
            viewport.outer_rect = Some(Rect::from_min_size(egui::pos2(40.0, 60.0) / zoom, size));
            viewport.inner_rect = Some(Rect::from_min_size(egui::pos2(48.0, 88.0) / zoom, size));
            render_frame(app, ctx, input)
        };
        let click = |app: &mut App, label: &str| {
            render(app, &ctx, vec![]);
            let output = render(app, &ctx, vec![]);
            let pos = painted_text(&output, ctx.content_rect()).find_map(|(text, clip)| {
                let center = text.pos + text.galley.size() * 0.5;
                (text.galley.text() == label && clip.contains(center)).then_some(center)
            }).unwrap_or_else(|| panic!("{label} is outside the visible dialog"));
            for pressed in [true, false] {
                render(app, &ctx, pointer_button(pos, pressed, egui::Modifiers::NONE));
            }
            render(app, &ctx, vec![]);
        };
        let expect_scale = |percent: u16| {
            let factor = f32::from(percent) / 100.0;
            assert_eq!(ctx.zoom_factor(), factor);
            assert!((ctx.pixels_per_point() - 1.5 * factor).abs() < 0.001);
        };

        app.exec(&ctx, Cmd::Options);
        for percent in (105..=140).step_by(5) {
            click(&mut app, "+");
            expect_scale(percent);
        }
        click(&mut app, "+");
        expect_scale(140);
        let frame = render(&mut app, &ctx, vec![]);
        for label in ["Options", "Interface scale", "OK", "Cancel"] {
            let (text, clip) = painted_text(&frame, ctx.content_rect())
                .find(|(text, _)| text.galley.text() == label).unwrap();
            let bounds = Rect::from_min_size(text.pos, text.galley.size());
            assert!(clip.intersect(ctx.content_rect()).expand(1.0).contains_rect(bounds), "{label} is clipped at 140%");
        }
        let (text, clip) = painted_text(&frame, ctx.content_rect())
            .find(|(text, _)| text.galley.text() == "NewFolder")
            .expect("A narrow F7 cell should still display the full action caption");
        assert!(!text.galley.elided);
        assert!(clip.expand(1.0).contains_rect(Rect::from_min_size(text.pos, text.galley.size())));
        click(&mut app, "140%");
        expect_scale(100);
        for percent in [95, 90] {
            click(&mut app, "−");
            expect_scale(percent);
        }
        click(&mut app, "−");
        expect_scale(90);
        assert_eq!(app.cfg.interface_scale.percent(), 100);
        click(&mut app, "Cancel");
        assert!(app.dialog.is_none());
        expect_scale(100);

        app.exec(&ctx, Cmd::Options);
        click(&mut app, "−");
        expect_scale(95);
        render(&mut app, &ctx, dialog_key(Key::Escape));
        render(&mut app, &ctx, vec![]);
        assert!(app.dialog.is_none());
        expect_scale(100);

        app.exec(&ctx, Cmd::Options);
        click(&mut app, "+");
        click(&mut app, "+");
        click(&mut app, "OK");
        expect_scale(110);
        assert!(app.dialog.is_none());
        let saved = crate::config::Config::load(app.cfg.file.clone());
        assert_eq!(saved.interface_scale.percent(), 110);
        for (actual, expected) in saved.window.unwrap().into_iter().zip([40.0, 60.0, 640.0, 420.0]) {
            assert!((actual - expected).abs() < 0.01, "{actual} != {expected}");
        }

        let restored_ctx = egui::Context::default();
        let opts = crate::app::Options { config: saved.file.clone(), left: None, right: None, steps: Default::default() };
        let mut restored = App::new(&eframe::CreationContext::_new_kittest(restored_ctx.clone()), saved, opts);
        render(&mut restored, &restored_ctx, vec![]);
        assert_eq!(restored_ctx.zoom_factor(), 1.1);
        assert!((restored_ctx.pixels_per_point() - 1.65).abs() < 0.001);
    }

    #[test]
    fn mouse_back_and_forward_walk_the_active_tabs_folder_history() {
        use egui::{Event, Modifiers, PointerButton};

        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first");
        let second = first.join("second");
        std::fs::create_dir_all(&second).unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        for side in [Side::Left, Side::Right] {
            app.go(side, Location::fs(&first), None);
            app.go(side, Location::fs(&second), None);
        }
        for (side, other) in [(Side::Left, Side::Right), (Side::Right, Side::Left)] {
            app.active = side;
            draw_frame(&mut app, &ctx, vec![]);
            let pos = app.list_rects[other.index()].center();
            let button_event = |button, pressed| Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE };
            let click = |app: &mut App, button| {
                draw_frame(app, &ctx, vec![Event::PointerMoved(pos), button_event(button, true), button_event(button, false)]);
            };

            draw_frame(&mut app, &ctx, vec![Event::PointerMoved(pos), button_event(PointerButton::Extra1, true)]);
            assert_eq!(app.atab().loc, Location::fs(&second));
            draw_frame(&mut app, &ctx, vec![button_event(PointerButton::Extra1, false)]);
            assert_eq!(app.atab().loc, Location::fs(&first));
            assert_eq!(app.atab().cursor_entry().unwrap().name, "second");
            assert_eq!(app.tab(other).loc, Location::fs(&second));
            click(&mut app, PointerButton::Extra1);
            click(&mut app, PointerButton::Extra1);
            assert_eq!(app.atab().loc, Location::fs(dir.path()));
            click(&mut app, PointerButton::Extra2);
            assert_eq!(app.atab().loc, Location::fs(&first));
            draw_frame(&mut app, &ctx, dialog_key(Key::BrowserForward));
            assert_eq!(app.atab().loc, Location::fs(&second));
            click(&mut app, PointerButton::Extra2);
            assert_eq!(app.atab().loc, Location::fs(&second));

            app.error("Modal");
            click(&mut app, PointerButton::Extra1);
            assert_eq!(app.atab().loc, Location::fs(&second));
            draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        }
    }

    #[test]
    fn panel_places_draw_distinct_system_icons_to_the_left_of_labels() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1024.0, 760.0));
        let draw = |app: &mut App, events| render_frame(app, &ctx, egui::RawInput {
            screen_rect: Some(screen), events, ..Default::default()
        });
        draw(&mut app, vec![]);
        let anchor = ctx.read_response(egui::Id::unique(("hdrplaces", Side::Left.index()))).unwrap();
        for pressed in [true, false] {
            draw(&mut app, pointer_button(anchor.rect.center(), pressed, egui::Modifiers::NONE));
        }
        assert!(matches!(app.popup.as_ref().map(|popup| popup.placement), Some(PopupPlacement::Places(Side::Left))));

        let icon_at = |frame: &egui::FullOutput, label| {
            let (text, _) = painted_text(frame, screen).find(|(t, _)| t.galley.text() == label)?;
            let center_y = text.pos.y + text.galley.size().y * 0.5;
            frame.shapes.iter().find_map(|clip| {
                let egui::Shape::Mesh(mesh) = &clip.shape else { return None };
                let rect = mesh.calc_bounds();
                let spacing = text.pos.x - rect.right();
                (clip.clip_rect.contains_rect(rect)
                    && (rect.width() - PLACE_MENU_ICON_SIZE).abs() < 1.0
                    && (rect.center().y - center_y).abs() < 3.0
                    && (4.0..=8.0).contains(&spacing)).then_some(mesh.texture_id)
            })
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            let frame = draw(&mut app, vec![]);
            if let (Some(documents), Some(recycle_bin)) = (icon_at(&frame, "Documents"), icon_at(&frame, "Recycle Bin"))
                && documents != recycle_bin
            {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "Expected distinct Shell icons in the menu's icon column");
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
    }

    #[test]
    fn panel_header_places_and_history_are_separate_on_both_sides() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let click = |app: &mut App, id| {
            let pos = ctx.read_response(id).unwrap().rect.center();
            for pressed in [true, false] {
                draw_frame(app, &ctx, pointer_button(pos, pressed, egui::Modifiers::NONE));
            }
            draw_frame(app, &ctx, vec![]);
            draw_frame(app, &ctx, vec![]);
        };
        draw_frame(&mut app, &ctx, vec![]);
        for side in [Side::Left, Side::Right] {
            let other = app.tab(side.other()).loc.clone();
            let id = egui::Id::unique(("hdrplaces", side.index()));
            click(&mut app, id);
            assert!(app.popup.is_some());
            click(&mut app, id);
            assert!(app.popup.is_none());
            click(&mut app, id);
            let popup = app.popup.as_ref().unwrap();
            assert!(matches!(popup.placement, PopupPlacement::Places(s) if s == side));
            assert_eq!(app.active, side);
            assert_eq!(popup.items[0].label, "Home");
            assert_eq!(popup.items.last().unwrap().label, "Recycle Bin");
            let profile = popup.items.iter().position(|i| i.cmd == Some(Cmd::OpenPlace(side, crate::win::places::PROFILE))).unwrap();
            assert!(!popup.items[profile].label.is_empty());
            let anchor = ctx.read_response(id).unwrap();
            let bounds = ctx.read_response(egui::Popup::default_response_id(&anchor)).unwrap().rect;
            assert!((bounds.left() - anchor.rect.left()).abs() < 1.0 && bounds.top() >= anchor.rect.bottom());
            for _ in 0..profile {
                draw_frame(&mut app, &ctx, dialog_key(Key::ArrowDown));
            }
            draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
            assert!(app.popup.is_none());
            assert_eq!(app.tab(side).loc, Location::fs(std::env::var_os("USERPROFILE").unwrap()));
            assert_eq!(app.tab(side.other()).loc, other);

            click(&mut app, egui::Id::unique(("hdrbtn", side.index(), 1usize)));
            let history = app.popup.as_ref().unwrap();
            assert!(history.items.iter().all(|i| matches!(i.cmd, Some(Cmd::HistoryGoto(_)))));
            assert_eq!(history.items.len(), 2);
            draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
            draw_frame(&mut app, &ctx, modified_key(Key::ArrowDown, egui::Modifiers::ALT));
            assert!(matches!(app.popup.as_ref().unwrap().items[0].cmd, Some(Cmd::HistoryGoto(1))));
            draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        }
    }

    #[test]
    fn start_menu_offers_wsl_only_when_the_launcher_and_a_distribution_are_available() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.open_main_menu(6);
        let items = &app.popup.as_ref().unwrap().items;
        let wsl = items.iter().find(|item| matches!(&item.cmd, Some(Cmd::RunButton { button, .. }) if button.params == crate::params::WSL_WORKING_DIR));
        assert_eq!(wsl.map(|item| item.label.as_str()), crate::win::wsl::launcher().map(|_| "Windows Subsystem for Linux"));
        app.popup = None;
        app.exec(&ctx, Cmd::ConfigureStartMenu);
        let render = |app: &mut App| render_frame(app, &ctx, egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 960.0))), ..Default::default()
        });
        render(&mut app);
        let frame = render(&mut app);
        dialog_label(&frame, "Windows Subsystem for Linux");
    }

    #[test]
    fn start_explorer_launch_uses_the_system_program_and_the_configured_directory() {
        let dir = tempfile::tempdir().unwrap();
        let start = dir.path().join("Другая папка");
        std::fs::create_dir(&start).unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.open_main_menu(6);
        let popup = app.popup.take().unwrap();
        let action = popup.items.into_iter().find(|item| item.label == "Explorer Here").unwrap().cmd;
        let Some(Cmd::RunButton { mut button, dropped }) = action else { panic!("expected a program launcher"); };
        assert_eq!(button.params, crate::params::WORKING_DIR);
        button.params.insert_str(0, "? ");
        button.path = start.to_string_lossy().into_owned();
        button.iconic = -1;
        app.exec(&ctx, Cmd::RunButton { button, dropped });
        let Some(crate::dialogs::Dialog::RunParams(run)) = &app.dialog else { panic!("expected the parameter prompt"); };
        assert_eq!(run.program, format!(r"{}\explorer.exe", std::env::var("SystemRoot").unwrap()));
        assert_eq!(run.dir.as_deref(), Some(start.as_path()));
        assert_eq!(run.args, format!("\"{}\"", start.display()));
        assert_eq!(run.show, 3);
    }

    #[test]
    fn start_menu_editor_saves_and_cancels_through_the_menu_and_preserves_shortcuts() {
        use egui::Modifiers;

        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        std::fs::write(app.user_command_file(), "[user]\nmenu1=-&Tools\nmenu2=&Brief view\ncmd2=cm_SrcShort\nkey2=Ctrl+Shift+K\nmenu3=--\n").unwrap();
        let open = |app: &mut App| {
            draw_frame(app, &ctx, modified_key(Key::S, Modifiers::ALT));
            let popup = app.popup.as_ref().expect("Start menu");
            assert_eq!(popup.start_route, Some(vec![]));
            assert!(popup.items.iter().any(|item| item.cmd == Some(Cmd::ConfigureMainMenu)));
        };
        let select = |app: &mut App, command| {
            let popup = app.popup.as_mut().unwrap();
            popup.sel = popup.items.iter().position(|item| item.cmd.as_ref() == Some(&command)).unwrap();
            popup.reveal_selection = false;
            draw_frame(app, &ctx, dialog_key(Key::Enter));
        };
        let render = |app: &mut App, events| render_frame(app, &ctx, egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 960.0))), events, ..Default::default()
        });
        let click = |app: &mut App, label| {
            render(app, vec![]);
            let pos = dialog_label(&render(app, vec![]), label);
            for pressed in [true, false] { render(app, pointer_button(pos, pressed, Modifiers::NONE)); }
        };

        open(&mut app);
        draw_frame(&mut app, &ctx, dialog_key(Key::T));
        assert_eq!(app.popup.as_ref().unwrap().start_route.as_deref().map(<[_]>::len), Some(1));
        assert!(app.popup.as_ref().unwrap().items.iter().any(|item| item.detail == "Ctrl+Shift+K"));
        draw_frame(&mut app, &ctx, dialog_key(Key::ArrowLeft));
        assert_eq!(app.popup.as_ref().unwrap().start_route, Some(vec![]));
        select(&mut app, Cmd::ConfigureStartMenu);
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::StartMenu(_))));

        click(&mut app, "Command Prompt");
        click(&mut app, "Delete item");
        click(&mut app, "Cancel");
        open(&mut app);
        assert!(app.popup.as_ref().unwrap().items.iter().any(|item| item.label == "Command Prompt"));
        select(&mut app, Cmd::ConfigureStartMenu);
        click(&mut app, "Command Prompt");
        click(&mut app, "Delete item");
        click(&mut app, "OK");
        assert!(app.dialog.is_none());

        open(&mut app);
        assert!(!app.popup.as_ref().unwrap().items.iter().any(|item| item.label == "Command Prompt"));
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        draw_frame(&mut app, &ctx, modified_key(Key::K, Modifiers::CTRL | Modifiers::SHIFT));
        assert_eq!(app.atab().view, ViewMode::Brief);
    }

    #[test]
    fn start_menu_changes_main_menu_file_and_restores_the_default_layout() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let click = |app: &mut App, label| {
            draw_frame(app, &ctx, vec![]);
            let pos = dialog_label(&draw_frame(app, &ctx, vec![]), label);
            for pressed in [true, false] { draw_frame(app, &ctx, pointer_button(pos, pressed, egui::Modifiers::NONE)); }
        };
        app.open_main_menu(6);
        let popup = app.popup.as_mut().unwrap();
        popup.sel = popup.items.iter().position(|item| item.cmd == Some(Cmd::ConfigureMainMenu)).unwrap();
        popup.reveal_selection = false;
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));

        let Some(crate::dialogs::Dialog::Options { config, page: crate::dialogs::OptionsPage::MainMenu, .. }) = &mut app.dialog else {
            panic!("Expected the main menu settings");
        };
        config.main_menu_file = "custom.mnu".into();
        click(&mut app, "OK");
        assert!(app.custom_menu.is_none());
        assert!(app.dialog.is_some());

        std::fs::write(dir.path().join("custom.mnu"), "STARTMENU\nPOPUP \"&Tools\"\nMENUITEM \"&Brief\",cm_SrcShort\nEND_POPUP\n").unwrap();
        click(&mut app, "OK");
        assert!(app.dialog.is_none());
        assert!(app.custom_menu.as_ref().unwrap().0[0].starter);
        let saved = crate::config::Config::load(app.cfg.file.clone());
        assert_eq!(saved.main_menu_file, "custom.mnu");

        app.exec(&ctx, Cmd::ConfigureMainMenu);
        click(&mut app, "Use default menu");
        click(&mut app, "OK");
        assert!(app.custom_menu.is_none());
        assert!(crate::config::Config::load(app.cfg.file.clone()).main_menu_file.is_empty());
    }

    #[test]
    fn start_menu_can_record_a_shortcut_and_drag_an_entry_into_a_submenu() {
        use egui::{Event, Modifiers};

        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        std::fs::write(app.user_command_file(), "[user]\nMCommanderStartMenu=1\nmenu1=-Tools\nmenu2=--\nmenu3=Brief view\ncmd3=cm_SrcShort\n").unwrap();
        app.exec(&ctx, Cmd::ConfigureStartMenu);
        let render = |app: &mut App, events| render_frame(app, &ctx, egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 960.0))), events, ..Default::default()
        });
        let click = |app: &mut App, label| {
            render(app, vec![]);
            let pos = dialog_label(&render(app, vec![]), label);
            for pressed in [true, false] { render(app, pointer_button(pos, pressed, Modifiers::NONE)); }
        };
        click(&mut app, "Brief view");
        click(&mut app, "Record shortcut");
        render(&mut app, modified_key(Key::K, Modifiers::CTRL | Modifiers::SHIFT));

        let frame = render(&mut app, vec![]);
        let from = dialog_label(&frame, "Brief view");
        let target = dialog_label(&frame, "▾ Tools");
        render(&mut app, pointer_button(from, true, Modifiers::NONE));
        render(&mut app, vec![Event::PointerMoved(target)]);
        render(&mut app, pointer_button(target, false, Modifiers::NONE));
        click(&mut app, "OK");
        assert!(app.dialog.is_none());

        let menu = crate::start_menu::Menu::load(&app.user_command_file()).unwrap();
        assert_eq!(menu.popup(&[]).len(), 1);
        let children = menu.popup(&[0]);
        assert_eq!(children.len(), 1);
        assert_eq!((&*children[0].label, &*children[0].detail), ("Brief view", "Ctrl+Shift+K"));
        render(&mut app, modified_key(Key::K, Modifiers::CTRL | Modifiers::SHIFT));
        assert_eq!(app.atab().view, ViewMode::Brief);
    }

    #[test]
    fn start_menu_fields_fill_the_dialog_and_keep_buttons_visible_on_resize() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        app.exec(&ctx, Cmd::ConfigureStartMenu);
        let render = |app: &mut App, width, height| {
            let mut input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, height))), ..Default::default() };
            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(1.5);
            for _ in 0..3 { render_frame(app, &ctx, input.clone()); }
            render_frame(app, &ctx, input)
        };
        let field = |label| ctx.read_response(egui::Id::unique(("start-menu-field", label))).unwrap().rect;

        let wide = render(&mut app, 1000.0, 760.0);
        let title = field("Title");
        let command = field("Command");
        assert!(title.width() > 520.0 && command.width() > 380.0, "title {title:?}, command {command:?}");
        for label in ["Parameters", "Start path"] {
            let rect = field(label);
            assert!((rect.left() - title.left()).abs() < 2.0 && (rect.right() - title.right()).abs() < 2.0, "{label}: {rect:?}");
        }
        let choose = dialog_label(&wide, "Choose...");
        assert!(choose.x > command.right() && (choose.y - command.center().y).abs() < 4.0, "Choose button at {choose:?}, command field {command:?}");
        let (first, _) = painted_text(&wide, Rect::EVERYTHING).find(|(text, _)| text.galley.text() == "Command Prompt").unwrap();
        assert!(first.pos.x < title.left(), "command list should align its labels to the left");

        let short = render(&mut app, 640.0, 420.0);
        assert!(field("Title").width() > 360.0);
        assert!(field("Shortcut key").width() > 260.0);
        for label in ["OK", "Cancel"] {
            assert!(ctx.content_rect().contains(dialog_label(&short, label)), "{label} must remain on screen");
        }

        let narrow = render(&mut app, 365.0, 680.0);
        let command = field("Command");
        assert!(command.width() > 240.0 && (command.width() - field("Title").width()).abs() < 2.0);
        assert!(dialog_label(&narrow, "Choose...").y > command.bottom(), "actions should fit on a separate line");
        assert!(ctx.content_rect().contains(dialog_label(&narrow, "Cancel")));
    }

    #[test]
    #[ignore = "requires a Windows user with an accessible WSL distribution"]
    fn live_linux_place_opens_wsl_and_returns_to_the_distro_list() {
        use crate::win::places;
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let distro = places::wsl_distributions().into_iter().next().expect("a registered WSL distribution");
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let side = Side::Left;
        let wait = |app: &mut App| {
            let deadline = Instant::now() + Duration::from_secs(30);
            while app.tab(side).loading.is_some() {
                draw_frame(app, &ctx, vec![]);
                assert!(Instant::now() < deadline, "WSL listing timed out");
                std::thread::sleep(Duration::from_millis(10));
            }
            if let Some(crate::dialogs::Dialog::Message { text, .. }) = &app.dialog {
                panic!("{text}");
            }
        };
        let other = app.tab(side.other()).loc.clone();
        app.exec(&ctx, Cmd::PlacesMenu(side));
        let place = app.popup.take().unwrap().items.into_iter().find(|item| item.label == "Linux").unwrap().cmd.unwrap();
        app.exec(&ctx, place);
        wait(&mut app);
        let linux = app.tab(side).loc.clone();
        assert!(matches!(&linux, Location::Shell { name, .. } if name == places::LINUX));
        let index = app.tab(side).index_of(&distro).unwrap();
        app.open_entry(side, index, false);
        wait(&mut app);
        let tab = app.tab(side);
        assert_eq!(tab.loc, Location::fs(format!(r"\\{}\{distro}\", places::wsl_host())));
        assert!(tab.entries.iter().any(|entry| entry.is_dir && !entry.is_parent));
        app.exec(&ctx, Cmd::Parent);
        wait(&mut app);
        assert_eq!(app.tab(side).loc, linux);
        assert_eq!(app.tab(side).cursor_entry().unwrap().name, distro);
        assert_eq!(app.tab(side.other()).loc, other);
    }

    #[test]
    #[ignore = "requires an interactive Windows profile with available personal folders and network discovery"]
    fn live_panel_places_open_in_the_selected_tab() {
        use crate::win::places::{self, Place};
        use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let wait = |app: &mut App, label: &str| {
            let start = std::time::Instant::now();
            while app.atab().loading.is_some() {
                assert!(start.elapsed().as_secs() < 45, "{label} timed out");
                std::thread::sleep(std::time::Duration::from_millis(25));
                draw_frame(app, &ctx, vec![]);
            }
            if let Some(crate::dialogs::Dialog::Message { text, .. }) = &app.dialog {
                panic!("{label}: {text}");
            }
            assert!(app.dialog.is_none() && app.atab().error.is_none(), "{label}");
        };
        draw_frame(&mut app, &ctx, vec![]);
        for (index, (label, place)) in places::entries().enumerate() {
            let side = if index % 2 == 0 { Side::Left } else { Side::Right };
            let other = app.tab(side.other()).loc.clone();
            let tab_id = app.tab(side).id;
            let anchor = ctx.read_response(egui::Id::unique(("hdrplaces", side.index()))).unwrap();
            for pressed in [true, false] {
                draw_frame(&mut app, &ctx, pointer_button(anchor.rect.center(), pressed, egui::Modifiers::NONE));
            }
            draw_frame(&mut app, &ctx, vec![]);
            for _ in 0..index {
                draw_frame(&mut app, &ctx, dialog_key(Key::ArrowDown));
            }
            let menu = app.popup.as_ref().unwrap();
            assert_eq!(menu.items[menu.sel].cmd, Some(Cmd::OpenPlace(side, place)));
            draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
            wait(&mut app, label);
            assert_eq!(app.active, side);
            assert_eq!(app.atab().id, tab_id);
            assert_eq!(app.tab(side.other()).loc, other);
            let tab = app.atab();
            let count = tab.entries.iter().filter(|e| !e.is_parent).count();
            println!("{label}: {count} entries, {} virtual targets", tab.entries.iter().filter(|e| e.navigation().is_some()).count());
            match place {
                Place::Folder(id) => assert_eq!(tab.loc, Location::fs(places::folder_path(&id).unwrap())),
                Place::Network => assert_eq!(tab.loc, Location::Network(None)),
                Place::Shell(id) => {
                    assert!(matches!(&tab.loc, Location::Shell { name, .. } if name == id));
                    assert!(tab.entries[0].is_parent);
                    if label == "Recycle Bin" {
                        assert!(tab.entries.iter().all(|e| e.full_path.is_none() && e.navigation().is_none() && (e.is_parent || e.shell_id().is_some())));
                        println!("  {} dated items, {} non-empty files", tab.entries.iter().filter(|e| e.modified.is_some()).count(),
                            tab.entries.iter().filter(|e| e.size > 0).count());
                    }
                    if matches!(label, "This PC" | "Libraries" | "Control Panel") {
                        let parent = tab.loc.clone();
                        let i = tab.entries.iter().position(|e| e.navigation().is_some_and(|target| {
                            label != "This PC" || target.drive_letter() == Location::fs(dir.path()).drive_letter()
                        })).expect(label);
                        app.open_entry(side, i, false);
                        wait(&mut app, label);
                        assert_ne!(app.atab().loc, parent, "{label}");
                        println!("  Child opened with {} entries", app.atab().entries.len());
                        app.exec(&ctx, Cmd::Parent);
                        wait(&mut app, label);
                        assert_eq!(app.atab().loc, parent);
                    }
                }
            }
        }
        unsafe { CoUninitialize() };
    }

    #[test]
    fn wlx_uses_the_registered_plugin_from_f3_and_quick_view() {
        use crate::plugins::lister::tests::{Parent, fixture};
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().unwrap();
        let parent = Parent::new();
        let plugin = fixture(dir.path());
        std::fs::write(dir.path().join("한글.wlxtest"), "WLX sample").unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.hwnd = Some(parent.0);
        app.cfg.plugins = vec![plugin];
        let index = app.atab().index_of("한글.wlxtest").unwrap();
        app.atab_mut().set_cursor(index);
        app.exec(&ctx, Cmd::View);
        let lister_ctx = egui::Context::default();
        let palette = app.pal.clone();
        let viewer = app.viewers.first_mut().unwrap();
        let mut frame = lister_ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(viewer.show_root(ui, &palette, Some(parent.0)));
        });
        frame.textures_delta.clear();
        assert_eq!(viewer.active_plugin(), Some(0));
        app.viewers.clear();
        app.exec(&ctx, Cmd::ViewInternal(false));
        let viewer = app.viewers.first_mut().unwrap();
        lister_ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(viewer.show_root(ui, &palette, Some(parent.0)));
        }).textures_delta.clear();
        assert!(viewer.active_plugin().is_none());
        app.viewers.clear();
        app.exec(&ctx, Cmd::QuickView);
        let limit = Instant::now() + Duration::from_secs(3);
        while app.panel_preview.wlx.active().is_none() {
            draw_frame(&mut app, &ctx, vec![]);
            assert!(Instant::now() < limit, "Quick view did not open the registered WLX");
            std::thread::sleep(Duration::from_millis(5));
        }
        use windows::Win32::{Foundation::{WPARAM,LPARAM}, UI::WindowsAndMessaging::{GetWindow,GW_CHILD,SendMessageW, WM_COMMAND}};
        let source=app.active;
        unsafe {
            let container=parent.container();
            let child=GetWindow(container,GW_CHILD).unwrap();
            SendMessageW(container,WM_COMMAND,Some(WPARAM(0xfff8_0000)),Some(LPARAM(child.0 as isize)));
        }
        draw_frame(&mut app,&ctx,vec![]);
        assert!(crate::quick_preview::WindowState::focused(&ctx));
        assert_eq!(app.active,source);
        app.exec(&ctx, Cmd::QuickView);
        assert!(app.panel_preview.wlx.active().is_none());
        app.exec(&ctx, Cmd::QuickViewBuiltin { separate: false });
        draw_frame(&mut app, &ctx, vec![]);
        assert!(app.quick_view && app.panel_preview.wlx.active().is_none());
    }

    #[test]
    fn path_header_completes_unicode_folder_before_navigating() {
        use std::time::{Duration, Instant};
        let temp = tempfile::tempdir().unwrap();
        let child = temp.path().join("한 папка Ⅳ");
        std::fs::create_dir(&child).unwrap();
        std::fs::write(temp.path().join("한 file.txt"), b"file").unwrap();
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        app.cfg.auto_complete_paths = true;
        app.exec(&ctx, Cmd::EditPath(crate::commands::PanelRef::Left));
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, vec![egui::Event::Text("한".into())]);
        let until = Instant::now() + Duration::from_secs(3);
        while app.popup.is_none() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
            draw_frame(&mut app, &ctx, vec![]);
        }
        let popup = app.popup.as_ref().unwrap();
        assert!(matches!(popup.placement, PopupPlacement::PathCompletion(Some(Side::Left))));
        assert_eq!(popup.items.len(), 1);
        assert_eq!(popup.items[0].label, "한 папка Ⅳ\\");

        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert_eq!(app.path_edit.as_ref().unwrap().text, "한 папка Ⅳ\\");
        assert_eq!(app.tab(Side::Left).loc.fs_path(), Some(temp.path()));
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert!(app.path_edit.is_none());
        assert_eq!(app.tab(Side::Left).loc.fs_path(), Some(child.as_path()));
        assert_eq!(app.tab(Side::Right).loc.fs_path(), Some(temp.path()));
    }

    #[test]
    fn command_line_completes_unicode_directory_and_waits_for_execution() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("Проект Ⅳ");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(temp.path().join("Проекты.txt"), b"file").unwrap();
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        app.cmdline = "cd про".into();
        app.exec(&ctx, Cmd::FocusCmdLine);
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, modified_key(Key::Space, egui::Modifiers::CTRL));
        let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while app.popup.is_none() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(5));
            draw_frame(&mut app, &ctx, vec![]);
        }
        let popup = app.popup.as_ref().unwrap();
        assert!(matches!(popup.placement, PopupPlacement::PathCompletion(None)));
        assert_eq!(popup.items.len(), 1);
        draw_frame(&mut app, &ctx, modified_key(Key::Enter, egui::Modifiers::NONE));
        assert_eq!(app.cmdline, "cd \"Проект Ⅳ\\\"");
        assert_eq!(app.atab().loc.fs_path(), Some(temp.path()));
        draw_frame(&mut app, &ctx, modified_key(Key::Enter, egui::Modifiers::NONE));
        assert_eq!(app.atab().loc.fs_path(), Some(folder.as_path()));

        app.run_command_line("cd \"%commander_ini_path%\"", false);
        assert_eq!(app.atab().loc.fs_path(), Some(temp.path()));
        assert_eq!(app.cfg.cmd_history[0], "cd \"%commander_ini_path%\"");
        app.go(Side::Left, Location::fs(&folder), None);
        draw_frame(&mut app, &ctx, modified_key(Key::O, egui::Modifiers::CTRL | egui::Modifiers::SHIFT));
        assert_eq!(app.cmdline, Location::fs(&folder).display());
        assert_eq!(app.active, Side::Right);
    }

    #[test]
    fn absolute_cd_completion_can_cycle_with_tab_and_continues_inside_quotes() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("Проект A");
        let second = dir.path().join("Проект B");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.cfg.complete_tab = 1;
        app.cmdline = format!("cd \"{}\\", dir.path().display());
        app.exec(&ctx, Cmd::FocusCmdLine);
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, vec![egui::Event::Text("Про".into())]);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while app.popup.is_none() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(5));
            draw_frame(&mut app, &ctx, vec![]);
        }
        assert_eq!(app.popup.as_ref().unwrap().items.len(), 2);
        draw_frame(&mut app, &ctx, modified_key(Key::Tab, egui::Modifiers::NONE));
        draw_frame(&mut app, &ctx, modified_key(Key::Enter, egui::Modifiers::NONE));
        assert_eq!(app.cmdline, format!("cd \"{}\\\"", second.display()));
        draw_frame(&mut app, &ctx, vec![egui::Event::Text("sub".into())]);
        assert_eq!(app.cmdline, format!("cd \"{}\\sub\"", second.display()));
    }

    #[test]
    fn command_line_cd_tilde_opens_the_windows_profile_in_the_active_panel() {
        let home = std::path::PathBuf::from(std::env::var_os("USERPROFILE").unwrap());
        let dir = tempfile::tempdir().unwrap();
        let start = Location::fs(dir.path());
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        for line in ["cd ~", r#"CD /D "~""#] {
            app.go(Side::Right, start.clone(), None);
            draw_frame(&mut app, &ctx, vec![]);
            draw_frame(&mut app, &ctx, vec![egui::Event::Text(line.into())]);
            draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
            assert!(app.dialog.is_none());
            assert_eq!(app.tab(Side::Right).loc, Location::fs(&home), "{line}");
            assert_eq!(app.tab(Side::Left).loc, start);
        }
    }

    #[test]
    fn options_sidebar_rows_have_hand_cursor_and_expand_without_changing_the_page() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        app.exec(&ctx, Cmd::Options);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1200., 960.));
        let render = |app: &mut App, events| render_frame(app, &ctx, egui::RawInput {
            screen_rect: Some(screen), events, ..Default::default()
        });
        let click = |app: &mut App, pos| {
            let frame = render(app, vec![egui::Event::PointerMoved(pos)]);
            assert_eq!(frame.platform_output.cursor_icon, egui::CursorIcon::PointingHand, "at {pos:?}");
            for pressed in [true, false] {
                render(app, pointer_button(pos, pressed, egui::Modifiers::NONE));
            }
            render(app, vec![])
        };
        render(&mut app, vec![]);
        let frame = render(&mut app, vec![]);
        let group = dialog_label(&frame, "Appearance");
        let child = dialog_label(&frame, "Language and menu");
        let search = dialog_label(&frame, "Search settings…");
        let edit = render(&mut app, vec![egui::Event::PointerMoved(search)]);
        assert_eq!(edit.platform_output.cursor_icon, egui::CursorIcon::Text);
        let frame = click(&mut app, group + vec2(92., 0.));
        assert!(!painted_text(&frame, screen).any(|(t, _)| t.galley.text() == "Language and menu"));
        assert!(dialog_label(&frame, "Interface scale").x > child.x);
        let frame = click(&mut app, group);
        assert_eq!(dialog_label(&frame, "Language and menu"), child);
        let frame = click(&mut app, child);
        assert!(dialog_label(&frame, "Main menu file (.mnu)").x > child.x);
        let ok = dialog_label(&frame, "OK");
        let cancel = dialog_label(&frame, "Cancel");
        assert!((ok.y - cancel.y).abs() < 1.);
        let window = ctx.memory(|memory| memory.area_rect(egui::Id::unique("dlg-options"))).unwrap();
        assert!((window.bottom() - ok.y - 27.).abs() <= 4., "{window:?} {ok:?}");

        render(&mut app, modified_key(Key::F, egui::Modifiers::CTRL));
        render(&mut app, vec![egui::Event::Text("VerifyCopy".into())]);
        render(&mut app, dialog_key(Key::Enter));
        let frame = render(&mut app, vec![]);
        let leaf = dialog_label(&frame, "Copy and sound");
        let field = dialog_label(&frame, "Verify after copying");
        assert!(leaf.x < field.x && leaf.x < window.left() + 240.);
        let focus = ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id)).unwrap();
        assert!(focus.rect.contains(field));
        let original = app.cfg.verify_copy;
        click(&mut app, focus.rect.right_center() - vec2(12., 0.));
        assert!(matches!(&app.dialog, Some(crate::dialogs::Dialog::Options {config, ..}) if config.verify_copy != original));
        for pressed in [true, false] {
            render(&mut app, pointer_button(cancel, pressed, egui::Modifiers::NONE));
        }
        assert!(app.dialog.is_none());
        assert_eq!(app.cfg.verify_copy, original);
    }

    #[test]
    fn options_scroll_in_a_short_window_and_expand_after_resize() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let short = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 420.0));
        let tall = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 1000.0));
        let render = |app: &mut App, screen, events| {
            let mut input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(1.75);
            render_frame(app, &ctx, input)
        };
        let label_rect = |frame: &egui::FullOutput, screen, label| {
            painted_text(frame, screen)
                .find(|(text, clip)| text.galley.text() == label && clip.contains(text.pos + text.galley.size() * 0.5))
                .map(|(text, clip)| (text.pos + text.galley.size() * 0.5, clip))
        };

        app.exec(&ctx, Cmd::Options);
        render(&mut app, short, vec![]);
        let frame = render(&mut app, short, vec![]);
        let (title, _) = label_rect(&frame, short, "Options").expect("The title must fit in the window");
        let (display, _) = label_rect(&frame, short, "Appearance").expect("The first settings group must fit");
        assert!(display.y - title.y > 18.0, "The title must stay above the settings");
        let (_, fields_clip) = label_rect(&frame, short, "Theme").unwrap();
        let (ok, _) = label_rect(&frame, short, "OK").unwrap();
        assert!(ok.y - fields_clip.bottom() < 36.0, "The buttons must follow the scroll area");
        assert!(label_rect(&frame, short, "Cancel").is_some());
        assert!(label_rect(&frame, short, "Session and history").is_none());

        render(&mut app, short, vec![
            egui::Event::PointerMoved(display),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, -2500.0), phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel, modifiers: egui::Modifiers::NONE,
            },
        ]);
        let frame = render(&mut app, short, vec![]);
        assert!(label_rect(&frame, short, "Session and history").is_some());
        assert!(label_rect(&frame, short, "OK").unwrap().0.distance(ok) < 4.0);

        render(&mut app, tall, vec![]);
        let frame = render(&mut app, tall, vec![]);
        assert!(label_rect(&frame, tall, "Theme").is_some());
        assert!(label_rect(&frame, tall, "Interface scale").is_some());
        assert!(label_rect(&frame, tall, "Viewer and editor").is_none());
        let (group, _) = label_rect(&frame, tall, "Programs and plugins").unwrap();
        for pressed in [true, false] {
            render(&mut app, tall, pointer_button(group, pressed, egui::Modifiers::NONE));
        }
        let frame = render(&mut app, tall, vec![]);
        let (programs, _) = label_rect(&frame, tall, "Viewer and editor").unwrap();
        for pressed in [true, false] {
            render(&mut app, tall, pointer_button(programs, pressed, egui::Modifiers::NONE));
        }
        let frame = render(&mut app, tall, vec![]);
        assert!(label_rect(&frame, tall, "Viewer (F3)").is_some());
        assert!(label_rect(&frame, tall, "Command prompt").is_some());
        assert!(label_rect(&frame, tall, "Archive tools").is_none());
        let (network, _) = label_rect(&frame, tall, "Network and archives").unwrap();
        for pressed in [true, false] {
            render(&mut app, tall, pointer_button(network, pressed, egui::Modifiers::NONE));
        }
        let frame = render(&mut app, tall, vec![]);
        assert!(label_rect(&frame, tall, "Archive tools").is_some());
        let (profile, _) = painted_text(&frame, tall).find(|(t, _)| t.galley.text().starts_with("Profile   ")).unwrap();
        let (ok, _) = label_rect(&frame, tall, "OK").unwrap();
        assert!((ok.y - profile.pos.y).abs() < 24.0);
    }

    #[test]
    fn saved_connections_actions_align_with_the_dialog_footer_at_each_width() {
        use crate::remote::{ConnParams, Protocol, sites::Site};

        for (size, zoom) in [(vec2(900.0, 500.0), 1.0), (vec2(640.0, 420.0), 1.4)] {
            let dir = tempfile::tempdir().unwrap();
            let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
            app.cfg.sites = vec![Site::new(&"Long connection name ".repeat(8), ConnParams::new(Protocol::Sftp, "localhost"))];
            app.exec(&ctx, Cmd::FtpConnect);
            ctx.set_zoom_factor(zoom);
            ctx.all_styles_mut(|style| style.animation_time = 0.0);
            let screen = Rect::from_min_size(Pos2::ZERO, size / zoom);
            let draw = |app: &mut App, events| {
                let mut input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
                input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(1.75);
                render_frame(app, &ctx, input)
            };
            for _ in 0..3 {
                draw(&mut app, vec![]);
            }
            let frame = draw(&mut app, vec![]);
            let button = |label, width: f32| {
                let point = dialog_label(&frame, label);
                frame.shapes.iter().find_map(|clipped| match &clipped.shape {
                    egui::Shape::Rect(shape) if (22.0..=26.0).contains(&shape.rect.height())
                        && (shape.rect.width() - width).abs() <= 1.0 && shape.rect.contains(point) && clipped.clip_rect.contains(point) => Some(shape.rect),
                    _ => None,
                }).unwrap_or_else(|| panic!("Missing visible button {label} at {zoom}"))
            };
            let close = button("Close", 84.0);
            let connect = button("Connect", 140.0);
            let dialog = ctx.memory(|memory| memory.area_rect(egui::Id::unique("dlg-sites"))).unwrap();
            assert!(screen.contains_rect(dialog), "{dialog:?} does not fit in {screen:?}");
            assert!((12.0..=16.0).contains(&(dialog.right() - close.right())), "{dialog:?}, {close:?}");
            for label in ["Connect", "New connection...", "Duplicate", "Edit...", "Delete", "Import from TC"] {
                let action = button(label, 140.0);
                assert!((action.right() - close.right()).abs() <= 1.0, "{label}: {action:?} vs {close:?}");
                assert!((action.left() - connect.left()).abs() <= 1.0, "{label}: {action:?} vs {connect:?}");
            }
            for pressed in [true, false] {
                draw(&mut app, pointer_button(close.center(), pressed, egui::Modifiers::NONE));
            }
            assert!(app.dialog.is_none());
        }
    }

    #[test]
    fn dialogs_keep_actions_visible_at_the_minimum_window_height() {
        use crate::dialogs::{ConfirmAction, Dialog};
        use crate::remote::{ConnParams, Protocol, sites::Site};

        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 420.0));
        let long_text = (0..40).map(|i| format!("Line {i}")).collect::<Vec<_>>().join("\n");
        let entries = (0..40).map(|i| crate::config::HotlistEntry::path(
            format!("Folder {i}"), dir.path().to_string_lossy(),
        )).collect();
        app.cfg.sites = (0..40).map(|i| Site::new(&format!("Connection {i}"), ConnParams::new(Protocol::Ftp, "localhost"))).collect();

        for (dialog, title, action, scrolls) in [
            (Dialog::Message { title: "Short message".into(), text: "Done".into(), error: false }, "Short message", "OK", false),
            (Dialog::Message { title: "Long message".into(), text: long_text.clone(), error: false }, "Long message", "OK", true),
            (Dialog::Confirm { title: "Confirm operation".into(), text: long_text, action: ConfirmAction::Delete(vec![], true) }, "Confirm operation", "No", true),
            (Dialog::Keyboard, "Keyboard", "OK", true),
            (Dialog::Hotlist { entries, sel: 0, reveal: false }, "Directory hotlist", "OK", true),
            (Dialog::Sites { sel: 0 }, "Connect to server", "Close", true),
            (Dialog::Sync(Box::new(crate::sync::SyncTool::new(dir.path(), dir.path()))), "Synchronize directories", "Close", false),
        ] {
            app.dialog = Some(dialog);
            let draw = |app: &mut App| render_frame(app, &ctx, egui::RawInput { screen_rect: Some(screen), ..Default::default() });
            draw(&mut app);
            let frame = draw(&mut app);
            let visible = |label| painted_text(&frame, screen).any(|(text, clip)| {
                text.galley.text() == label && clip.contains(text.pos + text.galley.size() * 0.5)
            });
            assert!(visible(title), "{title}: title is clipped");
            assert!(visible(action), "{title}: {action} is clipped");
            let tracks = frame.shapes.iter().filter(|clipped| matches!(&clipped.shape, egui::Shape::Rect(shape)
                if shape.fill == app.pal.scrollbar_track && shape.rect.height() > 48.0
                && (shape.rect.width() - COMPACT_SCROLL_W).abs() < 1.0)).count();
            assert_eq!(tracks, usize::from(scrolls), "{title}: unexpected scrollbars");
        }
    }

    #[test]
    fn command_line_cd_opens_a_unc_computer_in_the_active_panel() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, _ctx) = test_app(dir.path(), ViewMode::Brief);
        assert_eq!(app.active, Side::Right);

        for line in [r"cd \\localhost", r#"CD /d "\\localhost\""#, r"cd \\\localhost"] {
            let local = Location::fs(dir.path().to_path_buf());
            app.tab_mut(Side::Right).loc = local.clone();
            app.run_command_line(line, false);

            let network = Location::Network(Some("localhost".into()));
            assert_eq!(app.tab(Side::Right).loc, network, "{line}");
            assert_eq!(app.tab(Side::Right).loading.as_ref(), Some(&network));
            assert_eq!(app.tab(Side::Left).loc, local);
        }
    }

    #[test]
    fn menu_key_edits_copy_target_without_submitting_the_dialog() {
        use crate::dialogs::Dialog;

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("пример.txt"), b"").unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let render = |app: &mut App, events| draw_frame(app, &ctx, events);
        app.atab_mut().set_cursor(1);
        app.exec(&ctx, Cmd::Copy);
        let id = egui::Id::unique("dlg-transfer-target");
        render(&mut app, vec![]);
        render(&mut app, vec![]);
        for key in [Key::Menu, Key::F10] {
            let mut events = dialog_key(key);
            if key == Key::F10 {
                for event in &mut events {
                    if let egui::Event::Key { modifiers, .. } = event {
                        *modifiers = egui::Modifiers::SHIFT;
                    }
                }
            }
            render(&mut app, events);
            let frame = render(&mut app, vec![]);
            assert!(crate::text_edit::menu_open(&ctx, id));
            assert!(!command_line_menu_open(&ctx));
            if key == Key::Menu {
                render(&mut app, dialog_key(Key::Escape));
                assert!(ctx.memory(|m| m.has_focus(id)));
            } else {
                let focus = ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id)).unwrap();
                assert!(focus.rect.contains(dialog_label(&frame, "Cut")));
                render(&mut app, dialog_key(Key::Enter));
                let cut = render(&mut app, vec![]);
                assert!(cut.platform_output.commands.contains(&egui::OutputCommand::CopyText("пример.txt".into())));
                let Some(Dialog::Transfer { target, .. }) = &app.dialog else { panic!("Copy dialog closed") };
                assert!(target.ends_with('\\'));
            }
            assert!(!crate::text_edit::menu_open(&ctx, id));
            assert!(app.dialog.is_some() && app.jobs.is_empty());
        }
    }

    #[test]
    fn path_header_context_menu_targets_the_clicked_directory() {
        use egui::{Event, Modifiers, PointerButton};

        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        for side in [Side::Left, Side::Right] {
            let current = Location::fs(r"D:\GitHub\MCommander");
            app.tab_mut(side).loc = current.clone();
            let render = |app: &mut App, events| {
                let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(400.0, HEADER_H));
                let mut frame = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| path_header(app, ui, rect, side));
                frame.textures_delta.clear();
                frame
            };
            let frame = render(&mut app, vec![]);
            let text_rect = ctx.read_response(egui::Id::unique(("hdrpath", side.index()))).unwrap().rect;

            for (at, path, modifiers) in [
                (dialog_label(&frame, r"D:\"), r"D:\", Modifiers::NONE),
                (dialog_label(&frame, r"GitHub\"), r"D:\GitHub", Modifiers::SHIFT),
                (dialog_label(&frame, r"MCommander\"), r"D:\GitHub\MCommander", Modifiers::NONE),
                (dialog_label(&frame, "*.*"), r"D:\GitHub\MCommander", Modifiers::NONE),
                (text_rect.right_center() - vec2(8.0, 0.0), r"D:\GitHub\MCommander", Modifiers::NONE),
            ] {
                app.active = side.other();
                for pressed in [true, false] {
                    render(&mut app, vec![Event::PointerMoved(at), Event::PointerButton {
                        pos: at, button: PointerButton::Secondary, pressed, modifiers,
                    }]);
                }
                assert_eq!(std::mem::take(&mut app.pending), [Cmd::FolderContextMenu {
                    side, dir: path.into(), at, extended: modifiers.shift,
                }]);
                assert_eq!(app.active, side);
                assert_eq!(app.tab(side).loc, current);
                assert!(app.path_edit.is_none());
            }
        }
    }

    #[test]
    fn path_header_double_click_opens_the_hotlist_in_the_clicked_panel() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("Projects").join("MCommander");
        let favorite = dir.path().join("Favorite");
        std::fs::create_dir_all(&current).unwrap();
        std::fs::create_dir(&favorite).unwrap();

        for (side, same_frame) in [(Side::Left, false), (Side::Right, true)] {
            let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
            app.go(side, Location::fs(&current), None);
            app.active = side.other();
            let path = favorite.to_string_lossy().into_owned();
            app.cfg.hotlist.push(crate::config::HotlistEntry::path("Favorite", path.clone()));
            let render = |app: &mut App, time: f64, events| render_frame(app, &ctx, egui::RawInput {
                time: Some(time), events, screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1600.0, 500.0))),
                ..Default::default()
            });
            let frame = render(&mut app, 0.0, vec![]);
            let rect = ctx.read_response(egui::Id::unique(("hdrpath", side.index()))).unwrap().rect;
            let at = rect.right_center() - vec2(8.0, 0.0);
            assert!(painted_text(&frame, rect).all(|(text, _)| text.pos.x + text.galley.size().x < at.x));
            let click = || [true, false].into_iter().flat_map(|pressed| pointer_button(at, pressed, egui::Modifiers::NONE));
            let delay = ctx.options(|o| o.input_options.max_double_click_delay);
            if same_frame {
                render(&mut app, 1.0, click().chain(click()).collect());
            } else {
                render(&mut app, 1.0, click().collect());
                assert!(app.popup.is_none() && app.path_edit.is_none());
                assert_eq!(app.tab(side).loc, Location::fs(&current));
                render(&mut app, 1.0 + delay / 2.0, click().collect());
            }
            render(&mut app, 1.0 + delay * 2.0, vec![]);
            assert_eq!(app.active, side);
            assert_eq!(app.tab(side).loc, Location::fs(&current));
            assert!(app.path_edit.is_none());
            let popup = app.popup.as_ref().unwrap();
            assert!(matches!(popup.placement, PopupPlacement::Point(pos) if pos == at));
            assert_eq!(popup.items.iter().filter_map(|item| item.cmd.as_ref()).cloned().collect::<Vec<_>>(),
                [Cmd::GotoPath(path), Cmd::AddToHotlist, Cmd::ConfigureHotlist]);
            render(&mut app, 2.0 + delay * 2.0, dialog_key(Key::Enter));
            assert_eq!(app.tab(side).loc, Location::fs(&favorite));
            assert_eq!(app.tab(side.other()).loc, Location::fs(dir.path()));
        }
    }

    #[test]
    fn path_header_folder_click_navigates_without_waiting_for_a_double_click() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("Projects");
        let current = parent.join("MCommander");
        std::fs::create_dir_all(&current).unwrap();
        let (mut app, ctx) = test_app(&current, ViewMode::Brief);
        let frame = timed_frame(&mut app, &ctx, 0.0, vec![]);
        let at = dialog_label(&frame, r"Projects\");
        let events = [true, false].into_iter().flat_map(|pressed| pointer_button(at, pressed, egui::Modifiers::NONE)).collect();
        timed_frame(&mut app, &ctx, 1.0, events);
        assert_eq!(app.tab(Side::Left).loc, Location::fs(&parent));
        assert_eq!(app.tab(Side::Right).loc, Location::fs(&current));
        assert!(app.popup.is_none() && app.path_click.is_none());

        let frame = timed_frame(&mut app, &ctx, 2.0, vec![]);
        let rect = ctx.read_response(egui::Id::unique(("hdrpath", Side::Left.index()))).unwrap().rect;
        let at = rect.right_center() - vec2(8.0, 0.0);
        assert!(painted_text(&frame, rect).all(|(text, _)| text.pos.x + text.galley.size().x < at.x));
        let events = [true, false].into_iter().flat_map(|pressed| pointer_button(at, pressed, egui::Modifiers::NONE)).collect();
        timed_frame(&mut app, &ctx, 2.1, events);
        assert!(app.path_edit.is_none());
        let delay = ctx.options(|o| o.input_options.max_double_click_delay);
        timed_frame(&mut app, &ctx, 2.2 + delay, vec![]);
        assert!(app.path_edit.as_ref().is_some_and(|edit| edit.side == Side::Left && !edit.edit_mask));
    }

    #[test]
    fn header_navigation_closes_the_search_box_and_remembers_the_filter() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("Projects");
        let current = parent.join("MCommander");
        std::fs::create_dir_all(&current).unwrap();
        std::fs::write(current.join("readme.md"), b"").unwrap();
        let (mut app, ctx) = test_app(&current, ViewMode::Brief);
        app.active = Side::Left;
        draw_frame(&mut app, &ctx, modified_key(Key::S, egui::Modifiers::CTRL));
        let frame = draw_frame(&mut app, &ctx, vec![egui::Event::Text("read".into())]);
        assert_eq!(app.atab().search_text, "read");
        let at = dialog_label(&frame, r"Projects\");
        for pressed in [true, false] {
            draw_frame(&mut app, &ctx, pointer_button(at, pressed, egui::Modifiers::NONE));
        }
        assert_eq!(app.atab().loc, Location::fs(&parent));
        assert!(app.quick.is_none() && app.atab().search_text.is_empty());
        assert_eq!(app.last_filter, "read");
    }

    #[test]
    fn path_header_selects_the_mask_and_filters_only_the_clicked_panel() {
        use egui::{Event, Modifiers};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Мои файлы");
        std::fs::create_dir_all(root.join("src")).unwrap();
        for file in ["ba.txt", "a.txt", "test.exe"] {
            std::fs::write(root.join(file), b"").unwrap();
        }
        let (mut app, ctx) = test_app(&root, ViewMode::Brief);
        let click_mask = |app: &mut App, label: &str| {
            let frame = draw_frame(app, &ctx, vec![]);
            let pos = dialog_label(&frame, label);
            let events = [true, false].into_iter().flat_map(|pressed| pointer_button(pos, pressed, Modifiers::NONE)).collect();
            draw_frame(app, &ctx, events);
            assert!(app.path_edit.is_some() && app.popup.is_none() && app.path_click.is_none());
            draw_frame(app, &ctx, vec![]);
            draw_frame(app, &ctx, vec![]);
            let id = egui::Id::unique(("path-edit", app.active.index()));
            let state = egui::TextEdit::load_state(&ctx, id).unwrap();
            let field = &app.path_edit.as_ref().unwrap().text;
            assert_eq!(field, &format!("{}{label}", app.atab().loc.display()));
            assert_eq!(state.cursor.char_range().unwrap().slice_str(field), label);
        };
        draw_frame(&mut app, &ctx, vec![]);
        click_mask(&mut app, "*.*");
        let side = app.active;
        draw_frame(&mut app, &ctx, vec![Event::Text("?a.*".into())]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert!(app.path_edit.is_none());
        assert_eq!(app.atab().filter, FileFilter::Custom("?a.*".into()));
        assert!(app.atab().index_of("src").is_some() && app.atab().entries[0].is_parent);
        assert!(app.atab().index_of("ba.txt").is_some() && app.atab().index_of("a.txt").is_none());
        assert!(app.tab(side.other()).index_of("a.txt").is_some());
        click_mask(&mut app, "?a.*");
        draw_frame(&mut app, &ctx, dialog_key(Key::Backspace));
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert_eq!(app.atab().filter, FileFilter::All);
        assert!(app.atab().index_of("test.exe").is_some());
    }

    #[test]
    fn hotlist_import_restores_nested_menus_commands_and_both_panel_paths() {
        let root = tempfile::tempdir().unwrap();
        let left = root.path().join("Два слова");
        let right = root.path().join("Target");
        std::fs::create_dir(&left).unwrap();
        std::fs::create_dir(&right).unwrap();
        let (mut app, ctx) = test_app(root.path(), ViewMode::Brief);
        let ini = crate::ini::Ini::parse(&format!(
            "[DirMenu]\nmenu1=-Work\nmenu2=-Nested\nmenu3=Two panels\ncmd3=Cd \"{}\"\npath3=cd \"{}\"\nmenu4=Brief\ncmd4=cm_SrcShort\nmenu5=--\nmenu6=--\n",
            left.display(), right.display(),
        ));
        app.cfg.import_tc(&ini);
        app.cfg.save().unwrap();
        assert_eq!(crate::config::Config::load(app.cfg.file.clone()).hotlist, app.cfg.hotlist);

        app.active = Side::Left;
        app.exec(&ctx, Cmd::Hotlist);
        for title in ["Work", "Nested", "Two panels"] {
            let command = app.popup.take().unwrap().items.into_iter().find(|item| item.label == title).unwrap().cmd.unwrap();
            app.exec(&ctx, command);
        }
        assert_eq!(app.active, Side::Left);
        assert_eq!(app.tab(Side::Left).loc.fs_path().unwrap(), left);
        assert_eq!(app.tab(Side::Right).loc.fs_path().unwrap(), right);

        app.exec(&ctx, Cmd::Full);
        app.exec(&ctx, Cmd::ApplyHotlist(app.cfg.hotlist[3].clone()));
        assert_eq!(app.tab(Side::Left).view, ViewMode::Brief);
    }

    #[test]
    fn hotlist_editor_edits_the_selected_entry_and_saves_only_on_ok() {
        use crate::config::{Config, HotlistEntry};
        use egui::{Event, Modifiers};

        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let original = [
            HotlistEntry::path("First shortcut", r"D:\First"),
            HotlistEntry::path("Second shortcut", r"\\server\Second"),
        ];
        app.cfg.hotlist = original.to_vec();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 420.0));
        let render = |app: &mut App, events| render_frame(app, &ctx, egui::RawInput { screen_rect: Some(screen), events, ..Default::default() });
        let click_at = |app: &mut App, at| {
            for pressed in [true, false] {
                render(app, pointer_button(at, pressed, Modifiers::NONE));
            }
        };
        let click = |app: &mut App, label| {
            let frame = render(app, vec![]);
            click_at(app, dialog_label(&frame, label));
        };

        app.exec(&ctx, Cmd::ConfigureHotlist);
        render(&mut app, vec![]);
        click(&mut app, "Second shortcut");
        let frame = render(&mut app, vec![]);
        let text = |label| painted_text(&frame, Rect::EVERYTHING).any(|(text, _)| text.galley.text() == label);
        assert!(text(r"\\server\Second"));
        assert!(!text(r"D:\First"));
        click(&mut app, "Move up");
        assert!(matches!(&app.dialog, Some(crate::dialogs::Dialog::Hotlist { entries, sel: 0, .. }) if entries[0] == original[1]));
        click(&mut app, "Cancel");
        assert!(app.dialog.is_none());
        assert_eq!(app.cfg.hotlist, original);

        app.exec(&ctx, Cmd::ConfigureHotlist);
        render(&mut app, vec![]);
        click(&mut app, "Add item");
        render(&mut app, vec![Event::Text("Archive shortcut".into())]);
        click(&mut app, "OK");
        assert!(app.dialog.is_some());
        assert_eq!(app.cfg.hotlist, original);
        let at = ctx.read_response(egui::Id::unique("hotlist-path")).unwrap().rect.center();
        click_at(&mut app, at);
        render(&mut app, vec![Event::Text(r"D:\Archive".into())]);
        click(&mut app, "Add separator");
        click(&mut app, "Move up");
        click(&mut app, "OK");
        assert!(app.dialog.is_none());
        assert_eq!(app.cfg.hotlist[..2], original);
        assert_eq!(app.cfg.hotlist[2], HotlistEntry::path("-", ""));
        assert_eq!(app.cfg.hotlist[3], HotlistEntry::path("Archive shortcut", r"D:\Archive"));
        assert_eq!(Config::load(app.cfg.file.clone()).hotlist, app.cfg.hotlist);
    }

    #[test]
    fn path_header_accepts_masks_relative_paths_and_the_user_profile() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("Моя папка");
        std::fs::create_dir(&sub).unwrap();
        for file in ["app.EXE", "other.txt", "skip.txt"] {
            std::fs::write(sub.join(file), b"").unwrap();
        }
        let (mut app, _ctx) = test_app(dir.path(), ViewMode::Brief);
        let side = app.active;
        assert!(app.goto_typed_path(side, r".\Моя папка\*.exe"));
        assert_eq!(app.atab().loc, Location::fs(&sub));
        assert!(app.atab().index_of("app.EXE").is_some() && app.atab().index_of("other.txt").is_none());
        let history = app.atab().history.clone();
        assert!(app.goto_typed_path(side, "*.txt;*.exe | skip*"));
        assert_eq!(app.atab().history, history);
        assert!(app.atab().index_of("other.txt").is_some() && app.atab().index_of("skip.txt").is_none());
        assert!(!app.goto_typed_path(side, r"missing\*.rs"));
        assert_eq!(app.atab().loc, Location::fs(&sub));
        assert_eq!(app.atab().filter.mask(), "*.txt;*.exe | skip*");
        app.dialog = None;
        assert!(app.goto_typed_path(side, "*"));
        assert_eq!(app.atab().filter, FileFilter::All);
        assert!(app.goto_typed_path(side, "."));
        assert_eq!(app.atab().loc, Location::fs(&sub));
        assert!(app.goto_typed_path(side, ".."));
        assert_eq!(app.atab().loc, Location::fs(dir.path()));
        assert!(app.goto_typed_path(side, "~"));
        assert_eq!(app.atab().loc, Location::fs(std::env::var_os("USERPROFILE").unwrap()));
        assert!(app.goto_typed_path(side, r"~\*.md"));
        assert_eq!(app.atab().filter.mask(), "*.md");
    }

    #[test]
    fn path_header_applies_the_mask_to_the_new_tab_when_the_source_is_locked() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("release")).unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let side = app.active;
        app.atab_mut().locked_name = Some("locked".into());
        assert!(app.goto_typed_path(side, "*.txt"));
        assert!(app.goto_typed_path(side, r"release\*.exe"));
        assert_eq!(app.panels[side.index()].tabs[0].filter.mask(), "*.txt");
        assert_eq!(app.atab().filter.mask(), "*.exe");
        app.exec(&ctx, Cmd::ShowAll);
        assert_eq!(app.atab().filter, FileFilter::All);
    }

    #[test]
    fn path_menu_escape_restores_the_selected_path_without_navigation() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let side = app.active;
        let id = egui::Id::unique(("path-edit", side.index()));
        let original = app.atab().loc.clone();
        let path = "другой путь";
        app.path_edit = Some(PathEdit { side, text: path.into(), edit_mask: false, init: true });
        for events in [vec![], vec![], dialog_key(Key::Menu), vec![]] {
            draw_frame(&mut app, &ctx, events);
        }
        assert!(crate::text_edit::menu_open(&ctx, id));
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        draw_frame(&mut app, &ctx, vec![]);
        assert!(!crate::text_edit::menu_open(&ctx, id));
        assert!(ctx.memory(|m| m.has_focus(id)));
        let state = egui::TextEdit::load_state(&ctx, id).unwrap();
        assert_eq!(state.cursor.char_range().unwrap().slice_str(&app.path_edit.as_ref().unwrap().text), path);
        assert_eq!(app.atab().loc, original);
    }

    #[test]
    fn menu_targets_the_focused_field_and_disables_password_export() {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let mut user = "User".to_owned();
        let mut password = "secret".to_owned();
        let mut render = |events| {
            let mut ids = [egui::Id::NULL; 2];
            let mut frame = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                ids[0] = ui.add(crate::text_edit::field(&mut user, 200.0)).id;
                ids[1] = ui.add(crate::text_edit::field(&mut password, 200.0).password()).id;
            });
            frame.textures_delta.clear();
            (ids, frame)
        };
        let (ids, _) = render(vec![]);
        for (index, label) in [(0, "Copy"), (1, "Copy"), (1, "Cut")] {
            let id = ids[index];
            ctx.memory_mut(|m| m.request_focus(id));
            let mut state = egui::TextEdit::load_state(&ctx, id).unwrap();
            state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(4))));
            state.store(&ctx, id);
            render(dialog_key(Key::Menu));
            let (_, frame) = render(vec![]);
            assert!(crate::text_edit::menu_open(&ctx, id));
            assert!(!crate::text_edit::menu_open(&ctx, ids[1 - index]));
            let pos = dialog_label(&frame, label);
            for pressed in [true, false] {
                render(pointer_button(pos, pressed, egui::Modifiers::NONE));
            }
            let output = render(vec![]).1.platform_output.commands;
            if index == 0 {
                assert!(output.contains(&egui::OutputCommand::CopyText("User".into())));
            } else {
                assert!(!output.iter().any(|cmd| matches!(cmd, egui::OutputCommand::CopyText(_))));
            }
            render(dialog_key(Key::Escape));
        }
        assert_eq!(password, "secret");
    }

    #[test]
    fn rename_context_menu_edits_the_stem_without_selecting_or_renaming_files() {
        use egui::{Event, Modifiers, PointerButton};

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("пример.txt");
        std::fs::write(&source, b"").unwrap();
        for right_button_select in [true, false] {
            let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
            ctx.all_styles_mut(|style| style.animation_time = 0.0);
            app.cfg.right_button_select = right_button_select;
            app.cfg.rename_select_only_name = true;
            app.active = Side::Left;
            app.atab_mut().set_cursor(1);
            let render = |app: &mut App, events| draw_frame(app, &ctx, events);
            render(&mut app, vec![]);
            app.start_mouse_rename();
            render(&mut app, vec![]);
            let id = egui::Id::unique("inline-rename");
            let pos = ctx.read_response(id).unwrap().rect.center();
            for pressed in [true, false] {
                render(&mut app, vec![Event::PointerMoved(pos), Event::PointerButton { pos, button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE }]);
            }
            assert!(crate::text_edit::menu_open(&ctx, id));
            let frame = render(&mut app, vec![]);
            let delete = dialog_label(&frame, "Delete");
            for pressed in [true, false] {
                render(&mut app, pointer_button(delete, pressed, Modifiers::NONE));
            }
            render(&mut app, vec![]);
            assert_eq!(app.rename.as_ref().unwrap().text, ".txt");
            assert!(!app.atab().cursor_entry().unwrap().selected.get());
            assert!(app.jobs.is_empty() && source.exists());
        }
    }

    #[test]
    fn command_line_context_menu_edits_selected_text_and_escape_only_closes_menu() {
        use egui::{Event, Modifiers, PointerButton, text::{CCursor, CCursorRange}};

        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let render = |app: &mut App, events| draw_frame(app, &ctx, events);
        render(&mut app, vec![]);
        render(&mut app, vec![Event::Text("echo Привет".into())]);
        let id = egui::Id::unique("cmdline");
        let selection = CCursorRange::two(CCursor::new(5), CCursor::new(11));
        let mut state = egui::TextEdit::load_state(&ctx, id).unwrap();
        state.cursor.set_char_range(Some(selection));
        state.store(&ctx, id);
        render(&mut app, vec![]);

        let right_click = |app: &mut App| {
            let rect = ctx.read_response(id).unwrap().rect;
            let pos = pos2(rect.right() - 8.0, rect.center().y);
            for pressed in [true, false] {
                render(app, vec![Event::PointerMoved(pos), Event::PointerButton { pos, button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE }]);
            }
            assert!(command_line_menu_open(&ctx));
            render(app, vec![])
        };
        let click_item = |app: &mut App, frame: &egui::FullOutput, label| {
            let pos = dialog_label(frame, label);
            for pressed in [true, false] {
                render(app, pointer_button(pos, pressed, Modifiers::NONE));
            }
            assert!(!command_line_menu_open(&ctx));
            render(app, vec![])
        };
        let current_selection = || egui::TextEdit::load_state(&ctx, id).unwrap().cursor.char_range().unwrap();

        let frame = right_click(&mut app);
        for (label, shortcut) in [("Undo", "Ctrl+Z"), ("Cut", "Ctrl+X"), ("Copy", "Ctrl+C"), ("Paste", "Ctrl+V"), ("Delete", "Del"), ("Select All", "Ctrl+A")] {
            let item = dialog_label(&frame, label);
            let hint = dialog_label(&frame, shortcut);
            assert!(hint.x > item.x && (hint.y - item.y).abs() < 1.0);
        }
        assert_eq!(current_selection(), selection);
        let copied = click_item(&mut app, &frame, "Copy");
        assert!(copied.platform_output.commands.contains(&egui::OutputCommand::CopyText("Привет".into())));
        assert_eq!(app.cmdline, "echo Привет");
        assert!(ctx.memory(|m| m.has_focus(id)));

        let frame = right_click(&mut app);
        let deleted = click_item(&mut app, &frame, "Delete");
        assert_eq!(app.cmdline, "echo ");
        assert!(!deleted.platform_output.commands.iter().any(|cmd| matches!(cmd, egui::OutputCommand::CopyText(_))));

        let frame = right_click(&mut app);
        click_item(&mut app, &frame, "Undo");
        assert_eq!(app.cmdline, "echo Привет");

        let frame = right_click(&mut app);
        click_item(&mut app, &frame, "Select All");
        assert_eq!(current_selection().slice_str(&app.cmdline), "echo Привет");
        let frame = right_click(&mut app);
        let cut = click_item(&mut app, &frame, "Cut");
        assert!(app.cmdline.is_empty());
        assert!(cut.platform_output.commands.contains(&egui::OutputCommand::CopyText("echo Привет".into())));

        render(&mut app, vec![Event::Text("echo kept".into())]);
        right_click(&mut app);
        render(&mut app, dialog_key(Key::Escape));
        assert!(!command_line_menu_open(&ctx));
        assert_eq!(app.cmdline, "echo kept");
        assert!(app.dialog.is_none());

        let word = CCursorRange::two(CCursor::new(5), CCursor::new(9));
        ctx.data_mut(|data| data.insert_temp(id.with("context-edit"), Some((Some(word), Event::Paste("вставка".into())))));
        render(&mut app, vec![]);
        assert_eq!(app.cmdline, "echo вставка");
    }

    #[test]
    fn menu_key_opens_the_command_line_menu_and_supports_keyboard_selection() {
        use egui::{Event, Modifiers, text::{CCursor, CCursorRange}};

        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let render = |app: &mut App, events| draw_frame(app, &ctx, events);
        render(&mut app, vec![]);
        render(&mut app, dialog_key(Key::Menu));
        assert!(app.popup.is_some(), "The Menu key should use the file panel when idle");
        render(&mut app, dialog_key(Key::Escape));
        render(&mut app, vec![]);
        render(&mut app, vec![Event::Text("echo Привет".into())]);

        let id = egui::Id::unique("cmdline");
        let selection = CCursorRange::two(CCursor::new(5), CCursor::new(11));
        let mut state = egui::TextEdit::load_state(&ctx, id).unwrap();
        state.cursor.set_char_range(Some(selection));
        state.store(&ctx, id);
        assert!(ctx.pointer_hover_pos().is_none());

        render(&mut app, dialog_key(Key::Menu));
        let frame = render(&mut app, vec![]);
        assert!(command_line_menu_open(&ctx));
        assert!(app.popup.is_none());
        let copy = dialog_label(&frame, "Copy");
        let command = ctx.read_response(id).unwrap().rect;
        assert!(copy.y < command.top(), "The keyboard menu should fit above the command line");
        let copy_focused = || ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id)).is_some_and(|r| r.rect.contains(copy));
        for _ in 0..3 {
            if copy_focused() {
                break;
            }
            render(&mut app, dialog_key(Key::ArrowDown));
            render(&mut app, vec![]);
        }
        assert!(copy_focused());
        render(&mut app, dialog_key(Key::Enter));
        let copied = render(&mut app, vec![]);
        assert!(copied.platform_output.commands.contains(&egui::OutputCommand::CopyText("Привет".into())));
        assert_eq!(app.cmdline, "echo Привет");
        assert!(!command_line_menu_open(&ctx));

        for key in [Key::Menu, Key::F10] {
            let shifted = [true, false].map(|pressed| Event::Key {
                key, physical_key: Some(key), pressed, repeat: false, modifiers: Modifiers::SHIFT,
            });
            render(&mut app, shifted.into());
            render(&mut app, vec![]);
            assert!(command_line_menu_open(&ctx));
            assert!(app.popup.is_none());
            render(&mut app, dialog_key(Key::Escape));
            assert!(!command_line_menu_open(&ctx));
            assert!(ctx.memory(|m| m.has_focus(id)));
            assert_eq!(egui::TextEdit::load_state(&ctx, id).unwrap().cursor.char_range(), Some(selection));
            assert_eq!(app.cmdline, "echo Привет");
        }
    }

    #[test]
    fn ctrl_a_selects_the_command_text_when_editing_and_files_when_idle() {
        use egui::{Event, Modifiers};

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("file.txt"), b"test").unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let modifiers = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
        let ctrl_a = || [true, false].map(|pressed| Event::Key { key: Key::A, physical_key: Some(Key::A), pressed, repeat: false, modifiers });
        let files_selected = |app: &App| app.atab().entries.iter().any(|entry| entry.selected.get());
        let id = egui::Id::unique("cmdline");
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, ctrl_a().into());
        assert!(files_selected(&app));
        app.exec(&ctx, Cmd::UnselectAll);

        for same_frame in [false, true] {
            let text = Event::Text("echo Привет".into());
            let mut keys = ctrl_a().to_vec();
            if same_frame {
                keys.insert(0, text);
            } else {
                draw_frame(&mut app, &ctx, vec![text]);
            }
            draw_frame(&mut app, &ctx, keys);
            let state = egui::TextEdit::load_state(&ctx, id).unwrap();
            assert_eq!(state.cursor.char_range().unwrap().slice_str(&app.cmdline), "echo Привет");
            assert!(!files_selected(&app));
            draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        }

        let pos = ctx.read_response(id).unwrap().rect.center();
        for pressed in [true, false] {
            draw_frame(&mut app, &ctx, pointer_button(pos, pressed, Modifiers::NONE));
        }
        assert_eq!(app.focus, MainFocus::CommandLine);
        draw_frame(&mut app, &ctx, ctrl_a().into());
        assert!(!files_selected(&app));
        draw_frame(&mut app, &ctx, dialog_key(Key::Delete));
        assert!(app.dialog.is_none());
        assert!(app.jobs.is_empty());
    }

    #[test]
    fn command_line_routes_keys_by_focus_even_with_a_saved_draft() {
        use egui::{Event, Modifiers};

        let dir = tempfile::tempdir().unwrap();
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(dir.path().join(name), b"text").unwrap();
        }
        let ctrl = Modifiers::CTRL | Modifiers::COMMAND;
        for view in [ViewMode::Brief, ViewMode::Full, ViewMode::Thumbs] {
            let (mut app, ctx) = test_app(dir.path(), view);
            app.active = Side::Left;
            app.atab_mut().set_cursor(1);
            let render = |app: &mut App, events| draw_frame(app, &ctx, events);
            let id = egui::Id::unique("cmdline");
            let caret = || egui::TextEdit::load_state(&ctx, id).unwrap().cursor.char_range().unwrap().primary.index.0;
            render(&mut app, vec![]);
            render(&mut app, vec![Event::Text("тест".into())]);
            render(&mut app, dialog_key(Key::Home));
            assert_eq!(caret(), 0);
            render(&mut app, dialog_key(Key::End));
            assert_eq!(caret(), 4);
            render(&mut app, modified_key(Key::ArrowLeft, ctrl));
            assert_eq!(caret(), 0);
            render(&mut app, dialog_key(Key::Space).into_iter().chain([Event::Text(" ".into())]).collect());
            assert_eq!(app.cmdline, " тест");
            assert_eq!(app.atab().cursor, 1);
            assert!(!app.atab().entries.iter().any(|e| e.selected.get()));
            for key in [Key::ArrowDown, Key::ArrowUp] {
                if key == Key::ArrowUp {
                    render(&mut app, modified_key(Key::ArrowRight, Modifiers::SHIFT));
                }
                assert_eq!(app.focus, MainFocus::CommandLine);
                let before = app.atab().cursor;
                let frame = render(&mut app, dialog_key(key));
                assert!(frame.platform_output.ime.is_none());
                assert_eq!(app.focus, MainFocus::Panel);
                assert_eq!(app.atab().cursor, before);
                assert_eq!(app.cmdline, " тест");
                render(&mut app, dialog_key(key));
                if key == Key::ArrowDown {
                    assert!(app.atab().cursor > before);
                } else {
                    assert!(app.atab().cursor < before);
                }
            }
            render(&mut app, dialog_key(Key::Home));
            assert_eq!(app.atab().cursor, 0);
            render(&mut app, dialog_key(Key::End));
            assert_eq!(app.atab().cursor, 3);
            render(&mut app, modified_key(Key::A, ctrl));
            assert!(app.atab().entries.iter().skip(1).all(|e| e.selected.get()));
            render(&mut app, dialog_key(Key::Menu));
            assert!(app.popup.is_some() && !command_line_menu_open(&ctx));
            render(&mut app, dialog_key(Key::Escape));
            render(&mut app, vec![Event::Text("!".into())]);
            assert_eq!(app.cmdline, " тест!");
            render(&mut app, dialog_key(Key::Escape));
            assert_eq!(app.focus, MainFocus::Panel);
            assert!(app.cmdline.is_empty());
        }
    }

    #[test]
    fn ctrl_up_opens_a_folder_or_the_current_directory_in_a_background_tab() {
        let dir = tempfile::tempdir().unwrap();
        let child = dir.path().join("child");
        let file = dir.path().join("file.txt");
        std::fs::create_dir(&child).unwrap();
        std::fs::write(&file, b"test").unwrap();
        let ctrl = egui::Modifiers::CTRL | egui::Modifiers::COMMAND;
        for side in [Side::Left, Side::Right] {
            for (name, expected) in [("child", child.as_path()), ("file.txt", dir.path())] {
                let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
                app.active = side;
                let cursor = app.atab().index_of(name).unwrap();
                app.atab_mut().set_cursor(cursor);
                draw_frame(&mut app, &ctx, vec![egui::Event::Text("draft".into())]);
                draw_frame(&mut app, &ctx, dialog_key(Key::ArrowUp));
                draw_frame(&mut app, &ctx, modified_key(Key::ArrowUp, ctrl));
                let panel = &app.panels[side.index()];
                assert_eq!(panel.tabs.len(), 2);
                assert_eq!(panel.active, 0);
                assert_eq!(panel.tab().loc, Location::fs(dir.path()));
                assert_eq!(panel.tab().cursor, cursor);
                assert_eq!(panel.tabs[1].loc, Location::fs(expected));
                assert_eq!(app.panels[side.other().index()].tabs.len(), 1);
                assert_eq!(app.focus, MainFocus::Panel);
                assert_eq!(app.cmdline, "draft");
                draw_frame(&mut app, &ctx, modified_key(Key::Tab, ctrl));
                assert_eq!(app.panels[side.index()].active, 1);
                assert_eq!(app.atab().loc, Location::fs(expected));
            }
        }
    }

    #[test]
    fn background_listing_keeps_the_active_tab_even_after_switching_tabs() {
        use crate::app::{BgMsg, ListingTarget};
        let dir = tempfile::tempdir().unwrap();
        for switch in [false, true] {
            let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
            let loc = Location::Network(Some("Office".into()));
            let source = app.atab_mut();
            source.loading = Some(loc.clone());
            let (tab_id, generation) = (source.id, source.listing_generation);
            if switch {
                app.exec(&ctx, Cmd::NewTab);
            }
            let active_id = app.atab().id;
            app.bg_tx.send(BgMsg::Listed(crate::app::Listed { order: None, branch: None,
                tab_id, generation, loc: loc.clone(), resolved: None, listing: Ok((Vec::new(), None)),
                focus: None, target: ListingTarget::NewTab { activate: false, filter: None }, opts: app.list_opts(),
            })).unwrap();
            draw_frame(&mut app, &ctx, vec![]);
            assert_eq!(app.atab().id, active_id);
            assert_eq!(app.panels[app.active.index()].tabs[1].loc, loc);
        }
    }

    #[test]
    fn ctrl_up_resolves_folder_and_file_locations_in_search_results() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("nested");
        let child = folder.join("child");
        std::fs::create_dir_all(&child).unwrap();
        let file = folder.join("item.txt");
        std::fs::write(&file, b"test").unwrap();
        let results = Location::Results { title: "Search".into(), items: std::sync::Arc::new(vec![child.clone(), file]), origin: None };
        for (name, expected) in [("child", child), ("item.txt", folder)] {
            let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
            app.go(app.active, results.clone(), Some(name));
            draw_frame(&mut app, &ctx, modified_key(Key::ArrowUp, egui::Modifiers::CTRL | egui::Modifiers::COMMAND));
            assert_eq!(app.atab().loc, results);
            assert_eq!(app.panels[app.active.index()].tabs[1].loc, Location::fs(expected));
        }
    }

    #[test]
    fn command_line_editing_shortcuts_never_change_tabs_or_delete_files() {
        use egui::{Event, Modifiers};
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("keep.txt"), b"keep").unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.atab_mut().set_cursor(1);
        let ctrl = Modifiers::CTRL | Modifiers::COMMAND;
        let render = |app: &mut App, events| draw_frame(app, &ctx, events);
        render(&mut app, vec![Event::Text("one two".into())]);
        render(&mut app, modified_key(Key::W, ctrl));
        assert_eq!(app.cmdline, "one ");
        render(&mut app, dialog_key(Key::Home));
        render(&mut app, modified_key(Key::T, ctrl));
        assert_eq!(app.cmdline.trim(), "");
        assert_eq!(app.panels[app.active.index()].tabs.len(), 1);
        render(&mut app, modified_key(Key::A, ctrl));
        render(&mut app, vec![Event::Paste("пример".into())]);
        render(&mut app, modified_key(Key::A, ctrl));
        let copied = render(&mut app, vec![Event::Copy]);
        assert!(copied.platform_output.commands.contains(&egui::OutputCommand::CopyText("пример".into())));
        render(&mut app, vec![Event::Cut]);
        assert!(app.cmdline.is_empty());
        render(&mut app, dialog_key(Key::Backspace));
        render(&mut app, dialog_key(Key::Delete));
        assert_eq!(app.focus, MainFocus::CommandLine);
        assert!(app.dialog.is_none() && app.jobs.is_empty());
        assert_eq!(app.atab().cursor_entry().unwrap().name, "keep.txt");
    }

    #[test]
    fn command_line_applies_last_edit_before_navigation_or_execution() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("child");
        std::fs::create_dir(&sub).unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        draw_frame(&mut app, &ctx, vec![]);
        let type_then = |app: &mut App, text: &str, key| {
            let mut events = vec![egui::Event::Text(text.into())];
            events.extend(dialog_key(key));
            draw_frame(app, &ctx, events);
            assert_eq!(app.focus, MainFocus::Panel);
            assert!(!ctx.memory(|m| m.has_focus(egui::Id::unique("cmdline"))));
        };
        type_then(&mut app, "cd ", Key::ArrowDown);
        assert_eq!(app.cmdline, "cd ");
        assert_eq!(app.atab().cursor, 0);
        type_then(&mut app, "child", Key::Enter);
        assert!(app.cmdline.is_empty());
        assert_eq!(app.cfg.cmd_history, ["cd child"]);
        assert_eq!(app.atab().loc.fs_path(), Some(sub.as_path()));
    }

    #[test]
    fn quick_filter_handles_shortcuts_without_losing_the_command_line_draft() {
        use egui::{Event, Modifiers};
        let dir = tempfile::tempdir().unwrap();
        for name in ["other.txt", "win.ini", "wincmd.ini"] {
            std::fs::write(dir.path().join(name), b"").unwrap();
        }
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.active = Side::Left;
        let ctrl = Modifiers::CTRL | Modifiers::COMMAND;
        let render = |app: &mut App, events| draw_frame(app, &ctx, events);
        render(&mut app, vec![]);
        render(&mut app, vec![Event::Text("draft".into())]);
        render(&mut app, modified_key(Key::S, ctrl));
        assert_eq!(app.focus, MainFocus::Panel);
        render(&mut app, vec![Event::Text("win".into())]);
        let mut events = dialog_key(Key::Period);
        events.push(Event::Text(".ix".into()));
        render(&mut app, events);
        assert_eq!(app.atab().search_text, "win.i");
        assert_eq!(app.atab().entries.len(), 3);
        assert_eq!(app.tab(Side::Right).entries.len(), 4);
        render(&mut app, dialog_key(Key::Insert));
        assert_eq!(app.atab().stats().sel_files, 1);
        render(&mut app, modified_key(Key::W, ctrl));
        assert_eq!(app.atab().search_text, "win.");
        render(&mut app, dialog_key(Key::Escape));
        assert!(app.quick.is_none());
        assert_eq!(app.atab().entries.len(), 3);
        render(&mut app, dialog_key(Key::Escape));
        assert_eq!(app.atab().entries.len(), 4);
        assert_eq!(app.cmdline, "draft");
        render(&mut app, modified_key(Key::S, ctrl | Modifiers::SHIFT));
        assert_eq!(app.atab().search_text, "win.");
        render(&mut app, vec![]);
        let funnel = ctx.read_response(egui::Id::unique(("quickfilter", Side::Left.index()))).unwrap();
        for pressed in [true, false] {
            render(&mut app, pointer_button(funnel.rect.center(), pressed, Modifiers::NONE));
            assert!(app.quick.is_some(), "filter button lost the search box on pressed={pressed}");
        }
        assert!(app.atab().search_text.is_empty());
        assert!(!app.cfg.filter_while_searching);
        render(&mut app, modified_key(Key::S, ctrl));
        assert_eq!(app.atab().search_text, "win.");
        render(&mut app, modified_key(Key::R, ctrl));
        assert!(app.quick.is_none() && app.atab().search_text.is_empty());
        assert_eq!(app.cmdline, "draft");
    }

    #[test]
    fn command_line_does_not_override_letter_search_or_capture_keys_while_hidden() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("query.txt"), b"").unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.cfg.quick_search = crate::config::QuickSearchMode::Letters;
        draw_frame(&mut app, &ctx, vec![egui::Event::Text("q".into())]);
        assert_eq!(app.quick.as_ref().unwrap().text, "q");
        assert_eq!(app.focus, MainFocus::Panel);
        draw_frame(&mut app, &ctx, modified_key(Key::ArrowRight, egui::Modifiers::SHIFT));
        draw_frame(&mut app, &ctx, vec![egui::Event::Text("q".into())]);
        assert!(app.quick.is_none());
        assert_eq!(app.cmdline, "q");
        app.cfg.show_cmdline = false;
        draw_frame(&mut app, &ctx, dialog_key(Key::End));
        assert_eq!(app.focus, MainFocus::Panel);
        assert!(!ctx.memory(|m| m.has_focus(egui::Id::unique("cmdline"))));
    }

    #[test]
    fn command_line_history_keeps_the_draft_and_never_moves_the_panel() {
        use egui::{Event, Modifiers};
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.cfg.cmd_history = vec!["echo один".into(), "echo два".into(), "echo три".into()];
        let ctrl = Modifiers::CTRL | Modifiers::COMMAND;
        let press = |app: &mut App, key, mods| draw_frame(app, &ctx, modified_key(key, mods));
        draw_frame(&mut app, &ctx, vec![Event::Text("draft".into())]);
        for (key, line) in [(Key::ArrowUp, "echo один"), (Key::ArrowUp, "echo два"),
                            (Key::ArrowDown, "echo один"), (Key::ArrowDown, "draft")] {
            press(&mut app, key, Modifiers::SHIFT);
            assert_eq!(app.cmdline, line);
            assert!(app.popup.is_none());
            draw_frame(&mut app, &ctx, vec![]);
            let state = egui::TextEdit::load_state(&ctx, egui::Id::unique("cmdline")).unwrap();
            let selection = state.cursor.char_range().unwrap().as_sorted_char_range();
            let end = line.chars().count();
            assert_eq!(selection.start.0, if line == "draft" { end } else { 0 });
            assert_eq!(selection.end.0, end);
        }
        let check_preview = |app: &mut App, index: usize| {
            let frame = draw_frame(app, &ctx, vec![]);
            let id = egui::Id::unique("cmdline-preview");
            let rect = ctx.read_response(id).unwrap().rect;
            let line = &app.cfg.cmd_history[index];
            assert!(frame.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                if rect.contains(t.pos) && t.galley.text() == line)));
            let state = egui::TextEdit::load_state(&ctx, id).unwrap();
            let selection = state.cursor.char_range().unwrap().as_sorted_char_range();
            assert_eq!(selection.start.0..selection.end.0, 0..line.chars().count());
            assert!(ctx.memory(|m| m.has_focus(id)));
        };
        for key in [Key::ArrowDown, Key::ArrowUp] {
            press(&mut app, key, ctrl);
            assert_eq!(app.popup.as_ref().unwrap().sel, 0);
            check_preview(&mut app, 0);
            press(&mut app, Key::ArrowDown, ctrl);
            assert_eq!(app.popup.as_ref().unwrap().sel, 1);
            check_preview(&mut app, 1);
            press(&mut app, Key::ArrowUp, ctrl);
            assert_eq!(app.popup.as_ref().unwrap().sel, 0);
            check_preview(&mut app, 0);
            press(&mut app, Key::Escape, Modifiers::NONE);
            assert!(app.popup.is_none());
            assert_eq!(app.cmdline, "draft");
        }
        press(&mut app, Key::ArrowDown, ctrl);
        press(&mut app, Key::ArrowDown, ctrl);
        draw_frame(&mut app, &ctx, vec![Event::Text("new".into())]);
        assert!(app.popup.is_none());
        assert_eq!(app.cmdline, "new");
        press(&mut app, Key::F8, Modifiers::ALT);
        press(&mut app, Key::ArrowDown, Modifiers::NONE);
        press(&mut app, Key::Enter, Modifiers::NONE);
        assert!(app.popup.is_none());
        assert_eq!(app.cmdline, "echo два");
        draw_frame(&mut app, &ctx, vec![Event::Text("!".into())]);
        assert_eq!(app.cmdline, "!");
        for key in [Key::ArrowUp, Key::ArrowDown] {
            press(&mut app, key, Modifiers::SHIFT);
            assert_eq!(app.cmdline, "echo один");
            draw_frame(&mut app, &ctx, vec![Event::Text("новая".into())]);
            assert_eq!(app.cmdline, "новая");
            assert!(app.cmd_recall.is_none());
        }
        assert_eq!(app.atab().cursor, 0);
        assert!(!app.atab().entries.iter().any(|e| e.selected.get()));
        assert_eq!(app.panels[app.active.index()].tabs.len(), 1);
    }

    #[test]
    fn command_line_releases_focus_on_file_press_and_keeps_the_draft() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
        std::fs::write(dir.path().join("b.txt"), b"b").unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let id = egui::Id::unique("cmdline");
        assert!(draw_frame(&mut app, &ctx, vec![]).platform_output.ime.is_none());

        for (side, index) in [(Side::Right, 1), (Side::Right, 2), (Side::Left, 1)] {
            let frame = draw_frame(&mut app, &ctx, vec![egui::Event::Text("я".into())]);
            assert!(frame.platform_output.ime.is_some());
            assert!(ctx.memory(|m| m.has_focus(id)));
            let list = app.list_rects[side.index()];
            let pos = pos2(list.left() + 40.0, list.top() + (index as f32 + 0.5) * file_row_height(&app));
            for pressed in [true, false] {
                let output = draw_frame(&mut app, &ctx, pointer_button(pos, pressed, egui::Modifiers::NONE));
                assert!(output.platform_output.ime.is_none());
                assert!(!ctx.memory(|m| m.has_focus(id)));
                assert_eq!(app.focus, MainFocus::Panel);
                assert_eq!(app.active, side);
                assert_eq!(app.tab(side).cursor, index, "The file should be current from the button press");
            }
        }

        let down = egui::Event::Key { key: Key::ArrowDown, physical_key: Some(Key::ArrowDown), pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
        let output = draw_frame(&mut app, &ctx, vec![down]);
        assert!(output.platform_output.ime.is_none());
        assert_eq!(app.atab().cursor, 2);
        assert_eq!(app.cmdline, "яяя");
    }

    #[test]
    fn command_line_tab_returns_to_source_before_switching_panels() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        draw_frame(&mut app, &ctx, Vec::new());
        draw_frame(&mut app, &ctx, vec![egui::Event::Text("draft".into())]);

        for side in [Side::Right, Side::Left, Side::Right] {
            let events = [true, false].map(|pressed| egui::Event::Key {
                key: Key::Tab, physical_key: Some(Key::Tab), pressed, repeat: false, modifiers: egui::Modifiers::NONE,
            });
            let frame = draw_frame(&mut app, &ctx, events.into());
            assert_eq!(app.active, side);
            assert!(frame.platform_output.ime.is_none());
            assert!(!ctx.memory(|m| m.has_focus(egui::Id::unique("cmdline"))));
            assert_eq!(app.cmdline, "draft");
        }
    }

    #[test]
    fn command_line_draft_survives_drive_switch_without_stealing_focus() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("drive-target");
        std::fs::create_dir(&target).unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.drives = ['C', 'E'].into_iter().map(|letter| crate::win::DriveInfo { letter, kind: crate::win::DriveKind::Fixed }).collect();
        for side in [Side::Left, Side::Right] {
            for letter in ['C', 'E'] {
                app.panels[side.index()].drive_dirs.insert(letter, target.clone());
            }
        }

        draw_frame(&mut app, &ctx, Vec::new());
        draw_frame(&mut app, &ctx, vec![egui::Event::Text("echo".into())]);
        let press = |key, modifiers| [true, false].into_iter().map(|pressed| egui::Event::Key {
            key, physical_key: Some(key), pressed, repeat: false, modifiers,
        }).collect();
        let render = |app: &mut App, events| {
            let frame = draw_frame(app, &ctx, events);
            assert!(frame.platform_output.ime.is_none());
            assert!(!ctx.memory(|m| m.has_focus(egui::Id::unique("cmdline"))));
            frame
        };

        for (shortcut, side) in [(Key::F1, Side::Left), (Key::F2, Side::Right)] {
            render(&mut app, press(shortcut, egui::Modifiers::ALT));
            render(&mut app, Vec::new());
            let frame = render(&mut app, Vec::new());
            assert!(matches!(app.popup.as_ref().map(|p| p.placement), Some(PopupPlacement::Drive(s)) if s == side));
            render(&mut app, vec![egui::Event::Text("ignored while the menu is open".into())]);
            assert_eq!(app.cmdline, "echo");
            if side == Side::Left {
                render(&mut app, press(Key::ArrowDown, egui::Modifiers::NONE));
                render(&mut app, press(Key::Enter, egui::Modifiers::NONE));
            } else {
                let anchor = ctx.read_response(egui::Id::unique(("drivecombo", side.index()))).unwrap();
                let bounds = ctx.read_response(egui::Popup::default_response_id(&anchor)).unwrap().rect;
                let (text, _) = painted_text(&frame, bounds).find(|(t, _)| t.galley.text().starts_with("e:")).unwrap();
                let pos = text.pos + text.galley.size() * 0.5;
                for pressed in [true, false] {
                    render(&mut app, pointer_button(pos, pressed, egui::Modifiers::NONE));
                }
            }
            assert!(app.popup.is_none());
            assert_eq!(app.active, side);
            assert_eq!(app.atab().loc.fs_path(), Some(target.as_path()));
            assert_eq!(app.cmdline, "echo");
            render(&mut app, Vec::new());
        }
        render(&mut app, press(Key::F2, egui::Modifiers::ALT));
        render(&mut app, press(Key::Escape, egui::Modifiers::NONE));
        assert!(app.popup.is_none());
    }

    #[test]
    fn brief_view_marks_on_press_and_drags_the_marked_files() {
        use egui::Modifiers;

        let dir = tempfile::tempdir().unwrap();
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(dir.path().join(name), b"text").unwrap();
        }
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        draw_frame(&mut app, &ctx, Vec::new());
        let list = app.list_rects[Side::Left.index()];
        let height = file_row_height(&app);
        let position = |row| pos2(list.left() + 40.0, list.top() + (row as f32 + 0.5) * height);

        for (row, modifiers, expected) in [(1, Modifiers::CTRL, 1), (3, Modifiers::SHIFT, 3)] {
            for pressed in [true, false] {
                draw_frame(&mut app, &ctx, pointer_button(position(row), pressed, modifiers));
                let tab = app.tab(Side::Left);
                assert_eq!(tab.cursor, row);
                assert_eq!(tab.targets().len(), expected);
                assert!(tab.entries[row].selected.get());
            }
        }

        draw_frame(&mut app, &ctx, pointer_button(position(3), true, Modifiers::NONE));
        draw_frame(&mut app, &ctx, vec![egui::Event::PointerMoved(position(2))]);
        assert_eq!(app.drag.as_ref().unwrap().names, ["a.txt", "b.txt", "c.txt"]);
        draw_frame(&mut app, &ctx, pointer_button(position(1), false, Modifiers::NONE));
        timed_frame(&mut app, &ctx, 2.0, Vec::new());
        assert!(app.drag.is_none());
        assert!(app.rename.is_none());
        assert_eq!(app.tab(Side::Left).cursor, 3);
    }

    #[test]
    fn f2_presets_apply_to_both_panels_and_survive_reloading_settings() {
        use egui::Modifiers;

        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        std::fs::write(app.user_command_file(), "[user]\nmenu1=My command\ncmd1=cm_RereadSource\n").unwrap();
        let click = |app: &mut App, label| {
            draw_frame(app, &ctx, vec![]);
            let pos = dialog_label(&draw_frame(app, &ctx, vec![]), label);
            for pressed in [true, false] {
                draw_frame(app, &ctx, pointer_button(pos, pressed, Modifiers::NONE));
            }
        };
        let change = |app: &mut App, current, action, confirm| {
            app.exec(&ctx, Cmd::ConfigureShortcuts);
            click(app, current);
            click(app, action);
            click(app, confirm);
            assert!(app.dialog.is_none());
        };
        let reload = |app: &mut App, expected| {
            app.cfg = crate::config::Config::load(app.cfg.file.clone());
            assert_eq!(crate::shortcuts::binding(&app.cfg.shortcuts, Key::F2, Modifiers::NONE), expected);
        };

        change(&mut app, "Rename in place", "Open user menu (Start)", "Cancel");
        assert!(app.cfg.shortcuts.is_empty());
        change(&mut app, "Rename in place", "Open user menu (Start)", "OK");
        reload(&mut app, Some(Cmd::OpenStartMenu));

        app.exec(&ctx, Cmd::FocusCmdLine);
        draw_frame(&mut app, &ctx, dialog_key(Key::F2));
        assert!(app.popup.is_none());
        app.exec(&ctx, Cmd::FocusPanel);
        for side in [Side::Left, Side::Right] {
            app.active = side;
            draw_frame(&mut app, &ctx, dialog_key(Key::F2));
            let popup = app.popup.as_ref().unwrap();
            assert_eq!(popup.menu, Some(6));
            assert!(popup.items.iter().any(|item| item.label == "My command"));
            assert_eq!(app.active, side);
            draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        }

        for (start, index) in [("STARTMENU\n", Some(0)), ("", None)] {
            std::fs::write(dir.path().join("custom.mnu"), format!("{start}POPUP \"&Files\"\nEND_POPUP\n")).unwrap();
            app.custom_menu = crate::main_menu_file::Layout::from_setting("custom.mnu", &app.cfg.file).unwrap();
            draw_frame(&mut app, &ctx, dialog_key(Key::F2));
            let popup = app.popup.as_ref().unwrap();
            assert_eq!(popup.menu, index);
            assert!(popup.items.iter().any(|item| item.label == "My command"));
            draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        }
        app.custom_menu = None;

        change(&mut app, "Open user menu (Start)", "Reread active panel", "OK");
        reload(&mut app, Some(Cmd::Reread));
        let new_file = "created outside.txt";
        assert!(app.atab().index_of(new_file).is_none());
        std::fs::write(dir.path().join(new_file), b"new").unwrap();
        app.exec(&ctx, Cmd::QuickFilter);
        assert!(app.quick.is_some());
        draw_frame(&mut app, &ctx, dialog_key(Key::F2));
        assert!(app.atab().index_of(new_file).is_some());
        assert!(app.quick.is_none() && app.rename.is_none());

        change(&mut app, "Reread active panel", "Rename in place", "OK");
        reload(&mut app, None);
        let row = app.atab().index_of(new_file).unwrap();
        app.atab_mut().set_cursor(row);
        draw_frame(&mut app, &ctx, dialog_key(Key::F2));
        assert_eq!(app.rename.as_ref().unwrap().original, new_file);
    }

    #[test]
    fn inline_rename_selects_the_configured_part_for_f2_and_shift_f6() {
        let dir = tempfile::tempdir().unwrap();
        let cases = [("отчет.tar.gz", "отчет.tar"), (".env", ".env"), ("README", "README"), ("Work.folder", "Work.folder")];
        for (name, _) in &cases[..3] {
            std::fs::write(dir.path().join(name), b"").unwrap();
        }
        std::fs::create_dir(dir.path().join("Work.folder")).unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
        let edit = egui::Id::unique("inline-rename");
        for only_name in [false, true] {
            app.cfg.rename_select_only_name = only_name;
            for (name, stem) in cases {
                let index = app.atab().index_of(name).unwrap();
                app.atab_mut().set_cursor(index);
                for (key, modifiers) in [(Key::F2, egui::Modifiers::NONE), (Key::F6, egui::Modifiers::SHIFT)] {
                    draw_frame(&mut app, &ctx, modified_key(key, modifiers));
                    draw_frame(&mut app, &ctx, vec![]);
                    assert_eq!(app.rename.as_ref().unwrap().text, name);
                    let selection = egui::TextEdit::load_state(&ctx, edit).unwrap().cursor.char_range().unwrap();
                    assert_eq!(selection.slice_str(name), if only_name { stem } else { name });
                    draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
                    assert!(app.rename.is_none());
                }
            }
        }
    }

    #[test]
    fn f2_renames_the_marked_file_and_focused_folder_and_escape_cancels() {
        let temp = tempfile::tempdir().unwrap();
        let file = "한글 Ⅳ.txt";
        let folder = "Work.folder";
        std::fs::write(temp.path().join("existing.txt"), b"keep").unwrap();
        std::fs::write(temp.path().join(file), b"original").unwrap();
        std::fs::create_dir(temp.path().join(folder)).unwrap();
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Full);
        app.cfg.rename_select_only_name = true;
        let folder_row = app.atab().index_of(folder).unwrap();
        let file_row = app.atab().index_of(file).unwrap();
        app.atab_mut().entries.set_selected(file_row, true);
        app.atab_mut().set_cursor(folder_row);
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, dialog_key(Key::F2));
        draw_frame(&mut app, &ctx, vec![]);
        assert_eq!(app.rename.as_ref().unwrap().original, file);
        draw_frame(&mut app, &ctx, vec![egui::Event::Text("취소 Ⅸ".into())]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        assert!(app.rename.is_none() && app.jobs.is_empty());
        assert!(temp.path().join(file).is_file() && !temp.path().join("취소 Ⅸ.txt").exists());
        draw_frame(&mut app, &ctx, dialog_key(Key::F2));
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, vec![egui::Event::Text("existing".into())]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert!(app.dialog.is_some() && app.jobs.is_empty());
        assert_eq!(std::fs::read(temp.path().join("existing.txt")).unwrap(), b"keep");
        assert_eq!(std::fs::read(temp.path().join(file)).unwrap(), b"original");
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));

        let rename = |app: &mut App, name: &str| {
            draw_frame(app, &ctx, dialog_key(Key::F2));
            draw_frame(app, &ctx, vec![]);
            draw_frame(app, &ctx, vec![egui::Event::Text(name.into())]);
            draw_frame(app, &ctx, dialog_key(Key::Enter));
            wait_for_job(app.jobs.first().expect("Rename job"), |state| state.finished);
            assert!(app.jobs[0].progress().errors.is_empty());
            draw_frame(app, &ctx, vec![]);
        };
        rename(&mut app, "새 이름 Ⅷ");
        assert_eq!(std::fs::read(temp.path().join("새 이름 Ⅷ.txt")).unwrap(), b"original");
        assert!(!temp.path().join(file).exists());

        let tab = app.atab_mut();
        for entry in &mut tab.entries { entry.selected = false.into(); }
        tab.set_cursor(tab.index_of(folder).unwrap());
        rename(&mut app, "프로젝트 Ⅴ");
        assert!(temp.path().join("프로젝트 Ⅴ").is_dir());
        assert!(!temp.path().join(folder).exists());

        let tab = app.atab_mut();
        tab.set_cursor(tab.index_of("existing.txt").unwrap());
        rename(&mut app, "Existing");
        assert!(std::fs::read_dir(temp.path()).unwrap().any(|entry| entry.unwrap().file_name() == "Existing.txt"));
    }

    #[test]
    fn a_slow_click_on_the_current_filename_starts_inline_rename() {
        use egui::{Event, Modifiers};

        for view in [ViewMode::Full, ViewMode::Brief, ViewMode::Thumbs] {
            let dir = tempfile::tempdir().unwrap();
            let original = dir.path().join("alpha.txt");
            std::fs::write(&original, b"a").unwrap();
            let (mut app, ctx) = test_app(dir.path(), view);
            app.active = Side::Left;
            let frame = timed_frame(&mut app, &ctx, 0.0, Vec::new());
            let pos = filename_pos(&app, &frame, Side::Left, "alpha.txt");
            let delay = ctx.options(|o| o.input_options.max_double_click_delay);

            timed_frame(&mut app, &ctx, 1.0, pointer_button(pos, true, Modifiers::NONE));
            timed_frame(&mut app, &ctx, 1.05, pointer_button(pos, false, Modifiers::NONE));
            timed_frame(&mut app, &ctx, 1.06 + delay, Vec::new());
            assert_eq!(app.atab().cursor, 1);
            assert!(app.rename.is_none(), "The first click only selects the file in {view:?}");

            let outside_name = pos + if view == ViewMode::Thumbs { vec2(0.0, -20.0) } else { vec2(48.0, 0.0) };
            timed_frame(&mut app, &ctx, 2.0 + delay, pointer_button(outside_name, true, Modifiers::NONE));
            timed_frame(&mut app, &ctx, 2.05 + delay, pointer_button(outside_name, false, Modifiers::NONE));
            timed_frame(&mut app, &ctx, 2.06 + 2.0 * delay, Vec::new());
            assert!(app.rename.is_none(), "Only the filename should start rename in {view:?}");

            let second_click = 3.0 + 2.0 * delay;
            timed_frame(&mut app, &ctx, second_click, pointer_button(pos, true, Modifiers::NONE));
            assert!(app.rename.is_none());
            timed_frame(&mut app, &ctx, second_click + 0.05, pointer_button(pos, false, Modifiers::NONE));
            assert!(app.rename.is_none());
            timed_frame(&mut app, &ctx, second_click + 0.06 + delay, Vec::new());
            let rename = app.rename.as_ref().unwrap_or_else(|| panic!("Rename should be active in {view:?}"));
            assert_eq!(rename.original, "alpha.txt");
            assert_eq!(app.atab().cursor, 1);

            let edit_time = second_click + 0.1 + delay;
            timed_frame(&mut app, &ctx, edit_time, vec![Event::Text("beta.log".into())]);
            assert_eq!(app.rename.as_ref().unwrap().text, "beta.log");
            let enter = Event::Key { key: Key::Enter, physical_key: Some(Key::Enter), pressed: true, repeat: false, modifiers: Modifiers::NONE };
            timed_frame(&mut app, &ctx, edit_time + 0.05, vec![enter]);
            assert!(app.rename.is_none());
            if let Some(job) = app.jobs.first() {
                wait_for_job(job, |p| p.finished);
            }
            assert!(!original.exists());
            assert_eq!(std::fs::read(dir.path().join("beta.log")).unwrap(), b"a");
        }
    }

    #[test]
    fn inline_rename_keeps_the_filename_vertically_aligned() {
        let dir = tempfile::tempdir().unwrap();
        let name = "alpha.txt";
        std::fs::write(dir.path().join(name), b"a").unwrap();

        for view in [ViewMode::Full, ViewMode::Brief, ViewMode::Thumbs] {
            for scale in [1.0, 1.5] {
                let (mut app, ctx) = test_app(dir.path(), view);
                app.active = Side::Left;
                app.atab_mut().set_cursor(1);
                let render = |app: &mut App| {
                    let mut input = egui::RawInput::default();
                    input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                    render_frame(app, &ctx, input)
                };

                let frame = render(&mut app);
                let label = filename_pos(&app, &frame, Side::Left, name);
                app.start_mouse_rename();
                assert!(app.rename.is_some());
                let frame = render(&mut app);
                let editor = filename_pos(&app, &frame, Side::Left, name);
                let offset = (editor.y - label.y) * frame.pixels_per_point;
                assert!(offset.abs() <= 1.0, "Rename text moved {offset:.2} px in {view:?} at {scale}");
            }
        }
    }

    #[test]
    fn windows_compatibility_junction_opens_its_target_from_the_panel_and_typed_path() {
        let windows = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        let root = windows.parent().unwrap();
        let alias = root.join("Documents and Settings");
        let target = root.join("Users");
        if alias.symlink_metadata().is_err() {
            return; // Windows can localize or omit the compatibility junction.
        }
        let Err(error) = alias.read_dir() else { return };
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);

        let workspace = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(workspace.path(), ViewMode::Full);
        app.cfg.show_hidden = true;
        app.cfg.show_system = true;
        app.go(Side::Right, Location::fs(root), None);
        let row = app.atab().index_of("Documents and Settings").unwrap();
        app.atab_mut().set_cursor(row);
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert_eq!(app.atab().loc.fs_path(), Some(target.as_path()));
        assert_eq!(app.tab(Side::Left).loc.fs_path(), Some(workspace.path()));
        assert!(app.dialog.is_none());

        app.exec(&ctx, Cmd::HistoryBack);
        assert_eq!(app.atab().loc.fs_path(), Some(root));
        assert_eq!(app.atab().cursor_entry().unwrap().name, "Documents and Settings");
        app.exec(&ctx, Cmd::HistoryForward);
        assert_eq!(app.atab().loc.fs_path(), Some(target.as_path()));

        let public = app.atab().index_of("Public").unwrap();
        app.open_entry(Side::Right, public, false);
        assert_eq!(app.atab().loc.fs_path(), Some(target.join("Public").as_path()));
        app.exec(&ctx, Cmd::Parent);
        assert_eq!(app.atab().cursor_entry().unwrap().name, "Public");
        app.atab_mut().set_cursor(0); // [..]
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert_eq!(app.atab().loc.fs_path(), Some(root));
        assert_eq!(app.atab().cursor_entry().unwrap().name, "Documents and Settings");

        let users = app.atab().index_of("Users").unwrap();
        app.open_entry(Side::Right, users, false);
        app.exec(&ctx, Cmd::Parent);
        assert_eq!(app.atab().cursor_entry().unwrap().name, "Users");

        assert!(app.goto_typed_path(Side::Left, &alias.to_string_lossy()));
        assert_eq!(app.tab(Side::Left).loc.fs_path(), Some(target.as_path()));
        app.run_command_line("cd ..", false);
        assert_eq!(app.atab().loc.fs_path(), Some(root));
        assert_eq!(app.atab().cursor_entry().unwrap().name, "Documents and Settings");
    }

    #[test]
    fn windows_protected_folder_still_reports_access_denied() {
        use crate::dialogs::Dialog;

        let windows = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        let root = windows.parent().unwrap();
        let folder = root.join("System Volume Information");
        if !folder.read_dir().is_err_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied) {
            return;
        }

        let workspace = tempfile::tempdir().unwrap();
        let (mut app, _) = test_app(workspace.path(), ViewMode::Full);
        assert!(!app.goto_typed_path(Side::Right, &folder.to_string_lossy()));
        assert_eq!(app.tab(Side::Right).loc.fs_path(), Some(workspace.path()));
        if crate::win::admin_listing::can_retry(&folder) {
            let Some(Dialog::AdminFolder { retry, .. }) = &app.dialog else { panic!("Expected folder retry") };
            assert_eq!(retry.path, folder);
        } else {
            assert!(matches!(app.dialog, Some(Dialog::Message { error: true, .. })));
        }
    }

    #[test]
    fn single_click_opens_a_folder_but_control_click_only_selects() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
        app.cfg.single_click_open = true;
        let frame = timed_frame(&mut app, &ctx, 0.0, Vec::new());
        let pos = filename_pos(&app, &frame, Side::Right, "[folder]");
        let click = |modifiers| {
            let mut events = vec![egui::Event::ModifiersChanged(modifiers)];
            events.extend(pointer_button(pos, true, modifiers));
            events.extend(pointer_button(pos, false, modifiers));
            events
        };
        timed_frame(&mut app, &ctx, 1.0, click(egui::Modifiers::CTRL));
        assert_eq!(app.atab().loc.fs_path(), Some(dir.path()));
        assert!(app.atab().cursor_entry().unwrap().selected.get());
        timed_frame(&mut app, &ctx, 2.0, click(egui::Modifiers::NONE));
        assert_eq!(app.atab().loc.fs_path(), Some(folder.as_path()));
        assert!(app.mouse_rename.is_none() && app.rename.is_none());
    }

    #[test]
    fn drag_transfer_option_skips_confirmation_and_keeps_the_captured_destination() {
        use crate::{dialogs::Dialog, ops::Source};
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("한 Ⅳ.txt");
        let target = dir.path().join("target");
        std::fs::write(&file, b"contents").unwrap();
        std::fs::create_dir(&target).unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
        app.drop_into_folder(vec![Source::Fs(file.clone())], &target, false);
        assert!(matches!(app.dialog, Some(Dialog::Transfer { .. })));
        assert!(app.jobs.is_empty());
        app.dialog = None;
        app.cfg.confirm_drag_transfer = false;
        app.drop_into_folder(vec![Source::Fs(file.clone())], &target, false);
        assert!(app.dialog.is_none());
        assert_eq!(app.jobs.len(), 1);
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !app.jobs.is_empty() && std::time::Instant::now() < limit {
            std::thread::sleep(std::time::Duration::from_millis(5));
            draw_frame(&mut app, &ctx, vec![]);
        }
        assert!(app.jobs.is_empty() && app.dialog.is_none());
        assert_eq!(std::fs::read(target.join(file.file_name().unwrap())).unwrap(), b"contents");
        assert_eq!(std::fs::read(&file).unwrap(), b"contents");
    }

    #[test]
    fn file_list_opens_a_folder_on_double_click() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
        let frame = timed_frame(&mut app, &ctx, 0.0, Vec::new());
        let pos = filename_pos(&app, &frame, Side::Right, "[folder]");
        let mut first_click = pointer_button(pos, true, egui::Modifiers::NONE);
        first_click.extend(pointer_button(pos, false, egui::Modifiers::NONE));
        timed_frame(&mut app, &ctx, 1.0, first_click.clone());
        assert_eq!(app.atab().cursor, 1);
        assert_eq!(app.atab().loc.fs_path(), Some(dir.path()));

        let delay = ctx.options(|o| o.input_options.max_double_click_delay);
        timed_frame(&mut app, &ctx, 2.0 + delay, first_click);
        assert!(app.mouse_rename.is_some(), "The first click of the double-click should queue rename");
        timed_frame(&mut app, &ctx, 2.0 + delay * 1.25, pointer_button(pos, true, egui::Modifiers::NONE));
        assert_eq!(app.atab().loc.fs_path(), Some(dir.path()));
        timed_frame(&mut app, &ctx, 2.0 + delay * 1.5, pointer_button(pos, false, egui::Modifiers::NONE));
        assert_eq!(app.atab().loc.fs_path(), Some(folder.as_path()));
        timed_frame(&mut app, &ctx, 2.0 + delay * 3.0, Vec::new());
        assert!(app.rename.is_none());
    }

    fn secondary_button(pos: Pos2, pressed: bool, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::PointerButton { pos, button: egui::PointerButton::Secondary, pressed, modifiers }
    }

    #[test]
    fn right_button_click_toggles_and_holding_opens_the_menu_for_the_group() {
        use egui::Modifiers;

        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("folder")).unwrap();
        for name in ["alpha.txt", "beta.txt", "gamma.txt"] {
            std::fs::write(dir.path().join(name), b"content").unwrap();
        }
        for view in [ViewMode::Full, ViewMode::Brief, ViewMode::Thumbs] {
            let (mut app, ctx) = test_app(dir.path(), view);
            let side = Side::Left;
            let frame = timed_frame(&mut app, &ctx, 0.0, vec![]);
            let positions = ["[folder]", "alpha.txt", "gamma.txt"].map(|name| filename_pos(&app, &frame, side, name));
            let marked = |app: &App| {
                app.tab(side).entries.iter().filter(|entry| entry.selected.get()).map(|entry| entry.name.clone()).collect::<Vec<_>>()
            };
            let reader = app.tab(side).entries.shared();
            for (index, pos) in positions.into_iter().enumerate() {
                let time = (index + 1) as f64;
                timed_frame(&mut app, &ctx, time, vec![secondary_button(pos, true, Modifiers::NONE)]);
                timed_frame(&mut app, &ctx, time + 0.05, vec![secondary_button(pos, false, Modifiers::NONE)]);
                assert!(app.popup.is_none(), "Marking an entry in {view:?} opened a menu");
                assert_eq!(marked(&app).len(), index + 1);
            }

            let pos = positions[2];
            timed_frame(&mut app, &ctx, 4.0, vec![secondary_button(pos, true, Modifiers::NONE)]);
            assert_eq!(marked(&app), ["folder", "alpha.txt", "gamma.txt"]);
            timed_frame(&mut app, &ctx, 4.05, vec![secondary_button(pos, false, Modifiers::NONE)]);
            assert!(app.popup.is_none(), "A short click opened a menu in {view:?}");
            assert_eq!(marked(&app), ["folder", "alpha.txt"]);
            assert_eq!(app.tab(side).entries.as_ptr(), reader.as_ptr());

            let pos = if view == ViewMode::Full {
                timed_frame(&mut app, &ctx, 5.0, vec![secondary_button(pos, true, Modifiers::NONE), secondary_button(pos, false, Modifiers::NONE)]);
                let beta = app.tab(side).index_of("beta.txt").unwrap();
                app.tab_mut(side).set_cursor(beta);
                app.exec(&ctx, Cmd::SelectSpace);
                app.exec(&ctx, Cmd::ShowOnlySelected);
                assert_eq!(app.tab(side).stats().sel_files, 3);
                app.exec(&ctx, Cmd::SelectSpace);
                assert_eq!(app.tab(side).stats().sel_files, 2);
                timed_frame(&mut app, &ctx, 5.1, vec![]);
                assert_eq!(app.tab(side).index_of("beta.txt"), Some(beta));
                assert_eq!(app.tab(side).entries.as_ptr(), reader.as_ptr());
                drop(reader);
                let frame = timed_frame(&mut app, &ctx, 5.2, vec![]);
                assert!(app.tab(side).index_of("beta.txt").is_none());
                filename_pos(&app, &frame, side, "gamma.txt")
            } else {
                pos
            };
            let delay = f64::from(app.cfg.popup_delay_ms) / 1000.0;
            timed_frame(&mut app, &ctx, 6.0, vec![secondary_button(pos, true, Modifiers::NONE)]);
            let frame = timed_frame(&mut app, &ctx, 6.0 + delay / 2.0, vec![]);
            let progress_at = pos + vec2(12.0, 14.0);
            assert!(frame.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(rect)
                if rect.fill == app.pal.accent && rect.rect.min == progress_at && rect.rect.width() > 0.0)));
            assert!(app.popup.is_none());
            assert_eq!(marked(&app), ["folder", "alpha.txt", "gamma.txt"], "The full group should be marked before the popup in {view:?}");
            for name in ["[folder]", "alpha.txt", "gamma.txt"] {
                let text = painted_filename(&app, &frame, side, name);
                assert_eq!(text.fallback_color, app.pal.marked, "Expected a visible mark on {name} during the hold in {view:?}");
            }
            timed_frame(&mut app, &ctx, 6.0 + delay + 0.01, vec![]);
            assert!(app.popup.is_none(), "The indicator should clear before the menu opens");
            timed_frame(&mut app, &ctx, 6.0 + delay + 0.02, vec![]);
            assert!(app.popup.is_some(), "Holding the button should still open the menu in {view:?}");
            assert_eq!(marked(&app), ["folder", "alpha.txt", "gamma.txt"]);
            let tab = app.tab(side);
            let targets = tab.context_targets(true, false);
            assert_eq!(targets.iter().map(|&i| tab.entries[i].name.as_str()).collect::<Vec<_>>(), ["folder", "alpha.txt", "gamma.txt"]);
        }
    }

    #[test]
    fn right_button_hold_opens_the_folder_menu_on_parent_or_empty_space() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("alpha.txt"), b"a").unwrap();
        for view in [ViewMode::Full, ViewMode::Brief, ViewMode::Thumbs] {
            let (mut app, ctx) = test_app(dir.path(), view);
            let frame = |app: &mut App, time, events| {
                let input = egui::RawInput {
                    time: Some(time),
                    events,
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 500.0))),
                    ..Default::default()
                };
                let mut output = ctx.run_ui(input, |ui| {
                    draw(app, ui);
                    if let Some(cmd) = app.take_held_context_menu(ui.ctx()) {
                        app.pending.push(cmd);
                    }
                });
                output.textures_delta.clear();
                output
            };
            let initial = frame(&mut app, 0.0, vec![]);
            let side = Side::Left;
            let parent = filename_pos(&app, &initial, side, "[..]");
            let list = app.list_rects[side.index()];
            let empty = list.left_bottom() + vec2(28.0, -38.0);
            let alpha = app.tab(side).index_of("alpha.txt").unwrap();
            app.tab_mut(side).toggle(alpha);
            let delay = f64::from(app.cfg.popup_delay_ms) / 1000.0;
            for (index, pos) in [parent, empty].into_iter().enumerate() {
                let time = (index + 1) as f64 * 4.0;
                let button = |pressed| secondary_button(pos, pressed, egui::Modifiers::NONE);
                frame(&mut app, time, vec![button(true), button(false)]);
                assert!(app.pending.is_empty(), "A short click opened a menu in {view:?}");

                frame(&mut app, time + 1.0, vec![button(true)]);
                let progress_at = pos + vec2(12.0, 14.0);
                let accent = app.pal.accent;
                let indicator_visible = |frame: &egui::FullOutput| {
                    frame.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(rect)
                        if rect.fill == accent && rect.rect.min == progress_at && rect.rect.width() > 0.0))
                };
                let held = frame(&mut app, time + 1.0 + delay / 2.0, vec![]);
                assert!(indicator_visible(&held));
                assert!(app.pending.is_empty());

                let cleared = frame(&mut app, time + 1.0 + delay + 0.01, vec![]);
                assert!(!indicator_visible(&cleared));
                assert!(app.pending.is_empty(), "Menu work blocked the frame that clears the indicator");
                assert!(app.release_pointer.is_none());

                let menu_frame = frame(&mut app, time + 1.0 + delay + 0.02, vec![]);
                assert!(!indicator_visible(&menu_frame));
                assert_eq!(std::mem::take(&mut app.pending), [
                    Cmd::PointerContextMenu { at: pos, background: true, extended: false },
                ]);
                assert_eq!(app.release_pointer.take(), Some(egui::PointerButton::Secondary));
                frame(&mut app, time + 2.0, vec![button(false)]);
                assert!(app.pending.is_empty(), "Release queued a second menu in {view:?}");
                assert_eq!(app.tab(side).targets(), [alpha]);
                assert!(app.tab(side).context_targets(true, true).is_empty());
            }

            frame(&mut app, 12.0, vec![secondary_button(empty, true, egui::Modifiers::NONE)]);
            frame(&mut app, 12.1, vec![egui::Event::PointerMoved(parent)]);
            frame(&mut app, 12.0 + delay + 0.01, vec![]);
            frame(&mut app, 13.0, vec![secondary_button(parent, false, egui::Modifiers::NONE)]);
            assert!(app.pending.is_empty(), "Moving between targets opened a menu in {view:?}");
            assert_eq!(app.tab(side).targets(), [alpha]);

            frame(&mut app, 14.0, vec![secondary_button(empty, true, egui::Modifiers::NONE)]);
            frame(&mut app, 14.0 + delay + 0.01, vec![]);
            app.exec(&ctx, Cmd::SwitchPanel);
            assert_eq!(app.active, Side::Right);
            frame(&mut app, 14.0 + delay + 0.02, vec![]);
            assert!(app.pending.is_empty(), "The hold opened a menu in the other panel");
        }
    }

    #[test]
    fn brief_right_drag_scrolls_beyond_window_and_reaches_partial_last_column() {
        use egui::{Event, Modifiers};

        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let side = Side::Right;
        let tab = app.tab_mut(side);
        tab.view = ViewMode::Brief;
        tab.entries = (0..120).map(|i| crate::vfs::FileEntry {
            name: format!("item{i}"),
            is_parent: i == 0,
            is_dir: i == 0,
            ..crate::vfs::FileEntry::parent_entry(None, 0)
        }).collect();
        timed_frame(&mut app, &ctx, 0.0, vec![]);
        let (rows, cols) = (app.tab(side).page_rows, app.tab(side).grid_cols);
        assert!(rows > 4 && cols >= 2);
        let last = (cols + 1) * rows + 1;
        app.tab_mut(side).entries = app.tab(side).entries.iter().take(last + 1).cloned().collect();
        let frame = timed_frame(&mut app, &ctx, 0.1, vec![]);
        let start = filename_pos(&app, &frame, side, "item4");
        let right = pos2(960.0, start.y);
        let left = pos2(-20.0, start.y);
        let button = |p, down| secondary_button(p, down, Modifiers::NONE);
        timed_frame(&mut app, &ctx, 1.0, vec![button(start, true)]);
        timed_frame(&mut app, &ctx, 1.1, vec![Event::PointerMoved(right)]);
        assert_eq!(app.tab(side).top, rows);
        assert_eq!(app.tab(side).cursor, cols * rows + 4);
        timed_frame(&mut app, &ctx, 1.2, vec![]);
        assert_eq!(app.tab(side).cursor, last);
        assert_eq!(app.tab(side).targets(), (4..=last).collect::<Vec<_>>());
        timed_frame(&mut app, &ctx, 2.0, vec![button(right, false)]);
        assert!(app.right_sel.is_none() && app.popup.is_none());

        let frame = timed_frame(&mut app, &ctx, 2.1, vec![]);
        let end = filename_pos(&app, &frame, side, &format!("item{last}"));
        timed_frame(&mut app, &ctx, 3.0, vec![button(end, true)]);
        timed_frame(&mut app, &ctx, 3.1, vec![Event::PointerMoved(left), Event::PointerGone]);
        assert_eq!(app.tab(side).cursor, rows + 4);
        timed_frame(&mut app, &ctx, 3.2, vec![Event::PointerMoved(left)]);
        assert_eq!((app.tab(side).top, app.tab(side).cursor), (0, 4));
        timed_frame(&mut app, &ctx, 3.3, vec![button(left, false)]);
        assert!(!app.tab(side).has_selection());
        assert!(app.right_sel.is_none() && app.popup.is_none());

        // A release in the same frame reaches the visible edge without an extra scroll.
        timed_frame(&mut app, &ctx, 4.0, vec![button(start, true), button(right, false)]);
        let edge = (cols - 1) * rows + 4;
        assert_eq!((app.tab(side).top, app.tab(side).cursor), (0, edge));
        assert_eq!(app.tab(side).targets(), (4..=edge).collect::<Vec<_>>());
        assert!(app.right_sel.is_none() && app.popup.is_none());
    }

    #[test]
    fn right_button_drag_finishes_without_a_menu_when_released_off_entries() {
        use egui::{Event, Modifiers};

        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("folder")).unwrap();
        for name in ["alpha.txt", "beta.txt"] {
            std::fs::write(dir.path().join(name), b"content").unwrap();
        }
        for (batched, deselect) in [(false, false), (true, false), (true, true)] {
            let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
            let side = Side::Left;
            if deselect {
                app.tab_mut(side).select_all(true, true);
            }
            let frame = timed_frame(&mut app, &ctx, 0.0, vec![]);
            let start = filename_pos(&app, &frame, side, "[folder]");
            let end = filename_pos(&app, &frame, side, "beta.txt");
            let list = app.list_rects[side.index()];
            let outside = if batched { end + vec2(0.0, file_row_height(&app) * 2.0) }
                else { pos2(end.x, list.bottom() + 2.0) };
            let press = secondary_button(start, true, Modifiers::NONE);
            let release = secondary_button(outside, false, Modifiers::NONE);
            if batched {
                timed_frame(&mut app, &ctx, 1.0, vec![press, Event::PointerMoved(end), release]);
            } else {
                timed_frame(&mut app, &ctx, 1.0, vec![press]);
                timed_frame(&mut app, &ctx, 1.1, vec![Event::PointerMoved(end), Event::PointerMoved(outside)]);
                timed_frame(&mut app, &ctx, 5.0, vec![]);
                assert!(app.popup.is_none(), "Holding a drag outside the list opened a menu");
                timed_frame(&mut app, &ctx, 5.1, vec![release]);
            }
            assert!(app.popup.is_none(), "Completing a drag opened a menu");
            assert!(app.right_sel.is_none());
            if deselect {
                assert!(app.tab(side).entries.iter().all(|entry| !entry.selected.get()));
                continue;
            }
            let targets = app.tab(side).targets();
            assert_eq!(targets.iter().map(|&i| app.tab(side).entries[i].name.as_str()).collect::<Vec<_>>(), ["folder", "alpha.txt", "beta.txt"]);

            timed_frame(&mut app, &ctx, 6.0, vec![secondary_button(end, true, Modifiers::NONE)]);
            timed_frame(&mut app, &ctx, 7.0, vec![]);
            timed_frame(&mut app, &ctx, 7.01, vec![]);
            assert!(app.popup.is_some());
            assert_eq!(app.tab(side).context_targets(true, false), targets);
        }
    }

    #[test]
    fn shift_right_click_requests_extended_menu_in_both_mouse_modes() {
        use egui::{Event, Modifiers, PointerButton, RawInput};

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("alpha.txt"), b"a").unwrap();
        std::fs::write(dir.path().join("beta.txt"), b"b").unwrap();
        for right_button_select in [true, false] {
            let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
            app.cfg.right_button_select = right_button_select;
            let tab = app.tab_mut(Side::Right);
            let alpha = tab.index_of("alpha.txt").unwrap();
            let beta = tab.index_of("beta.txt").unwrap();
            tab.set_cursor(alpha);
            tab.anchor = Some(alpha);
            tab.entries.set_selected(alpha, true);
            let frame = draw_frame(&mut app, &ctx, vec![]);
            let pos = filename_pos(&app, &frame, Side::Right, "beta.txt");
            for pressed in [true, false] {
                let events = vec![Event::PointerMoved(pos), Event::PointerButton {
                    pos, button: PointerButton::Secondary, pressed, modifiers: Modifiers::SHIFT,
                }, Event::ModifiersChanged(Modifiers::NONE)];
                ctx.run_ui(RawInput { events, screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 500.0))), ..Default::default() },
                    |ui| draw(&mut app, ui)).textures_delta.clear();
                if pressed {
                    assert!(app.pending.is_empty());
                }
            }
            assert_eq!(app.pending, [Cmd::PointerContextMenu { at: pos, background: false, extended: true }]);
            let tab = app.tab(Side::Right);
            assert_eq!(tab.cursor, beta);
            assert_eq!(tab.targets(), [alpha]);
            assert!(app.right_sel.is_none());
        }
    }

    #[test]
    fn shell_menu_follows_the_pointer_or_the_visible_cursor_cell() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..28 {
            std::fs::write(dir.path().join(format!("{i:02}.txt")), b"x").unwrap();
        }
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.active = Side::Left;
        app.hwnd = None;
        let loc = Location::Shell { title: "Test".into(), name: dir.path().to_string_lossy().into_owned(), parent: None };
        let (entries, _) = crate::panel::read_shell(&loc, Default::default()).unwrap();
        app.atab_mut().loc = loc;
        app.atab_mut().entries = entries.into();
        for view in [ViewMode::Full, ViewMode::Brief, ViewMode::Thumbs] {
            app.atab_mut().view = view;
            app.atab_mut().set_cursor(20);
            draw_frame(&mut app, &ctx, vec![]);
            let cell = app.cursor_rects[Side::Left.index()].unwrap();
            assert!(cell.is_positive());
            app.exec(&ctx, Cmd::ContextMenu { extended: false });
            let menu = app.popup.take().unwrap();
            assert!(matches!(menu.placement, PopupPlacement::Point(p) if cell.contains(p) && p.y == cell.bottom()));
            assert_eq!(menu.items[0].cmd, Some(Cmd::Open));
            let at = cell.center();
            for background in [false, true] {
                app.exec(&ctx, Cmd::PointerContextMenu { at, background, extended: false });
                let menu = app.popup.take().unwrap();
                assert!(matches!(menu.placement, PopupPlacement::Point(p) if p == at));
                assert_eq!(menu.items[0].cmd, Some(if background { Cmd::Reread } else { Cmd::Open }));
            }
        }
    }

    #[test]
    fn right_click_opens_the_context_menu_instead_of_a_pending_rename() {
        use egui::{Event, Modifiers, PointerButton};

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("alpha.txt"), b"a").unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.cfg.right_button_select = false;
        app.tab_mut(Side::Right).set_cursor(1);
        let frame = timed_frame(&mut app, &ctx, 0.0, Vec::new());
        let pos = filename_pos(&app, &frame, Side::Right, "alpha.txt");
        timed_frame(&mut app, &ctx, 1.0, pointer_button(pos, true, Modifiers::NONE));
        timed_frame(&mut app, &ctx, 1.05, pointer_button(pos, false, Modifiers::NONE));
        assert!(app.mouse_rename.is_some());

        let delay = ctx.options(|o| o.input_options.max_double_click_delay);
        for (pressed, time) in [(true, 1.05 + delay / 3.0), (false, 1.05 + 2.0 * delay / 3.0)] {
            let event = Event::PointerButton { pos, button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE };
            timed_frame(&mut app, &ctx, time, vec![event]);
        }
        timed_frame(&mut app, &ctx, 1.06 + delay, Vec::new());
        assert!(app.popup.is_some());
        assert!(app.rename.is_none());
        assert!(app.mouse_rename.is_none());
    }

    #[test]
    fn p3_files_and_system_commands_route_to_their_dialogs() {
        let temp = tempfile::tempdir().unwrap();
        let file = "file.txt";
        std::fs::write(temp.path().join(file), b"content").unwrap();
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        app.go(Side::Left, Location::fs(temp.path()), Some(file));
        app.active = Side::Left;
        type TestDialog = crate::dialogs::Dialog;
        app.exec(&ctx, commands::tc_command("562").unwrap().cmd.clone());
        assert!(matches!(app.dialog, Some(TestDialog::MimeFile { encode: true, .. })));
        app.exec(&ctx, commands::tc_command("563").unwrap().cmd.clone());
        assert!(matches!(app.dialog, Some(TestDialog::MimeFile { encode: false, .. })));
        app.exec(&ctx, commands::tc_command("2027").unwrap().cmd.clone());
        assert!(matches!(app.dialog, Some(TestDialog::Print(_))));
        app.exec(&ctx, commands::tc_command("2028").unwrap().cmd.clone());
        assert!(matches!(app.dialog, Some(TestDialog::Print(_))));
        app.exec(&ctx, commands::tc_command("504").unwrap().cmd.clone());
        assert!(matches!(app.dialog, Some(TestDialog::PrintFiles(ref paths)) if paths == &[temp.path().join(file)]));
        app.exec(&ctx, commands::tc_command("506").unwrap().cmd.clone());
        assert!(matches!(app.dialog, Some(TestDialog::SystemInformation(_))));
    }

    #[test]
    fn p3_manual_update_dialog_cancels_and_displays_an_offline_error() {
        let temp = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        let fixture = |app: &mut App| {
            let (sender, receiver) = std::sync::mpsc::channel();
            app.update_check = Some(crate::update::Check { receiver, show_result: false, notify: true });
            app.exec(&ctx, commands::tc_command("650").unwrap().cmd.clone());
            draw_frame(app, &ctx, Vec::new());
            sender
        };
        let sender = fixture(&mut app);
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        assert!(app.dialog.is_none());
        sender.send(Err("offline".into())).unwrap();
        draw_frame(&mut app, &ctx, Vec::new());
        assert!(app.dialog.is_none() && app.update_check.is_none());
        let sender = fixture(&mut app);
        sender.send(Err("offline".into())).unwrap();
        draw_frame(&mut app, &ctx, Vec::new());
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::UpdateResult(Some(Err(ref error)))) if error == "offline"));
    }

    #[test]
    fn p2_stacked_panels_persist_independent_dividers_and_use_panel_hit_areas() {
        let temp = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        app.cfg.divider = 0.63;
        app.exec(&ctx, commands::tc_command("305").unwrap().cmd.clone());
        app.exec(&ctx, Cmd::SetPanelSplit(30));
        for _ in 0..3 {
            draw_frame(&mut app, &ctx, Vec::new());
        }
        for scale in [1.0, 1.5, 2.0] {
            let mut input = egui::RawInput::default();
            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
            let frame = render_frame(&mut app, &ctx, input);
            assert_eq!(frame.pixels_per_point, scale);
            let [top, bottom] = app.panel_rects;
            assert!(top.bottom() < bottom.top() && top.left() == bottom.left() && top.width() == bottom.width());
            assert!(top.height() < bottom.height());
        }
        let config = crate::config::Config::load(app.cfg.file.clone());
        assert!(config.stacked_panels);
        assert_eq!(config.stacked_divider, 0.3);
        assert_eq!(config.divider, 0.63);
    }

    #[test]
    fn p2_tab_profiles_restore_both_active_tabs_and_allow_append() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = ["левый", "second", "right"].map(|name| temp.path().join(name));
        for dir in &dirs { std::fs::create_dir(dir).unwrap(); }
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        app.active = Side::Left;
        let tab_file = temp.path().join("folders.tab").to_string_lossy().into_owned();
        app.go(Side::Left, Location::fs(&dirs[0]), None);
        app.exec(&ctx, Cmd::NewTab);
        app.go(Side::Left, Location::fs(&dirs[1]), None);
        app.go(Side::Right, Location::fs(&dirs[2]), None);
        let left_count = app.panels[0].tabs.len();
        let index = app.panels[0].active;
        app.exec(&ctx, Cmd::SaveTabs { name: tab_file.clone(), side: Some(Side::Left), both: true });
        app.go(Side::Left, Location::fs(temp.path()), None);
        app.go(Side::Right, Location::fs(temp.path()), None);
        app.exec(&ctx, Cmd::LoadTabs { name: tab_file.clone(), side: None, append: false });
        assert_eq!(app.panels[0].active, index);
        assert_eq!(app.tab(Side::Left).loc.fs_path(), Some(dirs[1].as_path()));
        assert_eq!(app.tab(Side::Right).loc.fs_path(), Some(dirs[2].as_path()));
        app.exec(&ctx, Cmd::LoadTabs { name: tab_file, side: Some(Side::Left), append: true });
        assert_eq!(app.panels[0].tabs.len(), left_count * 2);
        assert_eq!(app.panels[0].active, left_count + index);
    }

    #[test]
    fn p2_lists_keep_unicode_names_and_shortcuts_preserve_existing_files() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("links");
        std::fs::create_dir(&dest).unwrap();
        let name = "Пробелы и кириллица.txt";
        std::fs::write(temp.path().join(name), "original").unwrap();
        std::fs::write(dest.join(format!("{name}.lnk")), "existing").unwrap();
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        app.go(Side::Right, Location::fs(&dest), None);
        app.active = Side::Left;
        app.apply_selection_list(&format!("Name\tSize\tDate\tAttributes\r\n{name}\t8\t\t\r\nmissing.txt"));
        assert_eq!(app.atab().entries.iter().filter(|entry| entry.selected.get()).count(), 1);
        let key = commands::map_key(Key::F5, egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
            commands::KeyCtx { editing: false, brief: true }).unwrap();
        app.exec(&ctx, key);
        assert_eq!(std::fs::read(dest.join(format!("{name}.lnk"))).unwrap(), b"existing");
        assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 2);
        assert_eq!(std::fs::read(temp.path().join(name)).unwrap(), b"original");
    }

    #[test]
    fn p2_sync_folder_change_tracks_children_and_resumes_after_missing_branch() {
        let temp = tempfile::tempdir().unwrap();
        let left = temp.path().join("left/base");
        let right = temp.path().join("right/base");
        for dir in [left.join("common"), left.join("only here/deeper"), right.join("common")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let (mut app, ctx) = test_app(&left, ViewMode::Brief);
        app.go(Side::Right, Location::fs(&right), None);
        app.cfg.sync_change_dir_mode = 7;
        app.exec(&ctx, Cmd::SyncChangeDir);
        app.go(Side::Left, Location::fs(left.join("common")), None);
        assert_eq!(app.tab(Side::Right).loc.fs_path(), Some(right.join("common").as_path()));
        app.go(Side::Left, Location::fs(&left), None);
        assert_eq!(app.tab(Side::Right).loc.fs_path(), Some(right.as_path()));
        app.go(Side::Left, Location::fs(left.join("only here")), None);
        app.go(Side::Left, Location::fs(left.join("only here/deeper")), None);
        assert_eq!(app.tab(Side::Right).loc.fs_path(), Some(right.as_path()));
        app.go(Side::Left, Location::fs(&left), None);
        app.go(Side::Left, Location::fs(left.join("common")), None);
        assert_eq!(app.tab(Side::Right).loc.fs_path(), Some(right.join("common").as_path()));
    }

    #[test]
    fn synchronized_navigation_follows_local_history_into_an_archive_and_keeps_it_on_missing_folders() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("base");
        let matched = local.join("Общий");
        let missing = local.join("Только локально");
        for folder in [&matched, &missing] { std::fs::create_dir_all(folder).unwrap(); }
        let file = dir.path().join("archive.zip");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&file).unwrap());
        zip.add_directory("base/Общий", zip::write::SimpleFileOptions::default()).unwrap();
        zip.finish().unwrap();
        let in_archive = |inner: &str| Location::Archive { archive: std::fs::canonicalize(&file).unwrap(), inner: inner.into() };
        let (mut app, ctx) = test_app(&local, ViewMode::Brief);
        app.go(Side::Right, in_archive("base"), None);
        app.active = Side::Left;
        app.cfg.sync_change_dir_mode = 7;
        app.exec(&ctx, Cmd::SyncChangeDir);
        app.go(Side::Left, Location::fs(&matched), None);
        assert_eq!(app.tab(Side::Right).loc, in_archive("base/Общий"));
        app.exec(&ctx, Cmd::HistoryBack);
        assert_eq!(app.tab(Side::Right).loc, in_archive("base"));
        app.go(Side::Left, Location::fs(&missing), None);
        assert_eq!(app.tab(Side::Right).loc, in_archive("base"));
        app.exec(&ctx, Cmd::Parent);
        app.go(Side::Left, Location::fs(&matched), None);
        assert_eq!(app.tab(Side::Right).loc, in_archive("base/Общий"));
    }

    #[test]
    fn synchronized_navigation_waits_for_both_slow_listings_and_keeps_peer_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let left = dir.path().join("left");
        let right = dir.path().join("right");
        for path in [left.join("common"), right.join("common"), left.join("missing")] {
            std::fs::create_dir_all(path).unwrap();
        }
        let (mut app, ctx) = test_app(&left, ViewMode::Brief);
        app.go(Side::Right, Location::fs(&right), None);
        let drive = app.atab().loc.drive_letter().unwrap();
        app.drives = vec![crate::win::DriveInfo { letter: drive, kind: crate::win::DriveKind::Network }];
        app.active = Side::Left;
        app.cfg.sync_change_dir_mode = 3;
        app.exec(&ctx, Cmd::SyncChangeDir);
        let wait = |app: &mut App| {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while [Side::Left, Side::Right].into_iter().any(|side| app.tab(side).loading.is_some()) && std::time::Instant::now() < until {
                draw_frame(app, &ctx, vec![]);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        app.go(Side::Left, Location::fs(left.join("common")), None);
        assert_eq!(app.tab(Side::Right).loc, Location::fs(&right));
        wait(&mut app);
        assert_eq!(app.tab(Side::Right).loc, Location::fs(right.join("common")));

        app.exec(&ctx, Cmd::HistoryBack);
        wait(&mut app);
        app.go(Side::Left, Location::fs(left.join("missing")), None);
        wait(&mut app);
        assert_eq!(app.tab(Side::Left).loc, Location::fs(left.join("missing")));
        assert_eq!(app.tab(Side::Right).loc, Location::fs(&right));
        assert!(app.sync_change_dir);
        assert!(app.toast.as_ref().is_some_and(|toast| toast.text.contains("matching folder")));
    }

    #[test]
    fn synchronized_navigation_follows_ftp_ftps_and_sftp_folders_on_loopback() {
        use crate::remote::{ConnParams, Connection, Protocol, live_tests::{servers, trust_in}};
        let local = tempfile::tempdir().unwrap();
        let host = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let child = "sub dir";
        std::fs::create_dir(local.path().join(child)).unwrap();
        std::fs::create_dir(host.path().join(child)).unwrap();
        let tls = servers::self_signed(state.path());
        let ssh = servers::sftp(host.path(), "sync-user", "sync-password");
        let ports = [(Protocol::Ftp, servers::ftp(host.path(), None)),
            (Protocol::Ftps, servers::ftp(host.path(), Some(&tls))), (Protocol::Sftp, ssh.port)];
        let trust = trust_in(state.path());
        trust.store.save_cert("127.0.0.1", ports[1].1, &crate::remote::trust::cert_fingerprint(&tls.der)).unwrap();

        for (protocol, port) in ports {
            let mut params = ConnParams::new(protocol, "127.0.0.1");
            params.port = port;
            let mut trust = trust.clone();
            if protocol == Protocol::Sftp {
                params.user = "sync-user".into();
                params.password = Some(crate::remote::Secret("sync-password".into()));
                params.key_file = Some(state.path().join("no-key"));
                trust.accepted.push(crate::remote::trust::ssh_fingerprint(&ssh.host_key));
            }
            let session = crate::remote::connect(&params, &trust).unwrap();
            let connection = Connection::new(params, protocol.short().into(), trust, session);
            let remote = |path: &str| Location::Remote { conn: connection.clone(), path: path.into() };
            let (mut app, ctx) = test_app(local.path(), ViewMode::Brief);
            let wait = |app: &mut App, ready: &dyn Fn(&App) -> bool| {
                let until = std::time::Instant::now() + std::time::Duration::from_secs(8);
                while !ready(app) {
                    draw_frame(app, &ctx, vec![]);
                    assert!(std::time::Instant::now() < until, "Navigation did not finish for {}", protocol.short());
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            };
            app.go(Side::Right, remote("/"), None);
            wait(&mut app, &|app| app.tab(Side::Right).loc == remote("/"));
            app.active = Side::Left;
            app.exec(&ctx, Cmd::SyncChangeDir);
            app.go(Side::Left, Location::fs(local.path().join(child)), None);
            wait(&mut app, &|app| app.tab(Side::Right).loc == remote("/sub dir"));
            app.active = Side::Right;
            app.exec(&ctx, Cmd::Parent);
            wait(&mut app, &|app| app.tab(Side::Left).loc == Location::fs(local.path()));
        }
    }

    #[test]
    fn p2_selection_lists_round_trip_ansi_and_unicode_details() {
        let temp = tempfile::tempdir().unwrap();
        let ascii = "alpha.txt";
        let unicode = "テスト и слова.txt";
        for name in [ascii, unicode] {
            std::fs::write(temp.path().join(name), b"data").unwrap();
        }
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        app.active = Side::Left;
        for (name, list, ansi) in [(ascii, "ansi.txt", true), (unicode, "wide.txt", false)] {
            app.apply_selection_list(name);
            app.exec(&ctx, Cmd::SaveFileSelection {
                name: list.into(), details: !ansi, ansi, headers: !ansi,
            });
            assert_eq!(std::fs::read(temp.path().join(list)).unwrap().starts_with(&[255, 254]), !ansi);
            for entry in &mut app.tab_mut(Side::Left).entries {
                entry.selected = false.into();
            }
            app.exec(&ctx, Cmd::LoadFileSelection(list.into()));
            let names: Vec<_> = app.atab().entries.iter().filter(|entry| entry.selected.get())
                .map(|entry| entry.name.as_str()).collect();
            assert_eq!(names, [name]);
            for entry in &mut app.tab_mut(Side::Left).entries {
                entry.selected = false.into();
            }
        }
    }

    #[test]
    fn p2_mark_newer_hides_equal_files_and_restores_both_lists() {
        let temp = tempfile::tempdir().unwrap();
        let left = temp.path().join("left");
        let right = temp.path().join("right");
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        for (dir, age) in [(&left, 5), (&right, 0)] {
            std::fs::create_dir(dir).unwrap();
            for (file, age) in [("same.txt", 0), ("newer.txt", age)] {
                let mut handle = std::fs::File::create(dir.join(file)).unwrap();
                std::io::Write::write_all(&mut handle, b"example").unwrap();
                handle.set_times(std::fs::FileTimes::new().set_modified(time + std::time::Duration::from_secs(age))).unwrap();
            }
        }
        std::fs::write(right.join("only right.txt"), b"keep").unwrap();
        let (mut app, ctx) = test_app(&left, ViewMode::Brief);
        app.go(Side::Right, Location::fs(&right), None);
        app.active = Side::Left;
        app.exec(&ctx, Cmd::MarkNewerHideSame);
        for side in [Side::Left, Side::Right] {
            let tab = app.tab(side);
            assert!(tab.comparison_active());
            assert!(tab.index_of("same.txt").is_none());
            assert_eq!(tab.entries[tab.index_of("newer.txt").unwrap()].selected.get(), side == Side::Left);
        }
        let tab = app.tab(Side::Right);
        assert!(tab.entries[tab.index_of("only right.txt").unwrap()].selected.get());
        app.exec(&ctx, Cmd::Reread);
        for side in [Side::Left, Side::Right] {
            assert!(app.tab(side).index_of("same.txt").is_some());
        }
        app.exec(&ctx, Cmd::MarkNewerHideSame);
        app.go(Side::Left, Location::fs(temp.path()), None);
        assert!(!app.tab(Side::Left).comparison_active());
        assert!(!app.tab(Side::Right).comparison_active());
        assert_eq!(std::fs::read(right.join("same.txt")).unwrap(), b"example");
    }

    #[test]
    fn p2_clipboard_listing_uses_names_paths_headers_and_target_side() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path();
        let target = source.join("target");
        std::fs::create_dir(&target).unwrap();
        let file = "notes α.txt";
        let path = target.join(file);
        std::fs::write(&path, b"text").unwrap();
        let (mut app, _) = test_app(source, ViewMode::Brief);
        app.go(Side::Right, Location::fs(&target), Some(file));
        assert_eq!(app.clipboard_listing(&Cmd::CopyNames, Side::Right), file);
        let details = app.clipboard_listing(
            &Cmd::CopyListing { paths: true, network: true, details: true, headers: true },
            Side::Right,
        );
        assert!(details.starts_with(&format!("Name\tSize\tDate\tAttributes\r\n{}\t4\t", path.display())));
        assert_eq!(app.clipboard_listing(&Cmd::CopyDirectories, Side::Right), target.to_string_lossy());
    }

    #[test]
    fn p2_nested_bar_commands_replace_only_requested_toolbar_or_open_popup() {
        use crate::buttonbar::{Action, BarKind, Step, parse_action};
        let temp = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        let path = temp.path().join("custom.bar");
        std::fs::write(&path, "[Buttonbar]\r\nButtoncount=1\r\nCmd1=cm_RereadSource\r\nIconic1=0\r\nMenu1=Refresh Here\r\n").unwrap();
        let execute = |app: &mut App, command: &str| {
            let Action::Internal(steps) = parse_action(command) else { panic!("expected internal command"); };
            let [Step::Cmd(command)] = steps.as_slice() else { panic!("expected one command"); };
            app.exec(&ctx, command.clone());
        };
        let main = app.bar_file(BarKind::Main);
        let vertical = app.bar_file(BarKind::Vertical);
        execute(&mut app, &format!("OPENBAR2 \"{}\"", path.display()));
        assert_eq!(app.bar_file(BarKind::Main), main);
        assert_eq!(app.bar_file(BarKind::Vertical), path);
        execute(&mut app, &format!("OPENBARMENU \"{}\"", path.display()));
        assert_eq!(app.popup.take().unwrap().items[0].label, "Refresh Here");
        assert_eq!(app.bar_file(BarKind::Main), main);
        assert_eq!(app.bar_file(BarKind::Vertical), path);
        execute(&mut app, "OPENBAR2 *");
        execute(&mut app, &format!("OPENBAR1 \"{}\"", path.display()));
        assert_eq!(app.bar_file(BarKind::Vertical), vertical);
        assert_eq!(app.bar_file(BarKind::Main), path);
        execute(&mut app, "OPENBAR *");
        assert_eq!(app.bar_file(BarKind::Main), main);
    }

    #[test]
    fn p2_activation_refresh_respects_each_drive_and_preserves_manual_refresh() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let (mut app, ctx) = test_app(dir, ViewMode::Brief);
        app.active = Side::Left;
        let drive = app.atab().loc.drive_letter().unwrap();
        app.cfg.refresh.changes = false;
        app.cfg.refresh.activation_excluded = drive.to_ascii_lowercase().to_string();
        app.update_watches();
        std::fs::write(dir.join("new.txt"), b"new").unwrap();
        app.refresh_on_activation();
        assert!(app.atab().index_of("new.txt").is_none());
        app.exec(&ctx, Cmd::Reread);
        assert!(app.atab().index_of("new.txt").is_some());
        std::fs::write(dir.join("activated.txt"), b"new").unwrap();
        app.cfg.refresh.activation_excluded.clear();
        app.refresh_on_activation();
        assert!(app.atab().index_of("activated.txt").is_some());
        app.save_config();
        assert_eq!(crate::config::Config::load(app.cfg.file.clone()).refresh, app.cfg.refresh);
    }

    #[test]
    #[ignore = "requires the isolated NTFS VHD prepared for the P2 acceptance stand"]
    fn p2_volume_label_round_trip_on_the_isolated_ntfs_volume() {
        use crate::dialogs::{Dialog, InputKind};
        use crate::win::volume;

        let root = std::path::PathBuf::from(std::env::var_os("MCOMMANDER_TEST_NTFS_LABEL_ROOT").unwrap());
        let marker = std::fs::read_to_string(root.join("mcommander-p2-fixture.txt")).unwrap();
        assert_eq!(marker.trim(), "MCommander P2 isolated NTFS VHD");
        let letter = root.to_str().unwrap().chars().next().unwrap();
        assert_eq!(root, std::path::Path::new(&format!("{letter}:\\")));
        let initial = volume::read(letter).unwrap();
        assert_eq!(initial.filesystem, "NTFS");
        assert_eq!(initial.label, "MC P2 TEST");
        let trial = tempfile::tempdir_in(root).unwrap();
        let (mut app, ctx) = test_app(trial.path(), ViewMode::Brief);
        let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for (key, expected) in [(Key::Escape, initial.label.as_str()), (Key::Enter, "MCommander Проверка")] {
                app.exec(&ctx, Cmd::VolumeLabel);
                let Some(Dialog::Input { kind: InputKind::VolumeLabel { serial, .. }, text, .. }) = &mut app.dialog else {
                    panic!("Expected Volume Label dialog");
                };
                assert_eq!(*serial, initial.serial);
                *text = "MCommander Проверка".into();
                draw_frame(&mut app, &ctx, vec![]);
                draw_frame(&mut app, &ctx, dialog_key(key));
                assert!(app.dialog.is_none());
                assert_eq!(volume::read(letter).unwrap().label, expected);
            }
        }));
        volume::set(letter, initial.serial, &initial.label).unwrap();
        assert_eq!(volume::read(letter).unwrap().label, initial.label);
        if let Err(failure) = run {
            std::panic::resume_unwind(failure);
        }
    }

    #[test]
    #[ignore = "set MCOMMANDER_TEST_NTFS_SMB_ROOT and MCOMMANDER_TEST_SMB_DRIVE to the same test share"]
    fn p2_smb_unc_and_mapped_panels_refresh_for_external_changes() {
        use std::{fs, path::{Component, PathBuf, Prefix}, time::{Duration, Instant}};

        let unc = PathBuf::from(std::env::var_os("MCOMMANDER_TEST_NTFS_SMB_ROOT").unwrap());
        assert!(matches!(unc.components().next(), Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..))));
        let drive = std::env::var("MCOMMANDER_TEST_SMB_DRIVE").unwrap();
        let [letter] = drive.as_bytes() else { panic!("Expected a drive letter without punctuation") };
        assert!(letter.is_ascii_uppercase());
        let letter = char::from(*letter);
        assert!(crate::win::drives().iter().any(|entry| entry.letter == letter
            && matches!(entry.kind, crate::win::DriveKind::Network)));
        let mapped = PathBuf::from(format!("{letter}:\\"));
        let share = tempfile::tempdir_in(&unc).unwrap();
        let mapped_dir = mapped.join(share.path().file_name().unwrap());
        let created = "новый файл.txt";
        fs::write(share.path().join(created), b"initial").unwrap();
        assert_eq!(fs::read(mapped_dir.join(created)).unwrap(), b"initial");

        let state = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(state.path(), ViewMode::Brief);
        app.cfg.refresh.slow_paths = true;
        app.cfg.refresh.on_activate = false;
        assert!(app.goto_typed_path(Side::Left, &share.path().to_string_lossy()));
        assert!(app.goto_typed_path(Side::Right, &mapped_dir.to_string_lossy()));
        let wait_for = |app: &mut App, present: &str, absent: Option<&str>| {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                draw_frame(app, &ctx, vec![]);
                if [Side::Left, Side::Right].into_iter().all(|side| {
                    let tab = app.tab(side);
                    tab.loading.is_none() && tab.index_of(present).is_some()
                        && absent.is_none_or(|name| tab.index_of(name).is_none())
                }) {
                    break;
                }
                assert!(Instant::now() < deadline, "Expected {present:?} and no {absent:?} on both SMB panels");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        wait_for(&mut app, created, None);
        app.active = Side::Right;
        let index = app.tab(Side::Right).index_of(created).unwrap();
        app.tab_mut(Side::Right).set_cursor(index);
        app.exec(&ctx, crate::commands::tc_command("cm_CopyNetNamesToClip").unwrap().cmd.clone());
        let frame = draw_frame(&mut app, &ctx, vec![]);
        let unc_name = share.path().join(created);
        assert!(frame.platform_output.commands.iter().any(|command| {
            matches!(command, egui::OutputCommand::CopyText(text) if std::path::Path::new(text) == unc_name)
        }), "{:?}", frame.platform_output.commands);
        app.update_watches();
        let second = "добавлен.txt";
        fs::write(mapped_dir.join(second), b"added after opening").unwrap();
        wait_for(&mut app, second, None);
        let renamed = "переименован.txt";
        fs::rename(share.path().join(second), share.path().join(renamed)).unwrap();
        wait_for(&mut app, renamed, Some(second));
        fs::remove_file(mapped_dir.join(renamed)).unwrap();
        wait_for(&mut app, created, Some(renamed));
        assert_eq!(fs::read(share.path().join(created)).unwrap(), b"initial");

        let nested = "общая папка";
        fs::create_dir(share.path().join(nested)).unwrap();
        fs::write(share.path().join(nested).join("nested.txt"), b"paired navigation").unwrap();
        wait_for(&mut app, nested, None);
        app.active = Side::Left;
        app.exec(&ctx, Cmd::SetSyncChangeDir(true));
        app.open_entry(Side::Left, app.tab(Side::Left).index_of(nested).unwrap(), false);
        wait_for(&mut app, "nested.txt", Some(created));
        assert_eq!(app.tab(Side::Left).loc, Location::fs(share.path().join(nested)));
        assert_eq!(app.tab(Side::Right).loc, Location::fs(mapped_dir.join(nested)));
        app.exec(&ctx, Cmd::Parent);
        wait_for(&mut app, created, Some("nested.txt"));
        assert_eq!(app.tab(Side::Left).loc, Location::fs(share.path()));
        assert_eq!(app.tab(Side::Right).loc, Location::fs(&mapped_dir));
    }

    #[test]
    fn disconnected_network_drive_drops_stale_entries_and_keeps_a_locked_tab() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("previous-share-file.txt"), b"fixture").unwrap();
        let (mut app, _) = test_app(dir.path(), ViewMode::Brief);
        let peer = app.tab(Side::Left).loc.clone();
        let fallback = dir.path().join("other");
        std::fs::create_dir(&fallback).unwrap();
        let disconnected = Location::fs(r"Z:\previous");
        app.tab_mut(Side::Right).history = vec![Location::fs(&fallback), disconnected.clone()];
        app.tab_mut(Side::Right).hist_pos = 1;
        app.tab_mut(Side::Right).loc = disconnected.clone();
        app.tab_mut(Side::Right).locked_name = Some("Share".into());
        let locked_id = app.tab(Side::Right).id;
        app.panels[Side::Right.index()].drive_dirs.insert('Z', disconnected.fs_path().unwrap().to_owned());
        app.drives.push(crate::win::DriveInfo { letter: 'Z', kind: crate::win::DriveKind::Network });
        app.sync_change_dir = true;
        let active = app.active;
        let current = app.drives.iter().filter(|drive| drive.letter != 'Z').cloned().collect();

        app.apply_drive_snapshot(current, 0);

        assert_eq!(app.active, active);
        assert_eq!(app.tab(Side::Left).loc, peer);
        assert!(app.tab(Side::Left).index_of("previous-share-file.txt").is_some());
        assert_eq!(app.tab(Side::Right).loc, Location::fs(fallback));
        assert!(app.tab(Side::Right).index_of("previous-share-file.txt").is_none());
        let locked = app.panels[Side::Right.index()].tabs.iter().find(|tab| tab.id == locked_id).unwrap();
        assert_eq!(locked.loc, disconnected);
        assert_eq!(locked.locked_name.as_deref(), Some("Share"));
        assert!(locked.entries.is_empty());
        assert!(!app.panels[Side::Right.index()].drive_dirs.contains_key(&'Z'));
    }

    #[test]
    fn disconnected_usb_drive_restores_the_last_local_folder_and_keeps_the_other_panel() {
        use crate::app::{BgMsg, ListingTarget};
        use crate::win::{DriveInfo, DriveKind};
        use std::{path::PathBuf, sync::{Arc, atomic::{AtomicBool, Ordering}}};

        for (kind, same_letter) in [(DriveKind::Removable, false), (DriveKind::Fixed, true)] {
            let dir = tempfile::tempdir().unwrap();
            let usb = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("keep.txt"), b"local").unwrap();
            std::fs::write(usb.path().join("old-usb.txt"), b"old media").unwrap();
            let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
            let local = app.tab(Side::Right).loc.clone();
            app.tab_mut(Side::Left).entries.iter_mut().find(|row| row.name == "keep.txt").unwrap().selected = true.into();
            let disconnected = Location::fs(r"Z:\old folder");
            let opts = app.list_opts();
            let tab = app.tab_mut(Side::Right);
            tab.loc = disconnected.clone();
            tab.history.push(disconnected.clone());
            tab.hist_pos = tab.history.len() - 1;
            tab.entries = crate::vfs::list_fs(usb.path(), opts).unwrap().into();
            tab.loading = Some(disconnected.clone());
            let cancelled = Arc::new(AtomicBool::new(false));
            tab.listing_cancel = Some(cancelled.clone());
            let (tab_id, generation) = (tab.id, tab.listing_generation);
            let mut background = tab.with_layout(Location::Archive {
                archive: PathBuf::from(r"Z:\old folder\archive.zip"), inner: String::new(),
            });
            background.entries = tab.full_listing().into();
            app.panels[Side::Right.index()].tabs.push(background);
            app.drives.retain(|drive| drive.letter != 'Z');
            app.drives.push(DriveInfo { letter: 'Z', kind });
            app.sync_change_dir = true;
            let drives = app.drives.iter().filter(|drive| same_letter || drive.letter != 'Z').cloned().collect();
            app.bg_tx.send(BgMsg::Listed(crate::app::Listed { order: None, branch: None,
                tab_id, generation, loc: disconnected, resolved: None, target: ListingTarget::Watch, opts,
                focus: None, listing: Ok((crate::vfs::list_fs(usb.path(), opts).unwrap(), None)),
            })).unwrap();

            app.apply_drive_snapshot(drives, if same_letter { 1 << 25 } else { 0 });
            draw_frame(&mut app, &ctx, vec![]);

            assert!(cancelled.load(Ordering::Relaxed));
            assert_eq!(app.active, Side::Right);
            assert_eq!(app.tab(Side::Right).loc, local);
            assert!(app.tab(Side::Right).index_of("old-usb.txt").is_none());
            let background = app.panels[Side::Right.index()].tabs.last().unwrap();
            assert!(background.entries.is_empty() && background.zip.is_none());
            assert_eq!(background.error.as_deref(), Some("Drive Z: disconnected."));
            assert_eq!(app.tab(Side::Left).loc, local);
            assert!(app.tab(Side::Left).entries.iter().any(|row| row.name == "keep.txt" && row.selected.get()));
            assert!(app.dialog.is_none());
        }
    }

    #[test]
    fn p2_help_selects_context_and_returns_to_the_same_dialog() {
        let temp = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        app.exec(&ctx, Cmd::Options);
        draw_frame(&mut app, &ctx, Vec::new());
        draw_frame(&mut app, &ctx, dialog_key(Key::F1));
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::Help { topic: 4, .. })));
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::Options { .. })));
    }

    #[test]
    fn toolbar_context_menu_runs_program_actions_and_navigates_to_the_start_path() {
        use crate::buttonbar::{BarButton, BarKind, ButtonBar};
        use egui::{Event, Modifiers, PointerButton};
        let temp = tempfile::tempdir().unwrap();
        let working = temp.path().join("Рабочая папка");
        std::fs::create_dir(&working).unwrap();
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        app.active = Side::Left;
        app.cfg.show_toolbar = true;
        app.cfg.show_middle_bar = true;
        let button = BarButton {
            cmd: "notepad.exe -flag".into(),
            params: "?%P".into(),
            path: working.to_string_lossy().into_owned(),
            tip: "Tool title|Second line".into(),
            ..Default::default()
        };
        for kind in [BarKind::Main, BarKind::Vertical] {
            assert!(app.set_bar(kind, ButtonBar { buttons: vec![button.clone()], ..Default::default() }));
            draw_frame(&mut app, &ctx, vec![]);
            let pos = app.bar_hits.iter().find(|(bar, _, _)| *bar == kind).unwrap().2.center();
            for pressed in [true, false] {
                draw_frame(&mut app, &ctx, vec![Event::PointerMoved(pos), Event::PointerButton {
                    pos, button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE,
                }]);
            }
            let items = app.popup.take().unwrap().items;
            let command = |label: &str| items.iter().find(|item| item.label == label).unwrap().cmd.clone().unwrap();
            let labels: Vec<_> = items.iter().filter(|item| !item.label.is_empty() && item.label != "Paste")
                .map(|item| item.label.as_str()).collect();
            assert_eq!(labels, ["Tool title", "As Administrator", "Change...", "Delete",
                &format!("cd {}", working.display()), "Cut", "Copy",
                &format!("Change {}...", kind.title()), &format!("Hide {}", kind.title())]);
            for (label, admin) in [("Tool title", false), ("As Administrator", true)] {
                app.exec(&ctx, command(label));
                let Some(crate::dialogs::Dialog::RunParams(run)) = app.dialog.take() else {
                    panic!("expected the existing parameter dialog");
                };
                assert_eq!(run.admin, admin);
                assert_eq!(run.program, "notepad.exe");
                assert!(run.args.starts_with("-flag"));
                assert_eq!(run.dir.as_deref(), Some(working.as_path()));
            }
            app.exec(&ctx, command(&format!("cd {}", working.display())));
            assert_eq!(app.atab().loc.fs_path(), Some(working.as_path()));
        }
        let internal = BarButton::command("cm_RereadSource");
        assert!(app.set_bar(BarKind::Main, ButtonBar { buttons: vec![internal], ..Default::default() }));
        let items = app.bar_menu_items(BarKind::Main, Some(0), None);
        assert!(items.iter().all(|item| item.label != "As Administrator" && !item.label.starts_with("cd ")));
    }

    #[test]
    fn toolbar_cut_copy_and_paste_persist_and_keep_the_original_on_failure() {
        use crate::buttonbar::{BarButton, BarKind, ButtonBar};
        let temp = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(temp.path(), ViewMode::Brief);
        let source = BarButton { tip: "Копия".into(), ..BarButton::command("cm_RereadSource") };
        let target = BarButton::command("cm_SrcLong");
        let main = BarKind::Main;
        let vertical = BarKind::Vertical;
        assert!(app.set_bar(main, ButtonBar { buttons: vec![source.clone()], ..Default::default() }));
        assert!(app.set_bar(vertical, ButtonBar { buttons: vec![target.clone()], ..Default::default() }));
        app.copy_bar_button(main, 0, true, |_| Err("Clipboard is busy".into()));
        assert!(app.dialog.take().is_some());
        assert_eq!(ButtonBar::load(&app.bar_file(main)).unwrap().buttons, [source.clone()]);

        let mut clipboard = String::new();
        app.copy_bar_button(main, 0, false, |text| { clipboard = text.into(); Ok(()) });
        assert_eq!(app.bars[main.index()].buttons, [source.clone()]);
        let paste = BarButton::from_clipboard_text(&clipboard).unwrap();
        let items = app.bar_menu_items(vertical, Some(0), Some(paste));
        let cmd = items.into_iter().find(|item| item.label == "Paste").unwrap().cmd.unwrap();
        app.exec(&ctx, cmd);
        assert_eq!(ButtonBar::load(&app.bar_file(vertical)).unwrap().buttons, [target, source.clone()]);

        app.active_bar_files[main.index()] = Some(temp.path().to_owned());
        app.copy_bar_button(main, 0, true, |text| { assert_eq!(text, clipboard); Ok(()) });
        assert!(app.dialog.take().is_some());
        assert_eq!(app.bars[main.index()].buttons, [source]);
        app.active_bar_files[main.index()] = None;
        app.copy_bar_button(main, 0, true, |text| { assert_eq!(text, clipboard); Ok(()) });
        assert!(app.bars[main.index()].buttons.is_empty());
        assert!(ButtonBar::load(&app.bar_file(main)).unwrap().buttons.is_empty());
    }

    #[test]
    fn toolbar_editor_previews_insertion_and_saves_only_on_ok() {
        use crate::buttonbar::{BarButton, BarKind, ButtonBar};
        use crate::dialogs::Dialog;
        use egui::{Event, Modifiers};

        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let render = |app: &mut App, events| render_frame(app, &ctx, egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200., 960.))),
            events,
            ..Default::default()
        });
        let button_rect = |index: usize| ctx.read_response(egui::Id::unique(("bar-preview-button", index))).unwrap().rect;
        let begin_drag = |app: &mut App, from, to| {
            render(app, pointer_button(from, true, Modifiers::NONE));
            render(app, vec![Event::PointerMoved(to)])
        };
        let click = |app: &mut App, label| {
            let pos = dialog_label(&render(app, vec![]), label);
            for pressed in [true, false] {
                render(app, pointer_button(pos, pressed, Modifiers::NONE));
            }
        };
        let mut original = ButtonBar {
            buttons: vec![
                BarButton { params: "source args".into(), ..BarButton::command("cm_RereadSource") },
                BarButton::default(),
                BarButton::command("-2"),
            ],
            button_size: None,
        };
        original.buttons.extend((0..22).map(|i| BarButton { tip: format!("Item {i}"), ..BarButton::command("cm_SrcShort") }));
        original.buttons.push(BarButton { tip: "Destination".into(), ..BarButton::command("cm_SrcLong") });
        let last = original.buttons.len() - 1;

        for (kind, query, confirm, size) in [
            (BarKind::Main, "reorder top toolbar buttons", "Cancel", 32),
            (BarKind::Vertical, "reorder middle toolbar buttons", "OK", 64),
        ] {
            original.button_size = Some(size);
            let mut inserted = original.clone();
            inserted.buttons.swap(0, 3);
            inserted.buttons[3..].rotate_left(1);
            let expected = if confirm == "OK" { &inserted } else { &original };
            assert!(app.set_bar(kind, original.clone()));
            render(&mut app, modified_key(Key::P, Modifiers::CTRL | Modifiers::SHIFT));
            render(&mut app, vec![]);
            render(&mut app, vec![Event::Text(query.into())]);
            render(&mut app, dialog_key(Key::Enter));
            assert!(matches!(&app.dialog, Some(Dialog::BarEditor(ed)) if ed.kind == kind && ed.bar == original));
            for _ in 0..5 {
                render(&mut app, vec![]);
            }
            let source = button_rect(0).center();
            let target = button_rect(last).center();
            assert!(target.y > source.y);
            let hover = render(&mut app, vec![Event::PointerMoved(source)]);
            assert_eq!(hover.platform_output.cursor_icon, CursorIcon::PointingHand);

            // Track the long horizontal strokes of the Full icon as its neighbor moves past it.
            let previous = button_rect(last - 1);
            let full_x = |frame: &egui::FullOutput| {
                frame.shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::LineSegment { points: [a, b], .. }
                        if previous.union(button_rect(last)).contains(*a) && b.x - a.x > 9. => Some(a.x),
                    _ => None,
                }).expect("Full icon in last two slots")
            };
            let initial_x = full_x(&hover);
            ctx.all_styles_mut(|style| style.animation_time = 0.12);
            let adjacent = begin_drag(&mut app, previous.center(), target);
            assert_eq!(adjacent.platform_output.cursor_icon, CursorIcon::PointingHand);
            let moving_x = full_x(&render(&mut app, vec![]));
            for _ in 0..10 {
                render(&mut app, vec![]);
            }
            let settled_x = full_x(&render(&mut app, vec![]));
            assert!(settled_x < moving_x && moving_x < initial_x);
            assert!(previous.x_range().contains(settled_x));
            ctx.all_styles_mut(|style| style.animation_time = 0.);
            assert!(!adjacent.shapes.iter().any(|clip| matches!(&clip.shape, egui::Shape::Rect(shape)
                if shape.rect == button_rect(0) && shape.stroke.color == app.pal.accent)));
            render(&mut app, dialog_key(Key::Escape));
            render(&mut app, pointer_button(target, false, Modifiers::NONE));

            for invalid in [button_rect(1).center(), button_rect(2).center(), pos2(source.x, source.y - 44.)] {
                let frame = begin_drag(&mut app, source, invalid);
                assert_eq!(frame.platform_output.cursor_icon, CursorIcon::NotAllowed);
                render(&mut app, pointer_button(invalid, false, Modifiers::NONE));
                let Some(Dialog::BarEditor(editor)) = &app.dialog else { panic!("Editor closed at {invalid:?}") };
                assert_eq!(editor.bar, original, "{kind:?}: {source:?} to {invalid:?}, preview now {:?}", button_rect(0));
            }
            let reverse = begin_drag(&mut app, target, source);
            assert_eq!(reverse.platform_output.cursor_icon, CursorIcon::PointingHand);
            assert!(reverse.shapes.iter().any(|clip| matches!(&clip.shape, egui::Shape::Rect(shape)
                if shape.rect == button_rect(0) && shape.stroke.color == app.pal.accent)));
            let cancelled = render(&mut app, dialog_key(Key::Escape));
            assert_eq!(full_x(&cancelled), initial_x);
            render(&mut app, pointer_button(source, false, Modifiers::NONE));
            assert!(matches!(&app.dialog, Some(Dialog::BarEditor(ed)) if ed.bar == original));

            // Reverse direction mid-drag and insert between two neighbors.
            let between = button_rect(4).right_center() + vec2(1., 0.);
            begin_drag(&mut app, target, source);
            let middle = render(&mut app, vec![Event::PointerMoved(between)]);
            assert!(middle.shapes.iter().any(|clip| matches!(&clip.shape, egui::Shape::Rect(shape)
                if shape.rect == button_rect(5) && shape.stroke.color == app.pal.accent)));
            render(&mut app, pointer_button(between, false, Modifiers::NONE));
            let mut placed = original.clone();
            placed.buttons[5..].rotate_right(1);
            assert!(matches!(&app.dialog, Some(Dialog::BarEditor(ed)) if ed.bar == placed && ed.sel == Some(5)));
            begin_drag(&mut app, button_rect(5).center(), target);
            render(&mut app, pointer_button(target, false, Modifiers::NONE));
            assert!(matches!(&app.dialog, Some(Dialog::BarEditor(ed)) if ed.bar == original));

            let frame = begin_drag(&mut app, source, target);
            assert_eq!(frame.platform_output.cursor_icon, CursorIcon::PointingHand);
            assert!(previous.x_range().contains(full_x(&frame)));
            assert!(frame.shapes.iter().any(|clip| matches!(&clip.shape, egui::Shape::Rect(shape)
                if shape.rect == button_rect(last) && shape.stroke.color == app.pal.accent)));
            assert!(!frame.shapes.iter().any(|clip| matches!(&clip.shape, egui::Shape::Rect(shape)
                if shape.rect == button_rect(0) && shape.stroke.color == app.pal.accent)));
            assert!(matches!(&app.dialog, Some(Dialog::BarEditor(ed)) if ed.bar == original));
            let tail = button_rect(last).right_center() + vec2(12., 0.);
            render(&mut app, pointer_button(tail, false, Modifiers::NONE));
            assert!(matches!(&app.dialog, Some(Dialog::BarEditor(ed)) if ed.bar == inserted && ed.sel == Some(last)));
            begin_drag(&mut app, target, source);
            render(&mut app, pointer_button(source, false, Modifiers::NONE));
            assert!(matches!(&app.dialog, Some(Dialog::BarEditor(ed)) if ed.bar == original && ed.sel == Some(0)));
            begin_drag(&mut app, source, target);
            render(&mut app, pointer_button(target, false, Modifiers::NONE));
            assert!(matches!(&app.dialog, Some(Dialog::BarEditor(ed)) if ed.bar == inserted && ed.sel == Some(last)));
            let file = app.bar_file(kind);
            assert_eq!(app.bars[kind.index()], original);
            assert_eq!(ButtonBar::load(&file).unwrap(), original);
            click(&mut app, confirm);
            assert!(app.dialog.is_none());
            assert_eq!(&app.bars[kind.index()], expected);
            assert_eq!(&ButtonBar::load(&file).unwrap(), expected);
        }
    }

    #[test]
    fn toolbar_button_size_is_searchable_and_applies_only_after_saving() {
        use crate::buttonbar::{BarKind, ButtonBar};
        use crate::dialogs::Dialog;

        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.cfg.show_toolbar = true;
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let render = |app: &mut App, events| render_frame(app, &ctx, egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200., 960.))),
            events,
            ..Default::default()
        });
        let click = |app: &mut App, label| {
            let frame = render(app, vec![]);
            let pos = dialog_label(&frame, label);
            for pressed in [true, false] {
                render(app, pointer_button(pos, pressed, egui::Modifiers::NONE));
            }
        };
        for (confirm, expected) in [("Cancel", None), ("OK", Some(48))] {
            render(&mut app, modified_key(Key::P, egui::Modifiers::CTRL | egui::Modifiers::SHIFT));
            render(&mut app, vec![]);
            render(&mut app, vec![egui::Event::Text("top button size".into())]);
            render(&mut app, dialog_key(Key::Enter));
            assert!(matches!(&app.dialog, Some(Dialog::BarEditor(ed)) if ed.kind == BarKind::Main && ed.bar.button_size.is_none()));
            render(&mut app, vec![]);
            click(&mut app, "▾");
            assert!(matches!(&app.dialog, Some(Dialog::BarEditor(ed)) if ed.bar.button_size == Some(28)));
            click(&mut app, "28");
            render(&mut app, vec![egui::Event::Text("5".into())]);
            assert!(matches!(&app.dialog, Some(Dialog::BarEditor(ed)) if ed.bar.button_size == Some(16)));
            click(&mut app, "▾");
            assert!(matches!(&app.dialog, Some(Dialog::BarEditor(ed)) if ed.bar.button_size == Some(16)));
            click(&mut app, "▴");
            assert!(matches!(&app.dialog, Some(Dialog::BarEditor(ed)) if ed.bar.button_size == Some(18)));
            click(&mut app, "Default");
            assert!(matches!(&app.dialog, Some(Dialog::BarEditor(ed)) if ed.bar.button_size.is_none()));
            click(&mut app, "30");
            render(&mut app, vec![egui::Event::Text("48".into())]);
            assert!(matches!(&app.dialog, Some(Dialog::BarEditor(ed)) if ed.bar.button_size == Some(48)));
            assert_eq!(app.bars[0].button_size, None);
            click(&mut app, confirm);
            assert!(app.dialog.is_none());
            assert_eq!(app.bars[0].button_size, expected);
        }
        let file = app.bar_file(BarKind::Main);
        assert_eq!(ButtonBar::load(&file).unwrap(), app.bars[0]);
        assert_eq!(app.bars[1].button_size, None);
        for dpi in [1.0, 1.5] {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(440., 680.));
            let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpi);
            render_frame(&mut app, &ctx, input.clone());
            let frame = render_frame(&mut app, &ctx, input);
            let mut buttons = app.bar_hits.iter().filter(|(kind, _, _)| *kind == BarKind::Main);
            let first = buttons.next().unwrap().2;
            assert_eq!(first.size() * frame.pixels_per_point, vec2(48. * dpi, 48. * dpi));
            assert!(buttons.any(|(_, _, rect)| rect.top() > first.top() && screen.contains_rect(*rect)));
        }
    }

    #[test]
    fn divider_cursor_only_appears_away_from_toolbar_buttons() {
        use crate::buttonbar::{BarButton, BarKind};
        use crate::dialogs::{Dialog, InputKind};
        use egui::{Event, Modifiers};

        let dir = tempfile::tempdir().unwrap();
        for (stacked, size) in [(false, None), (true, None), (false, Some(16)), (true, Some(48))] {
            let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
            app.cfg.stacked_panels = stacked;
            app.cfg.show_middle_bar = true;
            let bar = BarKind::Vertical;
            app.bars[bar.index()].button_size = size;
            app.bars[bar.index()].buttons = vec![BarButton { cmd: "cm_MkDir".into(), ..Default::default() }];
            draw_frame(&mut app, &ctx, vec![]);
            let button_rect = app.bar_hits.iter().find(|(kind, _, _)| *kind == bar).unwrap().2;
            let area = app.bar_areas[bar.index()];
            let expected = f32::from(size.unwrap_or(28));
            assert_eq!(button_rect.size(), vec2(expected, expected));
            assert_eq!(if stacked { area.height() } else { area.width() }, expected + 8.0);
            let button = button_rect.right_center() - vec2(1., 0.);
            let (free, resize_cursor) = if stacked {
                (pos2(area.right() - 24.0, area.center().y), CursorIcon::ResizeVertical)
            } else {
                (pos2(area.center().x, area.bottom() - 24.0), CursorIcon::ResizeHorizontal)
            };

            for (pos, expected) in [(button, CursorIcon::Default), (free, resize_cursor), (button, CursorIcon::Default)] {
                let frame = draw_frame(&mut app, &ctx, vec![Event::PointerMoved(pos)]);
                assert_eq!(frame.platform_output.cursor_icon, expected, "stacked={stacked}, pos={pos:?}");
            }
            for pressed in [true, false] {
                draw_frame(&mut app, &ctx, pointer_button(button, pressed, Modifiers::NONE));
            }
            assert!(matches!(app.dialog, Some(Dialog::Input { kind: InputKind::MkDir, .. })));
        }
    }

    #[test]
    fn divider_menu_applies_and_saves_split_and_updates_vertical_bar_action() {
        use egui::{Event, Modifiers, PointerButton};

        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.cfg.show_middle_bar = false;
        let open_menu = |app: &mut App| {
            draw_frame(app, &ctx, vec![]);
            let [left, right] = app.panel_rects;
            let pos = pos2((left.right() + right.left()) * 0.5, left.bottom() - 24.0);
            for pressed in [true, false] {
                draw_frame(app, &ctx, vec![Event::PointerMoved(pos), Event::PointerButton {
                    pos, button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE,
                }]);
            }
        };

        open_menu(&mut app);
        let popup = app.popup.as_ref().unwrap();
        let labels: Vec<_> = popup.items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(labels, ["20/80", "30/70", "40/60", "50/50", "60/40", "70/30", "80/20", "",
            "Change vertical button bar...", "Show vertical button bar"]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        draw_frame(&mut app, &ctx, vec![]);
        let [left, right] = app.panel_rects;
        assert!((left.width() - 0.2 * (left.width() + right.width())).abs() <= 0.5);
        assert_eq!(crate::config::Config::load(app.cfg.file.clone()).divider, 0.2);

        open_menu(&mut app);
        draw_frame(&mut app, &ctx, dialog_key(Key::ArrowUp));
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert!(app.cfg.show_middle_bar);
        open_menu(&mut app);
        let popup = app.popup.as_ref().unwrap();
        assert_eq!(popup.items[6].label, "80/20");
        assert_eq!(popup.items.last().unwrap().label, "Hide vertical button bar");
    }

    #[test]
    fn hovering_disabled_tab_commands_never_highlights_or_activates_another_row() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let child = dir.path().join("child");
        std::fs::create_dir(&child).unwrap();
        let side = app.active;
        app.exec(&ctx, Cmd::NewTab);
        app.go(side, Location::fs(&child), None);
        draw_frame(&mut app, &ctx, vec![]);
        app.open_tab_menu(side, 1, pos2(100.0, 100.0));
        draw_frame(&mut app, &ctx, vec![]);
        let frame = draw_frame(&mut app, &ctx, vec![]);
        let menu = ctx.read_response(egui::Id::unique("mc-popup")).unwrap().rect;
        let color = app.pal.cursor_fill;
        let check = |frame: egui::FullOutput, target: Option<Pos2>| {
            let rows: Vec<_> = frame.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.fill == color && menu.contains_rect(r.rect) => Some(r.rect),
                _ => None,
            }).collect();
            assert_eq!(rows.len(), usize::from(target.is_some()), "Unexpected highlights: {rows:?}, target {target:?}");
            if let Some(pos) = target {
                assert!(rows[0].contains(pos));
            }
        };
        let first = dialog_label(&frame, "Duplicate this tab");
        let disabled = dialog_label(&frame, "Close duplicate tabs");
        let last = dialog_label(&frame, "Show list of all tabs");
        let hover = |app: &mut App, pos| draw_frame(app, &ctx, vec![egui::Event::PointerMoved(pos)]);
        check(hover(&mut app, first), Some(first));
        check(hover(&mut app, last), Some(last));
        for dx in [0.0, 4.0, 8.0, 0.0] {
            check(hover(&mut app, disabled + vec2(dx, 0.0)), None);
            check(draw_frame(&mut app, &ctx, vec![]), None);
        }
        for pressed in [true, false] {
            check(draw_frame(&mut app, &ctx, pointer_button(disabled, pressed, egui::Modifiers::NONE)), None);
        }
        check(draw_frame(&mut app, &ctx, dialog_key(Key::Enter)), None);
        assert_eq!(app.panels[side.index()].tabs.len(), 2);
        assert!(app.popup.is_some());
        check(draw_frame(&mut app, &ctx, dialog_key(Key::ArrowDown)), Some(last));
    }

    #[test]
    fn tab_menu_targets_the_clicked_tab_and_keeps_background_duplicates_inactive() {
        use egui::{Event, Modifiers, PointerButton};
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("child");
        std::fs::create_dir(&sub).unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        let side = Side::Left;
        app.active = side;
        app.exec(&ctx, Cmd::NewTab);
        app.go(side, Location::fs(&sub), None);
        app.exec(&ctx, Cmd::PrevTab);
        app.active = Side::Right;
        let click_tab = |app: &mut App| {
            draw_frame(app, &ctx, vec![]);
            let pos = ctx.read_response(egui::Id::unique(("tab", side.index(), 1_usize))).unwrap().rect.center();
            for pressed in [true, false] {
                draw_frame(app, &ctx, vec![Event::PointerMoved(pos), Event::PointerButton {
                    pos, button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE,
                }]);
            }
        };
        click_tab(&mut app);
        let popup = app.popup.as_ref().unwrap();
        assert_eq!(popup.items[0].detail, "Ctrl+Shift+T");
        assert_eq!(popup.items.iter().filter(|i| !i.label.is_empty()).count(), 13);
        assert!(popup.items.iter().any(|item| matches!(item.cmd, Some(Cmd::TabAt(_, _, TabAction::LockWithNavigation)))));
        assert_eq!(popup.items.iter().filter(|item| matches!(
            item.cmd, Some(Cmd::TabAt(_, _, TabAction::SaveFile { .. } | TabAction::LoadFile { .. }))
        )).count(), 4);
        assert!(popup.items.iter().find(|i| i.label == "Close duplicate tabs").unwrap().cmd.is_none());
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        let panel = &app.panels[side.index()];
        assert_eq!(panel.active, 0);
        assert_eq!(panel.tabs.len(), 3);
        assert_eq!(panel.tabs[2].loc, Location::fs(&sub));
        assert_ne!(panel.tabs[1].id, panel.tabs[2].id);
        assert_eq!(app.active, Side::Right);
        click_tab(&mut app);
        assert!(app.popup.as_ref().unwrap().items.iter().any(|i| matches!(i.cmd, Some(Cmd::TabAt(_, _, TabAction::CloseDuplicates)))));
        let steps = app.popup.as_ref().unwrap().items.iter().filter_map(|item| item.cmd.as_ref())
            .position(|command| matches!(command, Cmd::TabAt(_, _, TabAction::CopyToOther))).unwrap();
        for _ in 0..steps {
            draw_frame(&mut app, &ctx, dialog_key(Key::ArrowDown));
        }
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert_eq!(app.tab(Side::Right).loc, Location::fs(&sub));
        assert_eq!(app.panels[Side::Right.index()].tabs.len(), 2);
        assert_eq!(app.tab(side).loc, Location::fs(dir.path()));
    }

    #[test]
    fn tab_shortcuts_and_bulk_closing_preserve_the_target_and_locked_tabs() {
        use egui::Modifiers;
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
        let side = app.active;
        let original = app.atab().id;
        let press = |app: &mut App, key| {
            draw_frame(app, &ctx, modified_key(key, Modifiers::CTRL | Modifiers::COMMAND | Modifiers::SHIFT));
        };
        press(&mut app, Key::T);
        press(&mut app, Key::T);
        assert_eq!(app.atab().id, original);
        let panel = &app.panels[side.index()];
        let keep = panel.tabs[1].id;
        let locked = panel.tabs[2].id;
        app.exec(&ctx, Cmd::TabAt(side, locked, TabAction::ToggleLock));
        app.exec(&ctx, Cmd::TabAt(side, keep, TabAction::CloseDuplicates));
        assert_eq!(app.atab().id, keep);
        press(&mut app, Key::T);
        press(&mut app, Key::W);
        assert_eq!(app.panels[side.index()].tabs.len(), 2);
        press(&mut app, Key::A);
        assert_eq!(app.popup.as_ref().unwrap().items.len(), 2);
        draw_frame(&mut app, &ctx, dialog_key(Key::ArrowDown));
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert_eq!(app.atab().id, locked);
        app.exec(&ctx, Cmd::CurrentTab(TabAction::Close));
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::Confirm { .. })));
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        assert_eq!(app.atab().id, locked);
        app.exec(&ctx, Cmd::TabAt(side, keep, TabAction::Close));
        assert_eq!(app.atab().id, locked);
        assert_eq!(app.panels[side.index()].active, 0);
        draw_frame(&mut app, &ctx, vec![]);
        assert!(ctx.read_response(egui::Id::unique(("tab", side.index(), 0_usize))).is_some());
    }

    #[test]
    fn rename_tab_changes_only_its_caption_and_locks_the_location() {
        let dir = tempfile::tempdir().unwrap();
        let child = dir.path().join("child");
        std::fs::create_dir(&child).unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
        app.exec(&ctx, Cmd::CurrentTab(TabAction::Rename));
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, vec![egui::Event::Text("Проекты".into())]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert_eq!(app.atab().caption(), "Проекты");
        app.go(app.active, Location::fs(&child), None);
        let panel = &app.panels[app.active.index()];
        assert_eq!(panel.tabs.len(), 2);
        assert_eq!(panel.tabs[0].loc, Location::fs(dir.path()));
        assert_eq!(panel.tab().loc, Location::fs(&child));
        app.save_config();
        let cfg = crate::config::Config::load(dir.path().join("mcommander.ini"));
        let opts = crate::app::Options { config: cfg.file.clone(), left: None, right: None, steps: Default::default() };
        let saved = App::new(&eframe::CreationContext::_new_kittest(egui::Context::default()), cfg, opts);
        let restored = &saved.panels[app.active.index()].tabs[0];
        assert_eq!(restored.loc, Location::fs(dir.path()));
        assert_eq!(restored.caption(), "Проекты");
        app.exec(&ctx, Cmd::PrevTab);
        app.exec(&ctx, Cmd::CurrentTab(TabAction::ToggleLock));
        assert_eq!(app.atab().caption(), app.atab().loc.caption());
    }

    #[test]
    fn restored_wsl_tab_keeps_its_saved_path_and_one_history_entry() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
        let saved = r"\\wsl.localhost\Ubuntu\bin";
        let requested = Location::fs(saved);
        let alias = Location::FsAlias {
            path: saved.into(), target: r"\\wsl.localhost\Ubuntu\usr\bin".into(),
            parent: std::sync::Arc::new(Location::fs(r"\\wsl.localhost\Ubuntu\")),
        };
        let opts = app.list_opts();
        let tab = app.atab_mut();
        *tab = crate::panel::Tab::new(requested.clone(), tab.sort, tab.view);
        tab.loading = Some(requested.clone());
        let tab_id = tab.id;
        app.bg_tx.send(crate::app::BgMsg::Listed(crate::app::Listed { order: None, branch: None,
            tab_id, generation: 0, loc: requested, resolved: Some(alias.clone()),
            listing: Ok((vec![FileEntry::parent_entry(None, crate::format::ATTR_DIRECTORY)], None)),
            focus: None, target: crate::app::ListingTarget::Navigate(None), opts,
        })).unwrap();

        draw_frame(&mut app, &ctx, vec![]);
        assert_eq!(app.atab().loc, alias);
        assert_eq!(app.atab().history, vec![alias]);
        assert!(app.atab().loading.is_none());
        app.save_config();
        let cfg = crate::config::Config::load(dir.path().join("mcommander.ini"));
        assert_eq!(cfg.right.tabs, vec![saved]);
    }

    #[test]
    fn panel_header_menu_switches_only_the_clicked_panels_view() {
        use egui::{Event, Modifiers, PointerButton};

        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.tab_mut(Side::Right).view = ViewMode::Brief;
        app.active = Side::Right;
        draw_frame(&mut app, &ctx, vec![]);
        let sort = app.tab(Side::Left).sort;
        let right_click = |app: &mut App, pos| {
            for pressed in [true, false] {
                draw_frame(app, &ctx, vec![Event::PointerMoved(pos), Event::PointerButton {
                    pos, button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE,
                }]);
            }
        };
        let header_at = |app: &App| app.list_rects[Side::Left.index()].left_top() + vec2(25.0, -COLHDR_H * 0.5);
        let choose_next = |app: &mut App| {
            draw_frame(app, &ctx, dialog_key(Key::ArrowDown));
            draw_frame(app, &ctx, dialog_key(Key::Enter));
            assert!(app.popup.is_none());
            draw_frame(app, &ctx, vec![]);
        };

        let at = header_at(&app);
        right_click(&mut app, at);
        let popup = app.popup.as_ref().unwrap();
        assert_eq!(popup.sel, 0);
        assert_eq!(popup.items[..3].iter().map(|item| item.detail.as_str()).collect::<Vec<_>>(), ["Ctrl+F1", "Ctrl+F2", "Ctrl+Shift+F1"]);
        assert_eq!(popup.items[..3].iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["Brief", "Full", "Thumbnail View"]);
        assert_eq!(popup.items.last().unwrap().cmd, Some(Cmd::ConfigureColumns));
        assert!(popup.items[0].checked);
        assert!(!popup.items[1].checked && !popup.items[2].checked);
        assert_eq!(app.active, Side::Left);
        assert_eq!(app.tab(Side::Left).sort, sort);
        choose_next(&mut app);
        assert_eq!(app.tab(Side::Left).view, ViewMode::Full);

        let at = header_at(&app);
        right_click(&mut app, at);
        let popup = app.popup.as_ref().unwrap();
        assert_eq!(popup.sel, 1);
        assert!(popup.items[1].checked);
        choose_next(&mut app);
        assert_eq!(app.tab(Side::Left).view, ViewMode::Thumbs);

        let at = header_at(&app);
        right_click(&mut app, at);
        let popup = app.popup.as_ref().unwrap();
        assert_eq!(popup.sel, 2);
        assert!(popup.items[2].checked);
        choose_next(&mut app);
        assert_eq!(app.tab(Side::Left).view, ViewMode::Comments);
        let at = header_at(&app);
        right_click(&mut app, at);
        assert_eq!(app.popup.as_ref().unwrap().sel, 3);
        draw_frame(&mut app, &ctx, dialog_key(Key::ArrowDown));
        choose_next(&mut app);
        assert_eq!(app.tab(Side::Left).view, ViewMode::Brief);
        let at = header_at(&app);
        right_click(&mut app, at);
        draw_frame(&mut app, &ctx, dialog_key(Key::ArrowUp));
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::CustomColumns(_))));
        draw_frame(&mut app, &ctx, dialog_key(Key::Escape));
        assert_eq!(app.tab(Side::Left).view, ViewMode::Brief);
        assert_eq!(app.tab(Side::Right).view, ViewMode::Brief);
    }

    #[test]
    fn panel_header_modifier_clicks_sort_ties_and_restore_the_sort_keys() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.zip", "z.txt"] {
            std::fs::write(dir.path().join(name), b"xyz").unwrap();
        }
        std::fs::create_dir(dir.path().join("a.zip-dir")).unwrap();
        std::fs::create_dir(dir.path().join("z.abc-dir")).unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        draw_frame(&mut app, &ctx, vec![]);
        let list = app.list_rects[Side::Left.index()];
        let click = |app: &mut App, index: usize, modifiers| {
            let point = pos2(list.left() + list.width() * (index as f32 + 0.5) / 4.0, list.top() - COLHDR_H / 2.0);
            for pressed in [true, false] {
                draw_frame(app, &ctx, pointer_button(point, pressed, modifiers));
            }
        };
        let first_file = |app: &App| app.atab().entries.iter().find(|entry| matches!(entry.name.as_str(), "a.zip" | "z.txt"))
            .map(|entry| entry.name.clone()).unwrap();

        click(&mut app, 2, egui::Modifiers::NONE);
        click(&mut app, 1, egui::Modifiers::CTRL);
        assert_eq!(app.atab().sort.column, SortColumn::Size);
        assert_eq!(first_file(&app), "z.txt");
        click(&mut app, 1, egui::Modifiers::CTRL);
        assert_eq!(first_file(&app), "a.zip");
        click(&mut app, 1, egui::Modifiers::SHIFT);
        assert!(app.atab().secondary.is_empty());
        click(&mut app, 1, egui::Modifiers::SHIFT);
        assert_eq!(first_file(&app), "z.txt");

        app.cfg.directory_sort = crate::vfs::DirectorySort::Name;
        app.save_config();
        let cfg = crate::config::Config::load(app.cfg.file.clone());
        let opts = crate::app::Options { config: cfg.file.clone(), left: None, right: None, steps: Default::default() };
        let restored = App::new(&eframe::CreationContext::_new_kittest(ctx), cfg, opts);
        assert_eq!(restored.atab().secondary[0].column, SortColumn::Ext);
        assert_eq!(first_file(&restored), "z.txt");
        assert_eq!(restored.atab().directory_sort, crate::vfs::DirectorySort::Name);
    }

    #[test]
    fn brief_view_sorts_by_clicking_headers() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.zip"), b"a").unwrap();
        std::fs::write(dir.path().join("z.txt"), b"text").unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        draw_frame(&mut app, &ctx, Vec::new());

        let list = app.list_rects[Side::Left.index()];
        let header = Rect::from_min_max(pos2(list.left(), list.top() - COLHDR_H), list.right_top());
        let click_header = |app: &mut App, column: usize| {
            let pos = pos2(header.left() + header.width() * (column as f32 + 0.5) / 4.0, header.center().y);
            for pressed in [true, false] {
                draw_frame(app, &ctx, pointer_button(pos, pressed, egui::Modifiers::NONE));
            }
        };
        let assert_arrow = |app: &mut App, title: &str, descending| {
            let frame = draw_frame(app, &ctx, Vec::new());
            let (label, clip) = painted_text(&frame, header).find(|(text, _)| text.galley.text() == title).unwrap();
            let head = frame.shapes.iter().find_map(|clipped| match &clipped.shape {
                egui::Shape::Path(path) if clipped.clip_rect == clip && path.closed && path.fill == app.pal.text => {
                    Some(path.points.as_slice())
                }
                _ => None,
            }).unwrap();
            let [tip, right, left] = head else { panic!("Expected an arrowhead") };
            assert_eq!(tip.y > right.y, descending);
            assert!(head.iter().all(|p| clip.contains(*p) && p.x < label.pos.x));
            assert!(right.x - left.x >= 8.0);
        };
        let initial_right_sort = app.tab(Side::Right).sort;
        click_header(&mut app, 1);
        assert_eq!(app.tab(Side::Left).sort.column, SortColumn::Ext);
        assert_eq!(app.active, Side::Left);
        assert_eq!(app.tab(Side::Right).sort, initial_right_sort);
        assert_eq!(app.tab(Side::Left).entries[1].name, "z.txt");
        assert_arrow(&mut app, "Ext", false);

        click_header(&mut app, 1);
        assert!(app.tab(Side::Left).sort.reverse);
        assert_eq!(app.tab(Side::Left).entries[1].name, "a.zip");
        assert_arrow(&mut app, "Ext", true);

        for (index, column) in [(0, SortColumn::Name), (3, SortColumn::Date), (2, SortColumn::Size)] {
            click_header(&mut app, index);
            assert_eq!(app.tab(Side::Left).sort.column, column);
            assert!(!app.tab(Side::Left).sort.reverse);
        }
        assert_eq!(app.tab(Side::Left).entries[1].name, "z.txt");
        app.exec(&ctx, Cmd::Full);
        assert_eq!(app.tab(Side::Left).sort.column, SortColumn::Size);
        app.cfg.columns[1] = 20.0;
        for theme in [crate::config::ThemeMode::Light, crate::config::ThemeMode::Dark] {
            app.cfg.theme = theme;
            assert_arrow(&mut app, "Size", true);
        }
    }

    #[test]
    fn brief_status_shows_the_cursor_entry_until_files_are_marked() {
        use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
        use windows::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES};

        let dir = tempfile::tempdir().unwrap();
        let child = dir.path().join("child");
        std::fs::create_dir(&child).unwrap();
        std::fs::write(child.join("alpha.txt"), vec![0; 12_345]).unwrap();
        std::fs::write(child.join("beta.bin"), [0; 64]).unwrap();
        let parent_date = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        std::fs::OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES.0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
            .open(dir.path()).unwrap()
            .set_modified(parent_date).unwrap();
        assert_ne!(std::fs::metadata(&child).unwrap().modified().unwrap(), parent_date);
        let parent_attrs = format::attr_string(std::fs::metadata(dir.path()).unwrap().file_attributes());
        let (mut app, ctx) = test_app(&child, ViewMode::Brief);
        app.active = Side::Left;
        let index = app.atab().index_of("alpha.txt").unwrap();
        let status_text = |app: &App, frame: &egui::FullOutput| {
            let list = app.list_rects[Side::Left.index()];
            let footer = Rect::from_min_size(list.left_bottom() + vec2(0.0, 2.0), vec2(list.width(), STATUS_H));
            painted_text(frame, footer).map(|(shape, _)| shape.galley.text().to_owned()).collect::<Vec<_>>()
        };

        app.atab_mut().set_cursor(0);
        assert!(app.atab().cursor_entry().unwrap().is_parent);
        let frame = draw_frame(&mut app, &ctx, vec![]);
        let date = app.cfg.panel_formats.date(parent_date);
        assert_eq!(status_text(&app, &frame), ["[..]".to_owned(), format!("<DIR>   {date}   {parent_attrs}")]);

        app.atab_mut().set_cursor(index);
        let frame = draw_frame(&mut app, &ctx, vec![]);
        let alpha = app.atab().cursor_entry().unwrap();
        let date = format::datetime(alpha.modified.unwrap());
        assert_eq!(status_text(&app, &frame), ["alpha".to_owned(), format!("txt   12 345   {date}   {}", alpha.attr_text())]);

        draw_frame(&mut app, &ctx, vec![egui::Event::Key {
            key: Key::ArrowDown, physical_key: Some(Key::ArrowDown), pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
        }]);
        assert_eq!(app.atab().cursor_entry().unwrap().name, "beta.bin");
        let frame = draw_frame(&mut app, &ctx, vec![]);
        let texts = status_text(&app, &frame);
        assert_eq!(texts[0], "beta");
        assert!(texts[1].starts_with("bin   64   "));

        app.atab_mut().toggle(index);
        app.atab_mut().set_cursor(0);
        let frame = draw_frame(&mut app, &ctx, vec![]);
        assert!(status_text(&app, &frame)[0].contains("1 / 2 file(s)"));

        app.atab_mut().toggle(index);
        app.atab_mut().view = ViewMode::Full;
        let frame = draw_frame(&mut app, &ctx, vec![]);
        assert!(status_text(&app, &frame)[0].contains("0 / 2 file(s)"));
    }

    #[test]
    fn command_palette_opens_and_saves_aligned_file_extensions() {
        use crate::dialogs::{Dialog, OptionsPage};

        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let render = |app: &mut App, events| render_frame(app, &ctx, egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200., 960.))),
            events,
            ..Default::default()
        });
        let title = "Align file extensions in Brief and Full";
        for (query, enabled) in [("расширения файлов", true), (title, false)] {
            render(&mut app, modified_key(Key::P, egui::Modifiers::CTRL | egui::Modifiers::SHIFT));
            render(&mut app, vec![]);
            let results = render(&mut app, vec![egui::Event::Text(query.into())]);
            assert!(painted_text(&results, Rect::EVERYTHING).any(|(t, _)| t.galley.text().contains(title)));
            render(&mut app, dialog_key(Key::Enter));
            assert!(matches!(&app.dialog, Some(Dialog::Options { page: OptionsPage::FileList, config, .. })
                if config.panel_formats.separate_extension == enabled));
            render(&mut app, vec![]);
            for label in [title, "OK"] {
                assert_eq!(app.cfg.panel_formats.separate_extension, enabled);
                let pos = dialog_label(&render(&mut app, vec![]), label);
                for pressed in [true, false] {
                    render(&mut app, pointer_button(pos, pressed, egui::Modifiers::NONE));
                }
            }
            assert!(app.dialog.is_none());
            assert_eq!(app.cfg.panel_formats.separate_extension, !enabled);
            assert_eq!(crate::config::Config::load(app.cfg.file.clone()).panel_formats.separate_extension, !enabled);
        }
    }

    #[test]
    fn file_extensions_align_in_brief_and_full_and_switch_back_without_reloading() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.txt", "длинное имя.tar.gz", "README", ".gitignore"] {
            std::fs::write(dir.path().join(name), b"").unwrap();
        }
        std::fs::create_dir(dir.path().join("folder.v1")).unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.tab_mut(Side::Right).view = ViewMode::Full;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1400., 640.));
        for aligned in [true, false, true] {
            assert_eq!(app.cfg.panel_formats.separate_extension, aligned);
            let frame = render_frame(&mut app, &ctx, egui::RawInput { screen_rect: Some(screen), ..Default::default() });
            for side in [Side::Left, Side::Right] {
                let list = app.list_rects[side.index()];
                let find = |label: &str| painted_text(&frame, list).find(|(t, _)| t.galley.text() == label);
                for name in ["README", ".gitignore", "[folder.v1]"] {
                    assert!(find(name).is_some(), "{name}");
                }
                let mut left = None;
                for (full, stem, ext) in [("a.txt", "a", "txt"), ("длинное имя.tar.gz", "длинное имя.tar", "gz")] {
                    assert_eq!(find(full).is_none(), aligned);
                    assert_eq!(find(stem).is_some(), aligned);
                    assert_eq!(find(ext).is_some(), aligned);
                    if aligned {
                        let (extension, clip) = find(ext).unwrap();
                        let x = extension.pos.x;
                        assert_eq!(*left.get_or_insert(x), x);
                        assert!(find(stem).unwrap().1.right() < x);
                        assert!(x + extension.galley.size().x <= clip.right() + 1.);
                        if side == Side::Right {
                            assert!((x - list.left() - columns(&app, list.width(), side)[0] - FILE_NAME_PAD).abs() <= 1.);
                        }
                    }
                }
            }
            app.cfg.panel_formats.separate_extension = !aligned;
        }
    }

    #[test]
    fn brief_aligned_extensions_keep_their_own_cell_after_filter_and_resize() {
        let dir = tempfile::tempdir().unwrap();
        let stem = "длинное имя файла для проверки";
        let suffix = "longextension";
        for name in ["README", "a.txt", "b.txt", &format!("{stem}.gz"), &format!("c.{suffix}")] {
            std::fs::write(dir.path().join(name), b"").unwrap();
        }
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.cfg.panel_formats.separate_extension = true;
        let height = COLHDR_H + 3.0 * file_row_height(&app);
        let render = |app: &mut App, width| {
            let panel = Rect::from_min_size(pos2(8., 8.), vec2(width, height));
            let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| file_list(app, ui, panel, Side::Left));
            frame.textures_delta.clear();
            frame
        };
        app.tab_mut(Side::Left).set_search_text("README".into(), Default::default());
        render(&mut app, 800.);
        app.tab_mut(Side::Left).set_search_text(String::new(), Default::default());
        for width in [800., 140., 800.] {
            let frame = render(&mut app, width);
            let list = app.list_rects[Side::Left.index()];
            let mut offsets = Vec::new();
            for (text, clip) in painted_text(&frame, list) {
                if matches!(text.galley.text(), "txt" | "gz" | "longextension") {
                    assert!(text.pos.x + text.galley.size().x <= clip.right() + 1.);
                    assert!(clip.right() <= list.right());
                    offsets.push(text.pos.x);
                }
            }
            if width > 140. {
                assert_eq!(offsets.len(), 4);
                offsets.dedup();
                assert_eq!(offsets.len(), 2, "Each Brief column has its own extension position");
                assert!(painted_text(&frame, list).all(|(t, _)| !t.galley.elided));
            } else {
                assert!(!offsets.is_empty());
                assert!(offsets.iter().all(|&x| x > list.center().x && x < list.right()));
            }
        }
    }

    #[test]
    fn inline_rename_joins_aligned_extensions_and_checks_the_edited_name() {
        for view in [ViewMode::Brief, ViewMode::Full] {
            let dir = tempfile::tempdir().unwrap();
            let source = dir.path().join("отчет.tar.gz");
            let target = dir.path().join("новый.tar.gz");
            std::fs::write(&source, b"content").unwrap();
            std::fs::write(dir.path().join("other.png"), b"keep").unwrap();
            let (mut app, ctx) = test_app(dir.path(), view);
            app.active = Side::Left;
            app.cfg.panel_formats.separate_extension = true;
            let render = |app: &mut App, events| render_frame(app, &ctx, egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1400., 640.))), events, ..Default::default()
            });
            render(&mut app, vec![]);
            let list = app.list_rects[Side::Left.index()];
            let id = egui::Id::unique("inline-rename");
            for confirm in [false, true] {
                let index = app.atab().index_of("отчет.tar.gz").unwrap();
                app.atab_mut().set_cursor(index);
                render(&mut app, dialog_key(Key::F2));
                let frame = render(&mut app, vec![]);
                let has = |label: &str| painted_text(&frame, list).any(|(t, _)| t.galley.text() == label);
                assert!(has("отчет.tar.gz") && !has("gz") && has("png"));
                if view == ViewMode::Full {
                    assert!(has("7"), "The file size should stay visible");
                }
                let selected = egui::TextEdit::load_state(&ctx, id).unwrap().cursor.char_range().unwrap();
                assert_eq!(selected.slice_str("отчет.tar.gz"), "отчет.tar.gz");
                let frame = render(&mut app, vec![egui::Event::Text("новый.tar.gz".into())]);
                assert_eq!(app.rename.as_ref().unwrap().text, "новый.tar.gz");
                let edit = ctx.read_response(id).unwrap().rect;
                let button = dialog_label(&frame, "✔");
                assert!(button.x > edit.right() && list.contains(button));
                let pos = if confirm { button } else { list.center() };
                render(&mut app, pointer_button(pos, true, egui::Modifiers::NONE));
                assert!(app.jobs.is_empty() && source.exists());
                assert_eq!(app.rename.is_some(), confirm, "Button down in {view:?}");
                render(&mut app, pointer_button(pos, false, egui::Modifiers::NONE));
                assert!(app.rename.is_none());
                if !confirm {
                    assert!(app.jobs.is_empty() && source.exists() && !target.exists());
                }
            }
            if let Some(job) = app.jobs.first() {
                wait_for_job(job, |p| p.finished);
            }
            assert!(!source.exists(), "Confirmation did not rename the file in {view:?}");
            assert_eq!(std::fs::read(target).unwrap(), b"content");
        }
    }

    #[test]
    fn brief_view_fits_long_names_and_elides_in_a_narrow_panel() {
        let dir = tempfile::tempdir().unwrap();
        let folder = "Зарубежные хиты по-новому - сборник за 2024 год [03-06]";
        let file = "2024 - концертные записи и дополнительные материалы - выпуск 07-10.flac";
        std::fs::create_dir(dir.path().join(folder)).unwrap();
        std::fs::write(dir.path().join(file), b"audio").unwrap();
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.cfg.panel_formats.separate_extension = false;
        let folder_label = format!("[{folder}]");
        let labels = [folder_label.as_str(), file];
        let narrow = Rect::from_min_size(Pos2::ZERO, vec2(480.0, 500.0));
        let wide = Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 500.0));
        let draw_at = |app: &mut App, screen, events, time| {
            render_frame(app, &ctx, egui::RawInput { screen_rect: Some(screen), events, time, ..Default::default() })
        };

        for (screen, elided) in [(narrow, true), (wide, false), (narrow, true), (wide, false)] {
            let frame = draw_at(&mut app, screen, Vec::new(), None);
            let list = app.list_rects[Side::Left.index()];
            for label in labels {
                let (text, clip) = painted_text(&frame, list)
                    .find(|(text, _)| text.galley.text() == label)
                    .expect("The file name should be drawn in the brief panel");
                assert_eq!(text.galley.elided, elided, "{label} at window width {}", screen.width());
                assert!(text.pos.x + text.galley.size().x <= clip.right() + 1.0, "{label} exceeds the visible column");
            }
        }

        let frame = draw_at(&mut app, narrow, Vec::new(), None);
        let list = app.list_rects[Side::Left.index()];
        let (_, file_rect) = painted_text(&frame, list).find(|(text, _)| text.galley.text() == file).unwrap();
        draw_at(&mut app, narrow, vec![egui::Event::PointerMoved(file_rect.center())], Some(1.0));
        draw_at(&mut app, narrow, Vec::new(), Some(2.0));
        let frame = draw_at(&mut app, narrow, Vec::new(), Some(3.0));
        assert!(painted_text(&frame, narrow).any(|(text, clip)| {
            text.galley.text() == file && !text.galley.elided && text.pos.x + text.galley.size().x <= clip.right() + 1.0
        }), "The tooltip should display the full file name");
    }

    #[test]
    fn full_view_shows_the_file_name_tooltip_only_when_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let stem = "Зарубежные хиты и дополнительные материалы концерта 2024";
        let filename = format!("{stem}.flac");
        std::fs::write(dir.path().join(&filename), b"audio").unwrap();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(520.0, 500.0));
        for enabled in [false, true] {
            let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
            app.cfg.show_file_tooltips = enabled;
            app.cfg.panel_formats.separate_extension = true;
            let mut draw = |events, time| render_frame(&mut app, &ctx, egui::RawInput {
                screen_rect: Some(screen), events, time: Some(time), ..Default::default()
            });
            let frame = draw(Vec::new(), 0.0);
            let (text, clip) = painted_text(&frame, screen)
                .find(|(text, _)| text.galley.text() == stem).unwrap();
            assert!(text.pos.x + text.galley.size().x > clip.right());
            draw(vec![egui::Event::PointerMoved(clip.center())], 1.0);
            draw(Vec::new(), 2.0);
            let frame = draw(Vec::new(), 3.0);
            let tooltip = painted_text(&frame, screen).any(|(text, _)| text.galley.text() == filename);
            assert_eq!(tooltip, enabled);
        }
    }

    fn shown(parts: &[(String, Option<String>)]) -> String {
        parts.iter().map(|(s, _)| s.as_str()).collect()
    }

    #[test]
    fn recycle_protected_items_skip_all_keeps_files_without_cancelling() {
        use crate::ops::{Job, OpKind, OpRequest, Source};
        use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW};

        let dir = tempfile::tempdir().unwrap();
        let paths = ["first.png", "second.png"].map(|name| dir.path().join(name));
        for path in &paths {
            std::fs::write(path, b"keep").unwrap();
            let wide = crate::win::wide_path(path);
            unsafe { SetFileAttributesW(windows::core::PCWSTR(wide.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(crate::format::ATTR_HIDDEN)).unwrap() };
        }
        for label in ["Skip all", "Cancel"] {
            let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
            ctx.all_styles_mut(|style| style.animation_time = 0.);
            app.jobs.push(Job::start(1, OpRequest {
                kind: OpKind::Delete { recycle: true },
                sources: paths.iter().cloned().map(Source::Fs).collect(), dest: None, mask: String::new(),
            }, ctx.clone(), None));
            wait_for_job(&app.jobs[0], |p| p.confirmation.is_some());
            draw_frame(&mut app, &ctx, vec![]);
            let frame = draw_frame(&mut app, &ctx, vec![]);
            let pos = dialog_label(&frame, label);
            for pressed in [true, false] {
                draw_frame(&mut app, &ctx, pointer_button(pos, pressed, egui::Modifiers::NONE));
            }
            wait_for_job(&app.jobs[0], |p| p.finished);
            let p = app.jobs[0].progress();
            assert_eq!(p.cancelled, label == "Cancel");
            assert_eq!(p.transfer_skipped, label == "Skip all");
            assert!(p.errors.is_empty() && p.done_sources.is_empty());
            for path in &paths {
                assert_eq!(std::fs::read(path).unwrap(), b"keep");
            }
        }
    }

    #[test]
    fn file_views_overlay_only_system_file_icons() {
        let dir = tempfile::tempdir().unwrap();
        let file = "sample.txt";
        std::fs::write(dir.path().join(file), b"sample").unwrap();
        std::fs::create_dir(dir.path().join("folder")).unwrap();
        for view in [ViewMode::Brief, ViewMode::Full, ViewMode::Thumbs] {
            let (mut app, ctx) = test_app(dir.path(), view);
            let tab = app.tab_mut(Side::Left);
            let index = tab.index_of(file).unwrap();
            let folder = tab.index_of("folder").unwrap();
            tab.entries[folder].attrs |= format::ATTR_SYSTEM;
            app.cfg.show_overlay_icons = false;
            for (attrs, icons, expected) in [
                (0, true, 0),
                (format::ATTR_HIDDEN, true, 0),
                (format::ATTR_SYSTEM, true, 1),
                (format::ATTR_SYSTEM | format::ATTR_HIDDEN, true, 1),
                (format::ATTR_SYSTEM, false, 0),
            ] {
                app.tab_mut(Side::Left).entries[index].attrs = attrs;
                app.cfg.show_file_icons = icons;
                let frame = draw_frame(&mut app, &ctx, vec![]);
                let list = app.list_rects[Side::Left.index()];
                let badges = frame.shapes.iter().filter(|shape| matches!(&shape.shape,
                    egui::Shape::Circle(dot) if dot.fill == Color32::from_rgb(0xD8, 0x3B, 0x2B)
                        && list.contains(dot.center) && shape.clip_rect.contains(dot.center)));
                assert_eq!(badges.count(), expected, "{view:?}, attrs {attrs:#x}, icons {icons}");
            }
        }
    }

    #[test]
    fn path_line_pieces_and_ellipsis() {
        let parts = path_parts(r"c:\Users\me\", true);
        assert_eq!(parts, vec![(r"c:\".into(), Some(r"c:\".into())), (r"Users\".into(), Some(r"c:\Users\".into())), (r"me\".into(), Some(r"c:\Users\me\".into()))]);
        let unc = path_parts(r"\\nas\share\photos\", true);
        assert_eq!(unc[0], (r"\\nas\share\".into(), Some(r"\\nas\share\".into())));
        assert_eq!(unc[1].1.as_deref(), Some(r"\\nas\share\photos\"));
        assert_eq!(path_parts("sftp://me@nas/home/", false), vec![("sftp://me@nas/home/".into(), None)]);

        let elided = |max: f32| {
            let mut parts = path_parts(r"c:\Users\me\AppData\Local\Temp\", true);
            parts.push(("*.*".into(), None));
            elide_path_parts(&mut parts, max, |s: &str| s.chars().count() as f32);
            parts
        };
        assert_eq!(shown(&elided(100.0)), r"c:\Users\me\AppData\Local\Temp\*.*");
        let short = elided(20.0);
        assert_eq!(shown(&short), "c:\\\u{2026}\\Local\\Temp\\*.*");
        assert_eq!(short[1].1, None);
        assert_eq!(short[2].1.as_deref(), Some(r"c:\Users\me\AppData\Local\"));
        assert_eq!(shown(&elided(5.0)), "c:\\\u{2026}\\Temp\\*.*");
    }
}
