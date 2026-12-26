use crate::{rename, vfs::FileEntry};
use std::path::Path;
use std::time::SystemTime;

pub(crate) fn expand(
    input: &str, path: &Path, entry: Option<&FileEntry>, at: SystemTime, exists: impl Fn(&str) -> bool,
) -> Result<Vec<String>, String> {
    let input = input.trim();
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
    if input.starts_with('"') {
        let mut names = Vec::new();
        let mut rest = input;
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
    let names = input.split('|').map(str::trim).map(str::to_owned).collect::<Vec<_>>();
    if input.contains('"') || names.iter().any(|name| name.is_empty()) {
        return Err("Enter a valid name for each item.".into());
    }
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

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
