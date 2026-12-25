use crate::{format, ini::Ini};
use std::time::SystemTime;

const SIZE_LABELS: [&str; 10] = [
    "Bytes", "Kilobytes", "Automatic (k/M/G)", "Automatic (1 decimal, k/M/G)",
    "Automatic (k/M)", "Automatic (1 decimal, k/M)", "Automatic (k/M/G/T)",
    "Automatic (1 decimal, k/M/G/T)", "Automatic (2 decimals, k/M/G)",
    "Automatic (2 decimals, k/M/G/T)",
];

#[derive(Clone, Debug)]
pub(crate) struct Settings {
    pub separate_extension: bool,
    pub size_style: usize,
    pub footer_style: usize,
    pub decimal_units: bool,
    pub date_order: usize,
    pub full_year: bool,
    pub am_pm: bool,
    pub seconds: bool,
    pub show_directory_count: bool,
    pub separators: [char; 4],
}

impl Default for Settings {
    fn default() -> Self {
        Self { separate_extension: false, size_style: 0, footer_style: 1, decimal_units: false,
            date_order: 2, full_year: true, am_pm: false, seconds: false,
            show_directory_count: true, separators: ['-', ':', ' ', '.'] }
    }
}

impl Settings {
    pub fn apply(&mut self, ini: &Ini) {
        let section = "Configuration";
        self.separate_extension = ini.get_bool(section, "Aligned extension", self.separate_extension);
        self.decimal_units = ini.get_bool(section, "SizeStyle1000", self.decimal_units);
        self.full_year = ini.get_bool(section, "ShowCentury", self.full_year);
        self.am_pm = ini.get_bool(section, "ShowAMPM", self.am_pm);
        self.seconds = ini.get_i64(section, "CustomTimeFormat").map_or(self.seconds, |value| value & 1 != 0);
        self.show_directory_count = ini.get_bool(section, "MCommanderShowDirectoryCount", self.show_directory_count);
        if let Some(value) = ini.get_i64(section, "SizeStyle").filter(|value| (0..10).contains(value)) {
            self.size_style = value as usize;
        }
        if let Some(value) = ini.get_i64(section, "SizeFooter").filter(|value| (0..10).contains(value)) {
            self.footer_style = value as usize;
        }
        if let Some(value) = ini.get_i64(section, "CustomDateFormat").filter(|value| (0..3).contains(value)) {
            self.date_order = value as usize;
        }
        if let Some(value) = ini.get(section, "CustomSeparators") {
            let defaults = Self::default().separators;
            for ((separator, default), ch) in self.separators.iter_mut().zip(defaults).zip(value.chars()) {
                *separator = if ch == '0' || ch.is_control() { default } else { ch };
            }
        }
    }

    pub fn write(&self, ini: &mut Ini) {
        let section = "Configuration";
        for (key, value) in [
            ("Aligned extension", self.separate_extension as usize), ("SizeStyle1000", self.decimal_units as usize),
            ("ShowCentury", self.full_year as usize), ("ShowAMPM", self.am_pm as usize),
            ("CustomTimeFormat", self.seconds as usize), ("MCommanderShowDirectoryCount", self.show_directory_count as usize),
            ("SizeStyle", self.size_style), ("SizeFooter", self.footer_style), ("CustomDateFormat", self.date_order),
        ] {
            ini.set(section, key, value);
        }
        ini.set(section, "CustomSeparators", self.separators.into_iter().collect::<String>());
    }

    pub fn size(&self, bytes: u64, footer: bool) -> String {
        let style = if footer { self.footer_style } else { self.size_style };
        let base = if self.decimal_units { 1000 } else { 1024 };
        let group = |value| {
            let text = format::thousands(value);
            if self.separators[2] == ' ' { text } else { text.replace(' ', &self.separators[2].to_string()) }
        };
        if style == 0 { return group(bytes); }
        if style == 1 { return format!("{} k", group(bytes / base)); }
        let max_unit = match style { 4 | 5 => 2, 6 | 7 | 9 => 4, _ => 3 };
        let decimal_places = match style { 3 | 5 | 7 => 1, 8 | 9 => 2, _ => 0 };
        let mut unit = 0;
        let mut divisor = 1;
        while unit < max_unit && bytes / divisor >= base {
            unit += 1;
            divisor *= base;
        }
        if unit == 0 { return group(bytes); }
        let name = ["", "k", "M", "G", "T"][unit];
        if decimal_places == 0 {
            return format!("{} {name}", group(bytes / divisor));
        }
        let scale = 10u64.pow(decimal_places as u32);
        let fraction = ((bytes % divisor) * scale + divisor / 2) / divisor;
        let whole = group(bytes / divisor + fraction / scale);
        format!("{whole}{}{:0decimal_places$} {name}", self.separators[3], fraction % scale)
    }

