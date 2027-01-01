//! Conflict controls dispatch the same decisions as unattended copy/move.
use super::*;
use crate::ops::Conflict;
use crate::vfs::FileEntry;
use egui::{Rect, vec2};

#[derive(Clone, Default)]
struct Options {
    thumbnails: bool,
    fields: bool,
    edit_fields: bool,
    expression: String,
    rename: Option<(bool, String)>,
}

enum Action {
    Decide(Decision),
    View(PathBuf),
    Compare([PathBuf; 2]),
}

fn file_details(
    app: &mut App,
    ui: &mut Ui,
    c: &Conflict,
    entries: Option<&[FileEntry; 2]>,
    options: &Options,
    index: usize,
) {
    let (label, size, time) = if index == 0 {
        ("Overwrite", c.dst_size, c.dst_time)
    } else {
        ("With file", c.src_size, c.src_time)
    };
    let path = c.local_files.as_ref().map(|paths| paths[index].as_path());
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            if options.thumbnails
                && let Some(path) = path
            {
                let (area, _) = ui.allocate_exact_size(vec2(64., 64.), egui::Sense::hover());
                let image = app
                    .thumbs
                    .get(path, time, (64. * app.ppp).ceil() as i32)
                    .or_else(|| {
                        app.icons
                            .for_entry(&entries?[index], Some(path.into()))
                            .map(|t| (t, vec2(32., 32.) * app.ppp))
                    });
                if let Some((texture, pixels)) = image {
                    let scale = (64. / pixels.max_elem()).min(1. / app.ppp.max(0.5));
                    ui.painter().image(
                        texture,
                        Rect::from_center_size(area.center(), pixels * scale),
                        Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                        egui::Color32::WHITE,
                    );
                }
            }
            ui.vertical(|ui| {
                ui.weak(label);
                if let Some(path) = path {
                    ui.add(egui::Label::new(RichText::new(path.to_string_lossy()).strong()).wrap());
                } else if index == 0 {
                    ui.add(egui::Label::new(RichText::new(&c.target).strong()).wrap());
                }
                ui.label(format!(
                    "{} bytes    {}",
                    format::thousands(size),
                    time.map(format::datetime_secs).unwrap_or_default()
                ));
                if options.fields
                    && let (Some(path), Some(entries)) = (path, entries)
                {
                    let entry = &entries[index];
                    let text =
                        crate::custom_columns::evaluate_fields(&options.expression, |field| {
                            if field.builtin() {
                                crate::thumbs::caption_field(
                                    entry,
                                    Some(path),
                                    &field,
                                    &app.cfg.panel_formats,
                                )
                            } else {
                                app.content_cache
                                    .value(ui.ctx(), &app.cfg.plugins, path, entry, field)?
                                    .ok()
                                    .flatten()
                            }
                        });
                    ui.add(egui::Label::new(text).wrap());
                }
            });
        });
    });
}

fn rename(options: &mut Options, c: &Conflict, existing: bool) {
    let name = std::path::Path::new(&c.target)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    options.rename = Some((existing, name.into_owned()));
}

fn more(ui: &mut Ui, c: &Conflict, options: &mut Options, action: &mut Option<Action>) {
    if let Some(paths) = &c.local_files {
        if ui.button("Compare").clicked() {
            *action = Some(Action::Compare(paths.clone()));
            ui.close();
        }
        if ui
            .add_enabled(
                c.allow_rename_existing,
                egui::Button::new("Rename existing target file"),
            )
            .clicked()
        {
            rename(options, c, true);
            ui.close();
        }
    }
    for (label, decision, enabled) in [
        ("Auto-rename copied", Decision::AutoRenameAll, true),
        (
            "Auto-rename target files",
            Decision::AutoRenameExisting,
            c.allow_rename_existing,
        ),
        (
            "Rename older target files, skip newer",
            Decision::RenameOlderExisting,
            c.allow_rename_existing,
        ),
        (
            "Overwrite all older and of the same age",
            Decision::OverwriteOlderOrEqual,
            true,
        ),
        (
            "Copy all larger files (overwrite smaller)",
            Decision::CopyLarger,
            true,
        ),
        (
            "Copy all smaller files (overwrite larger)",
            Decision::CopySmaller,
            true,
        ),
    ] {
        if decision == Decision::OverwriteOlderOrEqual {
            ui.separator();
        }
        if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
            *action = Some(Action::Decide(decision));
            ui.close();
        }
    }
}

fn actions(ui: &mut Ui, c: &Conflict, options: &mut Options) -> Option<Action> {
    let mut action = None;
    let width = ((ui.available_width() - 2. * ui.spacing().item_spacing.x) / 3.).floor();
    // Preserve the keyboard sequence Skip -> Skip all even though they are stacked.
    let focus = initial_button_focus(ui, 6, Some(2));
    let choices = [
        ("Overwrite", Decision::Overwrite),
        ("Overwrite all", Decision::OverwriteAll),
        ("Skip", Decision::Skip),
        ("Skip all", Decision::SkipAll),
        ("Overwrite all older", Decision::OverwriteOlder),
        ("Cancel", Decision::Cancel),
    ];
    for row in [[0, 1, 2], [5, 4, 3]] {
        ui.horizontal(|ui| {
            for i in row {
                let (label, decision) = &choices[i];
                let response = ui.add(action_button(ui, label, width, i == 2));
                if focus == Some(i) {
                    response.request_focus();
                    ui.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
                }
                if response.clicked() {
                    action = Some(Action::Decide(decision.clone()));
                }
            }
        });
    }
    ui.horizontal(|ui| {
        if ui.add(action_button(ui, "Rename", width, false)).clicked() {
            if c.local_files.is_some() {
                rename(options, c, false);
            } else {
                action = Some(Action::Decide(Decision::AutoRename));
            }
        }
        let (label, decision, enabled) = if c.allow_resume {
            ("Resume transfer", Decision::Resume, true)
        } else {
            ("Append", Decision::Append, c.allow_append)
        };
        if ui
            .add_enabled(enabled, action_button(ui, label, width, false))
            .clicked()
        {
            action = Some(Action::Decide(decision));
        }
        let button = ui.add(action_button(ui, "More Options >>", width, false));
        egui::Popup::menu(&button).show(|ui| more(ui, c, options, &mut action));
    });
    action
}

