use crate::{ini::Ini, search::{EntryFilter, Preset}, vfs::FileEntry};
use egui::{Color32, Ui};
use std::sync::{Arc, atomic::AtomicBool};

const MAX_RULES: usize = 100;

#[derive(Clone, Debug)]
pub(crate) struct Rule {
    spec: String,
    colors: [Color32; 2],
    filter: Option<Arc<EntryFilter>>,
}

impl Rule {
    fn new(spec: String, colors: [Color32; 2], presets: &[Preset], plugins: &[crate::plugins::Plugin]) -> Self {
        let mut rule = Self { spec, colors, filter: None };
        rule.bind(presets, plugins);
        rule
    }

    fn bind(&mut self, presets: &[Preset], plugins: &[crate::plugins::Plugin]) {
        self.filter = (!self.spec.trim().is_empty()).then(|| EntryFilter::parse(&self.spec, presets, plugins).ok())
            .flatten().map(Arc::new);
    }
}

pub(crate) fn refresh(rules: &mut [Rule], presets: &[Preset], plugins: &[crate::plugins::Plugin]) {
    for rule in rules { rule.bind(presets, plugins); }
}

fn luminance(color: Color32) -> f32 {
    static LINEAR: std::sync::OnceLock<[f32; 256]> = std::sync::OnceLock::new();
    let channels = LINEAR.get_or_init(|| std::array::from_fn(|i| {
        let v = i as f32 / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    }));
    0.2126 * channels[color.r() as usize] + 0.7152 * channels[color.g() as usize]
        + 0.0722 * channels[color.b() as usize]
}

fn contrast(a: Color32, b: Color32) -> f32 {
    let a = luminance(a) + 0.05;
    let b = luminance(b) + 0.05;
    a.max(b) / a.min(b)
}

pub(crate) fn readable(color: Color32, background: Color32, fallback: Color32) -> Color32 {
    if contrast(color, background) >= 4.5 { color }
    else if contrast(fallback, background) >= 4.5 { fallback }
    else if contrast(Color32::WHITE, background) > contrast(Color32::BLACK, background) { Color32::WHITE }
    else { Color32::BLACK }
}

pub(crate) fn color(rules: &[Rule], dark: bool, mut matches: impl FnMut(&Arc<EntryFilter>) -> bool) -> Option<Color32> {
    rules.iter().find(|rule| rule.filter.as_ref().is_some_and(&mut matches)).map(|rule| rule.colors[usize::from(dark)])
}

type Job = (Arc<EntryFilter>, std::path::PathBuf, Arc<std::sync::OnceLock<bool>>, egui::Context);

#[derive(Default)]
pub(crate) struct ContentCache {
    worker: Option<std::sync::mpsc::SyncSender<Job>>,
    results: std::collections::HashMap<std::path::PathBuf, Vec<Cached>>,
}

struct Cached {
    filter: Arc<EntryFilter>,
    modified: Option<std::time::SystemTime>,
    size: u64,
    result: Arc<std::sync::OnceLock<bool>>,
}

impl ContentCache {
    pub fn matches(&mut self, filter: &Arc<EntryFilter>, entry: &FileEntry, path: impl FnOnce() -> Option<std::path::PathBuf>,
        ctx: &egui::Context) -> bool {
        if entry.is_parent || !filter.matches_values(&entry.name, entry.is_dir, entry.size, entry.attrs, entry.modified) {
            return false;
        }
        if !filter.reads_contents() { return true; }
        if (entry.is_dir && !filter.requires_path()) || entry.attrs & 0x400 != 0 { return false; }
        let Some(path) = path() else { return false };
        if let Some(hit) = self.results.get(&path).and_then(|list| list.iter().find(|v|
            Arc::ptr_eq(&v.filter, filter) && v.size == entry.size && v.modified == entry.modified))
        {
            return hit.result.get().copied().unwrap_or(false);
        }
        let worker = self.worker.get_or_insert_with(|| {
            let (send, receive) = std::sync::mpsc::sync_channel::<Job>(64);
            std::thread::spawn(move || {
                let mut last_filter: std::sync::Weak<EntryFilter> = Default::default();
                let mut content = None;
                while let Ok((filter, path, result, ctx)) = receive.recv() {
                    if Arc::strong_count(&result) == 1 { continue; }
                    if !last_filter.ptr_eq(&Arc::downgrade(&filter)) {
                        content = filter.content_matcher().ok();
                        last_filter = Arc::downgrade(&filter);
                    }
                    let matched = content.as_ref().is_some_and(|content| path.symlink_metadata().is_ok_and(|meta|
                        filter.matches_path_with(&path, &meta, &AtomicBool::new(false), Some(content)).unwrap_or(false)
                    ));
                    let _ = result.set(matched);
                    ctx.request_repaint();
                }
            });
            send
        });
        let result = Arc::new(std::sync::OnceLock::new());
        if worker.try_send((filter.clone(), path.clone(), result.clone(), ctx.clone())).is_ok() {
            if self.results.len() >= 4096 { self.results.clear(); }
            let list = self.results.entry(path).or_default();
            list.retain(|v| !Arc::ptr_eq(&v.filter, filter) && Arc::strong_count(&v.filter) > 1);
            list.push(Cached { filter: filter.clone(), modified: entry.modified, size: entry.size, result });
        }
        false
    }
}

