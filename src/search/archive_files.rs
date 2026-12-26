use super::{Query, TextMatcher, scope};
use quick_xml::{Reader, events::Event};
use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const MAX_XML_ENTRY: u64 = 16 * 1024 * 1024;
const MAX_XML_PER_DOCUMENT: u64 = 128 * 1024 * 1024;
const MAX_NESTING: usize = 3;
const MAX_NESTED_FILE: u64 = 128 * 1024 * 1024;
const MAX_NESTED_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct Hit {
    packers:std::sync::Arc<crate::plugins::packer::Packers>,
    pub archive: PathBuf,
    pub containers: Vec<String>,
    pub member: PathBuf,
}

pub(crate) struct StagedArchive {
    _directory: tempfile::TempDir,
    path: PathBuf,
}

impl StagedArchive {
    pub(crate) fn path(&self) -> &Path { &self.path }
}

impl Hit {
    pub fn display_path(&self) -> PathBuf {
        let mut path = self.archive.clone();
        path.extend(&self.containers);
        path.join(&self.member)
    }

    pub(crate) fn stage(&self, cancel: &AtomicBool) -> io::Result<Option<StagedArchive>> {
        let mut staged: Option<StagedArchive> = None;
        for name in &self.containers {
            let physical = staged.as_ref().map_or(self.archive.as_path(), |file| file.path());
            let index = self.packers.open_cancellable(physical, None, cancel)?;
            let mut next = None;
            crate::archive::for_each_entry(&index, &|entry| entry == name, &mut |item, reader| {
                next = Some(stage_container(item, reader, cancel)?);
                Ok(false)
            }, cancel)?;
            staged = Some(next.ok_or(io::ErrorKind::NotFound)?);
        }
        Ok(staged)
    }

    pub(crate) fn read(&self, cancel: &AtomicBool) -> io::Result<crate::viewer::ViewerFile> {
        let staged = self.stage(cancel)?;
        let physical = staged.as_ref().map_or(self.archive.as_path(), |file| file.path());
        let index = self.packers.open_cancellable(physical, None, cancel)?;
        let member = self.member.to_string_lossy();
        let mut file = tempfile::tempfile()?;
        let mut found = false;
        crate::archive::for_each_entry(&index, &|name| name == member, &mut |item, reader| {
            transfer(item, reader, &mut file, cancel)?;
            found = true;
            Ok(false)
        }, cancel)?;
        if !found { return Err(io::ErrorKind::NotFound.into()); }
        file.rewind()?;
        crate::viewer::ViewerFile::read(file)
    }
}

fn transfer(item: &crate::archive::ArchiveItem, reader: &mut dyn Read, file: &mut std::fs::File, cancel: &AtomicBool) -> io::Result<()> {
    crate::ops::extraction::write_entry(reader, file, &mut [0; 65536], item.size,
        |_, _| !cancel.load(Ordering::Relaxed))?;
    Ok(())
}

fn stage_container(item: &crate::archive::ArchiveItem, reader: &mut dyn Read, cancel: &AtomicBool) -> io::Result<StagedArchive> {
    if item.size > MAX_NESTED_FILE {
        return Err(io::Error::other("Nested archive exceeds the search size limit."));
    }
    let name = item.path.rsplit('/').next().unwrap_or_default();
    let directory = tempfile::Builder::new().prefix("mc-nested-").tempdir()?;
    let path = crate::archive::safe_join(directory.path(), name).ok_or(io::ErrorKind::InvalidData)?;
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
    transfer(item, reader, &mut file, cancel)?;
    Ok(StagedArchive { _directory: directory, path })
}

