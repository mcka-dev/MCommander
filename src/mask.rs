//! Wildcard masks (`*.txt *.doc | *.bak`) and TC-style rename masks.

mod quick;
pub(crate) use quick::literal_followers;

pub(crate) fn quick_pattern(pattern: String) -> impl Fn(&str) -> bool {
    quick::matcher(pattern.to_lowercase())
}

/// Case-insensitive DOS-style wildcard match with `*` and `?`.
/// As in Windows, `*.*` matches every name and `name.*` also matches `name`.
pub fn wildcard(pattern: &str, name: &str) -> bool {
    let lower = (!pattern.is_ascii()).then(|| pattern.to_lowercase());
    wildcard_lowered(lower.as_deref().unwrap_or(pattern), name)
}

fn wildcard_lowered(p: &str, name: &str) -> bool {
    if p == "*" || p == "*.*" {
        return true;
    }
    // A literal ASCII suffix needs no case conversion of the Unicode stem.
    if let Some(ext) = p.strip_prefix("*.")
        && ext.is_ascii() && !ext.contains(['*', '?', '.'])
        && let Some((_, actual)) = name.rsplit_once('.') && actual.is_ascii()
    {
        return ext.eq_ignore_ascii_case(actual);
    }
    // Fold ASCII while comparing. Keep Rust's full Unicode lowercase semantics
    // (including expansions and contextual Greek sigma) for other names.
    let name_lower = (!name.is_ascii()).then(|| name.to_lowercase());
    wildcard_folded(p, name_lower.as_deref().unwrap_or(name))
}

fn wildcard_folded(p: &str, n: &str) -> bool {
    if matches(p, n) {
        return true;
    }
    // "readme.*" should also match "readme" (no extension).
    if let Some(stem) = p.strip_suffix(".*") && !n.contains('.') {
        return matches(stem, n);
    }
    false
}

fn matches(mut p: &str, mut n: &str) -> bool {
    if let Some(suffix) = p.strip_prefix('*') && !suffix.contains(['*', '?']) {
        return n.len() >= suffix.len() && n.as_bytes()[n.len()-suffix.len()..].eq_ignore_ascii_case(suffix.as_bytes());
    }
    // Keep UTF-8 boundaries when '?' or backtracking consumes one character.
    let mut star = None;
    while let Some(c) = n.chars().next() {
        if p == "*" { return true; }
        if let Some(ch) = p.chars().next() && (ch == '?' || ch.eq_ignore_ascii_case(&c)) {
            p = &p[ch.len_utf8()..];
            n = &n[c.len_utf8()..];
        } else if let Some(rest) = p.strip_prefix('*') {
            p = rest;
            star = Some((p, n));
        } else if let Some((rest, prev)) = star {
            let Some(ch) = prev.chars().next() else { return false };
            p = rest;
            n = &prev[ch.len_utf8()..];
            star = Some((p, n));
        } else {
            return false;
        }
    }
    p.trim_start_matches('*').is_empty()
}

/// A set of include and exclude patterns, e.g. `*.rs;*.toml | target\`.
/// Patterns ending in a backslash only apply to directories.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MaskSet {
    include: Vec<String>,
    exclude: Vec<String>,
}

impl MaskSet {
    pub fn parse(spec: &str) -> MaskSet {
        let (inc, exc) = spec.split_once('|').unwrap_or((spec, ""));
        let split = |s: &str| -> Vec<String> {
            split_patterns(s).into_iter().filter(|p| !p.is_empty()).collect()
        };
        let mut include = split(inc);
        if include.is_empty() {
            include.push("*".to_string());
        }
        MaskSet { include, exclude: split(exc) }
    }

    /// Like [`MaskSet::parse`] but patterns without wildcards match anywhere
    /// in the name (quick filter / search behaviour).
    pub fn parse_loose(spec: &str) -> MaskSet {
        let mut m = MaskSet::parse(spec);
        for p in m.include.iter_mut() {
            if !p.contains('*') && !p.contains('?') && !p.ends_with('\\') {
                *p = format!("*{p}*");
            }
        }
        m
    }