fn from_colorref(value: &str) -> Option<Color32> {
    let bits = value.trim().parse::<u32>().ok()?.to_le_bytes();
    (bits[3] == 0).then(|| Color32::from_rgb(bits[0], bits[1], bits[2]))
}

fn to_colorref(color: Color32) -> u32 {
    u32::from_le_bytes([color.r(), color.g(), color.b(), 0])
}

pub(crate) fn read(ini: &Ini, presets: &[Preset], plugins: &[crate::plugins::Plugin]) -> Vec<Rule> {
    (0..MAX_RULES).map_while(|i| {
        let section = format!("FileColor{i}");
        let spec = ini.get(&section, "Filter")?.to_owned();
        let light = ini.get(&section, "Light").and_then(from_colorref).unwrap_or(Color32::BLACK);
        let dark = ini.get(&section, "Dark").and_then(from_colorref).unwrap_or(Color32::WHITE);
        Some(Rule::new(spec, [light, dark], presets, plugins))
    }).collect()
}

pub(crate) fn write(ini: &mut Ini, rules: &[Rule]) {
    for (i, rule) in rules.iter().enumerate() {
        let section = format!("FileColor{i}");
        ini.set(&section, "Filter", &rule.spec);
        ini.set(&section, "Light", to_colorref(rule.colors[0]));
        ini.set(&section, "Dark", to_colorref(rule.colors[1]));
    }
}

pub(crate) fn import_tc(ini: &Ini, presets: &[Preset], plugins: &[crate::plugins::Plugin], mut note: impl FnMut(&str, &str, &str)) -> Vec<Rule> {
    if ini.get("Configuration", "ColorFilters").is_some() {
        note("Configuration", "ColorFilters", "Read color filter switch");
    }
    (1..=MAX_RULES).filter_map(|index| {
        let key = format!("ColorFilter{index}");
        let filter = ini.get("Colors", &key)?;
        let light_key = format!("{key}Color");
        let dark_key = format!("{key}ColorDark");
        let light = ini.get("Colors", &light_key).and_then(from_colorref)?;
        let dark = ini.get("Colors", &dark_key).and_then(|value| {
            let (dark, original) = value.split_once(',')?;
            (from_colorref(original)? == light).then(|| from_colorref(dark)).flatten()
        });
        if ini.get("Colors", &dark_key).is_some() {
            note("Colors", &dark_key, if dark.is_some() { "Used dark color" } else { "Generated fallback dark color" });
        }
        let dark = dark.unwrap_or_else(|| {
            let rgb = [light.r(), light.g(), light.b()].map(|channel| channel / 2 + 127);
            Color32::from_rgb(rgb[0], rgb[1], rgb[2])
        });
        let rule = Rule::new(filter.into(), [light, dark], presets, plugins);
        note("Colors", &key, if rule.filter.is_some() { "Used file type rule" } else { "Stored rule without an applicable filter" });
        note("Colors", &light_key, "Used light color");
        Some(rule)
    }).collect()
}

