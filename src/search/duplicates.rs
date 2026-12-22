use crate::checksum::{Algorithm, hash_file};
use std::collections::{BTreeMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

pub const NAME: u8 = 1;
pub const SIZE: u8 = 2;
pub const CONTENT: u8 = 4;

pub fn groups(paths: Vec<PathBuf>, rules: u8, cancel: &AtomicBool) -> io::Result<Vec<Vec<PathBuf>>> {
    let mut by_metadata = BTreeMap::<(String, u64), Vec<PathBuf>>::new();
    let mut seen = HashSet::new();
    let content = rules & CONTENT != 0;
    for path in paths {
        check_cancel(cancel)?;
        let meta = path.symlink_metadata()?;
        if !meta.is_file() || crate::safe_output::is_reparse(&meta) || !seen.insert(path.canonicalize()?) {
            continue;
        }
        let name = if rules & NAME != 0 { path.file_name().unwrap_or_default().to_string_lossy().to_lowercase() } else { String::new() };
        let size = if rules & SIZE != 0 || content { meta.len() } else { 0 };
        by_metadata.entry((name, size)).or_default().push(path);
    }

    let mut out = Vec::new();
    for mut pool in by_metadata.into_values().filter(|files| files.len() > 1) {
        check_cancel(cancel)?;
        pool.sort_unstable();
        if !content {
            out.push(pool);
            continue;
        }
        let mut hashed = BTreeMap::<String, Vec<PathBuf>>::new();
        for path in pool {
            let hash = hash_file(Algorithm::Sha256, &path, Some(cancel))?;
            hashed.entry(hash).or_default().push(path);
        }
        for files in hashed.into_values().filter(|files| files.len() > 1) {
            let mut matching: Vec<Vec<PathBuf>> = Vec::new();
            for path in files {
                let mut existing = None;
                for group in &mut matching {
                    if crate::ops::compare_files_while(&group[0], &path, || !cancel.load(Ordering::Relaxed))?.is_none() {
                        existing = Some(group);
                        break;
                    }
                }
                if let Some(group) = existing { group.push(path); } else { matching.push(vec![path]); }
            }
            out.extend(matching.into_iter().filter(|group| group.len() > 1));
        }
    }
    Ok(out)
}

fn check_cancel(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) { Err(io::ErrorKind::Interrupted.into()) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_duplicates_by_combined_name_size_and_verified_contents() {
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<_> = (0..5).map(|i| {
            let folder = dir.path().join(i.to_string());
            std::fs::create_dir(&folder).unwrap();
            folder.join(if i == 4 { "renamed" } else { "file" })
        }).collect();
        for (path, data) in paths.iter().zip(["aaa", "aaa", "bbb", "aaaa", "aaa"]) {
            std::fs::write(path, data).unwrap();
        }
        let cancel = AtomicBool::new(false);
        assert_eq!(groups(paths.clone(), NAME, &cancel).unwrap(), [paths[..4].to_vec()]);
        assert_eq!(groups(paths.clone(), NAME | SIZE, &cancel).unwrap(), [paths[..3].to_vec()]);
        assert_eq!(groups(paths.clone(), NAME | SIZE | CONTENT, &cancel).unwrap(), [paths[..2].to_vec()]);
        assert_eq!(groups(paths.clone(), CONTENT, &cancel).unwrap(), [vec![paths[0].clone(), paths[1].clone(), paths[4].clone()]]);
        cancel.store(true, Ordering::Relaxed);
        assert!(groups(paths, CONTENT, &cancel).is_err());
    }
}