pub(super) fn show(
    app: &mut App,
    ctx: &Context,
    idx: usize,
    c: &Conflict,
    entries: Option<&[FileEntry; 2]>,
) {
    let pal = app.pal.clone();
    let id = egui::Id::unique("overwrite-options");
    let job = app.jobs[idx].id;
    let mut options = ctx
        .data_mut(|d| d.remove_temp::<(u64, Options)>(id))
        .and_then(|(previous, options)| (previous == job).then_some(options))
        .unwrap_or_else(|| Options {
            expression: "Attributes [=tc.attributes]    Created [=tc.creationdate]".into(),
            ..Default::default()
        });
    let (mut action, esc) = modal(ctx, "dlg-overwrite", "File exists", &pal, 520., |ui| {
        for index in 0..2 {
            file_details(app, ui, c, entries, &options, index);
        }
        if let Some((existing, name)) = &mut options.rename {
            ui.label(if *existing {
                "New name for the existing target"
            } else {
                "New name for the incoming file"
            });
            let field = ui.add(crate::text_edit::field(name, f32::INFINITY).id(id.with("name")));
            if !ui.memory(|m| m.focused().is_some()) && !field.lost_focus() {
                field.request_focus();
            }
            let valid = crate::vfs::valid_file_name(name)
                && std::path::Path::new(&c.target)
                    .file_name()
                    .is_none_or(|old| !old.to_string_lossy().eq_ignore_ascii_case(name));
            let submit = field.lost_focus() && enter(ui);
            let mut back = false;
            let rename = ui
                .horizontal(|ui| {
                    let ok = ui
                        .add_enabled(valid, action_button(ui, "Rename", 112., valid))
                        .clicked();
                    back = ui.button("Back").clicked();
                    ok
                })
                .inner;
            if valid && (rename || submit) {
                let name = std::mem::take(name);
                return Some(Action::Decide(if *existing {
                    Decision::RenameExisting(name)
                } else {
                    Decision::RenameCopied(name)
                }));
            }
            if back {
                options.rename = None;
            }
            return None;
        }
        let mut action = None;
        let mut editing = false;
        if let Some(paths) = &c.local_files {
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut options.thumbnails, "Thumbnails");
                ui.checkbox(&mut options.fields, "Custom fields");
                if ui.button("+").on_hover_text("Edit custom fields").clicked() {
                    options.edit_fields = !options.edit_fields;
                    options.fields = true;
                }
                for (i, label, modifiers) in [
                    (0, "View target (F3)", egui::Modifiers::NONE),
                    (1, "View source (Shift+F3)", egui::Modifiers::SHIFT),
                ] {
                    if ui.button(label).clicked()
                        || ui.input_mut(|input| input.consume_key(modifiers, Key::F3))
                    {
                        action = Some(Action::View(paths[i].clone()));
                    }
                }
                if ui.input_mut(|input| input.consume_key(egui::Modifiers::CTRL, Key::F3)) {
                    action = Some(Action::Compare(paths.clone()));
                }
            });
            if options.fields && options.edit_fields {
                ui.horizontal(|ui| {
                    let width = (ui.available_width() - 84.).max(60.);
                    let field = ui.add(
                        crate::text_edit::field(&mut options.expression, width)
                            .hint_text("[=tc.attributes] or [=plugin.field.unit]"),
                    );
                    editing = field.has_focus() || field.lost_focus();
                    ui.menu_button("Fields", |ui| {
                        for name in [
                            "name",
                            "ext",
                            "size",
                            "attributes",
                            "creationdate",
                            "writedate",
                            "hidden",
                            "system",
                            "readonly",
                        ] {
                            if ui.button(name).clicked() {
                                options.expression.push_str(&format!(" [=tc.{name}]"));
                                ui.close();
                            }
                        }
                        for set in &app.cfg.column_sets {
                            for field in set.content_fields() {
                                let expression = field.expression();
                                if ui.button(&expression).clicked() {
                                    options.expression.push(' ');
                                    options.expression.push_str(&expression);
                                    ui.close();
                                }
                            }
                        }
                    });
                });
            }
        }
        ui.add_space(4.);
        actions(ui, c, &mut options).or(action).or_else(|| {
            (!editing && options.rename.is_none() && default_enter(ui))
                .then_some(Action::Decide(Decision::Skip))
        })
    });
    if esc && options.rename.take().is_none() {
        action = Some(Action::Decide(Decision::Cancel));
    }
    if matches!(action, Some(Action::Decide(_))) {
        options.rename = None;
    }
    ctx.data_mut(|d| d.insert_temp(id, (job, options)));
    match action {
        Some(Action::Decide(Decision::Cancel)) => app.jobs[idx].cancel(),
        Some(Action::Decide(decision)) => app.jobs[idx].decide(decision),
        Some(Action::View(path)) => app.open_viewer(path),
        Some(Action::Compare(paths)) => app.open_comparison(ctx, paths, true),
        None => {}
    }
}