pub(crate) fn draw(ui: &mut Ui, rules: &mut Vec<Rule>, presets: &[Preset], plugins: &[crate::plugins::Plugin]) {
    let mut action = None;
    for (i, rule) in rules.iter_mut().enumerate() {
        ui.push_id(i, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.add(crate::text_edit::field(&mut rule.spec, 220.0).hint_text("Mask or >saved search")).changed() {
                    rule.bind(presets, plugins);
                }
                egui::ComboBox::from_id_salt("saved-color-search").selected_text("Saved searches").show_ui(ui, |ui| {
                    for preset in presets {
                        if ui.selectable_label(rule.spec.strip_prefix('>') == Some(&preset.name), &preset.name).clicked() {
                            rule.spec = format!(">{}", preset.name);
                            rule.bind(presets, plugins);
                        }
                    }
                });
                for (color, label) in rule.colors.iter_mut().zip(["Light", "Dark"]) {
                    ui.label(label);
                    let mut rgb = [color.r(), color.g(), color.b()];
                    if ui.color_edit_button_srgb(&mut rgb).changed() {
                        *color = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
                    }
                }
                if ui.add_enabled(i > 0, egui::Button::new("Up")).clicked() { action = Some((i, true)); }
                if ui.button("Remove").clicked() { action = Some((i, false)); }
            });
            if !rule.spec.is_empty() && rule.filter.is_none() {
                ui.label("Use a mask or a valid saved search.");
            }
        });
    }
    if let Some((i, up)) = action {
        if up { rules.swap(i - 1, i); } else { rules.remove(i); }
    }
    if ui.add_enabled(rules.len() < MAX_RULES, egui::Button::new("Add color rule")).clicked() {
        rules.push(Rule::new(String::new(), [Color32::DARK_BLUE, Color32::LIGHT_BLUE], presets, plugins));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_content_colors_and_icons_refresh_after_a_size_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("файл.txt");
        let presets = [Preset { name: "text".into(), start: None, criteria: crate::search::Criteria {
            pattern: "*.txt".into(), use_text: true, text: "hello".into(), ..Default::default()
        }}];
        let rules = [Rule::new(">text".into(), [Color32::RED;2], &presets, &[])];
        let mut icons = [crate::associations::Rule::default()];
        icons[0].mask = ">text".into();
        icons[0].icon = "hello.ico".into();
        crate::associations::refresh_presets(&mut icons, &presets, &[]);
        let mut entry = FileEntry::parent_entry(None, 0);
        entry.name = "файл.txt".into();
        entry.is_parent = false;
        entry.is_dir = false;
        let mut cache = ContentCache::default();
        let ctx = egui::Context::default();
        for (text, expected) in [("hello", true), ("other text", false)] {
            std::fs::write(&path, text).unwrap();
            entry.size = text.len() as u64;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            loop {
                let mut check = |filter: &Arc<EntryFilter>| cache.matches(filter, &entry, || Some(path.clone()), &ctx);
                let result = (color(&rules, false, &mut check), crate::associations::icon(&icons, &entry, check));
                if cache.results[&path].len() == 2 && cache.results[&path].iter().all(|v| v.result.get().is_some())
                    && result == (expected.then_some(Color32::RED), expected.then_some("hello.ico")) { break; }
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }

    #[test]
    fn p2_custom_colors_remain_readable_in_both_themes_and_on_cursor() {
        for palette in [crate::theme::Palette::light(), crate::theme::Palette::dark()] {
            for background in [palette.cursor_fill, palette.list_bg] {
                assert!(contrast(readable(background, background, palette.text), background) >= 4.5);
            }
        }
        let first = Rule::new("*.txt".into(), [Color32::DARK_BLUE; 2], &[], &[]);
        let second = Rule::new("*.*".into(), [Color32::BLACK; 2], &[], &[]);
        assert_eq!(color(&[first, second], false, |_| true), Some(Color32::DARK_BLUE));
    }

    #[test]
    fn imported_color_rule_uses_saved_search_and_retains_independent_theme_colors() {
        let ini = Ini::parse("[Colors]\nColorFilter1=>Big logs\nColorFilter1Color=255\nColorFilter1ColorDark=65280,255\n");
        let mut criteria = crate::search::Criteria { pattern: "*.log".into(), ..Default::default() };
        criteria.advanced.min_size = "512".into();
        let presets = [Preset { name: "Big logs".into(), criteria, start: None }];
        let mut recognized = Vec::new();
        let source = import_tc(&ini, &presets, &[], |_, key, _| recognized.push(key.to_owned()));
        assert_eq!(recognized, ["ColorFilter1ColorDark", "ColorFilter1", "ColorFilter1Color"]);
        let mut saved = Ini::default();
        write(&mut saved, &source);
        let rules = read(&saved, &presets, &[]);
        let mut entry = FileEntry::parent_entry(None, 0);
        entry.is_parent = false;
        entry.is_dir = false;
        entry.name = "report.log".into();
        let color = |rules: &[Rule], entry: &FileEntry, dark| super::color(rules, dark, |f| f.matches(entry, None, &AtomicBool::new(false), None).unwrap());
        entry.size = 1024;
        assert_eq!(color(&rules, &entry, false), Some(Color32::RED));
        assert_eq!(color(&rules, &entry, true), Some(Color32::GREEN));
        entry.size = 100;
        assert_eq!(color(&rules, &entry, true), None);
    }
}