    pub fn matches(&self, name: &str, is_dir: bool) -> bool {
        let hit = |pats: &[String]| {
            pats.iter().any(|p| match p.strip_suffix('\\') {
                Some(dir_pat) => is_dir && wildcard(dir_pat, name),
                None => wildcard(p, name),
            })
        };
        // Directory-only include patterns must not hide plain files and vice versa:
        // a file is included when any non-directory pattern matches.
        let included = if is_dir {
            hit(&self.include)
        } else {
            self.include.iter().filter(|p| !p.ends_with('\\')).any(|p| wildcard(p, name))
        };
        included && !hit(&self.exclude)
    }

    pub fn allows_directory(&self, name: &str) -> bool {
        !self.exclude.iter().filter_map(|pattern| pattern.strip_suffix('\\')).any(|pattern| wildcard(pattern, name))
    }
}

#[derive(Default)]
pub(crate) struct TransferDirectories {
    related: Option<String>,
    include: Vec<DirectoryPattern>,
    exclude: Vec<DirectoryPattern>,
    include_files: Vec<(DirectoryPattern, String)>,
    exclude_files: Vec<(DirectoryPattern, String)>,
    plain_files: MaskSet,
    pub(crate) exclude_root_files: bool,
    pub(crate) skip_empty: bool,
}

struct DirectoryPattern {
    parts: Vec<String>,
    rooted: bool,
    recursive: bool,
}

impl DirectoryPattern {
    fn parse(pattern: &str) -> Self {
        let rooted = pattern.starts_with(['\\', '/']);
        let mut parts: Vec<_> = pattern.split(['\\', '/']).filter(|p| !p.is_empty()).map(str::to_owned).collect();
        let recursive = parts.last().is_some_and(|part| part == "**");
        if recursive { parts.pop(); }
        Self { parts, rooted, recursive }
    }

    fn matches(&self, path: &[&str], inherit: bool) -> bool {
        let len = self.parts.len();
        if len == 0 { return self.recursive || self.rooted && path.is_empty(); }
        if path.len() < len { return false; }
        let first = if inherit || self.recursive || self.rooted { 0 } else { path.len() - len };
        let last = if self.rooted { 0 } else { path.len() - len };
        (first..=last).any(|start| {
            ((inherit || self.recursive) || start + len == path.len())
                && self.parts.iter().zip(&path[start..start + len]).all(|(pattern, name)| wildcard(pattern, name))
        })
    }
}

impl TransferDirectories {
    pub(crate) fn parse(spec: &str) -> Self {
        let (include, exclude) = spec.split_once('|').unwrap_or((spec, ""));
        let mut files = MaskSet::default();
        let mut dirs = Self::default();
        let include = if let Some((primary, related)) = include.split_once('>') {
            dirs.related = Some(related.trim().to_owned());
            primary
        } else {
            include
        };
        for (text, excluded) in [(include, false), (exclude, true)] {
            for pattern in split_patterns(text) {
                if pattern.ends_with(['\\', '/']) {
                    if excluded && matches!(pattern.as_str(), "\\" | "/") {
                        dirs.exclude_root_files = true;
                    } else if excluded && matches!(pattern.as_str(), "**\\" | "**/") {
                        dirs.skip_empty = true;
                    } else if excluded {
                        dirs.exclude.push(DirectoryPattern::parse(&pattern));
                    } else {
                        dirs.include.push(DirectoryPattern::parse(&pattern));
                    }
                } else if let Some((directory, filename)) = pattern.rsplit_once(['\\', '/']) {
                    let directory = if directory.is_empty() { "\\" } else { directory };
                    let parts = (DirectoryPattern::parse(directory), filename.to_owned());
                    if excluded { dirs.exclude_files.push(parts); }
                    else { dirs.include_files.push(parts); }
                } else if excluded {
                    files.exclude.push(pattern);
                } else {
                    files.include.push(pattern);
                }
            }
        }
        if files.include.is_empty() && dirs.include_files.is_empty() { files.include.push("*".into()); }
        dirs.plain_files = files;
        dirs
    }

