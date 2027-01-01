use super::{CompareView, Pending};
use crate::theme::Palette;
use egui::{Context, Ui, ViewportBuilder, ViewportClass, ViewportCommand, ViewportId};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub(crate) struct CompareWindow {
    id: ViewportId,
    title: String,
    dark: Option<bool>,
    state: Arc<Mutex<State>>,
}

struct State {
    view: CompareView,
    closed: bool,
    exit_after_close: bool,
    help: Option<usize>,
}

impl CompareWindow {
    pub(crate) fn new(
        ctx: &Context,
        number: u64,
        paths: [PathBuf; 2],
        read_only: bool,
        root: bool,
    ) -> Self {
        let id = if root {
            ViewportId::ROOT
        } else {
            ViewportId::from_hash_of(("compare", number))
        };
        let names = paths.each_ref().map(|path| {
            path.file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
        });
        let title = format!(
            "Compare by content [{number}] · {} ↔ {}",
            names[0], names[1]
        );
        let view = CompareView::new_in(ctx, paths, id);
        let view = if read_only { view.read_only() } else { view };
        Self {
            id,
            title,
            dark: None,
            state: Arc::new(Mutex::new(State {
                view,
                closed: false,
                exit_after_close: false,
                help: None,
            })),
        }
    }

    pub(crate) fn show(&mut self, ctx: &Context, pal: &Palette) -> bool {
        if self.state.lock().unwrap().closed {
            return false;
        }
        let title = self.title.clone();
        let builder = ViewportBuilder::default()
            .with_title(title.clone())
            .with_inner_size([1056.0, 704.0])
            .with_min_inner_size([520.0, 320.0]);
        let state = self.state.clone();
        let palette = pal.clone();
        ctx.show_viewport_deferred(self.id, builder, move |ui, class| {
            if class == ViewportClass::Deferred {
                let colors = crate::viewer::caption_colors(&palette, ui.ctx().system_theme());
                crate::win::set_title_bar_by_title(&title, palette.dark, colors);
            }
            state
                .lock()
                .unwrap()
                .show(ui, &palette, class == ViewportClass::Deferred);
        });
        if !ctx.embed_viewports() && self.dark != Some(pal.dark) {
            self.dark = Some(pal.dark);
            let theme = if pal.dark {
                egui::SystemTheme::Dark
            } else {
                egui::SystemTheme::Light
            };
            ctx.send_viewport_cmd_to(self.id, ViewportCommand::SetTheme(theme));
        }
        true
    }

    pub(crate) fn show_root(&self, ui: &mut Ui, pal: &Palette) -> bool {
        let mut state = self.state.lock().unwrap();
        state.show(ui, pal, true);
        !state.closed
    }

    /// Cancel the main-window close until the user resolves this comparison.
    pub(crate) fn intercept_app_close(&self, ctx: &Context) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.closed || state.view.close_requested() {
            return false;
        }
        state.help = None;
        state.exit_after_close = state.view.confirm == Some(Pending::Close);
        ctx.send_viewport_cmd_to(self.id, ViewportCommand::Focus);
        ctx.request_repaint_of(self.id);
        true
    }
}

impl State {
    fn show(&mut self, ui: &mut Ui, pal: &Palette, native: bool) {
        if self.closed {
            return;
        }
        let ctx = ui.ctx().clone();
        let close = native && ctx.input(|i| i.viewport().close_requested());
        if close {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.help = None;
        } else if self.view.confirm.is_none()
            && !self.view.external.open
            && !egui::Popup::is_any_open(&ctx)
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F1))
        {
            self.help = Some(3);
        }

        if let Some(topic) = &mut self.help {
            ui.add_enabled_ui(false, |ui| self.view.draw_content(ui, pal));
            if crate::dialogs::help_modal(&ctx, pal, topic) {
                self.help = None;
            }
            return;
        }
        if self.view.show(ui, pal, close) {
            self.closed = true;
            if native && ctx.viewport_id() != ViewportId::ROOT {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            if self.exit_after_close {
                ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Close);
            }
            ctx.request_repaint_of(ViewportId::ROOT);
        } else if self.view.confirm.is_none() {
            self.exit_after_close = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compare_view::{Comparison, Loaded};
    use egui::{Event, Key, Modifiers, RawInput, ViewportEvent, ViewportInfo};

    fn frame(
        window: &CompareWindow,
        ctx: &Context,
        pal: &Palette,
        close: bool,
        events: Vec<Event>,
    ) -> egui::FullOutput {
        let mut input = RawInput {
            viewport_id: window.id,
            events,
            ..Default::default()
        };
        let events = if close {
            vec![ViewportEvent::Close]
        } else {
            Vec::new()
        };
        input.viewports.insert(
            window.id,
            ViewportInfo {
                parent: Some(ViewportId::ROOT),
                events,
                ..Default::default()
            },
        );
        let mut output = ctx.run_ui(input, |ui| window.state.lock().unwrap().show(ui, pal, true));
        output.textures_delta.clear();
        output
    }

    #[test]
    fn native_compare_close_preserves_other_windows_and_cancel_preserves_edits() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ["left.txt", "right.txt"].map(|name| dir.path().join(name));
        std::fs::write(&paths[0], "left\n").unwrap();
        std::fs::write(&paths[1], "right\n").unwrap();
        let ctx = Context::default();
        ctx.set_embed_viewports(false);
        let pal = Palette::dark();
        let mut dirty = CompareWindow::new(&ctx, 1, paths.clone(), false, false);
        let mut clean = CompareWindow::new(&ctx, 2, paths.clone(), false, false);
        ctx.run_ui(RawInput::default(), |_| {
            assert!(dirty.show(&ctx, &pal));
            assert!(clean.show(&ctx, &pal));
        })
        .textures_delta
        .clear();
        {
            let mut state = dirty.state.lock().unwrap();
            let mut comparison = Comparison::open(paths.clone(), false).unwrap();
            comparison.copy_hunk(1);
            state.view.current = Some(Loaded::Standard(comparison));
            state.view.loading = None;
            assert!(state.view.dirty());
        }

        let closed = frame(&clean, &ctx, &pal, true, vec![]);
        assert!(
            closed.viewport_output[&clean.id]
                .commands
                .contains(&ViewportCommand::Close)
        );
        assert!(!clean.show(&ctx, &pal));
        assert!(dirty.state.lock().unwrap().view.dirty());

        let confirmation = frame(&dirty, &ctx, &pal, true, vec![]);
        let commands = &confirmation.viewport_output[&dirty.id].commands;
        assert!(commands.contains(&ViewportCommand::CancelClose));
        assert!(!commands.contains(&ViewportCommand::Close));
        assert!(dirty.state.lock().unwrap().view.confirm == Some(Pending::Close));

        assert!(dirty.intercept_app_close(&ctx));
        let cancelled = frame(
            &dirty,
            &ctx,
            &pal,
            false,
            vec![Event::Key {
                key: Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
        );
        assert!(
            !cancelled.viewport_output[&ViewportId::ROOT]
                .commands
                .contains(&ViewportCommand::Close)
        );
        let state = dirty.state.lock().unwrap();
        assert!(!state.closed);
        assert!(!state.exit_after_close);
        assert!(state.view.confirm.is_none());
        assert!(state.view.dirty());
        assert_eq!(std::fs::read_to_string(&paths[1]).unwrap(), "right\n");
    }
}