pub fn members(archive: &Path, query: &Query, cancel: &AtomicBool, scanned: &AtomicU64) -> (Vec<Hit>, u64) {
    struct Scan<'a> {
        query: Query,
        outer: &'a Path,
        cancel: &'a AtomicBool,
        scanned: &'a AtomicU64,
        remaining: u64,
        hits: Vec<Hit>,
        errors: u64,
    }
    impl Scan<'_> {
        fn descend(&mut self, path: &Path, chain: &mut Vec<String>) -> io::Result<()> {
            if self.query.text.is_some() && !self.query.packers.searchable(path){return Ok(());}
            let index = self.query.packers.open_cancellable(path, None, self.cancel)?;
            scope::archive_members(&index, &self.query, self.cancel, self.scanned, |member| {
                self.hits.push(Hit {
                    packers:self.query.packers.clone(), archive: self.outer.to_owned(), containers: chain.clone(), member,
                });
            })?;
            if chain.len() == MAX_NESTING || self.cancel.load(Ordering::Relaxed) { return Ok(()); }
            let depth = self.query.depth;
            let cancel = self.cancel;
            let packers=self.query.packers.clone();
            let wanted = |name: &str| {
                depth.is_none_or(|depth| name.matches('/').count() <= depth)
                    && (crate::archive::is_archive_name(name) || packers.handles(Path::new(name)))
            };
            if !index.items.iter().any(|entry| !entry.is_dir && wanted(&entry.path)) { return Ok(()); }
            // Finish the parent WCX session before re-entering a non-reentrant packer.
            let mut pending=Vec::new();
            crate::archive::for_each_entry(&index, &wanted, &mut |entry, reader| {
                if entry.size > self.remaining {
                    self.errors += 1;
                    return Ok(false);
                }
                self.remaining -= entry.size;
                let result = stage_container(entry, reader, cancel).and_then(|file| {
                    if index.format==crate::archive::Format::Wcx {
                        if pending.len()>=1024{return Err(io::Error::other("Too many nested archives."));}
                        pending.push((entry.path.clone(),file));
                        return Ok(());
                    }
                    chain.push(entry.path.clone());
                    let result = self.descend(file.path(), chain);
                    chain.pop();
                    result
                });
                if result.is_err() && !cancel.load(Ordering::Relaxed) { self.errors += 1; }
                Ok(!cancel.load(Ordering::Relaxed))
            }, cancel)?;
            for (name,file) in pending {
                if cancel.load(Ordering::Relaxed){break;}
                chain.push(name);
                if self.descend(file.path(),chain).is_err(){self.errors+=1;}
                chain.pop();
            }
            Ok(())
        }
    }
    let mut query = query.clone();
    query.selection = false;
    let mut scan = Scan { query, outer: archive, cancel, scanned, remaining: MAX_NESTED_BYTES,
        hits: Vec::new(), errors: 0 };
    if scan.descend(archive, &mut Vec::new()).is_err() && !cancel.load(Ordering::Relaxed) {
        scan.errors += 1;
    }
    (scan.hits, scan.errors)
}

pub fn is_office_document(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext|
        ["docx", "xlsx", "pptx", "odt", "ods", "odp", "epub"].iter().any(|name| name.eq_ignore_ascii_case(ext)))
}

pub fn office_matches(path: &Path, matcher: &TextMatcher, cancel: &AtomicBool) -> io::Result<bool> {
    let mut zip = crate::archive::open_archive(path)?;
    let mut remaining = MAX_XML_PER_DOCUMENT;
    for index in 0..zip.len() {
        check_cancel(cancel)?;
        let mut item = zip.by_index(index).map_err(io::Error::other)?;
        let name = item.name().map_err(io::Error::other)?;
        if !is_document_body(&name) {
            continue;
        }
        let limit = MAX_XML_ENTRY.min(remaining);
        if item.size() > limit {
            return Err(io::Error::other("Office XML search limit reached"));
        }
        let mut xml = Vec::new();
        let mut buf = [0; 65536];
        loop {
            check_cancel(cancel)?;
            let count = item.read(&mut buf)?;
            if count == 0 { break; }
            if xml.len() as u64 + count as u64 > limit {
                return Err(io::Error::other("Office XML search limit reached"));
            }
            xml.extend_from_slice(&buf[..count]);
        }
        remaining -= xml.len() as u64;
        let text = visible_xml_text(&xml, cancel)?;
        if matcher.reader_contains(&mut text.as_bytes(), cancel)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_document_body(name: &str) -> bool {
    name == "content.xml" || name == "xl/sharedStrings.xml"
        || name.ends_with(".xml") && (name.starts_with("word/") || name.starts_with("xl/worksheets/") || name.starts_with("ppt/slides/"))
        || name.ends_with(".xhtml") || name.ends_with(".html")
}

fn visible_xml_text(xml: &[u8], cancel: &AtomicBool) -> io::Result<String> {
    let mut reader = Reader::from_reader(xml);
    let mut text = String::new();
    loop {
        check_cancel(cancel)?;
        match reader.read_event().map_err(io::Error::other)? {
            Event::Text(content) => text.push_str(&content.xml10_content().map_err(io::Error::other)?),
            Event::CData(content) => text.push_str(&content.decode().map_err(io::Error::other)?),
            Event::GeneralRef(reference) => {
                if let Some(ch) = reference.resolve_char_ref().map_err(io::Error::other)? {
                    text.push(ch);
                } else if let Some(entity) = quick_xml::escape::resolve_predefined_entity(&reference.decode().map_err(io::Error::other)?) {
                    text.push_str(entity);
                }
            }
            Event::End(tag) if matches!(tag.local_name().as_ref(), b"p" | b"row" | b"c" | b"si" | b"div" | b"li") => text.push('\n'),
            Event::Eof => return Ok(text),
            _ => {}
        }
    }
}

fn check_cancel(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) { Err(io::ErrorKind::Interrupted.into()) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn office_search_matches_visible_text_across_runs_and_skips_markup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("document.docx");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        zip.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(br#"<w:p><w:r style="invisible"><w:t>Hello &amp; </w:t></w:r><w:r><w:t>world</w:t></w:r></w:p>"#).unwrap();
        drop(zip.finish().unwrap());
        let cancel = AtomicBool::new(false);
        let phrase = TextMatcher::new("Hello & world", true, false, false).unwrap();
        assert!(office_matches(&path, &phrase, &cancel).unwrap());
        let attr = TextMatcher::new("invisible", true, false, false).unwrap();
        assert!(!office_matches(&path, &attr, &cancel).unwrap());
    }
}