    pub(crate) fn excludes(&self, directory: &str) -> bool {
        if self.exclude.is_empty() { return false; }
        let parts: Vec<_> = directory.split(['\\', '/']).filter(|part| !part.is_empty()).collect();
        self.exclude.iter().any(|pattern| pattern.matches(&parts, true))
    }

    pub(crate) fn includes(&self, directory: &str) -> bool {
        if directory.is_empty() { return !self.exclude_root_files; }
        if self.include.is_empty() { return true; }
        let parts: Vec<_> = directory.split(['\\', '/']).filter(|part| !part.is_empty()).collect();
        self.include.iter().any(|pattern| pattern.matches(&parts, false))
    }

    pub(crate) fn includes_file(&self, directory: &str, filename: &str) -> bool {
        if !self.includes(directory) || self.excludes(directory) {
            return false;
        }
        let parts: Vec<_> = directory.split(['\\', '/']).filter(|part| !part.is_empty()).collect();
        let matches = |patterns: &[(DirectoryPattern, String)]| patterns.iter().any(|(directory, name)| {
            directory.matches(&parts, false) && wildcard(name, filename)
        });
        let plain = &self.plain_files;
        let path_filter = !self.include_files.is_empty() || !self.exclude_files.is_empty();
        if !path_filter && plain.include.is_empty() && plain.exclude.is_empty() {
            return true;
        }
        (self.related.is_some() || plain.include.iter().any(|pattern| wildcard(pattern, filename)) || matches(&self.include_files))
            && !plain.exclude.iter().any(|pattern| wildcard(pattern, filename)) && !matches(&self.exclude_files)
    }

    /// Only pair files that survived the selection and exclusions in the same source folder.
    pub(crate) fn related_paths<'a>(&self, paths: impl Iterator<Item = &'a std::path::Path>) -> Option<std::collections::HashSet<std::path::PathBuf>> {
        let related = self.related.as_ref()?;
        let mut selected = std::collections::HashSet::new();
        for path in paths {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
            if self.plain_files.matches(name, false) {
                selected.insert(path.with_file_name(name.to_lowercase()));
                selected.insert(path.with_file_name(apply_rename_mask(related, name).to_lowercase()));
            }
        }
        Some(selected)
    }

    pub(crate) fn selected_path(paths: &std::collections::HashSet<std::path::PathBuf>, path: &std::path::Path) -> bool {
        path.file_name().is_some_and(|name| paths.contains(&path.with_file_name(name.to_string_lossy().to_lowercase())))
    }
}

