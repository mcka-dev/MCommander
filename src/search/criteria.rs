//! Search criteria that can be reused in another folder.

use super::Query;
use crate::{ini::Ini, mask::MaskSet};
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime};
use std::fs::Metadata;
use crate::plugins::content::Comparison;

pub const UNITS: [&str; 4] = ["bytes", "KiB", "MiB", "GiB"];
pub const ENCODINGS: [(&str, u8); 4] = [("Windows ANSI", 1), ("DOS OEM", 2), ("UTF-8", 4), ("UTF-16", 8)];
pub const ATTRIBUTES: [(&str, u32); 7] = [
    ("Read-only", crate::format::ATTR_READONLY), ("Hidden", crate::format::ATTR_HIDDEN),
    ("System", crate::format::ATTR_SYSTEM), ("Directory", crate::format::ATTR_DIRECTORY),
    ("Archive", crate::format::ATTR_ARCHIVE), ("Compressed", 0x0800), ("Encrypted", 0x4000),
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Advanced {
    pub min_size: String,
    pub max_size: String,
    pub unit: usize,
    pub from: String,
    pub to: String,
    pub read_only: bool,
    pub min_age: String,
    pub max_age: String,
    pub require_attrs: u32,
    pub exclude_attrs: u32,
    pub duplicates: u8,
}

impl Advanced {
    pub fn active(&self) -> bool {
        self.read_only || self.require_attrs != 0 || self.exclude_attrs != 0 || self.duplicates != 0
            || [&self.min_size, &self.max_size, &self.from, &self.to, &self.min_age, &self.max_age].iter().any(|s| !s.trim().is_empty())
    }

    fn limits(&self) -> Result<Limits, String> {
        let size = |s: &str| {
            if s.trim().is_empty() {
                return Ok(None);
            }
            let (whole, fraction) = s.trim().split_once('.').unwrap_or((s.trim(), ""));
            let unit = 1024_u128.pow(self.unit as u32);
            let value = || -> Option<u64> {
                let whole: u128 = whole.parse().ok()?;
                let scale = 10u128.checked_pow(fraction.len().try_into().ok()?)?;
                let fraction: u128 = if fraction.is_empty() { 0 } else { fraction.parse().ok()? };
                let bytes = whole.checked_mul(unit)?.checked_add(fraction.checked_mul(unit)? / scale)?;
                bytes.try_into().ok()
            };
            value().map(Some).ok_or_else(|| "Enter a non-negative file size within range.".to_string())
        };
        let date = |s: &str, end: bool| -> Result<Option<NaiveDateTime>, String> {
            let s = s.trim();
            if s.is_empty() {
                return Ok(None);
            }
            ["%Y-%m-%d %H:%M:%S%.f", "%d.%m.%Y %H:%M:%S%.f", "%Y-%m-%d %H:%M"].iter()
                .find_map(|fmt| NaiveDateTime::parse_from_str(s, fmt).ok())
                .or_else(|| {
                    let day = ["%Y-%m-%d", "%d.%m.%Y", "%d/%m/%Y"].iter()
                        .find_map(|fmt| NaiveDate::parse_from_str(s, fmt).ok())?;
                    if end { day.and_hms_nano_opt(23, 59, 59, 999_999_999) } else { day.and_hms_opt(0, 0, 0) }
                })
                .map(Some)
                .ok_or_else(|| "Enter a valid date or date and time (YYYY-MM-DD HH:MM:SS).".into())
        };
        let age = |value: &str| {
            let value = value.trim();
            if value.is_empty() { return Ok(None); }
            value.parse::<u64>().ok().and_then(|d| d.checked_mul(86_400)).map(std::time::Duration::from_secs)
                .map(Some).ok_or_else(|| "Enter an age in whole days.".to_owned())
        };
        let (min_age, max_age) = (age(&self.min_age)?, age(&self.max_age)?);
        if min_age.zip(max_age).is_some_and(|(lo, hi)| lo >= hi) {
            return Err("The minimum age must be below the maximum age.".into());
        }
        let now = std::time::SystemTime::now();
        let cutoff = |span| now.checked_sub(span).ok_or_else(|| "The file age is outside the supported range.".to_owned());
        let limits = Limits {
            min: size(&self.min_size)?,
            max: size(&self.max_size)?,
            from: date(&self.from, false)?,
            to: date(&self.to, true)?,
            required: self.require_attrs | if self.read_only && self.exclude_attrs & crate::format::ATTR_READONLY == 0 {
                crate::format::ATTR_READONLY
            } else { 0 },
            excluded: self.exclude_attrs,
            older_than: min_age.map(cutoff).transpose()?,
            recent_since: max_age.map(cutoff).transpose()?,
        };
        if limits.min.zip(limits.max).is_some_and(|(lo, hi)| lo > hi) {
            return Err("Minimum size exceeds maximum size.".into());
        }
        if limits.from.zip(limits.to).is_some_and(|(lo, hi)| lo > hi) {
            return Err("The start date is after the end date.".into());
        }
        Ok(limits)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Limits {
    min: Option<u64>,
    max: Option<u64>,
    from: Option<NaiveDateTime>,
    to: Option<NaiveDateTime>,
    required: u32,
    excluded: u32,
    older_than: Option<std::time::SystemTime>,
    recent_since: Option<std::time::SystemTime>,
}

impl Limits {
    pub fn matches(&self, meta: &Metadata) -> bool {
        use std::os::windows::fs::MetadataExt;
        self.matches_values(meta.len(), meta.file_attributes(), || meta.modified().ok())
    }

    pub(super) fn matches_values(&self, size: u64, attrs: u32, modified: impl FnOnce() -> Option<std::time::SystemTime>) -> bool {
        if self.min.is_some_and(|min| size < min) || self.max.is_some_and(|max| size > max)
            || attrs & self.required != self.required || attrs & self.excluded != 0
        {
            return false;
        }
        if self.from.is_some() || self.to.is_some() || self.older_than.is_some() || self.recent_since.is_some() {
            let Some(modified) = modified() else { return false };
            if self.older_than.is_some_and(|bound| modified >= bound) || self.recent_since.is_some_and(|bound| modified < bound) {
                return false;
            }
            let time = DateTime::<Local>::from(modified).naive_local();
            return !self.from.is_some_and(|from| time < from) && !self.to.is_some_and(|to| time > to);
        }
        true
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ContentRule {
    pub field: String,
    pub op: Comparison,
    pub value: String,
}

impl Default for ContentRule {
    fn default() -> Self {
        Self { field: String::new(), op: Comparison::default(), value: String::new() }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Criteria {
    pub pattern: String,
    pub name_regex: bool,
    pub depth: Option<usize>,
    pub include_dirs: bool,
    pub include_hidden: bool,
    pub use_everything: bool,
    pub search_archives: bool,
    pub office_xml: bool,
    pub use_text: bool,
    pub text: String,
    pub case_sensitive: bool,
    pub regex: bool,
    pub whole_words: bool,
    pub exclude_text: bool,
    pub hex_text: bool,
    pub encodings: u8,
    pub advanced: Advanced,
    pub(crate) content_rules: Vec<ContentRule>,
    pub(crate) content_enabled: bool,
    pub(crate) content_any: bool,
}

impl Default for Criteria {
    fn default() -> Self {
        Self {
            pattern: "*.*".into(),
            name_regex: false,
            depth: None,
            include_dirs: true,
            include_hidden: false,
            use_everything: false,
            search_archives: false,
            office_xml: false,
            use_text: false,
            text: String::new(),
            case_sensitive: false,
            regex: false,
            whole_words: false,
            exclude_text: false,
            hex_text: false,
            encodings: 0,
            advanced: Advanced::default(),
            content_rules: vec![ContentRule::default()],
            content_enabled: true,
            content_any: false,
        }
    }
}

impl Criteria {
    pub(crate) fn active_content_rules(&self) -> impl Iterator<Item = &ContentRule> {
        self.content_rules.iter().filter(|rule| self.content_enabled && !rule.field.trim().is_empty())
    }

    pub(super) fn everything_prefix(&self) -> Option<(&str, bool)> {
        let (prefix, text) = self.pattern.trim().split_once(':')?;
        if prefix.eq_ignore_ascii_case("ev") { return Some((text, true)); }
        if prefix.eq_ignore_ascii_case("ed") { return Some((text, false)); }
        None
    }

    pub(super) fn everything(&self) -> Option<(&str, bool)> {
        self.everything_prefix().or_else(|| self.use_everything.then_some((self.pattern.trim(), false)))
    }

    pub fn files_only(&self) -> bool {
        self.use_text || !self.advanced.min_size.trim().is_empty() || !self.advanced.max_size.trim().is_empty()
    }

    pub fn query(&self) -> Result<Query, String> {
        if self.pattern.contains(['\r', '\n']) || (self.use_text && self.text.contains(['\r', '\n'])) {
            return Err("Enter a single line for each search field.".into());
        }
        let everything = self.everything();
        if everything.is_some_and(|(text, _)| text.trim().is_empty()) {
            return Err("Type something to search for.".into());
        }
        if self.use_text && self.text.is_empty() {
            return Err("Enter the text to find or clear Find text.".into());
        }
        let name_regex = if self.name_regex && everything.is_none() {
            Some(
                crate::tc_regex::build(&self.pattern, false)
                    .map_err(|e| format!("Invalid file name expression: {e}"))?,
            )
        } else {
            None
        };
        Ok(Query {
            packers: Default::default(),
            mask: if name_regex.is_some() || everything.is_some() { MaskSet::default() } else { MaskSet::parse_loose(&self.pattern) },
            name_regex,
            selection: false,
            text: self.use_text.then(|| self.text.clone()),
            case_sensitive: self.case_sensitive,
            regex: self.regex,
            whole_words: self.whole_words,
            exclude_text: self.exclude_text,
            hex_text: self.hex_text,
            encodings: self.encodings,
            depth: self.depth,
            include_dirs: self.include_dirs && !self.files_only(),
            include_hidden: self.include_hidden,
            everything: everything.map(|(text, _)| text.to_owned()),
            everything_global: everything.is_some_and(|(_, global)| global),
            everything_instance: None,
            uncapped_everything: false,
            limits: self.advanced.limits()?,
            content: Vec::new(),
            content_any: self.content_any,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preset {
    pub name: String,
    pub criteria: Criteria,
    pub start: Option<String>,
}

impl Preset {
    pub fn write(&self, ini: &mut Ini, index: usize) {
        let sec = &format!("FindPreset{index}");
        let c = &self.criteria;
        let a = &c.advanced;
        ini.set(sec, "Name", &self.name);
        if let Some(start) = &self.start { ini.set(sec, "Start", start); }
        // Quote patterns to retain leading and trailing spaces across INI parsing.
        ini.set(sec, "Pattern", format!("\"{}\"", c.pattern));
        if c.use_text {
            ini.set(sec, "Text", format!("\"{}\"", c.text));
        }
        if let Some(depth) = c.depth {
            ini.set(sec, "Depth", depth);
        }
        for (key, value) in [
            ("NameRegex", c.name_regex),
            ("Folders", c.include_dirs),
            ("Hidden", c.include_hidden),
            ("Everything", c.use_everything),
            ("SearchArchives", c.search_archives),
            ("OfficeXml", c.office_xml),
            ("Case", c.case_sensitive),
            ("Regex", c.regex),
            ("WholeWords", c.whole_words),
            ("ExcludeText", c.exclude_text),
            ("HexText", c.hex_text),
            ("ReadOnly", a.read_only),
        ] {
            ini.set(sec, key, value as u8);
        }
        ini.set(sec, "MinSize", &a.min_size);
        ini.set(sec, "MaxSize", &a.max_size);
        ini.set(sec, "Unit", a.unit);
        ini.set(sec, "From", &a.from);
        ini.set(sec, "To", &a.to);
        ini.set(sec, "MinAge", &a.min_age);
        ini.set(sec, "MaxAge", &a.max_age);
        ini.set(sec, "RequireAttrs", a.require_attrs);
        ini.set(sec, "ExcludeAttrs", a.exclude_attrs);
        ini.set(sec, "Duplicates", a.duplicates);
        ini.set(sec, "Encodings", c.encodings);
        ini.set(sec, "WdxEnabled", u8::from(c.content_enabled));
        ini.set(sec, "WdxAny", u8::from(c.content_any));
        for (index, rule) in c.content_rules.iter().filter(|rule| !rule.field.trim().is_empty()).enumerate() {
            let suffix = if index == 0 { String::new() } else { index.to_string() };
            ini.set(sec, &format!("WdxField{suffix}"), &rule.field);
            ini.set(sec, &format!("WdxCompare{suffix}"), rule.op.stored());
            ini.set(sec, &format!("WdxValue{suffix}"), format!("\"{}\"", rule.value));
        }
    }

    pub fn read(ini: &Ini) -> Vec<Self> {
        (0..ini.sections.len())
            .map_while(|i| {
                let sec = &format!("FindPreset{i}");
                let get = |key| ini.get_or(sec, key, "").to_string();
                let flag = |key| ini.get_bool(sec, key, false);
                let unquote = |value: &str| value.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(value).to_string();
                let mut rules: Vec<_> = (0..64).map_while(|index| {
                    let suffix = if index == 0 { String::new() } else { index.to_string() };
                    let field = ini.get(sec, &format!("WdxField{suffix}"))?.to_owned();
                    let op = ini.get_or(sec, &format!("WdxCompare{suffix}"), "").parse::<usize>().ok()
                        .and_then(Comparison::restore).unwrap_or_default();
                    let value = unquote(ini.get_or(sec, &format!("WdxValue{suffix}"), ""));
                    Some(ContentRule { field, op, value })
                }).collect();
                if rules.is_empty() { rules.push(ContentRule::default()); }
                Some(Self {
                    name: ini.get(sec, "Name")?.to_owned(),
                    start: ini.get(sec, "Start").map(str::to_owned),
                    criteria: Criteria {
                        pattern: unquote(&get("Pattern")),
                        name_regex: flag("NameRegex"),
                        depth: get("Depth").parse().ok(),
                        include_dirs: ini.get_bool(sec, "Folders", true),
                        include_hidden: flag("Hidden"),
                        use_everything: flag("Everything"),
                        search_archives: flag("SearchArchives"),
                        office_xml: flag("OfficeXml"),
                        use_text: ini.get(sec, "Text").is_some(),
                        text: unquote(&get("Text")),
                        case_sensitive: flag("Case"),
                        regex: flag("Regex"),
                        whole_words: flag("WholeWords"),
                        exclude_text: flag("ExcludeText"),
                        hex_text: flag("HexText"),
                        encodings: get("Encodings").parse().unwrap_or(0),
                        content_rules: rules,
                        content_enabled: ini.get_bool(sec, "WdxEnabled", true),
                        content_any: flag("WdxAny"),
                        advanced: Advanced {
                            min_size: get("MinSize"),
                            max_size: get("MaxSize"),
                            unit: get("Unit").parse().ok().filter(|&u| u < UNITS.len()).unwrap_or(0),
                            from: get("From"),
                            to: get("To"),
                            read_only: flag("ReadOnly"),
                            min_age: get("MinAge"),
                            max_age: get("MaxAge"),
                            require_attrs: get("RequireAttrs").parse().unwrap_or(0),
                            exclude_attrs: get("ExcludeAttrs").parse().unwrap_or(0),
                            duplicates: get("Duplicates").parse::<u8>().unwrap_or(0) & 7,
                        },
                    },
                })
            })
            .collect()
    }
}
