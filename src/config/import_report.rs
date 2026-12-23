use crate::ini::Ini;
use std::cell::RefCell;
use std::collections::BTreeMap;

pub(super) struct Audit<'a> {
    input: &'a Ini,
    seen: RefCell<BTreeMap<(String, String), String>>,
}

impl<'a> Audit<'a> {
    pub fn new(input: &'a Ini) -> Self {
        Self { input, seen: RefCell::default() }
    }

    pub fn note(&self, section: &str, key: &str, status: impl Into<String>) {
        self.seen.borrow_mut().insert((section.to_ascii_lowercase(), key.to_ascii_lowercase()), status.into());
    }

    pub fn integer(&self, section: &str, key: &str) -> Option<i64> {
        let value = self.input.get(section, key)?.trim().parse::<i64>();
        self.note(section, key, match value {
            Ok(value) => format!("Used integer ({value})"),
            Err(_) => "Ignored invalid integer".into(),
        });
        value.ok()
    }

    pub fn boolean(&self, section: &str, key: &str) -> bool {
        let parsed = self.input.get(section, key).and_then(|value| match value.trim() {
            "1" | "true" | "yes" => Some(true),
            "0" | "false" | "no" => Some(false),
            _ => None,
        });
        if self.input.get(section, key).is_some() {
            self.note(section, key, parsed
                .map_or_else(|| "Ignored invalid boolean".to_owned(), |value| format!("Used boolean ({value})")));
        }
        parsed.unwrap_or(false)
    }

    pub fn text(&self, section: &str, key: &str) -> Option<&'a str> {
        let value = self.input.get(section, key)?;
        self.note(section, key, "Used text");
        Some(value)
    }

    pub fn finish(self) -> String {
        let seen = self.seen.into_inner();
        let mut lines = Vec::new();
        for section in &self.input.sections {
            for (key, _) in &section.entries {
                let pair = (section.name.to_ascii_lowercase(), key.to_ascii_lowercase());
                let status = seen.get(&pair).map_or("Unmapped", String::as_str);
                lines.push(format!("[{}] {} — {status}", section.name, key));
            }
        }
        lines.join("\n")
    }
}
