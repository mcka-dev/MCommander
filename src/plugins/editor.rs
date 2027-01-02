use super::{Kind, Package, Plugin, filesystem, package::Prepared, packer};
use crate::{ignore_list::IgnoreList, theme::Palette};
use egui::{Button, Frame, Label, Margin, RichText, Stroke, Ui, vec2};
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
    sync::atomic::{AtomicBool, Ordering},
    sync::mpsc::{self, Receiver, TryRecvError},
};

const TYPES: [Kind; 4] = [Kind::Packer, Kind::FileSystem, Kind::Lister, Kind::Content];
const CATALOG_URL: &str = "https://www.ghisler.com/plugins.htm";

struct Installation {
    receiver: Receiver<io::Result<Prepared>>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Installation {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Kind {
    fn caption(self) -> &'static str {
        match self {
            Self::Packer => "Archives",
            Self::FileSystem => "File systems",
            Self::Lister => "Lister",
            Self::Content => "File properties",
        }
    }

    fn usage(self) -> &'static str {
        match self {
            Self::Packer => "Use this format to open or pack archives.",
            Self::FileSystem => "Find this plugin under Network after saving.",
            Self::Lister => "Use F3 or Ctrl+Q on a supported file after saving.",
            Self::Content => {
                "After saving, use Add property in Configuration → Custom columns. The fields are also available in search and multi-rename."
            }
        }
    }
}

pub(crate) struct Editor {
    pub pending: Vec<Plugin>,
    filter: Option<Kind>,
    selected: Option<usize>,
    reveal: bool,
    path: String,
    add_error: Option<String>,
    result: Option<io::Result<String>>,
    browser: Option<filesystem::Browser>,
    package: Option<Package>,
    installing: Option<Installation>,
    installed: Vec<tempfile::TempDir>,
    package_side: Option<crate::panel::Side>,
}

impl Editor {
    pub fn new(pending: Vec<Plugin>, source: Option<&Path>) -> Self {
        let source = source.filter(|path| Kind::from_path(path).is_some() || Package::is_zip(path));
        let existing = source.and_then(|path| {
            pending.iter().position(|plugin| {
                plugin
                    .path
                    .as_os_str()
                    .eq_ignore_ascii_case(path.as_os_str())
            })
        });
        let selected = existing.or_else(|| (!pending.is_empty()).then_some(0));
        Self {
            pending,
            filter: None,
            selected,
            reveal: existing.is_some(),
            path: source
                .filter(|_| existing.is_none())
                .map_or_else(String::new, |path| path.to_string_lossy().into_owned()),
            add_error: None,
            result: None,
            browser: None,
            package: None,
            installing: None,
            installed: Vec::new(),
            package_side: None,
        }
    }

    pub(crate) fn for_package(
        pending: Vec<Plugin>,
        package: Package,
        side: crate::panel::Side,
    ) -> Self {
        let mut editor = Self::new(pending, None);
        editor.package = Some(package);
        editor.package_side = Some(side);
        editor
    }

    pub(crate) fn has_installation_prompt(&self) -> bool {
        self.package.is_some() || self.installing.is_some()
    }

    pub(crate) fn cancel_installation(&mut self) {
        self.package = None;
        self.installing = None;
        self.package_side = None;
    }

    pub(crate) fn save_package_changes(&mut self, cfg: &crate::config::Config) -> io::Result<bool> {
        if self.installed.is_empty() {
            return Ok(false);
        }
        cfg.save_plugins(&self.pending)?;
        for dir in self.installed.drain(..) {
            if self
                .pending
                .iter()
                .any(|plugin| plugin.path.starts_with(dir.path()))
            {
                let _ = dir.keep();
            }
        }
        Ok(true)
    }

    pub(crate) fn show_save_error(&mut self, error: io::Error) {
        self.add_error = Some(format!("Could not save plugin settings. {error}"));
    }

    fn matches_filter(&self, plugin: &Plugin) -> bool {
        self.filter.is_none_or(|kind| plugin.kind == kind)
    }

    fn select(&mut self, index: Option<usize>) {
        if self.selected != index {
            self.selected = index;
            self.result = None;
            self.browser = None;
        }
    }

