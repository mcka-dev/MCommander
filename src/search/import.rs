use super::criteria::{Advanced, Criteria, Preset};
use crate::format::{ATTR_ARCHIVE, ATTR_DIRECTORY, ATTR_HIDDEN, ATTR_READONLY, ATTR_SYSTEM};
use crate::ini::Ini;
use chrono::{Days, NaiveDate, NaiveDateTime};

pub fn presets(ini: &Ini) -> (Vec<Preset>, Vec<String>) {
    let Some(section) = ini.section("Searches") else { return (Vec::new(), Vec::new()); };
    let mut presets = Vec::new();
    let mut skipped = Vec::new();
    for (key, pattern) in &section.entries {
        let Some(name) = key.get(..key.len().saturating_sub("_SearchFor".len())) else { continue; };
        if name.is_empty() || !key[name.len()..].eq_ignore_ascii_case("_SearchFor") { continue; }
        let get = |suffix: &str| section.get(&format!("{name}{suffix}")).unwrap_or_default();
        let parsed = criteria(pattern, get("_SearchText"), get("_SearchFlags"));
        match parsed.and_then(|criteria| {
            criteria.query().and_then(|query| query.text_matcher()).map(|_| criteria).map_err(|_| "invalid or unsupported expression")
        }) {
            Ok(criteria) => {
                let start = get("_SearchIn").trim();
                presets.push(Preset { name: name.into(), start: (!start.is_empty() && start != ">").then(|| start.to_owned()), criteria });
            }
            Err(reason) => skipped.push(format!("{name} ({reason})")),
        }
    }
    (presets, skipped)
}

