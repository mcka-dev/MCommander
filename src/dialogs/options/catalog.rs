use super::*;
use crate::commands::Cmd;
use crate::navigation::Entry;
use std::sync::LazyLock;

pub(super) struct Page {
    pub group: &'static str,
    pub name: &'static str,
    pub route: OptionsPage,
    pub fields: &'static [Field],
}
pub(super) struct Field {
    pub title: &'static str,
    tags: &'static str,
    edit: Control,
}
enum Control {
    Check(fn(&mut Config) -> &mut bool, bool),
    Widget(fn(&mut Ui, &mut Config, &mut Option<String>) -> Option<egui::Response>),
    Packer(&'static str, fn(&mut Config) -> &mut String),
    Link(fn() -> Cmd),
    Immediate(Action),
}
const fn check(title: &'static str, tags: &'static str, get: fn(&mut Config) -> &mut bool) -> Field {
    Field {
        title,
        tags,
        edit: Control::Check(get, false),
    }
}
const fn watch(title: &'static str, tags: &'static str, get: fn(&mut Config) -> &mut bool) -> Field {
    Field {
        title,
        tags,
        edit: Control::Check(get, true),
    }
}
const fn link(title: &'static str, cmd: fn() -> Cmd) -> Field {
    Field {
        title,
        tags: "configure settings",
        edit: Control::Link(cmd),
    }
}
const fn immediate(title: &'static str, action: Action) -> Field {
    Field {
        title,
        tags: "immediate",
        edit: Control::Immediate(action),
    }
}
const fn packer(title: &'static str, hint: &'static str, get: fn(&mut Config) -> &mut String) -> Field {
    Field {
        title,
        tags: "packer архиватор",
        edit: Control::Packer(hint, get),
    }
}
fn table(ui: &mut Ui, draw: impl FnOnce(&mut Ui)) {
    egui::ScrollArea::horizontal().id_salt(ui.scope_id()).show(ui, draw);
}
impl Field {
    pub(super) fn draw(
        &self,
        ui: &mut Ui,
        cfg: &mut Config,
        error: &mut Option<String>,
        action: &mut Option<Action>,
    ) -> Option<egui::Response> {
        match self.edit {
            Control::Check(get, watch) => {
                let enabled = !watch || cfg.refresh.changes;
                let response = ui.add_enabled(enabled, |ui: &mut Ui| switch(ui, self.title, get(cfg)));
                if !enabled {
                    response
                        .clone()
                        .on_disabled_hover_text("Enable monitoring of created, deleted or renamed files first.");
                }
                Some(response)
            }
            Control::Widget(draw) => draw(ui, cfg, error),
            Control::Packer(hint, get) => {
                ui.label(self.title);
                let path = get(cfg);
                Some(
                    ui.horizontal(|ui| {
                        let field = ui
                            .add(crate::text_edit::field(path, (ui.available_width() - 100.).max(60.)).hint_text(hint));
                        if ui.button("Browse...").clicked()
                            && let Ok(Some(exe)) = crate::win::file_dialog::pick(std::path::Path::new(path), false)
                        {
                            *path = exe.to_string_lossy().into_owned();
                        }
                        field
                    })
                    .inner,
                )
            }
            Control::Link(cmd) => {
                let response = ui.link(self.title);
                if response.clicked() {
                    *action = Some(Action::Open(cmd()))
                }
                Some(response)
            }
            Control::Immediate(ref a) => {
                let response = ui
                    .horizontal_wrapped(|ui| {
                        let response = ui.button(self.title);
                        ui.weak("Applies immediately");
                        response
                    })
                    .inner;
                if response.clicked() {
                    *action = Some(a.clone())
                }
                Some(response)
            }
        }
    }
}
fn switch(ui: &mut Ui, title: &str, value: &mut bool) -> egui::Response {
    let width = ui.available_width();
    let text = ui.painter().layout(
        title.into(),
        egui::TextStyle::Body.resolve(ui.style()),
        ui.visuals().text_color(),
        (width - 52.).max(40.),
    );
    let (rect, mut response) =
        ui.allocate_exact_size(egui::vec2(width, (text.size().y + 8.).max(28.)), egui::Sense::click());
    if response.clicked() {
        *value = !*value;
        response.mark_changed();
    }
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, ui.is_enabled(), *value, title));
    let track = egui::Rect::from_center_size(rect.right_center() - egui::vec2(18., 0.), egui::vec2(32., 18.));
    let visuals = ui.visuals();
    let fill = if *value {
        visuals.hyperlink_color
    } else {
        visuals.widgets.inactive.bg_fill
    };
    let knob = if *value {
        visuals.panel_fill
    } else {
        visuals.weak_text_color()
    };
    let border = if response.hovered() {
        visuals.text_color()
    } else {
        visuals.weak_text_color()
    };
    ui.painter().galley(
        rect.left_center() - egui::vec2(0., text.size().y * 0.5),
        text,
        visuals.text_color(),
    );
    ui.painter().rect(
        track,
        9.,
        fill,
        egui::Stroke::new(1., if *value && !response.hovered() { fill } else { border }),
        egui::StrokeKind::Inside,
    );
    ui.painter().circle_filled(
        track.center() + egui::vec2(if *value { 7. } else { -7. }, 0.),
        if response.hovered() { 6.5 } else { 5.5 },
        knob,
    );
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(3.),
            4.,
            visuals.widgets.active.bg_stroke,
            egui::StrokeKind::Inside,
        );
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn appearance(
    ui: &mut Ui,
    title: &str,
    hint: &str,
    control_width: f32,
    draw: impl FnOnce(&mut Ui) -> egui::Response,
) -> Option<egui::Response> {
    let width = ui.available_width();
    let label = |ui: &mut Ui| {
        ui.strong(title);
        ui.weak(hint);
    };
    let response = if width >= control_width + 212. {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 16.;
            ui.vertical(|ui| {
                ui.set_width(width - control_width - 16.);
                label(ui);
            });
            ui.allocate_ui_with_layout(
                egui::vec2(control_width, 28.),
                Layout::left_to_right(Align::Center),
                draw,
            )
            .inner
        })
        .inner
    } else {
        label(ui);
        ui.horizontal(draw).inner
    };
    ui.add_space(8.);
    ui.painter().hline(
        ui.available_rect_before_wrap().x_range(),
        ui.next_widget_position().y,
        divider(ui),
    );
    Some(response)
}