    fn change_filter(&mut self, filter: Option<Kind>) {
        if self.filter == filter {
            return;
        }
        self.filter = filter;
        let selected = self
            .selected
            .filter(|&index| self.matches_filter(&self.pending[index]))
            .or_else(|| {
                self.pending
                    .iter()
                    .position(|plugin| self.matches_filter(plugin))
            });
        self.select(selected);
        self.reveal = true;
    }

    fn add_plugin(&mut self) -> io::Result<()> {
        let path = PathBuf::from(crate::vfs::expand_env(self.path.trim().trim_matches('"')));
        if Package::is_zip(&path) {
            if !path.is_absolute() {
                return Err(io::Error::other("Enter the full path to the ZIP package."));
            }
            self.package = Some(Package::inspect(&path)?.ok_or_else(|| {
                io::Error::other("This ZIP does not contain pluginst.inf at its root.")
            })?);
            return Ok(());
        }
        let mut plugin = Plugin::from_path(path, true)?;
        plugin.path = plugin.checked_path()?;
        if self.pending.iter().any(|existing| {
            existing
                .path
                .as_os_str()
                .eq_ignore_ascii_case(plugin.path.as_os_str())
        }) {
            return Err(io::Error::other("This plugin is already listed."));
        }
        let index = self.pending.len();
        self.pending.push(plugin);
        self.show_added(index);
        Ok(())
    }

    fn show_added(&mut self, index: usize) {
        if self.filter.is_some() {
            self.filter = Some(self.pending[index].kind);
        }
        self.select(Some(index));
        self.result = None;
        self.browser = None;
        self.reveal = true;
        self.path.clear();
    }

    fn stage_package(&mut self, Prepared { mut plugin, files }: Prepared) {
        let family = files.path().parent().unwrap();
        let same_family = |existing: &Plugin| {
            existing.kind == plugin.kind
                && existing.path.starts_with(family)
                && existing
                    .path
                    .file_stem()
                    .zip(plugin.path.file_stem())
                    .is_some_and(|(old, new)| old.eq_ignore_ascii_case(new))
        };
        let index = if let Some(index) = self.pending.iter().position(same_family) {
            let existing = &mut self.pending[index];
            plugin.enabled = existing.enabled;
            plugin
                .archive_extension
                .clone_from(&existing.archive_extension);
            *existing = plugin;
            index
        } else {
            let index = self.pending.len();
            self.pending.push(plugin);
            index
        };
        self.installed.push(files);
        self.show_added(index);
    }

    pub(crate) fn draw_package(
        &mut self,
        ui: &mut Ui,
        pal: &Palette,
        config: &Path,
    ) -> Option<(crate::panel::Side, PathBuf)> {
        if let Some(installation) = &self.installing {
            match installation.receiver.try_recv() {
                Ok(result) => {
                    self.installing = None;
                    match result {
                        Ok(prepared) => self.stage_package(prepared),
                        Err(error) => {
                            self.add_error = Some(format!("Could not prepare the plugin. {error}"))
                        }
                    }
                    ui.ctx().request_repaint();
                }
                Err(TryRecvError::Disconnected) => {
                    self.installing = None;
                    self.add_error = Some("Plugin preparation ended unexpectedly.".into());
                    ui.ctx().request_repaint();
                }
                Err(TryRecvError::Empty) => {
                    ui.spinner();
                    ui.label("Preparing plugin files…");
                }
            }
            if crate::dialogs::buttons(ui, &["Cancel"], None).is_some() {
                self.cancel_installation();
            }
            return None;
        }
        let package = self.package.as_ref()?;
        crate::dialogs::scroll_above_actions(ui, pal, "plugin-package-details", |ui| {
            ui.strong(&package.description);
            ui.add(Label::new(package.path.display().to_string()).truncate());
            ui.label(format!(
                "{} · {}",
                package.kind.label(),
                package.module.display()
            ));
            if !package.version.is_empty() {
                ui.label(format!("Version {}", package.version));
            }
            ui.label("A native plugin runs in MCommander. Continue only if you trust this package. Save the Plugins dialog to apply your changes.");
        });
        let back = if self.package_side.is_some() {
            "Browse ZIP"
        } else {
            "Back"
        };
        match crate::dialogs::buttons(ui, &["Prepare install", back], None) {
            Some(0) => {
                let package = self.package.take().unwrap();
                self.package_side = None;
                let config = config.to_owned();
                let ctx = ui.ctx().clone();
                let (send, receive) = mpsc::channel();
                let cancel = Arc::new(AtomicBool::new(false));
                let worker_cancel = cancel.clone();
                std::thread::spawn(move || {
                    let _ = send.send(package.prepare(&config, &worker_cancel));
                    ctx.request_repaint();
                });
                self.installing = Some(Installation {
                    receiver: receive,
                    cancel,
                });
            }
            Some(1) => {
                let browse = self.package_side.map(|side| (side, package.path.clone()));
                self.cancel_installation();
                return browse;
            }
            _ => {}
        }
        None
    }

