use super::{ModeId, Profile, Settings};
use crate::app::App;
use crate::config::ViewMode;
use crate::panel::{Side, Tab};
use crate::vfs::{Location, SortSpec};
use egui::Context;

#[derive(Clone, Debug)]
pub(crate) struct Layout {
    pub sort: SortSpec,
    pub view: ViewMode,
    pub secondary: Vec<SortSpec>,
}

#[derive(Default)]
pub(crate) struct TabMode {
    pub manual: Option<ModeId>,
    pub current: Option<ModeId>,
    pub baseline: Option<Layout>,
    pub location: Option<Location>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Displayed {
    tab: u64,
    mode: Option<ModeId>,
}

impl Tab {
    pub(crate) fn saved_layout(&self) -> (SortSpec, ViewMode, &[SortSpec]) {
        self.mode.baseline.as_ref().map_or(
            (self.sort, self.view, self.secondary.as_slice()),
            |original| (original.sort, original.view, original.secondary.as_slice()),
        )
    }

    fn apply_profile(&mut self, profile: Option<&Profile>) {
        if let Some(profile) = profile {
            self.mode.baseline.get_or_insert_with(|| Layout {
                view: self.view,
                sort: self.sort,
                secondary: self.secondary.clone(),
            });
            self.view = profile.view;
            self.sort = profile.sort;
            self.secondary.clone_from(&profile.secondary);
        } else if let Some(layout) = self.mode.baseline.take() {
            self.view = layout.view;
            self.sort = layout.sort;
            self.secondary = layout.secondary;
        }
        self.mode.current = profile.map(|profile| profile.id);
        self.resort();
        self.follow_cursor = true;
    }
}

impl App {
    pub(crate) fn view_profile(&self, tab: &Tab) -> Option<&Profile> {
        self.cfg.view_modes.get(tab.mode.current)
    }

    pub(crate) fn replace_view_modes(&mut self, settings: Settings) {
        self.cfg.view_modes = settings;
        for panel in &mut self.panels {
            for tab in &mut panel.tabs {
                if self.cfg.view_modes.get(tab.mode.manual).is_none() {
                    tab.mode.manual = None;
                }
                if tab.mode.current.is_some() {
                    tab.apply_profile(None);
                }
                tab.mode.location = None;
            }
        }
        self.save_config();
    }

    pub(crate) fn set_named_view(&mut self, side: Side, id: Option<ModeId>) {
        let panel = &mut self.panels[side.index()];
        let tab = panel.tab_mut();
        let profile = self.cfg.view_modes.get(id);
        if id.is_some() && profile.is_none() {
            return;
        }
        tab.mode.manual = id;
        tab.mode.location = Some(tab.loc.clone());
        tab.apply_profile(profile);
    }

    pub(crate) fn update_view_modes(&mut self, ctx: &Context) {
        if self.cfg.view_modes.profiles.is_empty() {
            self.displayed_modes = [None; 2];
            return;
        }
        let mut actions = Vec::new();
        for side in [Side::Left, Side::Right] {
            let panel = &mut self.panels[side.index()];
            let tab = panel.tab_mut();
            let location_changed =
                tab.loading.is_none() && tab.mode.location.as_ref() != Some(&tab.loc);
            if location_changed {
                let modes = &self.cfg.view_modes;
                let target = modes
                    .for_location(&tab.loc, &tab.entries, &self.drives)
                    .or(tab.mode.manual)
                    .or_else(|| if modes.enabled { modes.fallback } else { None });
                let profile = modes.get(target);
                if profile.map(|mode| mode.id) != tab.mode.current {
                    tab.apply_profile(profile);
                }
                tab.mode.location = Some(tab.loc.clone());
            }
            let display = Displayed {
                tab: tab.id,
                mode: tab.mode.current,
            };
            let previous = self.displayed_modes[side.index()].replace(display);
            let tab_switch = previous.is_some_and(|previous| previous.tab != display.tab);
            let mode_changed = previous.and_then(|previous| previous.mode) != display.mode;
            if mode_changed
                && let Some(previous) = previous
                && let Some(profile) = self.cfg.view_modes.get(previous.mode)
            {
                actions.extend(
                    autorun(&profile.commands, true, tab_switch, false)
                        .map(|cmd| (side, cmd.to_owned())),
                );
            }
            if (mode_changed || location_changed && !tab_switch)
                && let Some(profile) = self.cfg.view_modes.get(display.mode)
            {
                actions.extend(
                    autorun(&profile.commands, false, tab_switch, !mode_changed)
                        .map(|cmd| (side, cmd.to_owned())),
                );
            }
        }
        for (side, command) in actions {
            let previous = self.active;
            self.active = side;
            if let Some(internal) = crate::commands::tc_command(&command) {
                self.exec(ctx, internal.cmd.clone());
            } else if command
                .get(..3)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("em_"))
            {
                self.run_button(
                    ctx,
                    crate::buttonbar::BarButton::command(&command),
                    Vec::new(),
                );
            }
            self.active = previous;
        }
    }
}

fn autorun(
    definition: &str,
    exiting: bool,
    tab_switch: bool,
    repeat_only: bool,
) -> impl Iterator<Item = &str> {
    let (enter, exit) = definition.split_once('|').unwrap_or((definition, ""));
    let commands = if exiting { exit } else { enter };
    commands.split(',').filter_map(move |command| {
        let command = command.trim();
        let prefix = command.trim_start_matches(['-', '*']);
        let markers = &command[..command.len() - prefix.len()];
        if prefix.is_empty()
            || (tab_switch && markers.contains('-'))
            || (repeat_only && !markers.contains('*'))
        {
            None
        } else {
            Some(prefix.trim())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autorun_selects_commands_for_each_transition() {
        let script = "cm_First,*cm_Repeat,-cm_Folder,*-em_Both | cm_Leave,-em_LeaveFolder";
        assert_eq!(
            autorun(script, false, false, false).collect::<Vec<_>>(),
            ["cm_First", "cm_Repeat", "cm_Folder", "em_Both"]
        );
        assert_eq!(
            autorun(script, false, false, true).collect::<Vec<_>>(),
            ["cm_Repeat", "em_Both"]
        );
        assert_eq!(
            autorun(script, false, true, false).collect::<Vec<_>>(),
            ["cm_First", "cm_Repeat"]
        );
        assert_eq!(
            autorun(script, true, true, false).collect::<Vec<_>>(),
            ["cm_Leave"]
        );
        assert_eq!(
            autorun(script, true, false, false).collect::<Vec<_>>(),
            ["cm_Leave", "em_LeaveFolder"]
        );
    }
}
