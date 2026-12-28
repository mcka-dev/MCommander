use crate::{rename, vfs::FileEntry};
use std::path::{Component, Path, PathBuf, Prefix};
use std::time::SystemTime;

pub(crate) fn expand(
    input: &str, path: &Path, entry: Option<&FileEntry>, at: SystemTime, exists: impl Fn(&str) -> bool,
) -> Result<Vec<String>, String> {
    let Some(template) = input.strip_prefix('<') else { return split_names(input) };
    if template.contains('|') {
        return Err("Use a counter or a list of names.".into());
    }
    let (range, template) = if let Some((range, rest)) = template.split_once('>') {
        let (first, last) = range.split_once('-').ok_or("Enter a range such as <1-10>.")?;
        let first = first.parse::<i64>().map_err(|_| "Invalid counter range.")?;
        let last = last.parse::<i64>().map_err(|_| "Invalid counter range.")?;
        if first < 0 || last < first || last - first >= 10_000 || last > 999_999_999 {
            return Err("Counter range must contain between 1 and 10000 entries.".into());
        }
        (Some(first..=last), rest)
    } else {
        (None, template)
    };
    let mut blank = FileEntry::parent_entry(None, 0);
    blank.name.clear();
    let mut entry = entry.cloned().unwrap_or(blank);
    entry.modified = Some(at);
    let render = |n: i64, optional: bool, first: bool| -> Result<String, String> {
        let mut expanded = String::new();
        let mut rest = template;
        while let Some(open) = rest.find('[') {
            expanded.push_str(&rest[..open]);
            rest = &rest[open + 1..];
            if let Some(escaped) = rest.strip_prefix('[') {
                expanded.push_str("[[");
                rest = escaped;
                continue;
            }
            let Some((token, tail)) = rest.split_once(']') else {
                return Err("Incomplete placeholder.".into());
            };
            if let Some(parts) = token.strip_prefix('"') {
                let (prefix, postfix) = parts.split_once("\"C\"").ok_or("Invalid formatted counter.")?;
                let postfix = postfix.strip_suffix('"').ok_or("Invalid formatted counter.")?;
                if !first {
                    expanded.push_str(prefix);
                    expanded.push_str(&n.to_string());
                    expanded.push_str(postfix);
                }
            } else if let Some(width) = token.strip_prefix('C') {
                let width = if width.is_empty() { 1 } else {
                    width.strip_prefix(':').and_then(|s| s.parse::<usize>().ok()).filter(|&n| n <= 16)
                        .ok_or("Enter a counter width between 0 and 16.")?
                };
                if !(optional && first) {
                    expanded.push_str(&format!("{n:0width$}"));
                }
            } else {
                expanded.push('[');
                expanded.push_str(token);
                expanded.push(']');
            }
            rest = tail;
        }
        expanded.push_str(rest);
        let name = rename::expand(&expanded, path, &entry, 0, &rename::Rules::default())?;
        if name.trim().is_empty() {
            return Err("The template produced an empty name.".into());
        }
        Ok(name)
    };
    if let Some(range) = range {
        let names = range.enumerate().map(|(i, n)| render(n, false, i == 0)).collect::<Result<Vec<_>, _>>()?;
        let mut seen = std::collections::HashSet::new();
        if !names.iter().all(|name| seen.insert(name.to_lowercase())) {
            return Err("The template produced duplicate names. Add a counter.".into());
        }
        return Ok(names);
    }
    if template.contains("[C") || template.contains("\"C\"") {
        for n in 1..=10_000 {
            let name = render(n, true, n == 1)?;
            if !exists(&name) {
                return Ok(vec![name]);
            }
        }
        return Err("No free name was found.".into());
    }
    Ok(vec![render(1, false, false)?])
}