    fn remove_selected(&mut self, index: usize) {
        self.select(None);
        self.pending.remove(index);
        self.selected = (index..self.pending.len())
            .chain((0..index).rev())
            .find(|&index| self.matches_filter(&self.pending[index]));
        self.reveal = true;
    }

    pub fn draw(
        &mut self,
        ui: &mut Ui,
        pal: &Palette,
        ignore: &Arc<IgnoreList>,
        runtime: &filesystem::Runtime,
        config: &Path,
    ) {
        self.draw_add(ui, pal, |url| crate::win::shell_execute("open", url, "", None));
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            if ui
                .selectable_label(self.filter.is_none(), "All plugins")
                .clicked()
            {
                self.change_filter(None);
            }
            for kind in TYPES {
                let count = self
                    .pending
                    .iter()
                    .filter(|plugin| plugin.kind == kind)
                    .count();
                if ui
                    .selectable_label(
                        self.filter == Some(kind),
                        format!("{} ({count})", kind.label()),
                    )
                    .on_hover_text(kind.caption())
                    .clicked()
                {
                    self.change_filter(Some(kind));
                }
            }
        });
        ui.add_space(4.0);

        if ui.available_width() >= 560.0 {
            ui.columns(2, |columns| {
                self.draw_list(&mut columns[0], pal, 248.0);
                self.draw_details(&mut columns[1], pal, ignore, runtime, config);
            });
        } else {
            self.draw_list(ui, pal, 120.0);
            ui.add_space(8.0);
            self.draw_details(ui, pal, ignore, runtime, config);
        }
    }

    fn draw_add(
        &mut self,
        ui: &mut Ui,
        pal: &Palette,
        open_catalog: impl FnOnce(&str) -> Result<(), String>,
    ) {
        ui.horizontal_wrapped(|ui| {
            ui.strong("Add a plugin");
            let link = ui.link("Plugin catalog").on_hover_text(CATALOG_URL);
            if link.clicked() {
                self.add_error = open_catalog(CATALOG_URL)
                    .err()
                    .map(|error| format!("Could not open the plugin catalog. {error}"));
            }
        });
        ui.horizontal(|ui| {
            let spacing = ui.spacing().item_spacing.x;
            let height = ui.spacing().interact_size.y.max(24.0);
            let choose_size = vec2(112.0, height);
            let add_size = vec2(48.0, height);
            let path_width =
                (ui.available_width() - choose_size.x - add_size.x - spacing * 2.0).max(0.0);
            let input_id = ui.make_persistent_id("plugin-path");
            let submit = ui.memory(|memory| memory.has_focus(input_id))
                && !egui::Popup::is_any_open(ui.ctx())
                && crate::dialogs::enter(ui);
            let field = egui::TextEdit::singleline(&mut self.path)
                .desired_width(path_width)
                .min_size(vec2(0.0, height));
            let response = ui.add(
                crate::text_edit::custom(field)
                    .id(input_id)
                    .hint_text("Full path to an x64 plugin or ZIP package"),
            );
            if response.changed() {
                self.add_error = None;
            }
            if ui
                .add(Button::new("Choose file…").min_size(choose_size))
                .clicked()
            {
                let initial = self.selected.map_or_else(
                    || std::env::current_dir().unwrap_or_default(),
                    |index| self.pending[index].path.clone(),
                );
                match crate::win::file_dialog::pick(&initial, false) {
                    Ok(Some(path)) => {
                        self.path = path.to_string_lossy().into_owned();
                        self.add_error = None;
                    }
                    Ok(None) => {}
                    Err(error) => self.add_error = Some(error.message()),
                }
            }
            let can_add = !self.path.trim().is_empty();
            let add = ui
                .add_enabled(can_add, Button::new("Add").min_size(add_size))
                .clicked();
            if submit {
                ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
            }
            if can_add && (add || submit) {
                self.add_error = self.add_plugin().err().map(|error| error.to_string());
            }
        });
        if let Some(error) = &self.add_error {
            ui.colored_label(pal.error, error);
        }
    }

    fn draw_list(&mut self, ui: &mut Ui, pal: &Palette, height: f32) {
        let frame = Frame::new()
            .fill(pal.list_bg)
            .stroke(Stroke::new(1.0, pal.border))
            .corner_radius(4)
            .inner_margin(Margin::same(4));
        let width = (ui.available_width() - frame.total_margin().sum().x).max(0.0);
        let reveal = std::mem::take(&mut self.reveal);
        let clicked = frame
            .show(ui, |ui| {
                ui.set_width(width);
                crate::dialogs::scroll_panel_with(ui, pal, "plugin-list", height, |area, ui| {
                    area.auto_shrink([false, false])
                        .min_scrolled_height(height)
                        .show(ui, |ui| {
                            let mut clicked = None;
                            let mut empty = true;
                            for (index, plugin) in self
                                .pending
                                .iter()
                                .enumerate()
                                .filter(|(_, plugin)| self.matches_filter(plugin))
                            {
                                empty = false;
                                let label = if self.filter.is_none() {
                                    format!("{}  ·  {}", plugin.name(), plugin.kind.label())
                                } else {
                                    plugin.name().to_owned()
                                };
                                let label = if plugin.enabled {
                                    RichText::new(label)
                                } else {
                                    RichText::new(format!("{label}  ·  Disabled")).weak()
                                };
                                let selected = self.selected == Some(index);
                                let row = ui
                                    .push_id((index, &plugin.path), |ui| {
                                        ui.add(
                                            Button::selectable(selected, "")
                                                .left_text(label)
                                                .truncate()
                                                .min_size(vec2(ui.available_width(), 24.0)),
                                        )
                                    })
                                    .inner
                                    .on_hover_text(plugin.name());
                                if row.clicked() {
                                    clicked = Some(index);
                                }
                                if selected && reveal {
                                    row.scroll_to_me(None);
                                }
                            }
                            if empty {
                                ui.weak(if self.filter.is_some() {
                                    "No plugins of this type."
                                } else {
                                    "No plugins added."
                                });
                            }
                            clicked
                        })
                })
            })
            .inner;
        if let Some(index) = clicked {
            self.select(Some(index));
        }
    }

    fn draw_details(
        &mut self,
        ui: &mut Ui,
        pal: &Palette,
        ignore: &Arc<IgnoreList>,
        runtime: &filesystem::Runtime,
        config: &Path,
    ) {
        let Some(index) = self.selected else {
            ui.weak(
                self.filter
                    .map_or("Choose a module above to get started.", Kind::usage),
            );
            return;
        };
        let plugin = &mut self.pending[index];
        ui.add(Label::new(RichText::new(plugin.name()).strong()).truncate())
            .on_hover_text(plugin.name());
        ui.label(format!(
            "{} · {}",
            plugin.kind.caption(),
            plugin.kind.label()
        ));
        ui.weak(plugin.kind.usage());
        ui.add_space(4.0);
        let path = plugin.path.to_string_lossy();
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), ui.spacing().interact_size.y),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                if ui.button("Copy path").clicked() {
                    ui.ctx().copy_text(path.to_string());
                }
                ui.add(Label::new(path.as_ref()).truncate())
                    .on_hover_text(path.as_ref());
            },
        );
        if ui.checkbox(&mut plugin.enabled, "Enabled").changed() {
            self.result = None;
            self.browser = None;
        }
        if plugin.kind == Kind::Packer {
            ui.horizontal_wrapped(|ui| {
                ui.label("Archive extension");
                ui.add(
                    crate::text_edit::field(&mut plugin.archive_extension, 132.0)
                        .hint_text("e.g. lst, xz"),
                )
                .on_hover_text(
                    "Separate extensions with commas. Built-in archive formats take precedence.",
                );
            });
            if plugin
                .archive_extensions()
                .any(|ext| crate::archive::is_archive_name(&format!("archive.{ext}")))
            {
                ui.weak("MCommander uses its built-in reader for extensions it already supports.");
            }
        }
        ui.add_space(4.0);
        let remove = ui
            .horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(plugin.enabled, Button::new("Check interface"))
                    .on_hover_text("Load this module to check its required exports")
                    .clicked()
                {
                    self.result = Some(check_interface(plugin));
                }
                if plugin.kind == Kind::Packer
                    && ui
                        .add_enabled(plugin.enabled, Button::new("Configure…"))
                        .clicked()
                {
                    self.result = packer::configure(plugin, config).err().map(Err);
                }
                if plugin.kind == Kind::FileSystem {
                    let label = if self.browser.is_some() {
                        "Close listing"
                    } else {
                        "Browse files"
                    };
                    if ui.add_enabled(plugin.enabled, Button::new(label)).clicked() {
                        self.browser = if self.browser.is_some() {
                            None
                        } else {
                            Some(filesystem::Browser::open(
                                plugin.clone(),
                                "\\".into(),
                                ignore.clone(),
                                ui.ctx().clone(),
                                runtime.clone(),
                                config.to_owned(),
                            ))
                        };
                    }
                }
                ui.button("Remove")
                    .on_hover_text("Remove from this list. The plugin file stays on disk.")
                    .clicked()
            })
            .inner;
        if remove {
            self.remove_selected(index);
        }
        match &self.result {
            Some(Ok(message)) => {
                ui.label(message);
            }
            Some(Err(error)) => {
                ui.colored_label(pal.error, error.to_string());
            }
            None => {}
        }
        if let Some(browser) = &mut self.browser {
            ui.separator();
            browser.draw(ui, ignore);
        }
    }
}

