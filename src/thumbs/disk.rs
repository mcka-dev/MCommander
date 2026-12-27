use crate::win::IconImage;
use std::io::{BufReader, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAGIC: &[u8; 8] = b"MCTHMB01";
const EDGE_LIMIT: usize = 768;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DiskCache {
    directory: PathBuf,
    budget: u64,
}

impl DiskCache {
    pub fn new(base: PathBuf, max_mib: usize) -> Self {
        Self { directory: base.join("mcommander-thumbnails-v1"), budget: max_mib as u64 * 1024 * 1024 }
    }

    fn file(&self, path: &Path, time: SystemTime, resolution: i32) -> PathBuf {
        let mut hash = blake3::Hasher::new();
        for unit in path.as_os_str().encode_wide() {
            hash.update(&unit.to_le_bytes());
        }
        let time = time.duration_since(UNIX_EPOCH).map_or_else(|error| -(error.duration().as_nanos() as i128), |time| time.as_nanos() as i128);
        hash.update(&time.to_le_bytes());
        hash.update(&resolution.to_le_bytes());
        self.directory.join(format!("{}.rgba", hash.finalize().to_hex()))
    }

    pub fn read(&self, path: &Path, time: SystemTime, resolution: i32) -> Option<IconImage> {
        let file = std::fs::File::open(self.file(path, time, resolution)).ok()?;
        let len = file.metadata().ok()?.len();
        let mut reader = BufReader::new(file);
        let mut header = [0; 16];
        reader.read_exact(&mut header).ok()?;
        if &header[..8] != MAGIC { return None; }
        let width = u32::from_le_bytes(header[8..12].try_into().ok()?) as usize;
        let height = u32::from_le_bytes(header[12..].try_into().ok()?) as usize;
        if !(1..=EDGE_LIMIT).contains(&width) || !(1..=EDGE_LIMIT).contains(&height) { return None; }
        let size = width * height * 4;
        if len != (header.len() + size) as u64 { return None; }
        let mut rgba = vec![0; size];
        reader.read_exact(&mut rgba).ok()?;
        Some(IconImage { width, height, rgba })
    }

    pub fn remove(&self, path: &Path, time: SystemTime, resolution: i32) {
        let _ = std::fs::remove_file(self.file(path, time, resolution));
    }

    pub fn write(&self, path: &Path, time: SystemTime, resolution: i32, image: &IconImage) -> std::io::Result<()> {
        if !(1..=EDGE_LIMIT).contains(&image.width) || !(1..=EDGE_LIMIT).contains(&image.height)
            || image.rgba.len() != image.width * image.height * 4
        {
            return Err(std::io::Error::other("Invalid thumbnail dimensions"));
        }
        std::fs::create_dir_all(&self.directory)?;
        let (mut output, temporary) = crate::archive::temp_output(&self.directory)?;
        output.write_all(MAGIC)?;
        output.write_all(&(image.width as u32).to_le_bytes())?;
        output.write_all(&(image.height as u32).to_le_bytes())?;
        output.write_all(&image.rgba)?;
        drop(output);
        crate::safe_output::replace(&temporary, &self.file(path, time, resolution))
    }

    pub fn trim(&self, clear: bool) -> std::io::Result<()> {
        let entries = match std::fs::read_dir(&self.directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        let mut images: Vec<_> = entries.filter_map(Result::ok).filter_map(|entry| {
            if !entry.file_type().ok()?.is_file() { return None; }
            let name = entry.file_name();
            let hex = name.to_str()?.strip_suffix(".rgba")?;
            if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) { return None; }
            let meta = entry.metadata().ok()?;
            Some((meta.modified().ok(), meta.len(), entry.path()))
        }).collect();
        let limit = if clear { 0 } else { self.budget };
        let target = if clear { 0 } else { limit * 3 / 4 };
        let mut size = images.iter().fold(0u64, |sum, image| sum.saturating_add(image.1));
        if !clear && size <= limit { return Ok(()); }
        images.sort_unstable_by_key(|image| image.0);
        let mut failure = None;
        for (_, bytes, path) in images {
            if !clear && size <= target { break; }
            let mut magic = [0; MAGIC.len()];
            if std::fs::File::open(&path).and_then(|mut file| file.read_exact(&mut magic)).is_err() || &magic != MAGIC {
                continue;
            }
            match std::fs::remove_file(path) {
                Ok(()) => size = size.saturating_sub(bytes),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => size = size.saturating_sub(bytes),
                Err(error) => { failure.get_or_insert(error); }
            }
        }
        failure.map_or(Ok(()), Err)
    }
}

#[test]
fn disk_thumbnails_reuse_matching_pixels_and_clear_only_owned_cache_files() {
    let temp = tempfile::tempdir().unwrap();
    let cache = DiskCache::new(temp.path().to_path_buf(), 16);
    let source = temp.path().join("Фото Ⅳ.png");
    let stamp = UNIX_EPOCH + std::time::Duration::from_secs(1234);
    let image = IconImage { width: 2, height: 1, rgba: vec![1, 2, 3, 255, 4, 5, 6, 123] };
    cache.write(&source, stamp, 96, &image).unwrap();
    assert_eq!(cache.read(&source, stamp, 96).unwrap().rgba, image.rgba);
    assert!(cache.read(&source, stamp, 128).is_none());
    assert!(cache.read(&source, stamp + std::time::Duration::from_secs(1), 96).is_none());
    let untouched = cache.directory.join(format!("{}.rgba", "a".repeat(64)));
    std::fs::write(&untouched, b"unrelated pixels").unwrap();
    cache.trim(true).unwrap();
    assert!(cache.read(&source, stamp, 96).is_none());
    assert_eq!(std::fs::read(untouched).unwrap(), b"unrelated pixels");
}
