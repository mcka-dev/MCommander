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
    fn new(spec: String, colors: [Color32; 2], presets: &[Preset]) -> Self {
        let mut rule = Self { spec, colors, filter: None };
        rule.bind(presets);
        rule
    }

    fn bind(&mut self, presets: &[Preset]) {
        self.filter = (!self.spec.trim().is_empty()).then(|| EntryFilter::parse(&self.spec, presets).ok())
            .flatten().filter(|filter| !filter.reads_contents()).map(Arc::new);
    }
}

pub(crate) fn refresh(rules: &mut [Rule], presets: &[Preset]) {
    for rule in rules { rule.bind(presets); }
}

pub(crate) fn color(rules: &[Rule], entry: &FileEntry, dark: bool) -> Option<Color32> {
    rules.iter().find(|rule| rule.filter.as_ref().is_some_and(|filter| {
        filter.matches(entry, None, &AtomicBool::new(false)).unwrap_or(false)
    })).map(|rule| rule.colors[usize::from(dark)])
}

fn from_colorref(value: &str) -> Option<Color32> {
    let bits = value.trim().parse::<u32>().ok()?.to_le_bytes();
    (bits[3] == 0).then(|| Color32::from_rgb(bits[0], bits[1], bits[2]))
}

fn to_colorref(color: Color32) -> u32 {
    u32::from_le_bytes([color.r(), color.g(), color.b(), 0])
}

pub(crate) fn read(ini: &Ini, presets: &[Preset]) -> Vec<Rule> {
    (0..MAX_RULES).map_while(|i| {
        let section = format!("FileColor{i}");
        let spec = ini.get(&section, "Filter")?.to_owned();
        let light = ini.get(&section, "Light").and_then(from_colorref).unwrap_or(Color32::BLACK);
        let dark = ini.get(&section, "Dark").and_then(from_colorref).unwrap_or(Color32::WHITE);
        Some(Rule::new(spec, [light, dark], presets))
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

pub(crate) fn import_tc(ini: &Ini, presets: &[Preset], mut note: impl FnMut(&str, &str, &str)) -> Vec<Rule> {
    if ini.get("Configuration", "ColorFilters").is_some() {
        note("Configuration", "ColorFilters", "Read color filter switch");
    }
    if !ini.get_bool("Configuration", "ColorFilters", true) { return Vec::new(); }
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
        let rule = Rule::new(filter.into(), [light, dark], presets);
        note("Colors", &key, if rule.filter.is_some() { "Used file type rule" } else { "Stored rule without an applicable filter" });
        note("Colors", &light_key, "Used light color");
        Some(rule)
    }).collect()
}

pub(crate) fn draw(ui: &mut Ui, rules: &mut Vec<Rule>, presets: &[Preset]) {
    let mut action = None;
    for (i, rule) in rules.iter_mut().enumerate() {
        ui.push_id(i, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.add(crate::text_edit::field(&mut rule.spec, 220.0).hint_text("Mask or >saved search")).changed() {
                    rule.bind(presets);
                }
                egui::ComboBox::from_id_salt("saved-color-search").selected_text("Saved searches").show_ui(ui, |ui| {
                    for preset in presets {
                        if ui.selectable_label(rule.spec.strip_prefix('>') == Some(&preset.name), &preset.name).clicked() {
                            rule.spec = format!(">{}", preset.name);
                            rule.bind(presets);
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
                ui.label("Use a mask or a saved search based on names or file properties.");
            }
        });
    }
    if let Some((i, up)) = action {
        if up { rules.swap(i - 1, i); } else { rules.remove(i); }
    }
    if ui.add_enabled(rules.len() < MAX_RULES, egui::Button::new("Add color rule")).clicked() {
        rules.push(Rule::new(String::new(), [Color32::DARK_BLUE, Color32::LIGHT_BLUE], presets));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imported_color_rule_uses_saved_search_and_retains_independent_theme_colors() {
        let ini = Ini::parse("[Colors]\nColorFilter1=>Big logs\nColorFilter1Color=255\nColorFilter1ColorDark=65280,255\n");
        let mut criteria = crate::search::Criteria { pattern: "*.log".into(), ..Default::default() };
        criteria.advanced.min_size = "512".into();
        let presets = [Preset { name: "Big logs".into(), criteria, start: None }];
        let mut recognized = Vec::new();
        let source = import_tc(&ini, &presets, |_, key, _| recognized.push(key.to_owned()));
        assert_eq!(recognized, ["ColorFilter1ColorDark", "ColorFilter1", "ColorFilter1Color"]);
        let mut saved = Ini::default();
        write(&mut saved, &source);
        let rules = read(&saved, &presets);
        let mut entry = FileEntry::parent_entry(None, 0);
        entry.is_parent = false;
        entry.is_dir = false;
        entry.name = "report.log".into();
        entry.size = 1024;
        assert_eq!(color(&rules, &entry, false), Some(Color32::RED));
        assert_eq!(color(&rules, &entry, true), Some(Color32::GREEN));
        entry.size = 100;
        assert_eq!(color(&rules, &entry, true), None);
    }
}
