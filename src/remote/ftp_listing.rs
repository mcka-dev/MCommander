//! Custom, site-scoped FTP LIST formats with a shared parser for preview and transfers.

use super::RemoteEntry;
use regex::{Regex, RegexBuilder};
use std::io;
use std::time::{Duration, SystemTime};

pub(crate) struct Pattern(Regex);

impl Pattern {
    pub(crate) fn compile(value: &str) -> io::Result<Option<Self>> {
        if value.trim().is_empty() { return Ok(None); }
        if value.len() > 4096 || value.contains(['\n', '\r']) {
            return Err(invalid("Enter a single pattern of at most 4096 bytes."));
        }
        let value = format!(r"\A(?:{value})\z");
        let regex = RegexBuilder::new(&value).size_limit(1024 * 1024).build().map_err(io::Error::other)?;
        if !regex.capture_names().flatten().any(|name| name == "name") {
            return Err(invalid("The pattern needs a named capture called name."));
        }
        Ok(Some(Self(regex)))
    }

    pub(crate) fn parse(&self, line: &str, offset: i16) -> io::Result<Option<RemoteEntry>> {
        let line = line.trim_end_matches(['\r', '\n']);
        if line.trim().is_empty() { return Ok(None); }
        let fields = self.0.captures(line).ok_or_else(|| invalid("The line does not match the custom FTP LIST pattern."))?;
        if fields.name("skip").is_some() { return Ok(None); }
        let field = |key| fields.name(key).map(|value| value.as_str());
        let name = field("name").filter(|name| !name.is_empty() && !name.contains(['\0', '\r', '\n', '/', '\\']))
            .ok_or_else(|| invalid("The LIST line has an invalid or missing name."))?;
        if matches!(name, "." | "..") { return Ok(None); }
        let kind = field("type").unwrap_or("file").to_ascii_lowercase();
        let (is_dir, is_link) = match kind.as_str() {
            "d" | "dir" | "<dir>" => (true, false),
            "-" | "f" | "file" => (false, false),
            "l" | "link" => (true, true),
            _ => return Err(invalid("The LIST line has an unknown item type.")),
        };
        let size = match field("size") {
            Some(size) => size.parse().map_err(|_| invalid("The LIST line has an invalid size."))?,
            None if is_dir => 0,
            None => return Err(invalid("The LIST line needs a size for files.")),
        };
        let modified = field("modified").map(|value| {
            chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S")
                .or_else(|_| chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S"))
                .map(|date| date.and_utc().into()).map_err(|_| invalid("The LIST line has an invalid timestamp."))
        }).transpose()?;
        Ok(Some(RemoteEntry { name: name.into(), is_dir, is_link, size, modified: time_to_utc(modified, offset), mode: None }))
    }
}

pub(crate) fn time_to_utc(time: Option<SystemTime>, offset: i16) -> Option<SystemTime> {
    let correction = Duration::from_secs(u64::from(offset.unsigned_abs()) * 60);
    if offset >= 0 { time?.checked_sub(correction) } else { time?.checked_add(correction) }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_ftp_listing_previews_names_timestamps_and_explicit_headers() {
        let pattern = Pattern::compile(r"(?P<skip>total [0-9]+)|(?P<type>file|dir)\|(?P<size>[0-9]+)\|(?P<modified>[^|]+)\|(?P<name>.+)").unwrap().unwrap();
        assert!(pattern.parse("total 4", 120).unwrap().is_none());
        let entry = pattern.parse("file|12|2026-03-08 02:40:00|한글 Ⅳ.txt", 120).unwrap().unwrap();
        assert_eq!((entry.name.as_str(), entry.size, entry.is_dir), ("한글 Ⅳ.txt", 12, false));
        let modified: chrono::DateTime<chrono::Utc> = entry.modified.unwrap().into();
        assert_eq!(modified.to_rfc3339(), "2026-03-08T00:40:00+00:00");
        assert!(pattern.parse("bad line", 0).is_err());
        assert!(pattern.parse("file|12|bad date|one.txt", 0).is_err());
        assert!(pattern.parse("file|12|2026-03-08 02:40:00|../one.txt", 0).is_err());
        assert!(Pattern::compile(".*").is_err());
    }
}