/// Splits on spaces and semicolons while honouring double quotes.
fn split_patterns(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in s.chars() {
        match c {
            '"' => quoted = !quoted,
            ' ' | ';' if !quoted => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Applies a TC copy/move target mask (`*.*`, `*.bak`, `h?.txt`, `start_**`)
/// to a file name. Name and extension parts are processed separately.
pub fn apply_rename_mask(mask: &str, name: &str) -> String {
    if mask.is_empty() || mask == "*.*" || mask == "*" {
        return name.to_string();
    }
    let (mask_name, mask_ext) = match mask.rfind('.') {
        Some(i) => (&mask[..i], Some(&mask[i + 1..])),
        None => (mask, None),
    };
    let (src_name, src_ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i + 1..]),
        _ => (name, ""),
    };
    let mut out = apply_part(mask_name, src_name);
    match mask_ext {
        Some(m) => {
            let ext = apply_part(m, src_ext);
            if !ext.is_empty() {
                out.push('.');
                out.push_str(&ext);
            }
        }
        None => {}
    }
    out
}

fn apply_part(mask: &str, src: &str) -> String {
    let m: Vec<char> = mask.chars().collect();
    let s: Vec<char> = src.chars().collect();
    let mut out = String::new();
    let mut pos = 0usize;
    let mut i = 0usize;
    while i < m.len() {
        match m[i] {
            '*' if m.get(i + 1) == Some(&'*') => {
                // "start**": insert the whole source part.
                out.extend(&s);
                pos = s.len();
                i += 2;
                continue;
            }
            '*' if m.get(i + 1) == Some(&'?') => {
                // "*?": reset the position in the source name.
                pos = 0;
                i += 2;
                continue;
            }
            '*' => {
                if pos < s.len() {
                    out.extend(&s[pos..]);
                }
                pos = s.len();
            }
            '?' => {
                if let Some(c) = s.get(pos) {
                    out.push(*c);
                }
                pos += 1;
            }
            c => {
                out.push(c);
                pos += 1;
            }
        }
        i += 1;
    }
    out
}

/// True when the string contains wildcard characters.
pub fn has_wildcards(s: &str) -> bool {
    s.contains('*') || s.contains('?')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_keeps_unicode_boundaries_case_expansions_and_dos_extensions() {
        for (pattern, name, expected) in [
            ("*?.TXT", "файл😀.txt", true), ("?.txt", "😀.txt", true),
            ("*.rs", "дЯ", false), ("**Б*?*.txt", "аБя.TXT", true),
            ("?x", "İx", false), ("??x", "İx", true), ("ΟΣ", "ος", true),
            ("*.ПНГ", "имя.пнг", true), ("*.txt", "док.txt.bak", false),
            ("Отчет.*", "ОТЧЕТ", true), ("*7.*", "а7", true), ("*?*", "", false),
        ] {
            assert_eq!(wildcard(pattern, name), expected, "{pattern} / {name}");
        }
    }

    #[test]
    fn wildcard_basics() {
        assert!(wildcard("*.txt", "README.TXT"));
        assert!(!wildcard("*.txt", "readme.md"));
        assert!(wildcard("*.*", "Makefile"));
        assert!(wildcard("read??.md", "readme.md"));
        assert!(wildcard("Makefile.*", "Makefile"));
        assert!(wildcard("*a*b*", "xxaYYbzz"));
        assert!(!wildcard("a*b", "acbd"));
    }

    #[test]
    fn mask_sets_with_exclusions() {
        let m = MaskSet::parse("*.* | *.bak *.old");
        assert!(m.matches("x.txt", false));
        assert!(!m.matches("x.bak", false));
        let m = MaskSet::parse("*.rs;*.toml");
        assert!(m.matches("main.rs", false));
        assert!(m.matches("Cargo.toml", false));
        assert!(!m.matches("a.md", false));
        let m = MaskSet::parse("* | target\\");
        assert!(!m.matches("target", true));
        assert!(m.matches("target", false));
        assert!(m.matches("src", true));
        assert!(MaskSet::parse("").matches("anything.x", false));
    }

    #[test]
    fn loose_masks_match_substrings() {
        let m = MaskSet::parse_loose("mand");
        assert!(m.matches("MCommander", true));
        assert!(!m.matches("Alarm", true));
    }

    #[test]
    fn rename_masks_follow_tc_help_examples() {
        assert_eq!(apply_rename_mask("*.*", "test.txt"), "test.txt");
        assert_eq!(apply_rename_mask("h?.txt", "test.txt"), "he.txt");
        assert_eq!(apply_rename_mask("f*.txt", "test.txt"), "fest.txt");
        assert_eq!(apply_rename_mask("F*Rest.*", "test.ext"), "FestRest.ext");
        assert_eq!(apply_rename_mask("start_**_rest.*", "test.txt"), "start_test_rest.txt");
        assert_eq!(apply_rename_mask("start_*?do*_rest.*", "name.txt"), "start_dome_rest.txt");
        assert_eq!(apply_rename_mask("*.bak", "a.txt"), "a.bak");
        assert_eq!(apply_rename_mask("new.txt", "a.md"), "new.txt");
    }
}