fn check_interface(plugin: &Plugin) -> io::Result<String> {
    let _module = plugin.load()?;
    Ok(match crate::win::file_version(&plugin.path) {
        Some((hi, lo)) => format!(
            "Interface available. File version {}.{}.{}.{}",
            hi >> 16,
            hi & 0xffff,
            lo >> 16,
            lo & 0xffff
        ),
        None => "Interface available. No file version resource.".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Context, Event, Key, Modifiers, PointerButton, RawInput, Shape};

    #[test]
    fn plugin_catalog_opens_from_keyboard_and_mouse_without_saving() {
        let ctx = Context::default();
        let mut editor = Editor::new(Vec::new(), None);
        let pal = Palette::light();
        let opens = std::cell::Cell::new(0);
        let mut draw = |events| {
            let mut frame = ctx.run_ui(RawInput { events, ..Default::default() }, |ui| {
                editor.draw_add(ui, &pal, |url| {
                    assert_eq!(url, "https://www.ghisler.com/plugins.htm");
                    opens.set(opens.get() + 1);
                    Err("Test browser error".into())
                });
                assert_eq!(crate::dialogs::buttons(ui, &["OK", "Cancel"], Some(0)), None);
            });
            frame.textures_delta.clear();
            frame
        };
        let key = |key| vec![Event::Key {
            key, physical_key: Some(key), pressed: true, repeat: false, modifiers: Modifiers::NONE,
        }];
        draw(Vec::new());
        draw(key(Key::Tab));
        let frame = draw(key(Key::Enter));
        assert_eq!(opens.get(), 1);
        let pos = frame.shapes.iter().find_map(|shape| match &shape.shape {
            Shape::Text(text) if text.galley.text() == "Plugin catalog" => {
                Some(text.pos + text.galley.size() * 0.5)
            }
            _ => None,
        }).expect("plugin catalog link");
        let click = |pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        draw(vec![Event::PointerMoved(pos), click(true)]);
        draw(vec![click(false)]);
        assert_eq!(opens.get(), 2);
        assert_eq!(editor.add_error.as_deref(), Some("Could not open the plugin catalog. Test browser error"));
    }
}