    pub fn date(&self, time: SystemTime) -> String {
        use chrono::{Datelike, Timelike};
        let local: chrono::DateTime<chrono::Local> = time.into();
        let year = if self.full_year { local.year() } else { local.year().rem_euclid(100) };
        let (y, m, d) = ((year, if self.full_year { 4 } else { 2 }), (local.month() as i32, 2), (local.day() as i32, 2));
        let date = match self.date_order { 0 => [m, d, y], 1 => [d, m, y], _ => [y, m, d] };
        let date_sep = self.separators[0];
        let time_sep = self.separators[1];
        let [(a, aw), (b, bw), (c, cw)] = date;
        let (pm, hour) = local.hour12();
        let hour = if self.am_pm { hour } else { local.hour() };
        let minutes = local.minute();
        let mut text = format!("{a:0aw$}{date_sep}{b:0bw$}{date_sep}{c:0cw$} {hour:02}{time_sep}{minutes:02}");
        if self.seconds {
            use std::fmt::Write as _;
            let _ = write!(text, "{time_sep}{:02}", local.second());
        }
        if self.am_pm { text.push(if pm { 'p' } else { 'a' }); }
        text
    }
}

pub(crate) fn edit(ui: &mut egui::Ui, settings: &mut Settings) {
    ui.checkbox(&mut settings.separate_extension, "Show file extensions in their own column");
    for (label, style) in [("File size", &mut settings.size_style), ("Header and footer size", &mut settings.footer_style)] {
        ui.horizontal(|ui| {
            ui.label(label);
            egui::ComboBox::from_id_salt(label).selected_text(SIZE_LABELS[*style]).show_ui(ui, |ui| {
                for (value, label) in SIZE_LABELS.into_iter().enumerate() {
                    ui.selectable_value(style, value, label);
                }
            });
        });
    }
    ui.checkbox(&mut settings.decimal_units, "Use powers of 1000 for file sizes");
    ui.checkbox(&mut settings.show_directory_count, "Show folder counts in the footer");
    ui.horizontal_wrapped(|ui| {
        ui.label("Date order");
        for (format, label) in [(0, "Month first"), (1, "Day first"), (2, "Year first")] {
            ui.radio_value(&mut settings.date_order, format, label);
        }
    });
    ui.checkbox(&mut settings.full_year, "Show four-digit years");
    ui.checkbox(&mut settings.am_pm, "Use 12-hour time");
    ui.checkbox(&mut settings.seconds, "Show seconds");
    ui.horizontal_wrapped(|ui| {
        for (label, separator) in ["Date separator", "Time separator", "Thousands separator", "Decimal separator"].into_iter()
            .zip(&mut settings.separators)
        {
            ui.push_id(label, |ui| {
                ui.label(label);
                let mut value = separator.to_string();
                if ui.add(egui::TextEdit::singleline(&mut value).desired_width(22.0).char_limit(1)).changed()
                    && let Some(ch) = value.chars().next().filter(|ch| !ch.is_control())
                {
                    *separator = ch;
                }
            });
        }
    });
}

#[test]
fn file_list_formats_round_trip_and_keep_independent_units_for_rows_and_totals() {
    use chrono::TimeZone;
    let ini = Ini::parse("[Configuration]\nAligned extension=1\nSizeStyle=3\nSizeFooter=0\nSizeStyle1000=1\nCustomDateFormat=1\nCustomSeparators=./_,\nCustomTimeFormat=1\nShowCentury=0\nShowAMPM=1\n");
    let mut settings = Settings::default();
    settings.apply(&ini);
    assert!(settings.separate_extension);
    assert_eq!(settings.size(1_234_567, false), "1,2 M");
    assert_eq!(settings.size(1_234_567, true), "1_234_567");
    let time = chrono::Local.with_ymd_and_hms(2025, 1, 23, 18, 30, 42).single().unwrap();
    assert_eq!(settings.date(time.into()), "23.01.25 06/30/42p");
    let mut saved = Ini::default();
    settings.write(&mut saved);
    let mut loaded = Settings::default();
    loaded.apply(&saved);
    assert_eq!(settings.date(time.into()), loaded.date(time.into()));
    assert_eq!(settings.size(999_995_580, false), loaded.size(999_995_580, false));
}
