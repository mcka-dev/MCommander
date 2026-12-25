use std::path::Path;

const MAX_SUGGESTIONS: usize = 40;

fn argument(line: &str) -> Option<(&str, &str, bool)> {
    let trimmed = line.trim_start();
    let (verb, argument) = trimmed.split_once(char::is_whitespace)?;
    if !verb.eq_ignore_ascii_case("cd") {
        return None;
    }
    let mut argument = argument.trim_start();
    if let Some((flag, path)) = argument.split_once(char::is_whitespace)
        && flag.eq_ignore_ascii_case("/d")
    {
        argument = path.trim_start();
    }
    let command = &line[..line.len() - argument.len()];
    let quoted = argument.starts_with('"');
    let path = argument.trim_start_matches('"');
    let path = path.strip_suffix('"').unwrap_or(path);
    if path.contains('"') || path.contains(['*', '?', '|']) {
        return None;
    }
    Some((command, path, quoted))
}

pub(crate) fn supports_automatic(line: &str) -> bool {
    argument(line).is_some_and(|(_, path, _)| {
        let Some((parent, name)) = path.rsplit_once(['\\', '/']) else { return false };
        !name.is_empty() && (Path::new(path).is_absolute() || parent.starts_with('~'))
    })
}

/// Completes the directory argument of an internal cd command.
pub(crate) fn directories(base: &Path, line: &str, automatic: bool) -> Vec<(String, String)> {
    let Some((command, path, quoted)) = argument(line) else { return Vec::new() };
    matching_paths(base, path, automatic).map(|path| {
        let completed = if quoted || path.contains(char::is_whitespace) {
            format!("{command}\"{path}\"")
        } else {
            format!("{command}{path}")
        };
        (path, completed)
    }).collect()
}

pub(crate) fn path_field(base: &Path, path: &str, automatic: bool) -> Vec<(String, String)> {
    let path = path.trim().trim_matches('"');
    matching_paths(base, path, automatic).map(|path| (path.clone(), path)).collect()
}

fn matching_paths<'a>(base: &Path, path: &'a str, automatic: bool) -> impl Iterator<Item = String> + 'a {
    let mut parent = "";
    let mut matches = Vec::new();
    if !path.contains(['"', '*', '?', '|']) && !(automatic && path.ends_with(['\\', '/'])) {
        let split = path.rfind(['\\', '/']).map_or(0, |i| i + 1);
        let (directory, prefix) = path.split_at(split);
        parent = directory;
        matches = matching_entries(base, parent, prefix, automatic);
    }
    matches.into_iter().take(MAX_SUGGESTIONS).map(move |(_, name)| format!("{parent}{name}\\"))
}

fn matching_entries(base: &Path, parent: &str, prefix: &str, automatic: bool) -> Vec<(String, String)> {
    let prefix = prefix.to_lowercase();
    let Some(directory) = crate::vfs::profile_path(parent).map_or_else(
        || Some(crate::vfs::resolve_input_path(base, parent)), Result::ok,
    ) else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(directory) else { return Vec::new() };
    let mut matches = entries.filter_map(Result::ok).filter_map(|entry| {
        let name = entry.file_name().into_string().ok()?;
        let key = name.to_lowercase();
        if !key.starts_with(&prefix) { return None; }
        let kind = entry.file_type().ok()?;
        let directory = kind.is_dir() || kind.is_symlink() && entry.path().is_dir();
        directory.then_some((key, name))
    }).take(4096).collect::<Vec<_>>();
    if automatic && matches.iter().any(|(key, _)| *key == prefix) { return Vec::new(); }
    matches.sort_unstable();
    matches
}