pub(super) static PAGES: &[Page] = &[
    Page {
        group: "Appearance",
        name: "Interface",
        route: OptionsPage::General,
        fields: &[
            Field {
                title: "Interface scale",
                tags: "InterfaceScale масштаб интерфейса zoom dpi 100%",
                edit: Control::Widget(|ui, cfg, _| {
                    appearance(
                        ui,
                        "Interface scale",
                        "Adjust from 90% to 140%. Select the percentage to reset to 100%.",
                        128.,
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 8.;
                            let scale = cfg.interface_scale;
                            let smaller = scale.stepped(-1);
                            let larger = scale.stepped(1);
                            if ui
                                .add_enabled(smaller != scale, action_button(ui, "−", 28.0, false))
                                .on_hover_text("Decrease interface scale")
                                .clicked()
                            {
                                cfg.interface_scale = smaller;
                            }
                            let reset = ui
                                .add(
                                    egui::Button::new(format!("{}%", scale.percent()))
                                        .min_size(egui::vec2(56.0, ACTION_HEIGHT)),
                                )
                                .on_hover_text("Reset to 100%");
                            if reset.clicked() {
                                cfg.interface_scale = InterfaceScale::default();
                            }
                            if ui
                                .add_enabled(larger != scale, action_button(ui, "+", 28.0, false))
                                .on_hover_text("Increase interface scale")
                                .clicked()
                            {
                                cfg.interface_scale = larger;
                            }
                            reset
                        },
                    )
                }),
            },
            Field {
                title: "Theme",
                tags: "тема dark light system windows",
                edit: Control::Widget(|ui, cfg, _| {
                    appearance(
                        ui,
                        "Theme",
                        "Choose a color scheme or use the Windows setting.",
                        156.,
                        |ui| {
                            let label = |theme| match theme {
                                ThemeMode::Light => "Light",
                                ThemeMode::Dark => "Dark",
                                ThemeMode::System => "Follow Windows",
                            };
                            egui::ComboBox::from_id_salt("theme")
                                .width(156.)
                                .selected_text(label(cfg.theme))
                                .show_ui(ui, |ui| {
                                    for mode in [ThemeMode::Light, ThemeMode::Dark, ThemeMode::System] {
                                        ui.selectable_value(&mut cfg.theme, mode, label(mode));
                                    }
                                })
                                .response
                        },
                    )
                }),
            },
            Field {
                title: "Font size",
                tags: "FontSize шрифт размер",
                edit: Control::Widget(|ui, cfg, _| {
                    appearance(ui, "Font size", "Adjust the interface text size.", 176., |ui| {
                        ui.spacing_mut().item_spacing.x = 8.;
                        ui.spacing_mut().slider_width = 128.;
                        ui.add(egui::Slider::new(&mut cfg.font_size, 10.0..=18.0).step_by(0.5))
                    })
                }),
            },
            Field {
                title: "Font family",
                tags: "FontFamily шрифт гарнитура",
                edit: Control::Widget(|ui, cfg, font_error| {
                    appearance(
                        ui,
                        "Font family",
                        "Choose an installed interface font. Lister has separate font settings.",
                        200.,
                        |ui| {
                            let family = cfg.font_family.as_str();
                            let selected = egui::ComboBox::from_id_salt("font-family")
                                .width(200.0)
                                .truncate()
                                .height(280.0)
                                .selected_text(family)
                                .show_ui(ui, |ui| {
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
                            selected.response
                        },
                    )
                }),
            },
        ],
    },
    Page {
        group: "Appearance",
        name: "Language and menu",
        route: OptionsPage::Language,
        fields: &[
            Field {
                title: "Menu language",
                tags: "язык русский lng English Russian",
                edit: Control::Widget(|ui, cfg, font_error| {
                    let current = cfg
                        .language
                        .file
                        .as_deref()
                        .and_then(std::path::Path::file_name)
                        .map_or_else(|| {
                            if cfg.language.builtin_russian { "Русский (частично)".into() } else { "English".into() }
                        }, |name| name.to_string_lossy());
                    ui.label(format!("Menu language  ·  {current}"));
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Choose language file...").clicked() {
                            match crate::win::file_dialog::pick(
                                cfg.language.file.as_deref().unwrap_or(&cfg.file),
                                false,
                            ) {
                                Ok(Some(path)) => match crate::language::Language::read(&path) {
                                    Ok(language) => {
                                        cfg.language = language;
                                        *font_error = None;
                                    }
                                    Err(error) => *font_error = Some(error.to_string()),
                                },
                                Ok(None) => {}
                                Err(error) => *font_error = Some(error.message()),
                            }
                        }
                        if ui
                            .add_enabled(cfg.language.file.is_some() || cfg.language.builtin_russian, egui::Button::new("Use English"))
                            .clicked()
                        {
                            cfg.language = Default::default();
                            *font_error = None;
                        }
                        if ui.add_enabled(!cfg.language.builtin_russian, egui::Button::new("Русский")).clicked() {
                            cfg.language = crate::language::Language::russian();
                            *font_error = None;
                        }
                    });
                    None
                }),
            },
            Field {
                title: "Main menu file",
                tags: "Mainmenu MainMenuFile меню mnu default",
                edit: Control::Widget(|ui, cfg, font_error| {
                    ui.label("Main menu file (.mnu)");
                    ui.add(
                        crate::text_edit::field(&mut cfg.main_menu_file, ui.available_width())
                            .hint_text("Default menu"),
                    );
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Browse...").clicked() {
                            match crate::win::file_dialog::pick(&cfg.file, false) {
                                Ok(Some(path)) => {
                                    cfg.main_menu_file = path.to_string_lossy().into_owned();
                                    *font_error = None;
                                }
                                Ok(None) => {}
                                Err(error) => *font_error = Some(error.to_string()),
                            }
                        }
                        if ui.button("Use default menu").clicked() {
                            cfg.main_menu_file.clear();
                            *font_error = None;
                        }
                    });
                    None
                }),
            },
        ],
    },
    Page {
        group: "Appearance",
        name: "File colors",
        route: OptionsPage::GeneralAt(GeneralSection::Colors),
        fields: &[
            check("Apply colors by file type", "filecolorsenabled цвета", |c| {
                &mut c.file_colors_enabled
            }),
            Field {
                title: "Colors by file type",
                tags: "цвет правила",
                edit: Control::Widget(|ui, cfg, _| {
                    table(ui, |ui| {
                        crate::file_colors::draw(ui, &mut cfg.file_colors, &cfg.search_presets, &cfg.plugins);
                    });
                    None
                }),
            },
        ],
    },
    Page {
        group: "Panels",
        name: "Window layout",
        route: OptionsPage::GeneralAt(GeneralSection::Layout),
        fields: &[
            check("Button bar", "ShowToolbar панель окно", |c| {
                &mut c.show_toolbar
            }),
            check("Drive buttons", "ShowDriveButtons панель окно", |c| {
                &mut c.show_drive_buttons
            }),
            check("Vertical button bar", "ShowMiddleBar панель окно", |c| {
                &mut c.show_middle_bar
            }),
            check("Status lines", "ShowStatus панель окно", |c| {
                &mut c.show_status
            }),
            check("Command line", "ShowCmdLine панель окно", |c| {
                &mut c.show_cmdline
            }),
            check("Function key buttons", "ShowFKeys панель окно", |c| {
                &mut c.show_fkeys
            }),
            Field {
                title: "Separate tree",
                tags: "SeparateTree дерево",
                edit: Control::Widget(|ui, cfg, _| {
                    ui.label("Separate tree");
                    ui.vertical(|ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.radio_value(&mut cfg.separate_tree, 0, "None");
                            ui.radio_value(&mut cfg.separate_tree, 1, "One for both panels");
                            ui.radio_value(&mut cfg.separate_tree, 2, "One for each panel");
                        });
                        ui.checkbox(
                            &mut cfg.tree_follows_cursor,
                            "Open the folder under the tree cursor in the panel",
                        );
                    });
                    None
                }),
            },
            link("Button bar…", || Cmd::ConfigureBar(crate::buttonbar::BarKind::Main)),
            link("Vertical button bar…", || {
                Cmd::ConfigureBar(crate::buttonbar::BarKind::Vertical)
            }),
        ],
    },
    Page {
        group: "Panels",
        name: "File list",
        route: OptionsPage::GeneralAt(GeneralSection::Display),
        fields: &[
            check(
                "Show hidden files",
                "ShowHidden скрытые скрытых файлы файлов",
                |c| &mut c.show_hidden,
            ),
            check("Show system files", "ShowSystem системные файлы", |c| {
                &mut c.show_system
            }),
            check(
                "Show square brackets around directories",
                "DirBrackets скобки",
                |c| &mut c.dir_brackets,
            ),
        ],
    },
    Page {
        group: "Panels",
        name: "Formats and columns",
        route: OptionsPage::FileList,
        fields: &[
            check(
                "Align file extensions in Brief and Full",
                "aligned extension separate column tabstops расширения файлов выравнивание столбец колонка",
                |c| &mut c.panel_formats.separate_extension,
            ),
            Field {
                title: "Directory sorting",
                tags: "DirectorySort extension name сортировка",
                edit: Control::Widget(|ui, cfg, _| {
                    ui.label("Directory sort order");
                    use crate::vfs::DirectorySort;
                    ui.radio_value(&mut cfg.directory_sort, DirectorySort::Name, "Always by name");
                    ui.radio_value(
                        &mut cfg.directory_sort,
                        DirectorySort::Panel,
                        "Use the panel sort order",
                    );
                    ui.radio_value(
                        &mut cfg.directory_sort,
                        DirectorySort::PanelWithExtension,
                        "Use the panel sort order, including extensions",
                    );
                    None
                }),
            },
            Field {
                title: "File list formats",
                tags: "size date time размер дата",
                edit: Control::Widget(|ui, cfg, _| {
                    table(ui, |ui| {
                        crate::panel_format::edit(ui, &mut cfg.panel_formats);
                    });
                    None
                }),
            },
            link("Custom columns…", || Cmd::ConfigureColumns),
            link("View modes…", || Cmd::ConfigureViews(false)),
            link("Automatic view modes…", || Cmd::ConfigureViews(true)),
        ],
    },
    Page {
        group: "Panels",
        name: "Icons and paths",
        route: OptionsPage::Icons,
        fields: &[
            check(
                "Show icons beside file names",
                "ShowFileIcons значки иконки",
                |c| &mut c.show_file_icons,
            ),
            check(
                "Show link overlays",
                "ShowOverlayIcons значки иконки",
                |c| &mut c.show_overlay_icons,
            ),
            check(
                "Show file name tooltips",
                "ShowFileTooltips значки иконки",
                |c| &mut c.show_file_tooltips,
            ),
            check("A drive bar for each panel", "TwoDriveBars", |c| &mut c.two_drive_bars),
            check("Flat drive buttons", "FlatDriveBar", |c| &mut c.flat_drive_bar),
            check("Clickable folder names in the path", "ClickablePath", |c| {
                &mut c.clickable_path
            }),
            check("Flat panel borders", "FlatInterface", |c| &mut c.flat_interface),
            check("Show long file names", "UseLongNames", |c| &mut c.show_long_names),
            check("Show short names in lowercase", "Small83Names", |c| {
                &mut c.lowercase_short_names
            }),
        ],
    },
    Page {
        group: "Panels",
        name: "Folder tabs",
        route: OptionsPage::FolderTabs,
        fields: &[
            check(
                "Show the tab bar for a single tab",
                "foldertabs.showsingle вкладки",
                |c| &mut c.folder_tabs.show_single,
            ),
            check("Show tabs on multiple rows", "foldertabs.wrap вкладки", |c| {
                &mut c.folder_tabs.wrap
            }),
            check(
                "Give all tabs the same width",
                "foldertabs.equalwidth вкладки",
                |c| &mut c.folder_tabs.equal_width,
            ),
            Field {
                title: "Limit tab titles",
                tags: "вкладки",
                edit: Control::Widget(|ui, cfg, _| {
                    let settings = &mut cfg.folder_tabs;
                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(&mut settings.limit_titles, "Limit tab titles to");
                        ui.add_enabled(
                            settings.limit_titles,
                            egui::DragValue::new(&mut settings.max_chars).range(1..=255),
                        );
                        ui.label("characters");
                    });
                    None
                }),
            },
            check(
                "Return to the locked folder when switching back to a tab",
                "foldertabs.returnonswitch",
                |c| &mut c.folder_tabs.return_on_switch,
            ),
        ],
    },
    Page {
        group: "Panels",
        name: "Thumbnails",
        route: OptionsPage::Thumbnails,
        fields: &[
            Field {
                title: "Thumbnail dimensions",
                tags: "width height memory limit миниатюры",
                edit: Control::Widget(|ui, cfg, _| {
                    let settings = &mut cfg.thumbnails;
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Width");
                        ui.add(egui::DragValue::new(&mut settings.width).range(48..=384));
                        ui.label("Height");
                        ui.add(egui::DragValue::new(&mut settings.height).range(48..=384));
                        ui.label("Memory limit (MiB)");
                        ui.add(egui::DragValue::new(&mut settings.memory_mib).range(8..=256));
                    });
                    None
                }),
            },
            check("Show details under file names", "thumbnails.labelsenabled wdx", |c| {
                &mut c.thumbnails.labels_enabled
            }),
            Field {
                title: "Thumbnail labels",
                tags: "wdx details",
                edit: Control::Widget(|ui, cfg, _| {
                    let settings = &mut cfg.thumbnails;
                    ui.label("Thumbnail labels");
                    let edit = egui::TextEdit::singleline(&mut settings.labels)
                        .desired_width(ui.available_width())
                        .char_limit(1023)
                        .hint_text(r"[=tc.size] bytes\n[=tc.writedate]");
                    ui.add_enabled(settings.labels_enabled, crate::text_edit::custom(edit));
                    None
                }),
            },
            Field {
                title: "Cache folder",
                tags: "thumbnail cache каталог кеш",
                edit: Control::Widget(|ui, cfg, _| {
                    let settings = &mut cfg.thumbnails;
                    ui.label("Thumbnail cache folder");
                    ui.add(
                        crate::text_edit::field(&mut settings.cache_directory, ui.available_width())
                            .hint_text("Use the Windows thumbnail cache"),
                    );
                    None
                }),
            },
            Field {
                title: "Disk cache target",
                tags: "disk mib",
                edit: Control::Widget(|ui, cfg, _| {
                    let settings = &mut cfg.thumbnails;
                    if settings.cache_directory.trim().is_empty() {
                        ui.weak("Choose a cache folder to set the disk limit.");
                    }
                    ui.add_enabled_ui(!settings.cache_directory.trim().is_empty(), |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Disk cache target (MiB)");
                            ui.add(egui::DragValue::new(&mut settings.disk_mib).range(16..=512));
                        });
                    });
                    None
                }),
            },
            immediate("Clear thumbnail memory cache", Action::ClearMemory),
            immediate("Clear thumbnail disk cache", Action::ClearDisk),
            Field {
                title: "Thumbnail zoom",
                tags: "масштаб миниатюр ThumbScaleFactor Ctrl wheel",
                edit: Control::Widget(|ui, cfg, _| {
                    ui.add(egui::Slider::new(&mut cfg.thumbnails.zoom_percent, crate::thumbs::ZOOM_RANGE)
                        .step_by(f64::from(crate::thumbs::ZOOM_STEP)).suffix("%").text("Thumbnail zoom"));
                    None
                }),
            },
        ],
    },
    Page {
        group: "Panels",
        name: "Auto-refresh",
        route: OptionsPage::GeneralAt(GeneralSection::Refresh),
        fields: &[
            check(
                "When switching back to MCommander",
                "RefreshOnActivate активация обновление",
                |c| &mut c.refresh.on_activate,
            ),
            Field {
                title: "Excluded drives on exit",
                tags: "restart excluded",
                edit: Control::Widget(|ui, cfg, _| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Do not remember these drives on exit");
                        ui.add(crate::text_edit::field(&mut cfg.refresh.restart_excluded, 85.0));
                    });
                    None
                }),
            },
            Field {
                title: "Exclude from activation",
                tags: "activation excluded",
                edit: Control::Widget(|ui, cfg, _| {
                    if !cfg.refresh.on_activate {
                        ui.weak("Enable refresh on activation first.");
                    }
                    ui.add_enabled_ui(cfg.refresh.on_activate, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Exclude from activation");
                            ui.add(crate::text_edit::field(&mut cfg.refresh.activation_excluded, 85.0));
                        });
                    });
                    None
                }),
            },
            check(
                "When files are created, deleted or renamed",
                "refresh.changes watch folders наблюдение обновление",
                |c| &mut c.refresh.changes,
            ),
            watch("Also when size, date or attributes change", "refresh.metadata", |c| {
                &mut c.refresh.metadata
            }),
            watch("Add new files at the end of the list", "refresh.appendnew", |c| {
                &mut c.refresh.append_new
            }),
            watch("Apply changes only in the foreground", "refresh.foregroundonly", |c| {
                &mut c.refresh.foreground_only
            }),
            watch("Update file totals in the footer", "MCommanderWatchFooter", |c| {
                &mut c.refresh.update_footer
            }),
            watch("Update free space in the drive header", "refresh.updateheader", |c| {
                &mut c.refresh.update_header
            }),
            Field {
                title: "Exclude from monitoring",
                tags: "watch excluded",
                edit: Control::Widget(|ui, cfg, _| {
                    ui.add_enabled_ui(cfg.refresh.changes, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Exclude from monitoring");
                            ui.add(crate::text_edit::field(&mut cfg.refresh.watching_excluded, 85.0));
                        });
                    });
                    None
                }),
            },
            check(
                "Include network and other slow locations",
                "RefreshSlowPaths сеть smb",
                |c| &mut c.refresh.slow_paths,
            ),
        ],
    },
    Page {
        group: "Controls",
        name: "Mouse and selection",
        route: OptionsPage::GeneralAt(GeneralSection::Operation),
        fields: &[
            Field {
                title: "Mouse selection",
                tags: "мышь выделение правой explorer",
                edit: Control::Widget(|ui, cfg, _| {
                    ui.radio_value(&mut cfg.right_button_select, true, "Right button selects (Total Commander)")
                .on_hover_text("Right-click to mark or unmark. Drag to apply the same mark to a range. Hold the button still for the selection's context menu.");
                    ui.radio_value(
                        &mut cfg.right_button_select,
                        false,
                        "Left button with Ctrl/Shift, right button for the context menu (Explorer)",
                    );
                    None
                }),
            },
            check("Space on a directory calculates its size", "SpaceCalculatesDirs", |c| {
                &mut c.space_calculates_dirs
            }),
            check("Num + / Num * include directories", "NumPlusSelectsDirs", |c| {
                &mut c.num_plus_selects_dirs
            }),
            check("Open files and folders with a single click", "SingleClickOpen", |c| {
                &mut c.single_click_open
            }),
            check(
                "Select only the name when renaming",
                "RenameSelOnlyName filename extension F2 Shift+F6 переименование расширение",
                |c| &mut c.rename_select_only_name,
            ),
            link("Keyboard shortcuts…", || Cmd::ConfigureShortcuts),
            link("Start menu…", || Cmd::ConfigureStartMenu),
            link("Directory hotlist…", || Cmd::ConfigureHotlist),
        ],
    },
    Page {
        group: "Controls",
        name: "Quick search",
        route: OptionsPage::GeneralAt(GeneralSection::QuickSearch),
        fields: &[
            Field {
                title: "Quick search mode",
                tags: "QuickSearch поиск",
                edit: Control::Widget(|ui, cfg, _| {
                    ui.label("Quick search mode");
                    egui::ComboBox::from_id_salt("qs")
                        .selected_text(cfg.quick_search.label())
                        .show_ui(ui, |ui| {
                            for m in QuickSearchMode::ALL {
                                ui.selectable_value(&mut cfg.quick_search, m, m.label());
                            }
                        });
                    None
                }),
            },
            check(
                "Hide non-matching files and folders (Ctrl+S)",
                "FilterWhileSearching",
                |c| &mut c.filter_while_searching,
            ),
            check(
                "Names must start with the typed text (else: *text)",
                "QuickSearchMatchBeginning",
                |c| &mut c.quick_search_beginning,
            ),
            check(
                "A typed dot must follow the text directly (win.i: not wincmd.ini)",
                "QuickSearchExactMatch",
                |c| &mut c.quick_search_exact_end,
            ),
            Field {
                title: "Everything instance",
                tags: "UseEverythingInstance EverythingInstance",
                edit: Control::Widget(|ui, cfg, _| {
                    ui.label("Everything instance");
                    let response = ui.add(
                        crate::text_edit::field(&mut cfg.everything_instance, 252.0).hint_text("Default instance"),
                    );
                    Some(response)
                }),
            },
            check(
                "Suggest matches while typing an absolute cd path",
                "AutoComplete autocomplete",
                |c| &mut c.auto_complete_paths,
            ),
            Field {
                title: "Command line completion",
                tags: "tab suggestions",
                edit: Control::Widget(|ui, cfg, _| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Tab key");
                        ui.radio_value(&mut cfg.complete_tab, 0, "Return to file list");
                        ui.radio_value(&mut cfg.complete_tab, 1, "Next suggestion, otherwise file list");
                        ui.radio_value(&mut cfg.complete_tab, 2, "Next suggestion only");
                    });
                    None
                }),
            },
        ],
    },
    Page {
        group: "File operations",
        name: "Copy and sound",
        route: OptionsPage::GeneralAt(GeneralSection::Copy),
        fields: &[
            check(
                "Verify after copying",
                "VerifyCopy проверка копирования проверить копирование",
                |c| &mut c.verify_copy,
            ),
            check("Preserve folder modification times", "PreserveFolderTimes", |c| {
                &mut c.preserve_folder_times
            }),
            check(
                "Bypass the Windows file cache for copies of 64 MiB or more",
                "UnbufferedLargeCopy",
                |c| &mut c.unbuffered_large_copy,
            ),
            check("Copy file comments", "CopyFileComments", |c| &mut c.copy_file_comments),
            Field {
                title: "Operation sound",
                tags: "wav звук",
                edit: Control::Widget(|ui, cfg, _| {
                    let sound = ui.label("Operation sound");
                    ui.add(
                        crate::text_edit::field(&mut cfg.operation_sound, ui.available_width())
                            .hint_text("Full path to a WAV file (optional)"),
                    )
                    .labelled_by(sound.id);
                    ui.add_enabled_ui(!cfg.operation_sound.trim().is_empty(), |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Play after operations lasting at least");
                            ui.add(
                                egui::DragValue::new(&mut cfg.operation_sound_seconds)
                                    .range(0..=3600)
                                    .suffix(" s"),
                            );
                        });
                    });
                    None
                }),
            },
        ],
    },
    Page {
        group: "File operations",
        name: "Delete and confirm",
        route: OptionsPage::GeneralAt(GeneralSection::Confirmation),
        fields: &[
            check(
                "Delete to recycle bin (Shift+Del deletes permanently)",
                "UseRecycleBin корзина корзину удаление",
                |c| &mut c.use_recycle_bin,
            ),
            check(
                "Confirm before deleting",
                "ConfirmDelete удаление подтверждение",
                |c| &mut c.confirm_delete,
            ),
            check("Confirm drag-and-drop transfers", "ConfirmDragTransfer", |c| {
                &mut c.confirm_drag_transfer
            }),
            check(
                "Confirm protected overwrites and copying or moving hidden or system items",
                "ConfirmProtectedOverwrite read-only скрытые системные перезапись копирование перемещение",
                |c| &mut c.confirm_protected_overwrite,
            ),
            check(
                "Confirm deleting read-only, hidden or system items",
                "ConfirmProtectedDelete",
                |c| &mut c.confirm_protected_delete,
            ),
            check("Confirm deleting non-empty folders", "ConfirmNonemptyDelete", |c| {
                &mut c.confirm_nonempty_delete
            }),
        ],
    },
    Page {
        group: "File operations",
        name: "Ignore list",
        route: OptionsPage::GeneralAt(GeneralSection::Ignore),
        fields: &[
            check("Use ignore list", "ignoreenabled исключения", |c| {
                &mut c.ignore_enabled
            }),
            Field {
                title: "Ignore patterns",
                tags: "mask",
                edit: Control::Widget(|ui, cfg, _| {
                    ui.label("Ignore patterns");
                    ui.add(
                        egui::TextEdit::multiline(&mut cfg.ignore_text)
                            .desired_rows(5)
                            .desired_width(ui.available_width())
                            .hint_text("One mask or full path per line"),
                    );
                    None
                }),
            },
        ],
    },
    Page {
        group: "File operations",
        name: "File rules",
        route: OptionsPage::GeneralAt(GeneralSection::Associations),
        fields: &[
            check(
                "Load extra actions from all matching file rules",
                "associationextraactions",
                |c| &mut c.association_extra_actions,
            ),
            Field {
                title: "Internal associations",
                tags: "правила ассоциации",
                edit: Control::Widget(|ui, cfg, _| {
                    table(ui, |ui| {
                        crate::associations::draw(ui, &mut cfg.associations, &cfg.search_presets, &cfg.plugins);
                    });
                    None
                }),
            },
        ],
    },
    Page {
        group: "File operations",
        name: "Operation log",
        route: OptionsPage::GeneralAt(GeneralSection::Log),
        fields: &[
            check("Write operation log", "журнал лог", |c| {
                &mut c.operation_log.enabled
            }),
            Field {
                title: "Log file",
                tags: "журнал путь",
                edit: Control::Widget(|ui, cfg, _| {
                    ui.label("Log file");
                    Some(ui.add_enabled(
                        cfg.operation_log.enabled,
                        crate::text_edit::field(&mut cfg.operation_log.path, ui.available_width()),
                    ))
                }),
            },
            Field {
                title: "Logged operations",
                tags: "copy delete folders archives remote FTP",
                edit: Control::Widget(|ui, cfg, _| {
                    use crate::operation_log as log;
                    let settings = &mut cfg.operation_log;
                    ui.add_enabled_ui(settings.enabled, |ui| {
                        for (flag, label) in [
                            (log::TRANSFER, "Copy, move and rename"),
                            (log::DELETE, "Delete"),
                            (log::FOLDERS, "Create folders"),
                            (log::ARCHIVES, "Archives"),
                            (log::REMOTE, "FTP, FTPS and SFTP"),
                        ] {
                            let mut selected = settings.flags & flag != 0;
                            if ui.checkbox(&mut selected, label).changed() {
                                if selected {
                                    settings.flags |= flag
                                } else {
                                    settings.flags &= !flag
                                }
                            }
                        }
                    });
                    None
                }),
            },
            Field {
                title: "Rotation",
                tags: "Daily never by size ротация",
                edit: Control::Widget(|ui, cfg, _| {
                    use crate::operation_log::Rotation;
                    let settings = &mut cfg.operation_log;
                    Some(
                        ui.add_enabled_ui(settings.enabled, |ui| {
                            let size = if let Rotation::Size(kib) = settings.rotation {
                                kib
                            } else {
                                1024
                            };
                            ui.horizontal_wrapped(|ui| {
                                let first = ui.radio_value(&mut settings.rotation, Rotation::Never, "Never rotate");
                                ui.radio_value(&mut settings.rotation, Rotation::Daily, "Daily");
                                ui.radio_value(&mut settings.rotation, Rotation::Size(size), "By size");
                                first
                            })
                            .inner
                        })
                        .inner,
                    )
                }),
            },
            Field {
                title: "Maximum size (KiB)",
                tags: "максимальный размер журнала log size rotation",
                edit: Control::Widget(|ui, cfg, _| {
                    use crate::operation_log::Rotation;
                    let settings = &mut cfg.operation_log;
                    if settings.enabled
                        && let Rotation::Size(size) = &mut settings.rotation
                    {
                        ui.label("Maximum size (KiB)");
                        Some(ui.add(egui::DragValue::new(size).range(1..=1_000_000)))
                    } else {
                        ui.weak("Maximum size requires logging and rotation by size.");
                        None
                    }
                }),
            },
            Field {
                title: "Keep copies",
                tags: "log backups",
                edit: Control::Widget(|ui, cfg, _| {
                    use crate::operation_log::Rotation;
                    let settings = &mut cfg.operation_log;
                    ui.label("Keep copies");
                    Some(ui.add_enabled(
                        settings.enabled && settings.rotation != Rotation::Never,
                        egui::DragValue::new(&mut settings.keep).range(1..=1000),
                    ))
                }),
            },
        ],
    },
    Page {
        group: "Programs and plugins",
        name: "Viewer and editor",
        route: OptionsPage::GeneralAt(GeneralSection::Editor),
        fields: &[
            Field {
                title: "Viewer",
                tags: "F3 external просмотр",
                edit: Control::Widget(|ui, cfg, _| {
                    let label = ui.label("Viewer (F3)").on_hover_text("Alt+F3 uses the other viewer.");
                    ui.horizontal_wrapped(|ui| {
            ui.radio_value(&mut cfg.view_external_by_default, false, "Internal Lister");
            ui.radio_value(&mut cfg.view_external_by_default, true, "External viewer");
            ui.add(crate::text_edit::field(&mut cfg.viewer, 176.0).hint_text("External viewer command"))
                .labelled_by(label.id).on_hover_text("External viewer command. Leave empty to use Lister for files without a viewer association.");
        });
                    None
                }),
            },
            check("Browse selected files in Lister (F3)", "viewselected", |c| {
                &mut c.view_selected
            }),
            Field {
                title: "Editor (F4)",
                tags: "редактор путь",
                edit: Control::Widget(|ui, cfg, _| {
                    ui.label("Editor (F4)");
                    let response = ui.add(crate::text_edit::field(&mut cfg.editor, ui.available_width()));
                    Some(response)
                }),
            },
            Field {
                title: "Command prompt",
                tags: "terminal командная строка",
                edit: Control::Widget(|ui, cfg, _| {
                    ui.label("Command prompt");
                    let response = ui.add(crate::text_edit::field(&mut cfg.terminal, ui.available_width()));
                    Some(response)
                }),
            },
            link("Plugins…", || Cmd::ConfigurePlugins),
        ],
    },
    Page {
        group: "Programs and plugins",
        name: "Lister display",
        route: OptionsPage::Lister,
        fields: &[
            Field {
                title: "Startup mode",
                tags: "binary hex text html просмотр",
                edit: Control::Widget(|ui, cfg, _| {
                    use crate::viewer::Mode;
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Display at startup");
                        ui.radio_value(&mut cfg.lister.startup, None, "Autodetect");
                        ui.radio_value(&mut cfg.lister.startup, Some(Mode::Text), "Text");
                        ui.radio_value(&mut cfg.lister.startup, Some(Mode::Binary), "Binary");
                        ui.radio_value(&mut cfg.lister.startup, Some(Mode::Hex), "Hex");
                        ui.radio_value(&mut cfg.lister.startup, Some(Mode::Html), "HTML text");
                    });
                    None
                }),
            },
            Field {
                title: "Startup font",
                tags: "auto ANSI OEM variable",
                edit: Control::Widget(|ui, cfg, _| {
                    use crate::viewer::TextFont;
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Text font at startup");
                        for (value, label) in [
                            (TextFont::Auto, "Automatic"),
                            (TextFont::Ansi, "ANSI"),
                            (TextFont::Oem, "DOS"),
                            (TextFont::Variable, "Variable width"),
                        ] {
                            ui.radio_value(&mut cfg.lister.font, value, label);
                        }
                    });
                    None
                }),
            },
            Field {
                title: "Lister font families",
                tags: "ANSI DOS variable шрифт",
                edit: Control::Widget(|ui, cfg, _| {
                    for (label, family) in ["ANSI font family", "DOS font family", "Variable-width font family"]
                        .into_iter()
                        .zip(&mut cfg.lister_fonts)
                    {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(label);
                            egui::ComboBox::from_id_salt(label)
                                .selected_text(if family.is_empty() { "Default" } else { family.as_str() })
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(family, String::new(), "Default");
                                    for name in fonts::installed_families() {
                                        if ui.selectable_label(family == name, name).clicked() {
                                            family.clone_from(name);
                                        }
                                    }
                                });
                        });
                    }
                    None
                }),
            },
            check("Wrap text", "lister.wrap", |c| &mut c.lister.wrap),
            Field {
                title: "Line width and font size",
                tags: "columns",
                edit: Control::Widget(|ui, cfg, _| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Maximum line width (0 = window)");
                        ui.add(egui::DragValue::new(&mut cfg.lister.columns).range(0..=1024));
                        ui.label("Font size");
                        ui.add(egui::DragValue::new(&mut cfg.lister.font_size).range(8.0..=32.0));
                    });
                    None
                }),
            },
            Field {
                title: "Binary columns",
                tags: "hex",
                edit: Control::Widget(|ui, cfg, _| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Binary line width");
                        ui.add(egui::DragValue::new(&mut cfg.lister.binary_columns).range(1..=1024));
                    });
                    None
                }),
            },
            check("Display images automatically", "lister.showimages", |c| {
                &mut c.lister.show_images
            }),
            check("Display formatted RTF automatically", "lister.showrtf", |c| &mut c.lister.show_rtf),
            check("Open multimedia controls automatically", "lister.showmedia", |c| &mut c.lister.show_media),
            check("Center images", "lister.centerimages", |c| &mut c.lister.center_images),
            Field {
                title: "Image scaling",
                tags: "original fit shrink",
                edit: Control::Widget(|ui, cfg, _| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Image scale");
                        ui.radio_value(&mut cfg.lister.image_scale, 0, "Original size");
                        ui.radio_value(&mut cfg.lister.image_scale, 1, "Fit to window");
                        ui.radio_value(&mut cfg.lister.image_scale, 2, "Shrink only");
                    });
                    None
                }),
            },
        ],
    },
    Page {
        group: "Network and archives",
        name: "FTP defaults",
        route: OptionsPage::Ftp,
        fields: &[
            check("Use passive mode for new connections", "ftpdefaults.passive", |c| {
                &mut c.ftp_defaults.passive
            }),
            check("Request hidden files on connection", "ftpdefaults.hidden", |c| {
                &mut c.ftp_defaults.hidden
            }),
            Field {
                title: "Transfer mode",
                tags: "binary ASCII auto",
                edit: Control::Widget(|ui, cfg, _| {
                    use crate::remote::TransferMode;
                    let defaults = &mut cfg.ftp_defaults;
                    ui.label("Default transfer mode");
                    egui::ComboBox::from_id_salt("ftp-default-mode")
                        .selected_text(defaults.mode.label())
                        .show_ui(ui, |ui| {
                            for mode in [TransferMode::Binary, TransferMode::Ascii, TransferMode::Auto] {
                                ui.selectable_value(&mut defaults.mode, mode, mode.label());
                            }
                        });
                    None
                }),
            },
            Field {
                title: "Text file masks",
                tags: "ascii masks",
                edit: Control::Widget(|ui, cfg, _| {
                    let defaults = &mut cfg.ftp_defaults;
                    let label = ui.label("Text file masks in automatic mode");
                    ui.add(crate::text_edit::field(&mut defaults.ascii_masks, f32::INFINITY))
                        .labelled_by(label.id);
                    None
                }),
            },
        ],
    },
    Page {
        group: "Network and archives",
        name: "Archive tools",
        route: OptionsPage::Archivers,
        fields: &[
            check("Use external 7-Zip for ZIP by default", "архивы", |c| {
                &mut c.external_packers.prefer_external_zip
            }),
            packer("7-Zip (ZIP and 7z)", "Use installed 7z.exe", |cfg| {
                &mut cfg.external_packers.seven_zip
            }),
            packer("RAR", "Use installed Rar.exe", |cfg| &mut cfg.external_packers.rar),
            packer("ARJ", "Full path to arj.exe or arj32.exe", |cfg| {
                &mut cfg.external_packers.arj
            }),
            packer("LHA", "Full path to LHa for Windows (lha.exe)", |cfg| {
                &mut cfg.external_packers.lha
            }),
        ],
    },
    Page {
        group: "Session and history",
        name: "History and updates",
        route: OptionsPage::History,
        fields: &[
            check("Directories and folder tabs", "Savepath save on exit сеанс", |c| {
                &mut c.save_directories
            }),
            check(
                "Panel views and sort order",
                "Savepanels save on exit сеанс",
                |c| &mut c.save_panels,
            ),
            check("Command line history", "SaveCommands save on exit сеанс", |c| {
                &mut c.save_command_lines
            }),
            check(
                "Check GitHub for stable updates once a day",
                "MCommanderCheckForUpdates обновления",
                |c| &mut c.check_for_updates,
            ),
            check(
                "Save directory history on exit",
                "historycfg.foldertabs.save history история",
                |c| &mut c.history_settings.save,
            ),
            check(
                "Most recent first",
                "historycfg.foldertabs.newestfirst history история",
                |c| &mut c.history_settings.newest_first,
            ),
            check(
                "Hide brief visits",
                "historycfg.foldertabs.thin history история",
                |c| &mut c.history_settings.thin,
            ),
            Field {
                title: "Directory history limits",
                tags: "maximum show save minimum time",
                edit: Control::Widget(|ui, cfg, _| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Minimum time (ms)");
                        ui.add(egui::DragValue::new(&mut cfg.history_settings.milliseconds).range(0..=3_600_000));
                        ui.label("Maximum to show");
                        ui.add(egui::DragValue::new(&mut cfg.history_settings.shown).range(1..=100));
                        ui.label("Maximum to save");
                        ui.add(egui::DragValue::new(&mut cfg.history_settings.stored).range(1..=200));
                    });
                    None
                }),
            },
            check("Show icons", "historycfg.foldertabs.icons", |c| {
                &mut c.history_settings.icons
            }),
            Field {
                title: "History font",
                tags: "шрифт",
                edit: Control::Widget(|ui, cfg, _| {
                    ui.label("History font");
                    let font = &mut cfg.history_settings.font;
                    egui::ComboBox::from_id_salt("directory-history-font")
                        .selected_text(match font.as_str() {
                            "" | "0" => "File list",
                            "1" => "Main menu",
                            name => name,
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(font, "0".into(), "File list");
                            ui.selectable_value(font, "1".into(), "Main menu");
                            ui.separator();
                            for name in fonts::installed_families() {
                                if ui.selectable_label(font == name, name).clicked() {
                                    font.clone_from(name);
                                }
                            }
                        });
                    None
                }),
            },
            immediate("Save history now", Action::SaveHistory),
            immediate("Clear saved history", Action::ClearHistory),
            check(
                "Show in directory history",
                "historycfg.foldertabs.showfrequent frequent",
                |c| &mut c.history_settings.show_frequent,
            ),
            check(
                "Save frequently used folders on exit",
                "historycfg.foldertabs.savefrequent frequent",
                |c| &mut c.history_settings.save_frequent,
            ),
            check(
                "Show the most used folder last",
                "historycfg.foldertabs.mostusedlast frequent",
                |c| &mut c.history_settings.most_used_last,
            ),
            Field {
                title: "Frequent folder limits",
                tags: "maximum show save",
                edit: Control::Widget(|ui, cfg, _| {
                    ui.label("Frequent folders");
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Maximum to show");
                        ui.add(egui::DragValue::new(&mut cfg.history_settings.frequent_shown).range(1..=200));
                        ui.label("Maximum to save");
                        ui.add(egui::DragValue::new(&mut cfg.history_settings.frequent_stored).range(1..=10_000));
                    });
                    None
                }),
            },
            immediate("Save frequent folders now", Action::SaveFrequent),
            immediate("Clear frequent folders", Action::ClearFrequent),
        ],
    },
];
pub(crate) static SETTINGS: LazyLock<Vec<Entry<Setting>>> = LazyLock::new(|| {
    PAGES
        .iter()
        .enumerate()
        .flat_map(|(page, p)| {
            p.fields.iter().enumerate().map(move |(row, f)| {
                let id = Setting { page, row };
                Entry::new(
                    id,
                    f.title.into(),
                    &format!("{} {} {}", p.group, p.name, f.tags),
                    f.tags
                        .split_whitespace()
                        .next()
                        .filter(|s| s.chars().any(|c| c.is_ascii_uppercase()))
                        .unwrap_or(""),
                )
            })
        })
        .collect()
});
