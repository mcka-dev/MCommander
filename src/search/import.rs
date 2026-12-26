use super::criteria::{Advanced, ContentRule, Criteria, Preset};
use crate::format::{ATTR_ARCHIVE, ATTR_DIRECTORY, ATTR_HIDDEN, ATTR_READONLY, ATTR_SYSTEM};
use crate::ini::Ini;
use crate::plugins::content::{Comparison, Reference};
use chrono::{Days, NaiveDate, NaiveDateTime};

pub fn presets(ini: &Ini) -> (Vec<Preset>, Vec<String>) {
    let Some(section) = ini.section("Searches") else { return (Vec::new(), Vec::new()); };
    let mut presets = Vec::new();
    let mut skipped = Vec::new();
    for (key, pattern) in &section.entries {
        let Some(name) = key.get(..key.len().saturating_sub("_SearchFor".len())) else { continue; };
        if name.is_empty() || !key[name.len()..].eq_ignore_ascii_case("_SearchFor") { continue; }
        let get = |suffix: &str| section.get(&format!("{name}{suffix}")).unwrap_or_default();
        let parsed = criteria(pattern, get("_SearchText"), get("_SearchFlags"), get("_plugin"));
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

fn criteria(pattern: &str, text: &str, flags: &str, plugin: &str) -> Result<Criteria, &'static str> {
    // Field layout from TotalcmdWiki's SearchFlags page.
    let fields: Vec<_> = flags.split('|').collect();
    let field = |i: usize| fields.get(i).copied().unwrap_or_default();
    let bit = |i: usize| field(1).as_bytes().get(i) == Some(&b'1');
    let code = field(1).as_bytes().get(2).and_then(|digit| digit.checked_sub(b'0')).unwrap_or(0);
    if pattern.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("ev:") || p.eq_ignore_ascii_case("ed:")) {
        return Err("Everything expression");
    }
    let active_unknown = field(1).bytes().enumerate().any(|(i, value)| match i {
        2 => !matches!(value, b'0'..=b'7'),
        4 | 11.. => value != b'0',
        _ => !matches!(value, b'0'..=b'2'),
    });
    if active_unknown || !matches!(field(0), "" | "0" | "1")
        || !matches!(field(11), "" | "0") || fields.iter().skip(13).any(|s| s.bytes().any(|b| b != b'0'))
    {
        return Err("unsupported SearchFlags fields");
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
        if !matches!(field(6), "" | "0" | "1" | "2") { return Err("unsupported size comparison"); }
        a.unit = if field(8).is_empty() { 0 } else { field(8).parse().map_err(|_| "invalid size unit")? };
        if a.unit > 3 { return Err("unsupported size unit"); }
        let value = field(7).replace(',', ".");
        if field(6) != "2" { a.min_size = value.clone(); }
        if field(6) != "1" { a.max_size = value; }
    }
    if field(9).len() > 5 || field(9).bytes().any(|state| !matches!(state, b'0'..=b'2')) {
        return Err("unsupported attribute flags");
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
    if duplicates.iter().enumerate().any(|(i, &state)| {
        if i >= 4 { state != b'0' } else { !matches!(state, b'0'..=b'2') }
    }) {
        return Err("unsupported duplicate flags");
    }
    if duplicates.first() == Some(&b'1') {
        for (i, flag) in [super::duplicates::CONTENT, super::duplicates::NAME, super::duplicates::SIZE].into_iter().enumerate() {
            if duplicates.get(i + 1) == Some(&b'1') { a.duplicates |= flag; }
        }
    }
    let (content_rules, content_any) = plugin_rules(plugin)?;
    let depth = match field(12) {
        "" | "-1" => None,
        depth => Some(depth.parse().map_err(|_| "invalid search depth")?),
    };
    Ok(Criteria {
        pattern: pattern.to_owned(),
        name_regex: bit(8),
        depth,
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
        content_enabled: !content_rules.is_empty(),
        content_rules: if content_rules.is_empty() { vec![ContentRule::default()] } else { content_rules },
        content_any,
        ..Default::default()
    })
}

// TC 11.58 writes a separate _plugin entry. Only standalone & and | join
// rules. Values may contain either character and use doubled quotes.
fn plugin_tokens(input: &str) -> Result<Vec<String>, &'static str> {
    let mut chars = input.chars().peekable();
    let mut tokens = Vec::new();
    let mut token = None;
    let mut quoted = false;
    while let Some(ch) = chars.next() {
        match ch {
            '"' if quoted && chars.peek() == Some(&'"') => {
                token.get_or_insert_with(String::new).push('"');
                chars.next();
            }
            '"' => {
                token.get_or_insert_with(String::new);
                quoted = !quoted;
            }
            ch if ch.is_ascii_whitespace() && !quoted => {
                tokens.extend(token.take());
            }
            ch => token.get_or_insert_with(String::new).push(ch),
        }
    }
    if quoted { return Err("unclosed quote in plugin rule"); }
    tokens.extend(token);
    Ok(tokens)
}

