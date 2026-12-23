//! Minimal INI reader/writer.
//!
//! Section and key lookups are case-insensitive (like Windows' profile API) but
//! the original spelling and order are preserved on write. Reading detects
//! UTF-16 LE/BE and UTF-8 byte-order marks. Legacy Total Commander settings
//! use the Windows ANSI code page.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default)]
pub struct Section {
    pub name: String,
    pub entries: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default)]
pub struct Ini {
    pub sections: Vec<Section>,
}

impl Ini {
    pub fn parse(text: &str) -> Ini {
        let mut ini = Ini::default();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                ini.sections.push(Section {
                    name: line[1..line.len() - 1].trim().to_string(),
                    entries: Vec::new(),
                });
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            if ini.sections.is_empty() {
                ini.sections.push(Section::default());
            }
            let sec = ini.sections.last_mut().unwrap();
            sec.entries.push((k.trim().to_string(), v.trim().to_string()));
        }
        ini
    }

    pub fn load(path: &Path) -> std::io::Result<Ini> {
        let bytes = std::fs::read(path)?;
        Ok(Ini::parse(&decode_text(&bytes)))
    }

    pub fn load_tc(path: &Path) -> std::io::Result<Ini> {
        let bytes = std::fs::read(path)?;
        Ok(Ini::parse(&decode_tc_text(&bytes, windows::Win32::Globalization::CP_ACP)))
    }

    pub fn load_tc_profile(path: &Path) -> io::Result<(Ini, Vec<PathBuf>)> {
        const GLOBAL_EXCEPTIONS: &[&str] = &[
            "Configuration", "Layout", "Packer", "Confirmation", "Extensions", "Associations",
            "Shortcuts", "ShortcutsWin", "PackerPlugins", "FileSystemPlugins", "ListerPlugins", "ContentPlugins",
        ];
        let main = Self::load_tc(path)?;
        let dir = path.parent().unwrap_or(Path::new("."));
        let resolve = |value: &str| dir.join(crate::vfs::expand_env(value.trim_matches('"')));
        let alternate = main.get("Configuration", "AlternateUserIni").filter(|s| !s.is_empty()).map(resolve);
        let mut files = std::collections::HashMap::new();
        let mut failed = Vec::new();
        let mut load = |p: &Path| -> Option<Ini> {
            files.entry(p.to_path_buf()).or_insert_with(|| match Self::load_tc(p) {
                Ok(ini) => Some(ini),
                Err(_) => {
                    failed.push(p.to_owned());
                    None
                }
            }).clone()
        };
        let mut result = main.clone();
        for section in &mut result.sections {
            let redirect = section.get("RedirectSection");
            let globally_redirected = !GLOBAL_EXCEPTIONS.iter().any(|name| section.name.eq_ignore_ascii_case(name));
            let target = match redirect {
                Some("0") => None,
                Some("1") => alternate.clone(),
                Some(other) if !other.is_empty() => Some(resolve(other)),
                _ if globally_redirected => alternate.clone(),
                _ => None,
            };
            if let Some(target) = target {
                // A missing redirected section is empty. The main copy can
                // contain old settings left over before the redirection.
                let library = load(&target);
                let source = library.as_ref().and_then(|ini| ini.section(&section.name));
                let reserved = section.name.eq_ignore_ascii_case("Configuration").then(|| {
                    ["AlternateUserIni", "UseIniInProgramDir"].into_iter().filter_map(|key| {
                        section.get(key).map(|value| (key.to_owned(), value.to_owned()))
                    }).collect::<Vec<_>>()
                }).unwrap_or_default();
                section.entries = source.map_or_else(Vec::new, |s| s.entries.clone());
                if section.name.eq_ignore_ascii_case("Configuration") {
                    section.entries.retain(|(key, _)| !key.eq_ignore_ascii_case("AlternateUserIni") && !key.eq_ignore_ascii_case("UseIniInProgramDir"));
                    section.entries.extend(reserved);
                }
            }
            section.entries.retain(|(k, _)| !k.eq_ignore_ascii_case("RedirectSection"));
        }
        if let Some(path) = alternate && let Some(library) = load(&path) {
            for mut section in library.sections {
                if result.section(&section.name).is_none() && !GLOBAL_EXCEPTIONS.iter().any(|name| section.name.eq_ignore_ascii_case(name)) {
                    section.entries.retain(|(k, _)| !k.eq_ignore_ascii_case("RedirectSection"));
                    result.sections.push(section);
                }
            }
        }
        Ok((result, failed))
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        self.save_as(path, false)
    }

    pub(crate) fn save_utf16(&self, path: &Path) -> io::Result<()> {
        self.save_as(path, true)
    }

    fn save_as(&self, path: &Path, unicode: bool) -> io::Result<()> {
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir)?;
        let (mut file, temp) = crate::archive::temp_output(dir)?;
        if unicode {
            let mut bytes = vec![0xFF, 0xFE];
            bytes.extend(self.to_string().encode_utf16().flat_map(u16::to_le_bytes));
            file.write_all(&bytes)?;
        } else {
            write!(file, "{self}")?;
        }
        file.sync_all()?;
        drop(file);
        crate::safe_output::replace(&temp, path)
    }

    pub fn section(&self, name: &str) -> Option<&Section> {
        self.sections.iter().find(|s| s.name.eq_ignore_ascii_case(name))
    }

    pub fn section_mut(&mut self, name: &str) -> &mut Section {
        if let Some(i) = self.sections.iter().position(|s| s.name.eq_ignore_ascii_case(name)) {
            return &mut self.sections[i];
        }
        self.sections.push(Section { name: name.to_string(), entries: Vec::new() });
        self.sections.last_mut().unwrap()
    }

    pub fn get(&self, section: &str, key: &str) -> Option<&str> {
        self.section(section)?.get(key)
    }

    pub fn get_or<'a>(&'a self, section: &str, key: &str, default: &'a str) -> &'a str {
        self.get(section, key).unwrap_or(default)
    }

    pub fn get_i64(&self, section: &str, key: &str) -> Option<i64> {
        self.get(section, key)?.trim().parse().ok()
    }

    pub fn get_bool(&self, section: &str, key: &str, default: bool) -> bool {
        match self.get(section, key).map(str::trim) {
            Some("1") | Some("true") | Some("yes") => true,
            Some("0") | Some("false") | Some("no") => false,
            _ => default,
        }
    }

    pub fn set(&mut self, section: &str, key: &str, value: impl ToString) {
        self.section_mut(section).set(key, value.to_string());
    }
}