fn split_names(input: &str) -> Result<Vec<String>, String> {
    if input.trim_start().starts_with('"') {
        let mut names = Vec::new();
        let mut rest = input.trim_start();
        while let Some(quoted) = rest.strip_prefix('"') {
            let (name, tail) = quoted.split_once('"').ok_or("Close each quoted name.")?;
            if name.trim().is_empty() {
                return Err("A name is empty.".into());
            }
            names.push(name.to_owned());
            rest = tail.trim_start_matches(|c: char| c.is_whitespace() || c == '|');
        }
        return if rest.is_empty() { Ok(names) } else { Err("Put each name in double quotes.".into()) };
    }
    let names = input.split('|').map(str::to_owned).collect::<Vec<_>>();
    if input.contains('"') || names.iter().any(|name| name.trim().is_empty()) {
        return Err("Enter a valid name for each item.".into());
    }
    Ok(names)
}

// Validate the whole batch before creating the first file or intermediate directory.
pub(crate) fn local_paths(base: &Path, names: &[String]) -> Result<Vec<PathBuf>, String> {
    names.iter().map(|name| local_path(base, name)).collect()
}

pub(crate) fn local_path(base: &Path, name: &str) -> Result<PathBuf, String> {
    let path = crate::vfs::resolve_input_path(base, name);
    if !path.is_absolute() || path.file_name().is_none()
        || !matches!(path.components().next(), Some(Component::Prefix(p))
            if matches!(p.kind(), Prefix::Disk(_) | Prefix::UNC(..) | Prefix::VerbatimDisk(_) | Prefix::VerbatimUNC(..)))
    {
        return Err("Enter a file or folder name on a drive or share.".into());
    }
    for component in path.strip_prefix(base).unwrap_or(&path).components() {
        if let Component::Normal(part) = component
            && !part.to_str().is_some_and(crate::vfs::valid_file_name)
        {
            return Err(format!("Invalid Windows name \"{}\". Avoid device names, trailing spaces and trailing dots.", part.to_string_lossy()));
        }
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_names_devices_extensions_and_edge_spaces() {
        let base = Path::new(r"C:\test");
        let check = |name: &str| {
            assert!(!crate::vfs::valid_file_name(name), "{name:?}");
            assert!(local_path(base, name).is_err(), "{name:?}");
            assert!(local_path(base, &format!(r"parent\{name}\leaf")).is_err(), "{name:?}");
        };
        for name in ["con", "cOn.txt", "aux", "PRN .txt", "NuL.tar.gz", "conin$", "CONOUT$.dat",
            "file ", "file.", "   ", "a:b.txt", "a?b"]
        {
            check(name);
        }
        for prefix in ["lPt", "Com"] {
            for digit in "123456789¹²³".chars() {
                check(&format!("{prefix}{digit}"));
                check(&format!("{prefix}{digit}.log"));
            }
        }
        for name in ["  имя.txt", "two words", "console", "null", "COM10", "LPT10.txt", "x.prn", ".config"] {
            assert_eq!(local_path(base, name).unwrap(), base.join(name));
        }
        assert!(local_path(base, r"\\.\NUL").is_err());
        assert!(local_path(base, r"\\?\C:\temp\prn").is_err());
        assert_eq!(split_names(" first| second ").unwrap(), [" first", " second "]);
        assert_eq!(split_names(r#"" first" " second ""#).unwrap(), [" first", " second "]);
    }

    #[test]
    fn documented_lists_ranges_padding_and_optional_numbering() {
        let expand = |input| super::expand(input, Path::new(r"C:\test"), None, SystemTime::UNIX_EPOCH, |name| name == "test");
        assert_eq!(expand("first name|second name").unwrap(), ["first name", "second name"]);
        assert_eq!(expand("\"first name\" \"second name\"").unwrap(), ["first name", "second name"]);
        assert_eq!(expand("<5-7>Project [C:3]").unwrap(), ["Project 005", "Project 006", "Project 007"]);
        assert_eq!(expand("<1-3>test[\" (\"C\")\"]").unwrap(), ["test", "test (2)", "test (3)"]);
        assert_eq!(expand("<test[C]").unwrap(), ["test2"]);
        assert!(expand("<1-3>no counter").is_err());
    }
}
