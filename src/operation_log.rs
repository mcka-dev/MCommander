use crate::ini::Ini;
use crate::ops::{Dest, OpKind, OpRequest, Progress, Source};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const HEADER: &[u8] = b"# MCommander operation log v1\n";
const SECTION: &str = "OperationLog";
pub const TRANSFER: u16 = 2;
pub const DELETE: u16 = 4;
pub const FOLDERS: u16 = 8;
pub const ARCHIVES: u16 = 16;
pub const REMOTE: u16 = 32;

pub(crate) struct Summary<'a> {
    pub title: &'a str,
    pub completed: u64,
    pub total: u64,
    pub bytes: u64,
    pub errors: usize,
    pub cancelled: bool,
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub enabled: bool,
    pub path: String,
    pub flags: u16,
    pub rotation: Rotation,
    pub keep: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rotation {
    Never,
    Daily,
    Size(usize),
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            path: std::env::temp_dir().join("mcommander-operations.log").to_string_lossy().into_owned(),
            flags: TRANSFER | DELETE | FOLDERS | ARCHIVES | REMOTE,
            rotation: Rotation::Never,
            keep: 30,
        }
    }
}

impl Settings {
    pub fn read(ini: &Ini) -> Self {
        let defaults = Self::default();
        let rotation = match ini.get_i64(SECTION, "MaxKiB").unwrap_or(0) {
            -1 => Rotation::Daily,
            n if n > 0 => Rotation::Size(n.clamp(1, 1_000_000) as usize),
            _ => Rotation::Never,
        };
        Self {
            enabled: ini.get_bool(SECTION, "Enabled", false),
            path: ini.get_or(SECTION, "Path", &defaults.path).to_owned(),
            flags: ini.get_i64(SECTION, "Types").and_then(|n| n.try_into().ok()).unwrap_or(defaults.flags),
            rotation,
            keep: ini.get_i64(SECTION, "Keep").unwrap_or(defaults.keep as i64).clamp(1, 1000) as usize,
        }
    }

    pub fn write(&self, ini: &mut Ini) {
        ini.set(SECTION, "Enabled", self.enabled as u8);
        ini.set(SECTION, "Path", &self.path);
        ini.set(SECTION, "Types", self.flags);
        ini.set(SECTION, "MaxKiB", match self.rotation { Rotation::Never => 0, Rotation::Daily => -1, Rotation::Size(n) => n as i64 });
        ini.set(SECTION, "Keep", self.keep);
    }

    pub fn record(&self, job: u64, categories: u16, progress: &Progress) -> io::Result<()> {
        self.record_summary(job, categories, Summary {
            title: &progress.title, completed: progress.files_done, total: progress.files_total,
            bytes: progress.bytes_done, errors: progress.errors.len(), cancelled: progress.cancelled,
        })
    }

    pub(crate) fn record_summary(&self, job: u64, categories: u16, event: Summary<'_>) -> io::Result<()> {
        if !self.enabled || self.flags & categories == 0 {
            return Ok(());
        }
        let now = chrono::Local::now();
        let outcome = match (event.cancelled, event.errors == 0, event.completed) {
            (true, _, _) => "cancelled",
            (false, true, _) => "finished",
            (false, false, 0) => "failed",
            (false, false, _) => "partial failure",
        };
        // Use the fixed operation name and counters. Protocol errors and paths may contain credentials.
        let line = format!("{} job={} {}: {} processed={}/{} bytes={} errors={}\n",
            now.format("%Y-%m-%dT%H:%M:%S%:z"), job, event.title, outcome,
            event.completed, event.total, event.bytes, event.errors);
        self.append(&line, now)
    }

    fn append(&self, line: &str, now: chrono::DateTime<chrono::Local>) -> io::Result<()> {
        let path = PathBuf::from(crate::vfs::expand_env(self.path.trim()));
        let name = path.file_name().and_then(|s| s.to_str()).ok_or_else(|| io::Error::other("Choose a log file name"))?;
        let mut file = match std::fs::OpenOptions::new().append(true).create_new(true).open(&path) {
            Ok(mut file) => {
                file.write_all(HEADER)?;
                file
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let mut file = std::fs::OpenOptions::new().read(true).append(true).open(&path)?;
                let len = file.metadata()?.len();
                if !valid_header(&mut file)? {
                    return Err(io::Error::other("The file is not an MCommander operation log"));
                }
                let rotate = len > HEADER.len() as u64 && match self.rotation {
                    Rotation::Never => false,
                    Rotation::Size(kib) => len.saturating_add(line.len() as u64) > kib as u64 * 1024,
                    Rotation::Daily => {
                        let modified: chrono::DateTime<chrono::Local> = file.metadata()?.modified()?.into();
                        modified.date_naive() < now.date_naive()
                    }
                };
                if rotate {
                    drop(file);
                    file = self.rotate(&path, name, now)?;
                }
                file
            }
            Err(error) => return Err(error),
        };
        file.write_all(line.as_bytes())
    }

