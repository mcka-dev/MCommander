//! Panel profiles and the ordered rules used to select them.

mod editor;
mod runtime;

pub(crate) use editor::Editor;
pub(crate) use runtime::{Displayed, TabMode};

use crate::config::{
    ViewMode, read_sort_keys, sort_from_ini, sort_to_ini, view_from_ini, view_to_ini,
    write_sort_keys,
};
use crate::ini::Ini;
use crate::mask::{MaskSet, wildcard};
use crate::paint_icons::Icon;
use crate::vfs::{FileEntry, Location, SortSpec};
use crate::win::{DriveInfo, DriveKind};

pub(crate) type ModeId = u32;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Colors {
    pub background: Option<u32>,
    pub alternate: Option<u32>,
    pub tab: Option<u32>,
}

pub(crate) fn color(rgb: u32) -> egui::Color32 {
    let [_, r, g, b] = rgb.to_be_bytes();
    egui::Color32::from_rgb(r, g, b)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Profile {
    pub id: ModeId,
    pub name: String,
    pub view: ViewMode,
    pub sort: SortSpec,
    pub secondary: Vec<SortSpec>,
    pub light: Colors,
    pub dark: Colors,
    pub icon: usize,
    pub prefer_icon: bool,
    pub commands: String,
}

impl Profile {
    pub fn new(id: ModeId, name: String) -> Self {
        Self {
            id,
            name,
            view: ViewMode::Full,
            sort: SortSpec::default(),
            secondary: Vec::new(),
            light: Colors::default(),
            dark: Colors::default(),
            icon: 0,
            prefer_icon: false,
            commands: String::new(),
        }
    }

    pub fn colors(&self, dark: bool) -> &Colors {
        if dark { &self.dark } else { &self.light }
    }

    pub fn icon(&self) -> Option<Icon> {
        [
            None,
            Some(Icon::Folder),
            Some(Icon::File),
            Some(Icon::Pack),
            Some(Icon::Thumbs),
            Some(Icon::Network),
        ]
        .get(self.icon)
        .copied()
        .flatten()
    }
}

const SCOPES: [&str; 12] = [
    "Any location",
    "File-system folder",
    "Local drive",
    "UNC or mapped network drive",
    "Windows Shell",
    "FTP or FTPS",
    "SFTP",
    "Archive",
    "Search results",
    "Removable drive",
    "Optical drive",
    "RAM disk",
];
const FILE_TESTS: [&str; 4] = ["All files", "No files", "At least half", "At least one"];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Condition {
    pub scope: usize,
    pub path: String,
    pub files: String,
    pub test: usize,
}

impl Condition {
    fn matches(&self, loc: &Location, entries: &crate::panel::Entries, drives: &[DriveInfo]) -> bool {
        let fs = loc.logical_fs_path();
        let drive = loc
            .drive_letter()
            .and_then(|letter| {
                drives
                    .iter()
                    .find(|drive| drive.letter.eq_ignore_ascii_case(&letter))
            })
            .map(|drive| drive.kind);
        let network = fs
            .is_some_and(|path| crate::vfs::unc_parts(&path.to_string_lossy()).is_some())
            || drive == Some(DriveKind::Network);
        let scope = match self.scope {
            0 => true,
            1 => fs.is_some(),
            2 => loc.drive_letter().is_some() && !network,
            3 => network,
            4 => matches!(loc, Location::Shell { .. } | Location::Network(_)),
            5 => loc
                .remote()
                .is_some_and(|(conn, _)| conn.params.protocol.is_ftp()),
            6 => loc
                .remote()
                .is_some_and(|(conn, _)| conn.params.protocol == crate::remote::Protocol::Sftp),
            7 => matches!(loc, Location::Archive { .. }),
            8 => matches!(loc, Location::Results { .. }),
            9 => drive == Some(DriveKind::Removable),
            10 => drive == Some(DriveKind::Cdrom),
            11 => drive == Some(DriveKind::Ram),
            _ => false,
        };
        if !scope {
            return false;
        }
        let pattern = self.path.trim();
        if !pattern.is_empty() {
            let mut path = loc.display().replace('/', "\\");
            if !path.ends_with('\\') {
                path.push('\\');
            }
            let pattern = pattern.replace('/', "\\");
            if !wildcard(&pattern, &path) && !wildcard(&pattern, path.trim_end_matches('\\')) {
                return false;
            }
        }
        if self.files.trim().is_empty() {
            return true;
        }
        let mask = MaskSet::parse(&self.files);
        let mut files = entries
            .iter()
            .filter(|entry| !entry.is_dir && !entry.is_parent);
        let matches = |entry: &FileEntry| mask.matches(&entry.name, false);
        match self.test {
            0 => {
                // Empty folders do not satisfy a rule intended for a class of files.
                files
                    .next()
                    .is_some_and(|entry| matches(entry) && files.all(matches))
            }
            1 => !files.any(matches),
            2 => {
                let (mut total, mut matching) = (0_usize, 0_usize);
                for entry in files {
                    total += 1;
                    matching += usize::from(matches(entry));
                }
                total != 0 && matching >= total.div_ceil(2)
            }
            3 => files.any(matches),
            _ => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Rule {
    pub profile: ModeId,
    /// OR between groups, AND between conditions within a group.
    pub groups: Vec<Vec<Condition>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Settings {
    pub enabled: bool,
    pub profiles: Vec<Profile>,
    pub rules: Vec<Rule>,
    pub fallback: Option<ModeId>,
}

impl Settings {
    pub fn get(&self, id: Option<ModeId>) -> Option<&Profile> {
        let id = id?;
        self.profiles.iter().find(|mode| mode.id == id)
    }

    pub fn for_location(
        &self,
        loc: &Location,
        entries: &crate::panel::Entries,
        drives: &[DriveInfo],
    ) -> Option<ModeId> {
        if !self.enabled {
            return None;
        }
        self.rules
            .iter()
            .find(|rule| {
                self.get(Some(rule.profile)).is_some()
                    && rule.groups.iter().any(|group| {
                        !group.is_empty() && group.iter().all(|c| c.matches(loc, entries, drives))
                    })
            })
            .map(|rule| rule.profile)
    }

    pub fn read(ini: &Ini, column_sets: usize) -> Self {
        let Some(section) = ini.section("MCommanderViewModes") else {
            return Self::default();
        };
        let mut settings = Self {
            enabled: ini.get_bool("MCommanderViewModes", "AutoSwitch", false),
            fallback: section
                .get("Default")
                .and_then(|text| text.parse().ok())
                .filter(|&id| id != 0),
            ..Self::default()
        };
        for (_, _, raw_id) in section.indexed("Mode", "") {
            let Ok(id) = raw_id.parse::<ModeId>() else {
                continue;
            };
            if id == 0 || settings.get(Some(id)).is_some() {
                continue;
            }
            let Some(mode) = ini.section(&format!("MCommanderViewMode:{id}")) else {
                continue;
            };
            let mut profile = Profile::new(id, mode.get("Name").unwrap_or("View mode").to_owned());
            profile.view = mode
                .get("Columns")
                .and_then(|text| view_from_ini(text, column_sets))
                .unwrap_or(ViewMode::Full);
            profile.sort = mode.get("Sort").map(sort_from_ini).unwrap_or_default();
            profile.secondary =
                read_sort_keys(mode.get("Secondary").unwrap_or(""), profile.sort.column);
            profile.icon = mode
                .get("Icon")
                .and_then(|text| text.parse().ok())
                .filter(|&index| index < 6)
                .unwrap_or(0);
            profile.prefer_icon = mode.get("PreferIcon") == Some("1");
            profile.commands = mode.get("Commands").unwrap_or("").to_owned();
            let colors = |prefix| {
                let value = |key| {
                    mode.get(&format!("{prefix}{key}"))
                        .and_then(|rgb| u32::from_str_radix(rgb, 16).ok())
                        .filter(|&rgb| rgb <= 0xffffff)
                };
                Colors {
                    background: value("Background"),
                    alternate: value("Alternate"),
                    tab: value("Tab"),
                }
            };
            profile.light = colors("Light");
            profile.dark = colors("Dark");
            settings.profiles.push(profile);
        }
        for (index, _, profile) in section.indexed("Rule", "") {
            let Ok(profile) = profile.parse() else {
                continue;
            };
            if settings.get(Some(profile)).is_none() {
                continue;
            }
            let Some(rule) = ini.section(&format!("MCommanderViewRule:{index}")) else {
                continue;
            };
            let mut groups = Vec::new();
            for (group_index, _, count) in rule.indexed("Group", "") {
                let count = count.parse::<usize>().unwrap_or(0).min(100);
                let clauses = (0..count)
                    .map(|index| {
                        let prefix = format!("{group_index}.{index}.");
                        let scope = rule
                            .get(&format!("{prefix}Scope"))?
                            .parse()
                            .ok()
                            .filter(|&n| n < SCOPES.len())?;
                        let test = rule
                            .get(&format!("{prefix}Test"))?
                            .parse()
                            .ok()
                            .filter(|&n| n < FILE_TESTS.len())?;
                        Some(Condition {
                            scope,
                            test,
                            path: rule.get(&format!("{prefix}Path")).unwrap_or("").into(),
                            files: rule.get(&format!("{prefix}Files")).unwrap_or("").into(),
                        })
                    })
                    .collect::<Option<Vec<_>>>();
                if let Some(clauses) = clauses.filter(|clauses| !clauses.is_empty()) {
                    groups.push(clauses);
                }
            }
            if !groups.is_empty() {
                settings.rules.push(Rule { profile, groups });
            }
        }
        settings
    }

    pub fn write(&self, ini: &mut Ini) {
        const SETTINGS: &str = "MCommanderViewModes";
        const PREFIXES: [&str; 2] = ["MCommanderViewMode:", "MCommanderViewRule:"];
        ini.sections.retain(|section| {
            !section.name.eq_ignore_ascii_case(SETTINGS)
                && !PREFIXES.iter().any(|prefix| {
                    section
                        .name
                        .get(..prefix.len())
                        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
                })
        });
        if self.profiles.is_empty() && !self.enabled {
            return;
        }
        ini.set(SETTINGS, "AutoSwitch", self.enabled as u8);
        ini.set(SETTINGS, "Default", self.fallback.unwrap_or(0));
        for (index, profile) in self.profiles.iter().enumerate() {
            ini.set(SETTINGS, &format!("Mode{index}"), profile.id);
            let name = format!("MCommanderViewMode:{}", profile.id);
            ini.set(&name, "Name", &profile.name);
            ini.set(&name, "Columns", view_to_ini(profile.view));
            ini.set(&name, "Sort", sort_to_ini(profile.sort));
            ini.set(&name, "Secondary", write_sort_keys(&profile.secondary));
            ini.set(&name, "Icon", profile.icon);
            ini.set(&name, "PreferIcon", profile.prefer_icon as u8);
            ini.set(&name, "Commands", &profile.commands);
            for (prefix, colors) in [("Light", &profile.light), ("Dark", &profile.dark)] {
                for (key, value) in [
                    ("Background", colors.background),
                    ("Alternate", colors.alternate),
                    ("Tab", colors.tab),
                ] {
                    if let Some(rgb) = value {
                        ini.set(&name, &format!("{prefix}{key}"), format!("{rgb:06X}"));
                    }
                }
            }
        }
        for (index, rule) in self.rules.iter().enumerate() {
            ini.set(SETTINGS, &format!("Rule{index}"), rule.profile);
            let name = format!("MCommanderViewRule:{index}");
            for (group_index, group) in rule.groups.iter().enumerate() {
                ini.set(&name, &format!("Group{group_index}"), group.len());
                for (index, value) in group.iter().enumerate() {
                    let prefix = format!("{group_index}.{index}.");
                    ini.set(&name, &format!("{prefix}Scope"), value.scope);
                    ini.set(&name, &format!("{prefix}Test"), value.test);
                    ini.set(&name, &format!("{prefix}Path"), &value.path);
                    ini.set(&name, &format!("{prefix}Files"), &value.files);
                }
            }
        }
    }
}
