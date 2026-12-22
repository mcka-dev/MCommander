use crate::{app::Preview, archive::ArchiveIndex, ops::Source, remote::{Cancellation, JobSession}, vfs::FileEntry};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::{Arc, mpsc};
use std::time::SystemTime;

const TEXT_LIMIT: usize = 64 * 1024;
const IMAGE_LIMIT: usize = 8 * 1024 * 1024;

pub(crate) struct QuickPreview {
    source: Source,
    modified: Option<SystemTime>,
    receiver: mpsc::Receiver<Preview>,
    result: Preview,
    cancel: Arc<Cancellation>,
}

impl QuickPreview {
    pub fn is_current(&self, source: &Source, modified: Option<SystemTime>) -> bool {
        self.source == *source && self.modified == modified
    }

    pub fn start(ctx: &egui::Context, source: Source, entry: FileEntry, ignored: Arc<crate::ignore_list::IgnoreList>) -> Self {
        let modified = entry.modified;
        let cancel = Arc::new(Cancellation::default());
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        let active = cancel.clone();
        let worker_source = source.clone();
        std::thread::spawn(move || {
            let result = load(&ctx, &worker_source, &entry, &active, &ignored)
                .unwrap_or_else(|e| Preview::Info(format!("{}\n\nCould not preview the item: {e}", entry.name)));
            if !active.is_cancelled() {
                let _ = sender.send(result);
                ctx.request_repaint();
            }
        });
        Self { source, modified, receiver, cancel, result: Preview::Info("Loading preview...".into()) }
    }

    pub fn get(&mut self) -> &Preview {
        if let Ok(result) = self.receiver.try_recv() {
            self.result = result;
        }
        &self.result
    }
}

impl Drop for QuickPreview {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn load(ctx: &egui::Context, source: &Source, entry: &FileEntry, cancel: &Arc<Cancellation>, ignored: &crate::ignore_list::IgnoreList) -> io::Result<Preview> {
    if entry.is_dir {
        let bytes = match source {
            Source::Fs(path) => crate::vfs::dir_size(path, cancel.flag(), ignored).0,
            Source::Archive { archive, inner, .. } => ArchiveIndex::open(archive)?.items.iter()
                .filter(|item| !item.is_dir && crate::archive::within(&item.path, inner)).map(|item| item.size).sum(),
            Source::Remote { conn, path, .. } => crate::remote::directory_bytes(&mut JobSession::open_cancellable(conn, cancel.clone())?, path)?,
        };
        return Ok(Preview::Info(format!("{}\n\nFolder\n{} bytes", entry.name, crate::format::thousands(bytes))));
    }
    let image = crate::viewer::is_image(Path::new(&entry.name)) && entry.size <= IMAGE_LIMIT as u64;
    let bytes = read_sample(source, if image { IMAGE_LIMIT } else { TEXT_LIMIT }, cancel)?;
    if image && let Ok(decoded) = image::load_from_memory(&bytes) {
        let decoded = if decoded.width() > 1600 || decoded.height() > 1600 { decoded.thumbnail(1600, 1600) } else { decoded }.to_rgba8();
        let size = [decoded.width() as usize, decoded.height() as usize];
        let tex = ctx.load_texture("quickview", egui::ColorImage::from_rgba_unmultiplied(size, decoded.as_raw()), egui::TextureOptions::LINEAR);
        return Ok(Preview::Image(tex, size));
    }
    if !crate::viewer::looks_binary(&bytes) {
        Ok(Preview::Text(crate::viewer::decode(&bytes)))
    } else {
        Ok(Preview::Info(format!(
            "{}\n\n{}\n{} bytes\nModified {}",
            entry.name,
            crate::win::type_name(&entry.name, false),
            crate::format::thousands(entry.size),
            entry.modified.map(crate::format::datetime_secs).unwrap_or_default(),
        )))
    }
}

pub(crate) fn read_sample(source: &Source, limit: usize, cancel: &Arc<Cancellation>) -> io::Result<Vec<u8>> {
    cancel.check()?;
    let mut bytes = Vec::new();
    match source {
        Source::Fs(path) => crate::viewer::read_head(path, limit as u64),
        Source::Archive { archive, inner, .. } => {
            let index = ArchiveIndex::open(archive)?;
            let mut found = false;
            crate::archive::for_each_entry(&index, &|p| p == inner, &mut |_, reader| {
                reader.take(limit as u64).read_to_end(&mut bytes)?;
                found = true;
                Ok(false)
            }, cancel.flag())?;
            if found { Ok(bytes) } else { Err(io::ErrorKind::NotFound.into()) }
        }
        Source::Remote { conn, path, .. } => {
            let mut sess = JobSession::open_cancellable(conn, cancel.clone())?;
            let mut writer = PrefixWriter { bytes, limit };
            let result = sess.call_once(|fs| fs.download(path, &mut writer, &mut |_| !cancel.is_cancelled()));
            cancel.check()?;
            if writer.bytes.len() < limit {
                result?;
            }
            Ok(writer.bytes)
        }
    }
}

struct PrefixWriter {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for PrefixWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let size = data.len().min(self.limit - self.bytes.len());
        if size == 0 && !data.is_empty() { return Err(io::Error::other("Preview limit reached")); }
        self.bytes.extend_from_slice(&data[..size]);
        Ok(size)
    }

    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_preview_reads_the_same_member_and_stops_at_the_preview_limit() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("archive.zip");
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
        writer.start_file("nested/test.txt", zip::write::SimpleFileOptions::default()).unwrap();
        writer.write_all(b"hello from archive").unwrap();
        drop(writer.finish().unwrap());
        let source = Source::Archive { archive, inner: "nested/test.txt".into(), is_dir: false };
        let cancel = Arc::default();
        assert_eq!(read_sample(&source, 5, &cancel).unwrap(), b"hello");
        cancel.cancel();
        assert!(read_sample(&source, 5, &cancel).is_err());
    }

    #[test]
    fn prefix_writer_never_exceeds_limit() {
        let mut writer = PrefixWriter { bytes: Vec::new(), limit: 3 };
        assert!(writer.write_all(b"abcdef").is_err());
        assert_eq!(writer.bytes, b"abc");
    }

    #[test]
    fn replacing_preview_rejects_late_results_after_cursor_changes() {
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(Cancellation::default());
        let first = Source::Fs("old".into());
        let second = Source::Fs("new".into());
        let preview = QuickPreview {
            source: first.clone(), modified: None, receiver, cancel: cancel.clone(),
            result: Preview::Info("Loading".into()),
        };
        assert!(preview.is_current(&first, None) && !preview.is_current(&second, None));
        drop(preview);
        assert!(cancel.is_cancelled());
        assert!(sender.send(Preview::Text("Late response".into())).is_err());
    }
}