fn criteria(pattern: &str, text: &str, flags: &str) -> Result<Criteria, &'static str> {
    // Field layout from TotalcmdWiki's SearchFlags page.
    let fields: Vec<_> = flags.split('|').collect();
    let field = |i: usize| fields.get(i).copied().unwrap_or_default();
    let bit = |i: usize| field(1).as_bytes().get(i) == Some(&b'1');
    let code = field(1).as_bytes().get(2).and_then(|digit| digit.checked_sub(b'0')).unwrap_or(0);
    if pattern.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("ev:")) {
        return Err("Everything expression");
    }
    if !matches!(field(11), "" | "0") || fields.iter().skip(13).any(|s| s.bytes().any(|b| b != b'0')) {
        return Err("plug-in or newer search flags");
    }
    let mut a = Advanced::default();
    let date = |value: &str| -> Result<String, &'static str> {
        if value.is_empty() { return Ok(String::new()); }
        for format in ["%Y-%m-%d", "%d.%m.%Y"] {
            if let Ok(date) = NaiveDate::parse_from_str(value, format) { return Ok(date.to_string()); }
        }
        for format in ["%Y-%m-%d %H:%M:%S%.f", "%d.%m.%Y %H:%M:%S%.f", "%d.%m.%Y %H:%M", "%Y-%m-%d %H:%M"] {
            if let Ok(date) = NaiveDateTime::parse_from_str(value, format) {
                return Ok(date.format("%Y-%m-%d %H:%M:%S%.f").to_string());
            }
        }
        let (day, fraction) = value.split_once(['.', ',']).unwrap_or((value, ""));
        let days = day.parse().map_err(|_| "unsupported date")?;
        let date = NaiveDate::from_ymd_opt(1899, 12, 30).and_then(|base| base.checked_add_days(Days::new(days)))
            .ok_or("unsupported date")?;
        if fraction.is_empty() || fraction.bytes().all(|byte| byte == b'0') {
            return Ok(date.to_string());
        }
        let numerator: u128 = fraction.parse().map_err(|_| "unsupported date fraction")?;
        let scale = 10u128.checked_pow(fraction.len() as u32).ok_or("unsupported date fraction")?;
        let millis = numerator.checked_mul(86_400_000).ok_or("unsupported date fraction")? / scale;
        let time = date.and_hms_opt(0, 0, 0).ok_or("unsupported date")?
            .checked_add_signed(chrono::Duration::milliseconds(millis as i64)).ok_or("unsupported date")?;
        Ok(time.format("%Y-%m-%d %H:%M:%S%.f").to_string())
    };
    a.from = date(field(2))?;
    a.to = date(field(3))?;
    if !field(4).is_empty() {
        if !matches!(field(5), "0" | "1" | "") { return Err("unsupported age unit"); }
        a.max_age = field(4).to_owned();
    }
    if !field(7).is_empty() {
        a.unit = field(8).parse().unwrap_or(0);
        if a.unit > 3 { return Err("unsupported size unit"); }
        let value = field(7).replace(',', ".");
        if field(6) != "2" { a.min_size = value.clone(); }
        if field(6) != "1" { a.max_size = value; }
    }
    for (state, flag) in field(9).bytes().zip([ATTR_ARCHIVE, ATTR_READONLY, ATTR_HIDDEN, ATTR_SYSTEM, ATTR_DIRECTORY]) {
        match state {
            b'0' => a.exclude_attrs |= flag,
            b'1' => a.require_attrs |= flag,
            _ => {}
        }
    }
    if bit(5) { a.require_attrs |= 0x0800; }
    let duplicates = field(10).as_bytes();
    if duplicates.first() == Some(&b'1') {
        for (i, flag) in [super::duplicates::CONTENT, super::duplicates::NAME, super::duplicates::SIZE].into_iter().enumerate() {
            if duplicates.get(i + 1) == Some(&b'1') { a.duplicates |= flag; }
        }
    }
    Ok(Criteria {
        pattern: pattern.to_owned(),
        name_regex: bit(8),
        depth: field(12).parse().ok(),
        include_dirs: a.exclude_attrs & ATTR_DIRECTORY == 0,
        include_hidden: a.require_attrs & (ATTR_HIDDEN | ATTR_SYSTEM) != 0,
        use_text: !text.is_empty(),
        text: text.to_owned(),
        case_sensitive: bit(1),
        regex: bit(9),
        whole_words: bit(0),
        exclude_text: bit(3),
        hex_text: bit(6),
        encodings: ((code & 2) >> 1) | ((code & 1) << 1) | (u8::from(bit(10)) << 2) | (u8::from(bit(7)) << 3),
        search_archives: field(0) == "1",
        office_xml: code & 4 != 0,
        advanced: a,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imported_date_with_time_filters_the_same_entries_in_search_and_copy() {
        use chrono::{Local, TimeZone};
        let ini = Ini::parse("[Searches]\nAfternoon_SearchFor=*.txt\nAfternoon_SearchFlags=0||46036.5|46036.75\n");
        let (presets, skipped) = presets(&ini);
        assert!(skipped.is_empty(), "{skipped:?}");
        let rule = &presets[0];
        let query = rule.criteria.query().unwrap();
        let filter = super::super::EntryFilter::parse(">Afternoon", &presets, &[]).unwrap();
        let date = NaiveDate::parse_from_str(&rule.criteria.advanced.from[..10], "%Y-%m-%d").unwrap();
        for (hour, expected) in [(11, false), (12, true), (18, true), (19, false)] {
            let time = Local.from_local_datetime(&date.and_hms_opt(hour, 0, 0).unwrap()).single().unwrap().into();
            assert_eq!(query.limits.matches_values(1, 0, || Some(time)), expected);
            assert_eq!(filter.query.limits.matches_values(1, 0, || Some(time)), expected);
        }
    }

    #[test]
    fn reads_named_unicode_searches_and_keeps_history_separate() {
        let ini = Ini::parse("[SearchName]\n0=history\n[Searches]\nЛоги_SearchFor=*.log\nЛоги_SearchIn=C:\\Logs\nЛоги_SearchText=строка\nЛоги_SearchFlags=0|00000200|||||2|32|1|22220|0000\nРазное_SearchFor=ev: ext:txt\n");
        let (presets, omitted) = presets(&ini);
        assert_eq!(presets.len(), 1);
        assert_eq!(omitted, ["Разное (Everything expression)"]);
        let preset = &presets[0];
        assert_eq!(preset.name, "Логи");
        assert_eq!(preset.start.as_deref(), Some(r"C:\Logs"));
        assert_eq!(preset.criteria.text, "строка");
        assert_eq!(preset.criteria.advanced.max_size, "32");
        assert!(!preset.criteria.include_dirs);
    }
}
