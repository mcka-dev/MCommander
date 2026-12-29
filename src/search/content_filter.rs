use super::criteria::Criteria;
use crate::plugins::{
    Plugin,
    content::{Comparison, Predicate, Reader, Reference},
};
use std::{
    collections::HashMap,
    fs::Metadata,
    io,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

pub(super) fn resolve(criteria: &Criteria, plugins: &[Plugin]) -> Result<Vec<Predicate>, String> {
    criteria
        .active_content_rules()
        .map(|rule| {
            let field =
                Reference::parse(&rule.field).ok_or("Enter a WDX field in the form [=plugin.field.unit].")?;
            let plugin = if field.builtin() {
                if !field.builtin_field_supported() {
                    return Err("The built-in content field or unit is unavailable.".into());
                }
                None
            } else {
                Some(
                    field
                        .resolve(plugins)
                        .ok_or_else(|| format!("Content plugin {} is unavailable.", field.plugin))?
                        .clone(),
                )
            };
            Ok(Predicate {
                plugin,
                field,
                op: rule.op,
                value: rule.value.clone(),
            })
        })
        .collect()
}

#[derive(Debug)]
pub(super) struct Rule {
    predicate: Predicate,
    regex: Option<fancy_regex::Regex>,
}

pub(crate) struct ContentMatcher {
    readers: HashMap<PathBuf, Reader>,
}

pub(super) fn compile(predicates: Vec<Predicate>) -> Result<Vec<Rule>, String> {
    predicates
        .into_iter()
        .map(|predicate| {
            let regex = matches!(predicate.op, Comparison::Regex | Comparison::NotRegex)
                .then(|| crate::tc_regex::build(&predicate.value, true))
                .transpose()
                .map_err(|error| format!("Invalid content field expression: {error}"))?;
            Ok(Rule { predicate, regex })
        })
        .collect()
}

impl ContentMatcher {
    pub(super) fn new(rules: &[Rule]) -> io::Result<Self> {
        use std::collections::hash_map::Entry;
        let mut readers = HashMap::new();
        for rule in rules {
            let predicate = &rule.predicate;
            let Some(plugin) = &predicate.plugin else { continue };
            let reader = match readers.entry(plugin.path.clone()) {
                Entry::Vacant(slot) => slot.insert(Reader::open(plugin)?),
                Entry::Occupied(slot) => slot.into_mut(),
            };
            if !reader.fields.iter().any(|field| {
                field.name.eq_ignore_ascii_case(&predicate.field.field)
                    && predicate
                        .field
                        .unit
                        .as_ref()
                        .is_none_or(|unit| field.units.iter().any(|known| known.eq_ignore_ascii_case(unit)))
            }) {
                return Err(io::Error::other(
                    "The configured WDX field or unit is unavailable.",
                ));
            }
        }
        Ok(Self { readers })
    }

    pub(super) fn matches(
        &self,
        rules: &[Rule],
        any: bool,
        path: &Path,
        meta: &Metadata,
        cancel: &AtomicBool,
    ) -> io::Result<bool> {
        self.matches_with(rules, any, Some(path), cancel, |field| field.builtin_value(path, meta))
    }

    pub(super) fn needs_file(&self) -> bool {
        !self.readers.is_empty()
    }

    pub(super) fn matches_with(
        &self, rules: &[Rule], any: bool, path: Option<&Path>, cancel: &AtomicBool,
        builtin: impl Fn(&Reference) -> Option<crate::plugins::content::Value>,
    ) -> io::Result<bool> {
        if rules.is_empty() { return Ok(true); }
        let file_path = || path.ok_or_else(|| io::Error::other("A WDX field requires a local file."));
        for rule in rules {
            let predicate = &rule.predicate;
            if let Some(plugin) = &predicate.plugin
                && let Some(result) = self.readers[&plugin.path].search(file_path()?, predicate, cancel, |text| {
                    if let Some(regex) = &rule.regex {
                        regex
                            .is_match(text)
                            .map(|hit| hit != (predicate.op == Comparison::NotRegex))
                            .map_err(io::Error::other)
                    } else {
                        Ok(predicate.op.matches(
                            &crate::plugins::content::Value::Text(text.into()),
                            &predicate.value,
                        ))
                    }
                })?
            {
                if result == any {
                    return Ok(any);
                }
                continue;
            }
            let value = match &predicate.plugin {
                Some(plugin) => self.readers[&plugin.path].get(file_path()?, &predicate.field, cancel)?,
                None => builtin(&predicate.field),
            };
            let matched = match (value, &rule.regex) {
                (Some(value), Some(regex)) => {
                    regex.is_match(&value.to_string()).map_err(io::Error::other)?
                        != (predicate.op == Comparison::NotRegex)
                }
                (Some(value), None) => predicate.op.matches(&value, &predicate.value),
                (None, _) => false,
            };
            if matched == any {
                return Ok(any);
            }
        }
        Ok(!any)
    }
}
