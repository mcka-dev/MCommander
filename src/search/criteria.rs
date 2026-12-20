//! Search criteria that can be reused in another folder.

use super::Query;
use crate::{ini::Ini, mask::MaskSet};
use chrono::{DateTime, Local, NaiveDate};
use std::fs::Metadata;

pub const UNITS: [&str; 4] = ["bytes", "KiB", "MiB", "GiB"];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Advanced {
    pub min_size: String,
    pub max_size: String,
    pub unit: usize,
    pub from: String,
    pub to: String,
    pub read_only: bool,
}

impl Advanced {
    pub fn active(&self) -> bool {
        self.read_only || [&self.min_size, &self.max_size, &self.from, &self.to].iter().any(|s| !s.trim().is_empty())
    }

    fn limits(&self) -> Result<Limits, String> {
        let size = |s: &str| {
            if s.trim().is_empty() {
                return Ok(None);
            }
            s.trim()
                .parse::<u64>()
                .ok()
                .and_then(|n| n.checked_mul(1024_u64.pow(self.unit as u32)))
                .map(Some)
                .ok_or_else(|| "Enter a non-negative whole file size within range.".to_string())
        };
        let date = |s: &str| {
            let s = s.trim();
            if s.is_empty() {
                return Ok(None);
            }
            ["%Y-%m-%d", "%d.%m.%Y", "%d/%m/%Y"]
                .iter()
                .find_map(|fmt| NaiveDate::parse_from_str(s, fmt).ok())
                .map(Some)
                .ok_or_else(|| "Enter a valid date (YYYY-MM-DD or DD.MM.YYYY).".to_string())
        };
        let limits = Limits {
            min: size(&self.min_size)?,
            max: size(&self.max_size)?,
            from: date(&self.from)?,
            to: date(&self.to)?,
            read_only: self.read_only,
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
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
    read_only: bool,
}

impl Limits {
    pub fn matches(&self, meta: &Metadata) -> bool {
        self.matches_values(meta.len(), meta.permissions().readonly(), || meta.modified().ok())
    }

    pub(super) fn matches_values(&self, size: u64, read_only: bool, modified: impl FnOnce() -> Option<std::time::SystemTime>) -> bool {
        if self.min.is_some_and(|min| size < min) || self.max.is_some_and(|max| size > max) || (self.read_only && !read_only) {
            return false;
        }
        if self.from.is_some() || self.to.is_some() {
            let Some(modified) = modified() else { return false };
            let day = DateTime::<Local>::from(modified).date_naive();
            return !self.from.is_some_and(|from| day < from) && !self.to.is_some_and(|to| day > to);
        }
        true
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Criteria {
    pub pattern: String,
    pub name_regex: bool,
    pub depth: Option<usize>,
    pub include_dirs: bool,
    pub include_hidden: bool,
    pub use_everything: bool,
    pub use_text: bool,
    pub text: String,
    pub case_sensitive: bool,
    pub regex: bool,
    pub whole_words: bool,
    pub exclude_text: bool,
    pub advanced: Advanced,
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
            use_text: false,
            text: String::new(),
            case_sensitive: false,
            regex: false,
            whole_words: false,
            exclude_text: false,
            advanced: Advanced::default(),
        }
    }
}

impl Criteria {
    pub fn files_only(&self) -> bool {
        self.use_text || !self.advanced.min_size.trim().is_empty() || !self.advanced.max_size.trim().is_empty()
    }

    pub fn query(&self) -> Result<Query, String> {
        if self.pattern.contains(['\r', '\n']) || (self.use_text && self.text.contains(['\r', '\n'])) {
            return Err("Enter a single line for each search field.".into());
        }
        if self.use_everything && self.pattern.trim().is_empty() {
            return Err("Type something to search for.".into());
        }
        if self.use_text && self.text.is_empty() {
            return Err("Enter the text to find or clear Find text.".into());
        }
        let name_regex = if self.name_regex && !self.use_everything {
            Some(
                regex::RegexBuilder::new(&self.pattern)
                    .case_insensitive(true)
                    .build()
                    .map_err(|e| format!("Invalid file name expression: {e}"))?,
            )
        } else {
            None
        };
        Ok(Query {
            mask: if name_regex.is_some() || self.use_everything { MaskSet::default() } else { MaskSet::parse_loose(&self.pattern) },
            name_regex,
            selection: false,
            text: self.use_text.then(|| self.text.clone()),
            case_sensitive: self.case_sensitive,
            regex: self.regex,
            whole_words: self.whole_words,
            exclude_text: self.exclude_text,
            depth: self.depth,
            include_dirs: self.include_dirs && !self.files_only(),
            include_hidden: self.include_hidden,
            everything: self.use_everything.then(|| self.pattern.clone()),
            limits: self.advanced.limits()?,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Preset {
    pub name: String,
    pub criteria: Criteria,
}

impl Preset {
    pub fn write(&self, ini: &mut Ini, index: usize) {
        let sec = &format!("FindPreset{index}");
        let c = &self.criteria;
        let a = &c.advanced;
        ini.set(sec, "Name", &self.name);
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
            ("Case", c.case_sensitive),
            ("Regex", c.regex),
            ("WholeWords", c.whole_words),
            ("ExcludeText", c.exclude_text),
            ("ReadOnly", a.read_only),
        ] {
            ini.set(sec, key, value as u8);
        }
        ini.set(sec, "MinSize", &a.min_size);
        ini.set(sec, "MaxSize", &a.max_size);
        ini.set(sec, "Unit", a.unit);
        ini.set(sec, "From", &a.from);
        ini.set(sec, "To", &a.to);
    }

    pub fn read(ini: &Ini) -> Vec<Self> {
        (0..ini.sections.len())
            .map_while(|i| {
                let sec = &format!("FindPreset{i}");
                let get = |key| ini.get_or(sec, key, "").to_string();
                let flag = |key| ini.get_bool(sec, key, false);
                let unquote = |value: &str| value.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(value).to_string();
                Some(Self {
                    name: ini.get(sec, "Name")?.to_owned(),
                    criteria: Criteria {
                        pattern: unquote(&get("Pattern")),
                        name_regex: flag("NameRegex"),
                        depth: get("Depth").parse().ok(),
                        include_dirs: ini.get_bool(sec, "Folders", true),
                        include_hidden: flag("Hidden"),
                        use_everything: flag("Everything"),
                        use_text: ini.get(sec, "Text").is_some(),
                        text: unquote(&get("Text")),
                        case_sensitive: flag("Case"),
                        regex: flag("Regex"),
                        whole_words: flag("WholeWords"),
                        exclude_text: flag("ExcludeText"),
                        advanced: Advanced {
                            min_size: get("MinSize"),
                            max_size: get("MaxSize"),
                            unit: get("Unit").parse().ok().filter(|&u| u < UNITS.len()).unwrap_or(0),
                            from: get("From"),
                            to: get("To"),
                            read_only: flag("ReadOnly"),
                        },
                    },
                })
            })
            .collect()
    }
}
