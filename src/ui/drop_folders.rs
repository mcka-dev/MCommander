//! Drop targets below a hovered component of the current path.
use super::{App, DropTarget, Location, Rect, Ui, font, drop_position, pos2, vec2};
use std::sync::{Arc, OnceLock};

const DELAY: f64 = 0.5;
type Folders = Vec<(String, Location)>;

#[derive(Clone)]
struct Hover {
    parent: Location,
    anchor: Rect,
    started: f64,
    result: Option<Arc<OnceLock<Folders>>>,
    first: usize,
}

fn id() -> egui::Id { egui::Id::unique("drop-folder-path") }

pub(super) fn arm(ui: &Ui, parent: &Location, anchor: Rect) {
    if parent.fs_path().is_none() { return; }
    let started = ui.input(|input| input.time);
    ui.ctx().data_mut(|data| {
        if data.get_temp::<Hover>(id()).is_none_or(|old| old.parent != *parent || old.anchor != anchor) {
            data.insert_temp(id(), Hover { parent: parent.clone(), anchor, started, result: None, first: 0 });
        }
    });
}

fn children(parent: &Location, opts: crate::vfs::ListOptions, ignored: &crate::ignore_list::IgnoreList) -> Folders {
    let Some(path) = parent.fs_path() else { return Vec::new() };
    let mut rows: Folders = crate::vfs::list_fs(path, opts).unwrap_or_default().into_iter()
        .filter(|item| item.is_dir && !item.is_parent && !ignored.hides(&path.join(&item.name), true))
        .filter_map(|item| parent.entry_dir(&item).map(|child| (item.name, child)))
        .collect();
    rows.sort_by_cached_key(|(name, _)| name.to_lowercase());
    rows
}

pub(super) fn draw(app: &mut App, ui: &Ui) {
    let Some(mut hover) = ui.ctx().data_mut(|data| { let old = data.get_temp::<Hover>(id()); data.remove::<Hover>(id()); old }) else { return };
    let Some(at) = drop_position(app, ui) else { return };
    let on_path = hover.anchor.contains(at);
    let elapsed = ui.input(|input| input.time) - hover.started;
    let ctx = ui.ctx();
    if hover.result.is_none() {
        if !on_path { return; }
        if elapsed < DELAY {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(DELAY - elapsed));
        } else {
            let folders = Arc::new(OnceLock::new());
            hover.result = Some(folders.clone());
            let (parent, opts, ignored, ctx) = (hover.parent.clone(), app.list_opts(), app.ignored.clone(), ctx.clone());
            std::thread::spawn(move || {
                let _ = folders.set(children(&parent, opts, &ignored));
                ctx.request_repaint();
            });
        }
    }
    if let Some(rows) = hover.result.as_ref().and_then(|r| r.get()) {
        let bounds = ctx.content_rect();
        let width = bounds.width().min(280.0);
        let height = super::file_row_height(app);
        let top = hover.anchor.bottom();
        let visible = rows.len().min(16).min(((bounds.bottom() - top) / height) as usize);
        let left = hover.anchor.left().min(bounds.right() - width).max(bounds.left());
        let popup = Rect::from_min_size(pos2(left, top), vec2(width, height * visible as f32));
        if !on_path && (!popup.contains(at) || visible == 0) { return; }
        if !on_path {
            let delta = ui.input(|input| input.events.iter().find_map(|e| match e {
                egui::Event::MouseWheel { delta, .. } => Some(delta.y), _ => None,
            }).unwrap_or(0.0));
            hover.first = hover.first.saturating_add_signed(if delta == 0.0 { 0 } else if delta < 0.0 { 1 } else { -1 })
                .min(rows.len() - visible);
        }
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, id())).with_clip_rect(popup);
        painter.rect_filled(popup, 0.0, app.pal.bar);
        for (i, (name, loc)) in rows.iter().skip(hover.first).take(visible).enumerate() {
            let rect = Rect::from_min_size(pos2(left, top + i as f32 * height), vec2(width, height));
            if !on_path && rect.contains(at) {
                painter.rect_filled(rect, 0.0, ui.visuals().selection.bg_fill);
                app.drop_target = Some(DropTarget::Folder(loc.clone()));
            }
            painter.text(rect.left_center() + vec2(8.0, 0.0), egui::Align2::LEFT_CENTER, name, font(app), app.pal.text);
        }
    } else if !on_path { return; }
    ctx.data_mut(|data| data.insert_temp(id(), hover));
}

#[test]
fn drop_path_lists_only_visible_child_folders() {
    let root = tempfile::tempdir().unwrap();
    let child = root.path().join("под папка");
    std::fs::create_dir(&child).unwrap();
    std::fs::create_dir(root.path().join("excluded")).unwrap();
    std::fs::write(root.path().join("readme"), "text").unwrap();
    let parent = Location::fs(root.path());
    let rows = children(&parent, Default::default(), &crate::ignore_list::IgnoreList::parse("excluded"));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1.fs_path(), Some(child.as_path()));
}
