use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

pub fn decode(file: &Path) -> io::Result<String> {
    let bytes = std::fs::read(file)?;
    Ok(crate::ini::decode_tc_text(&bytes, windows::Win32::Globalization::CP_ACP))
}

pub fn load(file: &Path, base: &Path) -> io::Result<(Vec<PathBuf>, usize)> {
    let list = decode(file)?;
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    let mut missing = 0;
    for line in list.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let path = crate::vfs::resolve_input_path(base, line.trim_matches('"'));
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name.contains(['*', '?']) {
            let mut matches: Vec<_> = path.parent().and_then(|dir| std::fs::read_dir(dir).ok())
                .into_iter().flatten().filter_map(Result::ok)
                .filter(|entry| crate::mask::wildcard(&name, &entry.file_name().to_string_lossy()))
                .map(|entry| entry.path()).collect();
            missing += usize::from(matches.is_empty());
            matches.sort_unstable();
            items.extend(matches.into_iter().filter(|path| seen.insert(path.clone())));
        } else if path.try_exists().unwrap_or(false) {
            if seen.insert(path.clone()) {
                items.push(path);
            }
        } else {
            missing += 1;
        }
    }
    Ok((items, missing))
}

pub fn save(path: &Path, text: &str, ansi: bool) -> io::Result<()> {
    use std::io::Write;
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let (mut output, temp) = crate::archive::temp_output(dir)?;
    let bytes = if ansi {
        crate::params::legacy_encode(text, false)
    } else {
        [0xFF, 0xFE].into_iter().chain(text.encode_utf16().flat_map(u16::to_le_bytes)).collect()
    };
    output.write_all(&bytes)?;
    output.sync_all()?;
    drop(output);
    crate::safe_output::replace(&temp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_unicode_and_resolves_relative_and_wildcard_entries() {
        let root = tempfile::tempdir().unwrap();
        let name = "два слова.txt";
        std::fs::write(root.path().join(name), "").unwrap();
        let file = root.path().join("list");
        let mut bytes = vec![0xff, 0xfe];
        bytes.extend(format!("\"{name}\"\r\n*.txt\r\nmissing\r\n").encode_utf16().flat_map(u16::to_le_bytes));
        std::fs::write(&file, bytes).unwrap();
        assert_eq!(load(&file, root.path()).unwrap(), (vec![root.path().join(name)], 1));
    }

    #[test]
    fn selection_lists_round_trip_utf16_and_windows_ansi() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("files.txt");
        save(&path, "Работа 1.txt\r\nα.bin\r\n", false).unwrap();
        assert_eq!(decode(&path).unwrap(), "Работа 1.txt\r\nα.bin\r\n");
        save(&path, "hello.txt\r\n", true).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"hello.txt\r\n");
    }
}