    fn rotate(&self, path: &Path, name: &str, now: chrono::DateTime<chrono::Local>) -> io::Result<std::fs::File> {
        let prefix = format!("{name}.mcommander-");
        let snapshot = path.with_file_name(format!("{prefix}{}-{:09}.log", now.format("%Y%m%d-%H%M%S"), now.timestamp_subsec_nanos()));
        // Move only to a free backup name.
        crate::safe_output::move_new(path, &snapshot)?;
        let mut active = std::fs::OpenOptions::new().append(true).create_new(true).open(path)?;
        active.write_all(HEADER)?;
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let mut copies: Vec<_> = std::fs::read_dir(dir)?.filter_map(Result::ok)
            .filter(|item| item.file_name().to_string_lossy().starts_with(&prefix))
            .map(|item| item.path())
            .filter(|p| p.extension().is_some_and(|ext| ext == "log")
                && p.symlink_metadata().is_ok_and(|m| m.is_file() && !m.is_symlink())
                && std::fs::File::open(p).is_ok_and(|mut f| valid_header(&mut f).unwrap_or(false)))
            .collect();
        copies.sort_unstable();
        for old in copies.iter().take(copies.len().saturating_sub(self.keep)) {
            std::fs::remove_file(old)?;
        }
        Ok(active)
    }
}

fn valid_header(file: &mut std::fs::File) -> io::Result<bool> {
    let mut buffer = [0; HEADER.len()];
    match file.read_exact(&mut buffer) {
        Ok(()) => Ok(buffer == HEADER),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(error) => Err(error),
    }
}

pub fn categories(request: &OpRequest) -> u16 {
    let mut flags = match &request.kind {
        OpKind::CreateDir(_) | OpKind::CreateDirs(_) => FOLDERS,
        OpKind::Delete { .. } => request.sources.iter().fold(0, |flags, source| {
            flags | match source {
                Source::Fs(path) if path.is_dir() => FOLDERS,
                Source::Archive { is_dir: true, .. } | Source::Remote { is_dir: true, .. } => FOLDERS,
                _ => DELETE,
            }
        }),
        OpKind::Pack { .. } | OpKind::Unpack { .. } => ARCHIVES,
        OpKind::WebDownload(_) => REMOTE,
        _ => TRANSFER,
    };
    if matches!(request.dest, Some(Dest::Remote { .. })) || request.sources.iter().any(|source| matches!(source, Source::Remote { .. })) {
        flags = REMOTE;
    } else if matches!(request.dest, Some(Dest::Archive { .. })) || request.sources.iter().any(|source| matches!(source, Source::Archive { .. })) {
        flags |= ARCHIVES;
    }
    flags
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deletion_respects_the_file_and_folder_log_categories() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, b"").unwrap();
        let mut request = OpRequest { kind: OpKind::Delete { recycle: false },
            sources: vec![Source::Fs(dir.path().into())], dest: None, mask: String::new() };
        assert_eq!(categories(&request), FOLDERS);
        request.sources.push(Source::Fs(file.clone()));
        assert_eq!(categories(&request), FOLDERS | DELETE);
        request.sources = vec![Source::Fs(file)];
        assert_eq!(categories(&request), DELETE);
    }

    #[test]
    fn rotates_and_prunes_only_owned_log_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("activity.txt");
        let unrelated = dir.path().join("activity.txt.mcommander-other.log");
        std::fs::write(&unrelated, "preserve").unwrap();
        let settings = Settings { path: path.to_string_lossy().into_owned(), rotation: Rotation::Size(1), keep: 1, ..Settings::default() };
        let now = chrono::Local::now();
        let line = "x".repeat(800);
        for n in 0..3 {
            settings.append(&line, now + chrono::Duration::seconds(n)).unwrap();
        }
        assert_eq!(std::fs::read_to_string(unrelated).unwrap(), "preserve");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 3);
        assert_eq!(std::fs::read(&path).unwrap().len(), HEADER.len() + line.len());
    }

    #[test]
    fn masks_operations_and_records_partial_failure_and_cancel_without_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("activity.txt");
        let settings = Settings { enabled: true, path: path.to_string_lossy().into_owned(), flags: TRANSFER, ..Settings::default() };
        let job = crate::ops::Job::start(1, OpRequest {
            kind: OpKind::Copy, sources: vec![], dest: None, mask: "*.*".into(),
        }, egui::Context::default(), None);
        let mut progress = job.progress();
        progress.files_done = 1;
        progress.files_total = 2;
        progress.errors.push("sftp://name:secret@localhost/private".into());
        settings.record(1, REMOTE, &progress).unwrap();
        assert!(!path.exists());
        settings.record(1, TRANSFER, &progress).unwrap();
        progress.cancelled = true;
        settings.record(2, TRANSFER, &progress).unwrap();
        let log = std::fs::read_to_string(path).unwrap();
        assert!(log.contains("partial failure processed=1/2") && log.contains("cancelled processed=1/2"));
        assert!(!log.contains("secret") && !log.contains("private"));
    }
}
