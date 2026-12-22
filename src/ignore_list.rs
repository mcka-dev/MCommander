use crate::mask::MaskSet;
use std::path::Path;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct IgnoreList {
    names: Vec<MaskSet>,
    paths: Vec<(String, bool)>,
}

impl IgnoreList {
    pub fn parse(lines: &str) -> Self {
        let mut list = Self::default();
        for line in lines.lines().map(str::trim).filter(|line| !line.is_empty()) {
            let stripped = line.trim_end_matches(['\\', '/']);
            if stripped.contains(['\\', '/']) || line.as_bytes().get(1) == Some(&b':') {
                let path = stripped.replace('/', "\\").replace('"', "");
                list.paths.push((path, stripped.len() != line.len()));
            } else {
                list.names.push(MaskSet::parse(line));
            }
        }
        list
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty() && self.paths.is_empty()
    }

    pub fn hides(&self, path: &Path, is_dir: bool) -> bool {
        self.hides_below(path, is_dir, None)
    }

    pub fn hides_below(&self, path: &Path, is_dir: bool, base: Option<&Path>) -> bool {
        if self.is_empty() { return false; }
        for (index, current) in path.ancestors().enumerate() {
            if base == Some(current) { break; }
            let dir = index != 0 || is_dir;
            if let Some(name) = current.file_name() {
                let name = name.to_string_lossy();
                if self.names.iter().any(|mask| mask.matches(&name, dir)) { return true; }
            }
            if !self.paths.is_empty() {
                let full = current.to_string_lossy();
                let relative = if full.as_bytes().get(1) == Some(&b':') { &full[2..] } else { &full };
                if self.paths.iter().any(|(rule, dirs)| {
                    if *dirs && !dir { return false; }
                    let value = if rule.starts_with('\\') && !rule.starts_with("\\\\") { relative } else { &full };
                    crate::mask::wildcard(rule, value)
                }) { return true; }
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignore_patterns_apply_to_names_full_paths_and_hidden_ancestors() {
        let rules = IgnoreList::parse("*.bak *.old\nC:\\work\\private.txt\n\\scratch\\\ncache\\");
        for (path, dir, expected) in [
            (r"D:\deep\notebook.old", false, true), (r"c:\WORK\private.txt", false, true),
            (r"D:\work\private.txt", false, false), (r"F:\scratch\child.txt", false, true),
            (r"C:\code\cache\build", false, true), (r"C:\code\cache", false, false),
            (r"C:\code\cache", true, true),
        ] {
            assert_eq!(rules.hides(Path::new(path), dir), expected, "{path}");
        }
    }
}