fn plugin_rules(input: &str) -> Result<(Vec<ContentRule>, bool), &'static str> {
    let tokens = plugin_tokens(input)?;
    if tokens.is_empty() {
        return Ok((Vec::new(), false));
    }
    if tokens.len() % 4 != 3 {
        return Err("invalid plugin rule");
    }
    let mut rules = Vec::new();
    let mut combiner = None;
    for parts in tokens.chunks(4) {
        let [field, operator, value, rest @ ..] = parts else { return Err("incomplete plugin rule"); };
        if let Some(join) = rest.first() {
            let any = match join.as_str() {
                "&" => false,
                "|" => true,
                _ => return Err("unknown plugin rule separator"),
            };
            if combiner.replace(any).is_some_and(|previous| previous != any) {
                return Err("mixed AND and OR in plugin rules");
            }
        }
        let op = match operator.to_ascii_lowercase().as_str() {
            "=" => Comparison::Equal,
            "!=" => Comparison::NotEqual,
            "=(case)" => Comparison::EqualCase,
            "!=(case)" => Comparison::NotEqualCase,
            ">" => Comparison::Greater,
            "<" => Comparison::Less,
            ">=" => Comparison::GreaterEqual,
            "<=" => Comparison::LessEqual,
            "contains" => Comparison::Contains,
            "!contains" => Comparison::NotContains,
            "cont.(case)" => Comparison::ContainsCase,
            "!cont.(case)" => Comparison::NotContainsCase,
            "regex" => Comparison::Regex,
            "!regex" => Comparison::NotRegex,
            _ => return Err("unsupported plugin comparison"),
        };
        let field = if field.eq_ignore_ascii_case("tc.read only") {
            "[=tc.readonly]".into()
        } else {
            format!("[={field}]")
        };
        let Some(reference) = Reference::parse(&field) else { return Err("invalid plugin field"); };
        if reference.builtin() && !reference.builtin_field_supported() {
            return Err("unsupported built-in plugin field");
        }
        if matches!(op, Comparison::Regex | Comparison::NotRegex) && crate::tc_regex::build(value, true).is_err() {
            return Err("invalid regular expression in plugin rule");
        }
        rules.push(ContentRule { field, op, value: value.clone() });
    }
    Ok((rules, combiner.unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_tc_1158_plugin_rules_with_units_and_quoted_values() {
        let ini = Ini::parse(concat!(
            "[Searches]\n",
            "All_SearchFor=\nAll_SearchFlags=0|002002000020|||||||||0000|||\n",
            "All_plugin=tc.fullname contains fixture|unicode & tc.size.bytes > 42\n",
            "Any_SearchFor=\nAny_SearchFlags=0|002002000020|||||||||0000|||\n",
            "Any_plugin=tc.fullname contains fixture|unicode | tc.fullname contains \"данные OR проект\"\n",
        ));
        let (presets, skipped) = presets(&ini);
        assert!(skipped.is_empty(), "{skipped:?}");
        let [all, any] = &presets[..] else { panic!("expected two saved searches"); };
        assert!(!all.criteria.content_any);
        assert_eq!(all.criteria.content_rules[0].value, "fixture|unicode");
        assert_eq!(all.criteria.content_rules[1], ContentRule {
            field: "[=tc.size.bytes]".into(), op: Comparison::Greater, value: "42".into(),
        });
        assert!(any.criteria.content_any);
        assert_eq!(any.criteria.content_rules[1].value, "данные OR проект");
    }

    #[test]
    fn imports_the_entire_plugin_rule_or_reports_why_it_was_skipped() {
        let ini = Ini::parse(concat!(
            "[Searches]\n",
            "Invalid_SearchFor=*.txt\nInvalid_plugin=tc.name = readme & tc.name unknown something\n",
            "Mixed_SearchFor=*.txt\nMixed_plugin=tc.name = a & tc.name = b | tc.name = c\n",
            "Unknown_SearchFor=*.txt\nUnknown_SearchFlags=0|||||||||||3\n",
            "Broken_SearchFor=*.txt\nBroken_plugin=tc.fullname contains \"unclosed\n",
            "Valid_SearchFor=*.txt\nValid_plugin=fixture.Label.long contains \"x | y \"\"z\"\"\"\n",
        ));
        let (presets, skipped) = presets(&ini);
        assert_eq!(skipped, [
            "Invalid (unsupported plugin comparison)",
            "Mixed (mixed AND and OR in plugin rules)",
            "Unknown (unsupported SearchFlags fields)",
            "Broken (unclosed quote in plugin rule)",
        ]);
        let rule = &presets[0].criteria.content_rules[0];
        assert_eq!(rule.field, "[=fixture.Label.long]");
        assert_eq!(rule.value, "x | y \"z\"");
    }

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
