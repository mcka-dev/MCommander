use crate::config::ViewMode;
use crate::ini::Ini;
use crate::panel::Tab;
use crate::vfs::{Location, SortColumn, SortSpec};
use std::io;
use std::path::Path;

pub const ACTIVE: &str = "activetabs";
pub const INACTIVE: &str = "inactivetabs";

pub(crate) struct TabSettings {
    pub path: String,
    pub caption: Option<String>,
    pub sort: SortSpec,
    pub view: ViewMode,
    pub locked: bool,
    pub root: Option<String>,
    pub sort_keys: Vec<SortSpec>,
}

pub(crate) fn read(ini: &Ini, section: &str) -> (Vec<TabSettings>, usize) {
    let active = ini.get_i64(section, "activetab").unwrap_or(0).max(0) as usize;
    let Some(entries) = ini.section(section) else { return (Vec::new(), 0); };
    let mut index = 0usize;
    let tabs = entries.indexed("", "_path").into_iter().filter_map(|(i, _, value)| {
        let path = value.trim().to_owned();
        if path.is_empty() { return None; }
        let options: Vec<_> = ini.get_or(section, &format!("{i}_options"), "").split('|').collect();
        let view = if options.first() == Some(&"0") { ViewMode::Brief } else { ViewMode::Full };
        let sort = SortSpec {
            column: SortColumn::from_index(options.get(1).and_then(|v| v.parse().ok()).unwrap_or(0)),
            reverse: options.get(2) == Some(&"1"),
        };
        let caption = ini.get(section, &format!("{i}_name")).map(str::to_owned);
        let locked = ini.get_bool(section, &format!("{i}_locked"), false);
        if i <= active { index += 1; }
        let root = ini.get(section, &format!("{i}_mcommander_root")).filter(|root| !root.is_empty()).map(str::to_owned);
        let sort_keys = crate::config::read_sort_keys(ini.get_or(section, &format!("{i}_mcommander_sort"), ""), sort.column);
        Some(TabSettings { path, caption, sort, view, locked, root, sort_keys })
    }).collect();
    (tabs, index.saturating_sub(1))
}

pub(crate) fn write(ini: &mut Ini, section: &str, tabs: &[Tab], active: usize) {
    let mut count = 0;
    let mut selected = 0;
    for (i, tab) in tabs.iter().enumerate() {
        let path = match &tab.loc {
            Location::Fs(path) | Location::FsAlias { path, .. } => path.to_string_lossy().into_owned(),
            Location::Archive { .. } | Location::Shell { .. } | Location::Network(_) => tab.loc.display(),
            _ => continue,
        };
        if i <= active { selected = count; }
        ini.set(section, &format!("{count}_path"), path);
        let view = u8::from(tab.view != ViewMode::Brief);
        ini.set(section, &format!("{count}_options"), format!("{view}|{}|{}|0|0|0|0", tab.sort.column.index(), u8::from(tab.sort.reverse)));
        if !tab.secondary.is_empty() {
            ini.set(section, &format!("{count}_mcommander_sort"), crate::config::write_sort_keys(&tab.secondary));
        }
        if let Some(name) = &tab.locked_name {
            ini.set(section, &format!("{count}_name"), name);
            ini.set(section, &format!("{count}_locked"), 1);
            if let Some(root) = tab.locked_root.as_ref().and_then(Location::logical_fs_path) {
                ini.set(section, &format!("{count}_mcommander_root"), root.to_string_lossy());
            }
        }
        count += 1;
    }
    if count > 0 { ini.set(section, "activetab", selected); }
}

pub(crate) fn save(ini: &Ini, path: &Path) -> io::Result<()> {
    if ini.sections.is_empty() {
        return Err(io::Error::other("There are no file-system or archive tabs to save"));
    }
    ini.save_utf16(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p2_tab_files_keep_sparse_indices_beyond_the_old_limit() {
        let ini = Ini::parse("[activetabs]\n71_path=C:\\last\n1_path=C:\\first\n270_PATH=C:\\active\n270_locked=1\nactivetab=270\n");
        let (tabs, active) = read(&ini, ACTIVE);
        assert_eq!(tabs.iter().map(|tab| tab.path.as_str()).collect::<Vec<_>>(), [r"C:\first", r"C:\last", r"C:\active"]);
        assert_eq!(active, 2);
        assert!(tabs[active].locked);
    }

    #[test]
    fn tab_file_reads_active_and_inactive_panels_and_round_trips_order() {
        let ini = Ini::parse("[activetabs]\n0_path=D:\\Archive\n0_options=1|0|0|0|0|0|0\n1_path=C:\\Папка\n1_locked=1\n1_name=Работа\nactivetab=1\n[inactivetabs]\n0_path=E:\\\n");
        let (tabs, default) = read(&ini, ACTIVE);
        assert_eq!(tabs.len(), 2);
        assert_eq!(default, 1);
        assert_eq!(tabs[1].path, r"C:\Папка");
        assert!(tabs[1].locked);
        assert_eq!(read(&ini, INACTIVE).0[0].path, r"E:\");
        let model: Vec<_> = tabs.into_iter().map(|settings| {
            let mut tab = Tab::new(Location::fs(settings.path), settings.sort, settings.view);
            tab.locked_name = settings.caption;
            tab
        }).collect();
        let mut saved = Ini::default();
        write(&mut saved, ACTIVE, &model, default);
        assert_eq!(read(&saved, ACTIVE).1, default);
        assert_eq!(saved.get(ACTIVE, "1_name"), Some("Работа"));
    }
}
