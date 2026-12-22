use super::{Query, TextMatcher, scope};
use crate::vfs::Location;
use quick_xml::{Reader, events::Event};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const MAX_XML_ENTRY: u64 = 16 * 1024 * 1024;
const MAX_XML_PER_DOCUMENT: u64 = 128 * 1024 * 1024;

pub fn members(archive: &Path, query: &Query, cancel: &AtomicBool, scanned: &AtomicU64) -> Result<Vec<PathBuf>, String> {
    let mut query = query.clone();
    query.selection = false;
    let origin = Location::Archive { archive: archive.to_owned(), inner: String::new() };
    let mut matches = Vec::new();
    scope::run(&origin, &[], &query, cancel, scanned, |batch| matches.extend(batch))?;
    Ok(matches)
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