impl std::fmt::Display for Ini {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for s in &self.sections {
            if !s.name.is_empty() {
                writeln!(f, "[{}]", s.name)?;
            }
            for (k, v) in &s.entries {
                writeln!(f, "{k}={v}")?;
            }
        }
        Ok(())
    }
}

impl Section {
    pub(crate) fn indexed(&self, prefix: &str, suffix: &str) -> Vec<(usize, &str, &str)> {
        let mut rows: Vec<_> = self.entries.iter().filter_map(|(key, value)| {
            let end = key.len().checked_sub(suffix.len())?;
            if !key.get(..prefix.len())?.eq_ignore_ascii_case(prefix) || !key.get(end..)?.eq_ignore_ascii_case(suffix) {
                return None;
            }
            let digits = key.get(prefix.len()..end)?;
            if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            Some((digits.parse().ok()?, key.as_str(), value.as_str()))
        }).collect();
        rows.sort_by_key(|row| row.0);
        rows.dedup_by_key(|row| row.0);
        rows
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    pub fn set(&mut self, key: &str, value: String) {
        if let Some(e) = self.entries.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(key)) {
            e.1 = value;
        } else {
            self.entries.push((key.to_string(), value));
        }
    }
}

/// Decodes a text file of unknown encoding (BOM sniffing, then UTF-8, then ANSI).
pub fn decode_text(bytes: &[u8]) -> String {
    decode_unicode(bytes).unwrap_or_else(|| {
        let ansi = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        encoding_rs::WINDOWS_1252.decode(ansi).0.into_owned()
    })
}

fn decode_unicode(bytes: &[u8]) -> Option<String> {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return Some(encoding_rs::UTF_16LE.decode_with_bom_removal(bytes).0.into_owned());
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return Some(encoding_rs::UTF_16BE.decode_with_bom_removal(bytes).0.into_owned());
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    std::str::from_utf8(bytes).ok().map(str::to_owned)
}

pub(crate) fn decode_tc_text(bytes: &[u8], code_page: u32) -> String {
    use windows::Win32::Globalization::{MB_ERR_INVALID_CHARS, MultiByteToWideChar};

    if let Some(text) = decode_unicode(bytes) {
        return text;
    }
    if let Some(utf8) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(utf8).into_owned();
    }
    if i32::try_from(bytes.len()).is_ok() {
        let size = unsafe { MultiByteToWideChar(code_page, MB_ERR_INVALID_CHARS, bytes, None) };
        if size > 0 {
            let mut utf16 = vec![0; size as usize];
            let written = unsafe { MultiByteToWideChar(code_page, MB_ERR_INVALID_CHARS, bytes, Some(&mut utf16)) };
            if written == size {
                return String::from_utf16_lossy(&utf16);
            }
        }
    }
    encoding_rs::WINDOWS_1252.decode(bytes).0.into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tc_profile_honors_explicit_global_and_cancelled_redirections_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("wincmd.ini");
        std::fs::write(&root, "[Configuration]\nAlternateUserIni=user.ini\nRedirectSection=desk.ini\nUseIniInProgramDir=7\n[DirMenu]\nRedirectSection=0\nmenu1=main\n[SearchName]\n0=stale\n[Focused]\nRedirectSection=missing.ini\nold=ignored\n").unwrap();
        std::fs::write(dir.path().join("user.ini"), "[SearchName]\nRedirectSection=another.ini\n0=correct\n[Command line history]\n0=cd work\n[Layout]\nKeep=1\n").unwrap();
        std::fs::write(dir.path().join("desk.ini"), "[Configuration]\nDarkMode=2\nUseIniInProgramDir=0\n").unwrap();
        let (ini, missing) = Ini::load_tc_profile(&root).unwrap();
        assert_eq!(missing, [dir.path().join("missing.ini")]);
        assert_eq!(ini.get("Configuration", "DarkMode"), Some("2"));
        assert_eq!(ini.get("Configuration", "UseIniInProgramDir"), Some("7"));
        assert_eq!(ini.get("DirMenu", "menu1"), Some("main"));
        assert_eq!(ini.get("SearchName", "0"), Some("correct"));
        assert_eq!(ini.get("SearchName", "RedirectSection"), None);
        assert_eq!(ini.get("Command line history", "0"), Some("cd work"));
        assert_eq!(ini.get("Layout", "Keep"), None);
        assert_eq!(ini.get("Focused", "old"), None);
    }

    #[test]
    fn parse_and_lookup_is_case_insensitive() {
        let ini = Ini::parse("[Configuration]\nAltSearch=2\n; comment\n[left]\npath=d:\\Work\\\n");
        assert_eq!(ini.get("configuration", "altsearch"), Some("2"));
        assert_eq!(ini.get("LEFT", "Path"), Some("d:\\Work\\"));
        assert_eq!(ini.get_i64("Configuration", "AltSearch"), Some(2));
        assert!(ini.get("missing", "x").is_none());
    }

    #[test]
    fn set_preserves_order_and_round_trips() {
        let mut ini = Ini::default();
        ini.set("A", "one", 1);
        ini.set("A", "two", "2");
        ini.set("a", "ONE", 11);
        let text = ini.to_string();
        assert_eq!(text, "[A]\none=11\ntwo=2\n");
        let back = Ini::parse(&text);
        assert_eq!(back.get("A", "one"), Some("11"));
    }

    #[test]
    fn decodes_utf16_and_ansi() {
        let mut utf16 = vec![0xFF, 0xFE];
        for u in "[S]\nk=v\u{e5}".encode_utf16() {
            utf16.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(decode_text(&utf16), "[S]\nk=v\u{e5}");
        assert_eq!(decode_text(b"k=v\xe5"), "k=v\u{e5}");
        assert_eq!(decode_text("k=\u{e5}".as_bytes()), "k=\u{e5}");
    }

    #[test]
    fn total_commander_reads_unicode_and_the_supplied_ansi_code_page() {
        let text = "[SearchName]\r\n0=Passengers\r\n1=Пассажиры\r\n";
        let (ansi, _, errors) = encoding_rs::WINDOWS_1251.encode(text);
        assert!(!errors);
        assert_eq!(decode_tc_text(&ansi, 1251), text);
        assert_ne!(decode_text(&ansi), text);
        assert_eq!(decode_tc_text(text.as_bytes(), 1252), text);

        let mut utf8 = vec![0xEF, 0xBB, 0xBF];
        utf8.extend_from_slice(text.as_bytes());
        let mut utf16 = vec![0xFF, 0xFE];
        utf16.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(decode_tc_text(&utf8, 1252), text);
        assert_eq!(decode_tc_text(&utf16, 1252), text);
        assert_eq!(decode_tc_text(b"0=caf\xe9", 1252), "0=café");
    }
}
