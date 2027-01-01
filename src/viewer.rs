//! Lister (F3): a separate window that shows a file as text, hex or image.

use crate::theme::Palette;
use crate::ops::Source;
use egui::{Align2, Color32, FontId, Key, PointerButton, Rect, Sense, Stroke, ViewportBuilder, ViewportId, pos2, vec2};
use std::borrow::Cow;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use unicode_segmentation::UnicodeSegmentation;

mod html;
mod media;
mod rich_text;

const TEXT_CAP: u64 = 32 * 1024 * 1024;
const TEXT_PAGE_BYTES: u64 = 1024 * 1024;
const HEX_ROW_BYTES: u64 = 16;
const DEFAULT_BINARY_COLUMNS: usize = 74;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Text,
    Binary,
    Hex,
    Image,
    Html,
    RichText,
    Media,
}

impl Mode {
    fn is_text(self) -> bool {
        matches!(self, Self::Text | Self::Html)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TextFont {
    #[default]
    Auto,
    Ansi,
    Oem,
    Variable,
}

impl TextFont {
    fn code_page(self) -> Option<u32> {
        match self {
            Self::Ansi => Some(unsafe { windows::Win32::Globalization::GetACP() }),
            Self::Oem => Some(unsafe { windows::Win32::Globalization::GetOEMCP() }),
            _ => None,
        }
    }

    fn font_id(self, ctx: &egui::Context, size: f32) -> FontId {
        let family = match self {
            Self::Auto => return FontId::monospace(size),
            Self::Ansi => crate::fonts::LISTER_FAMILIES[0],
            Self::Oem => crate::fonts::LISTER_FAMILIES[1],
            Self::Variable => crate::fonts::LISTER_FAMILIES[2],
        };
        let family = egui::FontFamily::Name(family.into());
        if ctx.fonts(|fonts| fonts.definitions().families.contains_key(&family)) {
            FontId::new(size, family)
        } else if self == Self::Variable {
            FontId::proportional(size)
        } else {
            FontId::monospace(size)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Preferences {
    pub startup: Option<Mode>,
    pub show_images: bool,
    pub show_rtf: bool,
    pub show_media: bool,
    pub wrap: bool,
    pub columns: usize,
    pub binary_columns: usize,
    pub font: TextFont,
    pub font_size: f32,
    pub image_scale: u8,
    pub center_images: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self { startup: None, show_images: true, show_rtf: true, show_media: true, wrap: true, columns: 0, binary_columns: DEFAULT_BINARY_COLUMNS,
            font: TextFont::Auto, font_size: 13.0, image_scale: 2, center_images: true }
    }
}

#[derive(Default)]
pub(crate) struct StartupOptions {
    pub fullscreen: bool,
    pub preview: bool,
}

impl Preferences {
    pub(crate) fn resolve_startup_path(&mut self, path: PathBuf) -> (PathBuf, Option<String>) {
        if matches!(self.startup, None | Some(Mode::Html)) && let Some((file, bookmark)) = html::split_bookmark(&path) {
            self.startup = Some(Mode::Html);
            (file, Some(bookmark))
        } else {
            (path, None)
        }
    }

    fn detect(self, path: &Path, bytes: &[u8]) -> Mode {
        self.startup.unwrap_or_else(|| {
            if self.show_rtf && rich_text::looks_like_rtf(bytes) { Mode::RichText }
            else if self.show_images && is_image(path) { Mode::Image }
            else if self.show_media && media::supports(path) { Mode::Media }
            else if looks_binary(bytes) { Mode::Hex }
            else { Mode::Text }
        })
    }

    pub(crate) fn apply_arguments(&mut self, input: &str, code_page: &mut Option<u32>) -> Result<StartupOptions, String> {
        let upper = input.to_ascii_uppercase();
        let mut tail = upper.as_str();
        let mut launch = StartupOptions::default();
        while let Some(token) = tail.chars().next() {
            tail = &tail[token.len_utf8()..];
            match token {
                'A' => { self.font = TextFont::Ansi; *code_page = self.font.code_page(); }
                'S' => { self.font = TextFont::Oem; *code_page = self.font.code_page(); }
                'V' => self.font = TextFont::Variable,
                'F' => launch.fullscreen = true,
                'N' => {
                    self.startup = None;
                    self.show_images = false;
                    self.show_rtf = false;
                    self.show_media = false;
                    launch.preview = false;
                }
                'T' => {
                    let mode = tail.as_bytes().first().copied();
                    launch.preview = mode == Some(b'8');
                    self.startup = if launch.preview { None } else { Some(match mode {
                        Some(b'1') => Mode::Text,
                        Some(b'2') => Mode::Binary,
                        Some(b'3') => Mode::Hex,
                        Some(b'4') => Mode::Image,
                        Some(b'5') => Mode::Html,
                        Some(b'6') => { *code_page = Some(1200); Mode::Text }
                        Some(b'7') => { *code_page = Some(65001); Mode::Text }
                        _ => return Err("Choose a Lister mode from T1 to T8.".into()),
                    }) };
                    tail = &tail[1..];
                }
                'C' => {
                    let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
                    let cp = tail[..digits].parse::<u32>().ok().filter(|cp| code_page_supported(*cp))
                        .ok_or("Code page is missing or unsupported.")?;
                    *code_page = Some(cp);
                    tail = &tail[digits..];
                }
                _ => return Err(format!("Unsupported Lister startup option: {input}")),
            }
        }
        Ok(launch)
    }

    pub(crate) fn apply_ini(&mut self, ini: &crate::ini::Ini) {
        let value = |key| ini.get_i64("Lister", key);
        if let Some(startup) = value("Startup") {
            self.startup = match startup & 0xF {
                1 => Some(Mode::Text),
                2 => Some(Mode::Binary),
                3 => Some(Mode::Hex),
                _ => None,
            };
            self.font = match startup & 0x30 {
                16 => TextFont::Ansi,
                32 => TextFont::Oem,
                48 => TextFont::Variable,
                _ => TextFont::Auto,
            };
        }
        if ini.get_bool("Lister", "MCommanderHtmlStartup", false) {
            self.startup = Some(Mode::Html);
        }
        if let Some(wrap) = value("Wrap") { self.wrap = wrap != 0; }
        if let Some(width) = value("TextWidth") {
            self.columns = if width <= 0 { 0 } else { width.clamp(10, 1024) as usize };
        }
        if let Some(width) = value("BinWidth") {
            self.binary_columns = width.clamp(1, 1024) as usize;
        }
        if let Some(images) = value("BmpStartup") { self.show_images = images != 0; }
        if let Some(rtf) = value("MCommanderRtfStartup") { self.show_rtf = rtf != 0; }
        if let Some(media) = value("MCommanderMediaStartup") { self.show_media = media != 0; }
        if let Some(center) = value("CenterBitmap") { self.center_images = center != 0; }
        if let Some(scale) = value("ShrinkBitmap") { self.image_scale = scale.clamp(0, 2) as u8; }
        if let Some(size) = ini.get("Lister", "MCommanderFontSize").and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_finite()) {
            self.font_size = size.clamp(8.0, 32.0);
        }
    }

    pub(crate) fn write_ini(self, ini: &mut crate::ini::Ini) {
        let startup = match self.startup {
            Some(Mode::Text) => 1,
            Some(Mode::Binary) => 2,
            Some(Mode::Hex) => 3,
            _ => 0,
        };
        let font = match self.font { TextFont::Auto => 0, TextFont::Ansi => 16, TextFont::Oem => 32, TextFont::Variable => 48 };
        ini.set("Lister", "Startup", startup | font);
        ini.set("Lister", "MCommanderHtmlStartup", u8::from(self.startup == Some(Mode::Html)));
        ini.set("Lister", "Wrap", u8::from(self.wrap));
        ini.set("Lister", "TextWidth", self.columns);
        ini.set("Lister", "BinWidth", self.binary_columns);
        ini.set("Lister", "BmpStartup", u8::from(self.show_images));
        ini.set("Lister", "MCommanderRtfStartup", u8::from(self.show_rtf));
        ini.set("Lister", "MCommanderMediaStartup", u8::from(self.show_media));
        ini.set("Lister", "MCommanderFontSize", self.font_size);
        ini.set("Lister", "ShrinkBitmap", self.image_scale);
        ini.set("Lister", "CenterBitmap", u8::from(self.center_images));
    }
}

#[test]
fn lister_preferences_restore_display_and_apply_standalone_overrides() {
    let mut defaults = Preferences::default();
    defaults.apply_ini(&crate::ini::Ini::parse(
        "[Lister]\nStartup=35\nTextWidth=81\nWrap=0\nBmpStartup=0\nCenterBitmap=0\nShrinkBitmap=1\nMCommanderFontSize=17\n"
    ));
    assert_eq!(defaults.startup, Some(Mode::Hex));
    assert_eq!(defaults.font, TextFont::Oem);
    assert_eq!(defaults.columns, 81);
    assert_eq!(defaults.font_size, 17.0);
    assert!(!defaults.wrap && !defaults.center_images && !defaults.show_images);
    assert_eq!(defaults.image_scale, 1);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("пример.txt");
    std::fs::write(&path, [0xCF, 0xF0, 0xE8, 0xE2, 0xE5, 0xF2]).unwrap();
    let mut code = None;
    assert!(defaults.apply_arguments("AT1C1251F", &mut code).unwrap().fullscreen);
    let mut preview = Preferences::default();
    assert!(preview.apply_arguments("AT8C1251", &mut None).unwrap().preview);
    assert!(preview.startup.is_none());
    let mut window = ViewerWindow::open(1, path.clone(), ViewerFile::open(&path).unwrap(), &Palette::light(), None);
    window.set_preferences(defaults, code);
    let viewer = window.state.lock().unwrap();
    assert_eq!(viewer.mode, Mode::Text);
    assert_eq!(viewer.lines, ["Привет"]);
    assert!(!viewer.wrap);
    assert!(!viewer.encoding_changed);
    let mut ini = crate::ini::Ini::default();
    defaults.write_ini(&mut ini);
    let mut restored = Preferences::default();
    restored.apply_ini(&ini);
    assert_eq!(restored, defaults);
    restored.apply_arguments("N", &mut code).unwrap();
    assert_eq!(restored.detect(Path::new("example.png"), b"a text sample"), Mode::Text);
    assert!(restored.apply_arguments("Ю", &mut code).is_err());
    restored.startup = Some(Mode::Html);
    restored.write_ini(&mut ini);
    let mut html = Preferences::default();
    html.apply_ini(&ini);
    assert_eq!(html.startup, Some(Mode::Html));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct TextPosition {
    line: usize,
    byte: usize,
}

type PageMatch = Option<(u64, Range<usize>)>;

struct TextSearch {
    result: Receiver<io::Result<PageMatch>>,
    cancel: Arc<AtomicBool>,
}

struct ProviderSequence {
    items: Vec<Source>,
    packers: crate::plugins::packer::Packers,
    index: usize,
    load: Option<ProviderLoad>,
}

struct ProviderLoad {
    result: Receiver<io::Result<(PathBuf, ViewerFile)>>,
    cancel: Arc<crate::remote::Cancellation>,
}

impl Drop for ProviderLoad {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn provider_display(source: &Source) -> PathBuf {
    match source {
        Source::Fs(path) => path.clone(),
        Source::Archive { archive, inner, .. } => archive.join(inner),
        Source::Remote { conn, path, .. } => PathBuf::from(format!("{}{path}", conn.url_prefix())),
    }
}

fn read_provider_file(source: &Source, cancel: &Arc<crate::remote::Cancellation>,
    packers: &crate::plugins::packer::Packers,
) -> io::Result<ViewerFile> {
    if let Source::Fs(path) = source { return ViewerFile::open(path); }
    let mut file = tempfile::tempfile()?;
    match source {
        Source::Archive { archive, inner, is_dir: false } => {
            let index = packers.open(archive, None)?;
            let mut found = false;
            crate::archive::for_each_entry(&index, &|name| name == inner, &mut |item, reader| {
                let mut buffer = vec![0; 128 * 1024];
                crate::ops::extraction::write_entry(reader, &mut file, &mut buffer, item.size, |_, _| !cancel.is_cancelled())?;
                found = true;
                Ok(false)
            }, cancel.flag())?;
            if !found { return Err(io::ErrorKind::NotFound.into()); }
        }
        Source::Remote { conn, path, is_dir: false, size, .. } => {
            let mut session = crate::remote::JobSession::open_cancellable(conn, cancel.clone())?;
            session.call_once(|provider| provider.download(path, &mut file, &mut |_| !cancel.is_cancelled()))?;
            if file.metadata()?.len() != *size {
                return Err(io::Error::other("Downloaded data differs from the listed file size."));
            }
        }
        _ => return Err(io::Error::other("The selected item is a directory.")),
    }
    cancel.check()?;
    file.rewind()?;
    ViewerFile::read(file)
}

impl Drop for TextSearch {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy)]
enum CopyFormat {
    Text,
    Hex,
}

#[derive(Clone, Copy)]
enum Action {
    Open,
    SaveAs,
    Print,
    Reload,
    NextFile(isize),
    Close,
    Copy(CopyFormat),
    SelectAll,
    Find,
    FindNext { backwards: bool },
    Mode(Mode),
    Font(TextFont),
    Wrap,
    Fit,
    Encoding(Option<u32>),
    CodePage,
    Position,
    Plugin(usize),
    Internal,
}

#[derive(Clone, Copy)]
enum InputKind {
    CodePage,
    Position,
}

struct ViewerInput {
    kind: InputKind,
    text: String,
    error: Option<&'static str>,
    first: bool,
}

struct SaveCopy {
    result: Receiver<io::Result<()>>,
    cancel: Arc<AtomicBool>,
}

impl Drop for SaveCopy {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn push_hex_byte(text: &mut String, byte: u8) {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    text.push(DIGITS[(byte >> 4) as usize] as char);
    text.push(DIGITS[(byte & 0x0F) as usize] as char);
}

fn hex_values(bytes: &[u8]) -> String {
    let mut text = String::with_capacity((bytes.len() * 3).saturating_sub(1));
    for (i, &byte) in bytes.iter().enumerate() {
        if i != 0 {
            text.push(' ');
        }
        push_hex_byte(&mut text, byte);
    }
    text
}

#[cfg(test)]
fn find_match(line: &str, needle: &str) -> Option<Range<usize>> {
    let start = line.to_lowercase().find(needle)?;
    let end = start + needle.len();
    if line.is_ascii() {
        return Some(start..end);
    }
    let mut offset = 0;
    let mut first = None;
    for (byte, ch) in line.char_indices() {
        offset += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
        if start < offset {
            let first = *first.get_or_insert(byte);
            if end <= offset {
                return Some(first..byte + ch.len_utf8());
            }
        }
    }
    None
}

pub(crate) fn hex_pattern(input: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_whitespace() {
            continue;
        }
        if c == '"' {
            let mut quoted = String::new();
            loop {
                match chars.next() {
                    Some('"') => break,
                    Some(c) => quoted.push(c),
                    None => return Err("Close the quoted text in the hex pattern.".into()),
                }
            }
            out.extend_from_slice(quoted.as_bytes());
        } else {
            let byte = c.to_digit(16).zip(chars.next().and_then(|c| c.to_digit(16)))
                .map(|(h, l)| (h * 16 + l) as u8)
                .ok_or("Enter hexadecimal byte pairs such as 00 FF, or quoted text.")?;
            out.push(byte);
        }
    }
    if out.is_empty() { Err("Enter a hex pattern.".into()) } else { Ok(out) }
}

fn find_bytes(file: &mut File, size: u64, needle: &[u8], range: Range<u64>, backwards: bool) -> io::Result<Option<u64>> {
    let mut buf = vec![0; 65536 + needle.len() - 1];
    let mut block = range;
    while block.start < block.end {
        let start = if backwards { block.end.saturating_sub(65536).max(block.start) } else { block.start };
        let stop = if backwards { block.end } else { block.end.min(start + 65536) };
        let end = (stop + needle.len() as u64 - 1).min(size);
        if start >= end { break; }
        let data = &mut buf[..(end - start) as usize];
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(data)?;
        let limit = (stop - start) as usize;
        let mut candidates = data.windows(needle.len()).take(limit);
        let found = if backwards { candidates.rposition(|w| w == needle) } else { candidates.position(|w| w == needle) };
        if let Some(position) = found {
            return Ok(Some(start + position as u64));
        }
        if backwards { block.end = start } else { block.start = stop }
    }
    Ok(None)
}

pub fn is_image(p: &Path) -> bool {
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "bmp" | "ico" | "webp" | "tif" | "tiff")
}

pub fn read_head(p: &Path, n: u64) -> std::io::Result<Vec<u8>> {
    read_prefix(&mut File::open(p)?, n)
}

fn read_prefix(file: &mut File, limit: u64) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    file.take(limit).read_to_end(&mut buf)?;
    Ok(buf)
}

pub struct ViewerFile {
    file: File,
    size: u64,
    head: Vec<u8>,
}

impl ViewerFile {
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::read(File::open(path)?)
    }

    pub fn read(mut file: File) -> io::Result<Self> {
        let size = file.metadata()?.len();
        let head = read_prefix(&mut file, if size > TEXT_CAP { TEXT_PAGE_BYTES } else { TEXT_CAP })?;
        Ok(Self { file, size, head })
    }
}

pub fn looks_binary(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return false;
    }
    let sample = &bytes[..bytes.len().min(8192)];
    let ctrl = sample.iter().filter(|&&b| b == 0 || (b < 9) || (b > 13 && b < 32 && b != 27)).count();
    ctrl * 20 > sample.len().max(1)
}

/// Decodes text with BOM detection; UTF-8 if valid, else Windows-1252.
pub fn decode(bytes: &[u8]) -> String {
    crate::ini::decode_text(bytes).replace("\r\n", "\n").replace('\r', "\n")
}

fn encoding_name(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        "UTF-16 LE"
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        "UTF-16 BE"
    } else if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        "UTF-8 (BOM)"
    } else if std::str::from_utf8(bytes).is_ok() {
        "UTF-8"
    } else {
        "ANSI (Windows-1252)"
    }
}

fn read_text_page(file: &mut File, size: u64, index: u64, code_page: u32) -> io::Result<(u64, Vec<u8>)> {
    read_aligned_page(file, size, index, code_page, TEXT_PAGE_BYTES)
}

pub(crate) fn read_aligned_page(file: &mut File, size: u64, index: u64, code_page: u32, width: u64) -> io::Result<(u64, Vec<u8>)> {
    let align = |file: &mut File, offset: u64| -> io::Result<u64> {
        if offset == 0 || offset >= size { return Ok(offset.min(size)); }
        let unit = if matches!(code_page, 1200 | 1201) { 2 } else { 1 };
        let before = offset - unit;
        let mut bytes = [0; 6];
        let len = (size - before).min(bytes.len() as u64) as usize;
        file.seek(SeekFrom::Start(before))?;
        file.read_exact(&mut bytes[..len])?;
        if unit == 2 && len >= 4 {
            let pair = |i| [bytes[i], bytes[i + 1]];
            let word = |i| if code_page == 1200 { u16::from_le_bytes(pair(i)) } else { u16::from_be_bytes(pair(i)) };
            if (0xDC00..=0xDFFF).contains(&word(2)) || word(0) == 13 && word(2) == 10 {
                return Ok(offset + 2);
            }
        } else if unit == 1 {
            if bytes[0] == b'\r' && bytes[1] == b'\n' { return Ok(offset + 1); }
            if code_page == 65001 {
                let continuation = bytes[1..len].iter().take(3).take_while(|b| *b & 0xC0 == 0x80).count();
                return Ok(offset + continuation as u64);
            }
        }
        Ok(offset)
    };
    let start = align(file, index.saturating_mul(width))?;
    let end = align(file, index.saturating_add(1).saturating_mul(width))?;
    file.seek(SeekFrom::Start(start))?;
    let bytes = read_prefix(file, end.saturating_sub(start))?;
    Ok((start, bytes))
}

fn search_text_pages(file: &Mutex<File>, size: u64, page: u64, cp: u32, at: usize, backwards: bool,
    regex: &fancy_regex::Regex, cancel: &AtomicBool) -> io::Result<PageMatch> {
    let total = size.div_ceil(TEXT_PAGE_BYTES);
    if total == 0 { return Ok(None); }
    // A selection may end several pages past the start of the displayed window.
    let (mut page, mut at) = (page, at);
    while page + 1 < total && at != 0 {
        if cancel.load(Ordering::Relaxed) { return Err(io::ErrorKind::Interrupted.into()); }
        let (offset, bytes) = read_text_page(&mut file.lock().unwrap(), size, page, cp)?;
        let bom = if offset == 0 { matching_bom(&bytes, cp) } else { 0 };
        let len = decode_forced(&bytes[bom..], cp).replace("\r\n", "\n").len();
        if at <= len { break; }
        at -= len;
        page += 1;
    }
    for step in 0..=total {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let index = if backwards { (page + total - step) % total } else { (page + step) % total };
        let (offset, bytes) = read_text_page(&mut file.lock().unwrap(), size, index, cp)?;
        let bom = if offset == 0 { matching_bom(&bytes, cp) } else { 0 };
        let mut text = decode_forced(&bytes[bom..], cp).replace("\r\n", "\n").replace('\r', "\n");
        // Each page owns match starts, with real context on both sides for anchors.
        let prefix = if index > 0 {
            let (_, prior) = read_text_page(&mut file.lock().unwrap(), size, index - 1, cp)?;
            let ch = decode_forced(&prior, cp).chars().next_back().unwrap_or('\n');
            text.insert(0, ch);
            ch.len_utf8()
        } else { 0 };
        let limit = text.len();
        if index + 1 < total {
            let (_, next) = read_text_page(&mut file.lock().unwrap(), size, index + 1, cp)?;
            text.push_str(&decode_forced(&next, cp).replace("\r\n", "\n").replace('\r', "\n"));
        }
        let at = at + prefix;
        let mut cursor = prefix;
        let mut matched = None;
        while cursor < limit {
            let Some(hit) = regex.find_from_pos(&text, cursor).map_err(io::Error::other)? else { break };
            if hit.start() >= limit { break; }
            cursor = if hit.start() == hit.end() { text.ceil_char_boundary(hit.start() + 1) } else { hit.end() };
            let in_range = if step == 0 { (hit.start() < at) == backwards }
                else if step == total { (hit.start() >= at) == backwards } else { true };
            if in_range && hit.start() != hit.end() {
                matched = Some(hit);
                if !backwards { break; }
            }
        }
        if let Some(hit) = matched {
            return Ok(Some((index, hit.start() - prefix..hit.end() - prefix)));
        }
    }
    Ok(None)
}

const CODE_PAGES: &[(Option<u32>, &str)] = &[
    (None, "Automatic"), (Some(65001), "UTF-8"), (Some(1200), "UTF-16 LE"),
    (Some(1201), "UTF-16 BE"), (Some(0), "ANSI"), (Some(1), "OEM"),
    (Some(10000), "Macintosh"), (Some(1250), "Central European (1250)"),
    (Some(1251), "Cyrillic (1251)"), (Some(20866), "KOI8-R (20866)"),
];

fn code_page_supported(cp: u32) -> bool {
    cp <= 1 || matches!(cp, 1200 | 1201 | 65001)
        || unsafe { windows::Win32::Globalization::IsValidCodePage(cp) }.as_bool()
}

pub(crate) fn decode_forced(bytes: &[u8], code_page: u32) -> Cow<'_, str> {
    use windows::Win32::Globalization::{MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
    match code_page {
        65001 => String::from_utf8_lossy(bytes),
        1200 => encoding_rs::UTF_16LE.decode_without_bom_handling(bytes).0,
        1201 => encoding_rs::UTF_16BE.decode_without_bom_handling(bytes).0,
        _ => {
            let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
            let size = unsafe { MultiByteToWideChar(code_page, flags, bytes, None) };
            if size <= 0 { return Cow::Borrowed(""); }
            let mut out = vec![0; size as usize];
            let written = unsafe { MultiByteToWideChar(code_page, flags, bytes, Some(&mut out)) };
            Cow::Owned(String::from_utf16_lossy(&out[..written.max(0) as usize]))
        }
    }
}

fn matching_bom(bytes: &[u8], code_page: u32) -> usize {
    let bom: &[u8] = match code_page {
        65001 => &[0xef, 0xbb, 0xbf],
        1200 => &[0xff, 0xfe],
        1201 => &[0xfe, 0xff],
        _ => return 0,
    };
    if bytes.starts_with(bom) { bom.len() } else { 0 }
}

fn save_file_copy(source: &Mutex<File>, target: &Path, cancel: &AtomicBool) -> io::Result<()> {
    use std::io::Write;

    let target_stamp = || match target.symlink_metadata() {
        Ok(meta) if meta.is_file() && !crate::safe_output::is_reparse(&meta) => {
            Ok(Some((meta.len(), meta.modified()?)))
        }
        Ok(_) => Err(io::Error::other("Choose a regular file as the destination.")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    };
    let expected = target_stamp()?;
    let original = source.lock().unwrap().metadata()?;
    let modified = original.modified()?;
    let parent = target.parent().unwrap_or(Path::new("."));
    let (mut output, temporary) = crate::archive::temp_output(parent)?;
    let mut buffer = vec![0; 256 * 1024];
    let mut offset = 0;
    while offset < original.len() {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let count = (original.len() - offset).min(buffer.len() as u64) as usize;
        {
            let mut file = source.lock().unwrap();
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(&mut buffer[..count])?;
        }
        output.write_all(&buffer[..count])?;
        offset += count as u64;
    }
    output.sync_all()?;
    drop(output);
    let current = source.lock().unwrap().metadata()?;
    if current.len() != original.len() || current.modified()? != modified {
        return Err(io::Error::other("The file changed while saving the copy."));
    }
    if target_stamp()? != expected {
        return Err(io::Error::other("The destination changed while saving the copy."));
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    if expected.is_some() {
        crate::safe_output::replace(&temporary, target)
    } else {
        crate::safe_output::move_new(&temporary, target)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ListerMenu {
    File,
    Edit,
    Options,
    Plugins,
    Encoding,
}

impl ListerMenu {
    const HEADINGS: [(Self, &str, char); 5] = [
        (Self::File, "File", 'f'),
        (Self::Edit, "Edit", 'e'),
        (Self::Options, "Options", 'o'),
        (Self::Plugins, "Plugins", 'p'),
        (Self::Encoding, "Encoding", 'n'),
    ];

    fn visible(self, plugins: bool) -> bool {
        self != Self::Plugins || plugins
    }

    pub(crate) fn from_mnemonic(letter: char, plugins: bool) -> Option<Self> {
        Self::HEADINGS.iter().find_map(|&(menu, _, mnemonic)| {
            (mnemonic == letter.to_ascii_lowercase() && menu.visible(plugins)).then_some(menu)
        })
    }
}

pub(crate) fn caption_colors(pal: &Palette, system_theme: Option<egui::Theme>) -> Option<(Color32, Color32)> {
    let system_dark = system_theme.map(|theme| theme == egui::Theme::Dark);
    (system_dark != Some(pal.dark)).then_some((pal.face, pal.text))
}

/// A Lister window. Its state is shared with a deferred viewport so the
/// window repaints independently of the main window.
pub struct ViewerWindow {
    id: ViewportId,
    number: u64,
    state: Arc<Mutex<Viewer>>,
    title_dark: Option<bool>,
    builtin_only: bool,
}

impl ViewerWindow {
    pub(crate) fn show_root(&mut self, ui: &mut egui::Ui, pal: &Palette, hwnd: Option<windows::Win32::Foundation::HWND>) -> bool {
        let mut viewer = self.state.lock().unwrap();
        if viewer.id != ViewportId::ROOT {
            viewer.id = ViewportId::ROOT;
            self.id = ViewportId::ROOT;
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Title(format!("Lister - [{}]", viewer.path.display())));
        }
        viewer.pal = pal.clone();
        viewer.native_parent = hwnd.map(|hwnd| hwnd.0 as usize);
        if !viewer.closed { viewer.ui(ui); }
        !viewer.closed
    }

    pub(crate) fn set_preferences(&mut self, preferences: Preferences, code_page: Option<u32>) {
        self.set_startup_preferences(preferences, code_page, None);
    }

    pub(crate) fn set_startup_preferences(&mut self, preferences: Preferences, code_page: Option<u32>, bookmark: Option<&str>) {
        let mut viewer = self.state.lock().unwrap();
        viewer.preferences = preferences;
        viewer.wrap = preferences.wrap;
        viewer.fit = preferences.image_scale != 0;
        viewer.set_code_page(code_page.or_else(|| preferences.font.code_page()));
        viewer.encoding_changed = false;
        let mode = preferences.detect(&viewer.path, &viewer.head);
        if mode == Mode::Html && !viewer.paged && bookmark.is_some() {
            viewer.mode = Mode::Html;
            viewer.decode_text_at_bookmark(bookmark);
        } else {
            viewer.set_mode(mode);
        }
    }

    pub(crate) fn set_plugins(&mut self, plugins: &[crate::plugins::Plugin], config: &Path) {
        if !self.builtin_only { self.state.lock().unwrap().wlx.configure(plugins, config); }
    }

    pub(crate) fn set_named_plugin(&mut self, plugin: &crate::plugins::Plugin, config: &Path) {
        let mut viewer = self.state.lock().unwrap();
        viewer.wlx.configure(std::slice::from_ref(plugin), config);
        viewer.wlx.force_first();
    }

    pub(crate) fn use_builtin_only(&mut self) {
        self.builtin_only = true;
        let mut v = self.state.lock().unwrap();
        v.preferences.show_images = false;
        v.wlx.configure(&[], Path::new(""));
        let mode = v.preferences.detect(&v.path, &v.head);
        v.set_mode(mode);
    }

    pub fn open(id: u64, path: PathBuf, file: ViewerFile, pal: &Palette, code_page: Option<u32>) -> ViewerWindow {
        let mut viewer = Viewer::new(ViewportId::from_hash_of(("lister", id)), path, file, pal.clone());
        viewer.set_code_page(code_page);
        viewer.encoding_changed = false;
        ViewerWindow { id: viewer.id, number: id, state: Arc::new(Mutex::new(viewer)), title_dark: None, builtin_only: false }
    }

    pub fn viewport_id(&self) -> ViewportId {
        self.id
    }

    #[cfg(test)]
    pub(crate) fn active_plugin(&self) -> Option<usize> {
        self.state.lock().unwrap().wlx.active()
    }

    #[cfg(test)]
    pub(crate) fn display_state(&self) -> (PathBuf, Mode, TextFont, Option<u32>) {
        let viewer = self.state.lock().unwrap();
        (viewer.path.clone(), viewer.mode, viewer.preferences.font, viewer.code_page)
    }

    #[cfg(test)]
    pub(crate) fn startup_text_position(&self) -> Option<(usize, usize)> {
        self.state.lock().unwrap().top_source
    }

    pub fn take_open_error(&self) -> Option<(PathBuf, io::Error)> {
        self.state.lock().unwrap().open_error.take()
    }

    pub fn take_encoding_change(&self) -> Option<Option<u32>> {
        let mut viewer = self.state.lock().unwrap();
        std::mem::take(&mut viewer.encoding_changed).then_some(viewer.code_page)
    }

    pub fn replace_file(&mut self, path: PathBuf, file: ViewerFile) {
        let mut viewer = self.state.lock().unwrap();
        viewer.provider_sequence = None;
        if viewer.sequence.as_ref().is_some_and(|paths| !paths.contains(&path)) {
            viewer.sequence = None;
        }
        viewer.load(path, file);
    }

    pub(crate) fn set_file_sequence(&mut self, paths: Vec<PathBuf>) {
        self.state.lock().unwrap().sequence = Some(paths);
    }

    pub(crate) fn open_provider_sequence(ctx: &egui::Context, id: u64, items: Vec<Source>, pal: &Palette,
        code_page: Option<u32>, packers: crate::plugins::packer::Packers,
    ) -> io::Result<Self> {
        let first = items.first().ok_or(io::ErrorKind::NotFound)?;
        let window = Self::open(id, provider_display(first), ViewerFile::read(tempfile::tempfile()?)?, pal, code_page);
        {
            let mut viewer = window.state.lock().unwrap();
            viewer.provider_sequence = Some(ProviderSequence { items, packers, index: 0, load: None });
            viewer.load_provider(ctx, 0);
        }
        Ok(window)
    }

    /// Keeps the window alive for this frame. Returns false once it was closed.
    pub fn show(&mut self, ctx: &egui::Context, pal: &Palette) -> bool {
        let title = {
            let mut v = self.state.lock().unwrap();
            if v.closed {
                return false;
            }
            v.pal = pal.clone();
            if v.native_parent.is_none() {
                format!("Lister {} - [{}]", self.number, v.path.display())
            } else {
                let name = v.wlx.active().and_then(|index| v.wlx.plugins().nth(index)).map(|plugin| plugin.name());
                match name {
                    Some(name) => format!("Lister ({name}) - [{}]", v.path.display()),
                    None => format!("Lister - [{}]", v.path.display()),
                }
            }
        };
        let builder = ViewportBuilder::default().with_title(title.clone()).with_inner_size([960.0, 720.0]).with_min_inner_size([320.0, 200.0]);
        let colors = caption_colors(pal, ctx.system_theme());
        let state = self.state.clone();
        ctx.show_viewport_deferred(self.id, builder, move |ui, class| {
            let mut viewer = state.lock().unwrap();
            if class == egui::ViewportClass::Deferred {
                if viewer.native_parent.is_none()
                    && let Some(hwnd) = crate::win::owned_window(&title)
                {
                    viewer.native_parent = Some(hwnd.0 as usize);
                    ui.ctx().request_repaint_of(ViewportId::ROOT);
                }
                // The active caption can retain the system background after a theme change.
                crate::win::set_title_bar_by_title(&title, viewer.pal.dark, colors);
            }
            viewer.ui(ui);
        });
        if !ctx.embed_viewports() && self.title_dark != Some(pal.dark) {
            self.title_dark = Some(pal.dark);
            let theme = if pal.dark { egui::SystemTheme::Dark } else { egui::SystemTheme::Light };
            ctx.send_viewport_cmd_to(self.id, egui::ViewportCommand::SetTheme(theme));
        }
        true
    }
}

pub struct Viewer {
    id: ViewportId,
    pal: Palette,
    closed: bool,
    path: PathBuf,
    sequence: Option<Vec<PathBuf>>,
    provider_sequence: Option<ProviderSequence>,
    native_parent: Option<usize>,
    menu_cues: bool,
    wlx: crate::plugins::lister::View,
    pending_wlx: Option<usize>,
    mode: Mode,
    preferences: Preferences,
    size: u64,
    head: Vec<u8>,
    paged: bool,
    text_page: u64,
    page_offset: u64,
    auto_code_page: u32,
    auto_encoding: &'static str,
    last_rows: usize,
    lines: Vec<String>,
    links: Vec<(Range<TextPosition>, html::Target)>,
    encoding: String,
    code_page: Option<u32>,
    input: Option<ViewerInput>,
    saving: Option<SaveCopy>,
    printing: Option<Box<crate::printing::State>>,
    encoding_changed: bool,
    top_source: Option<(usize, usize)>,
    wrap: bool,
    /// Wrapped display lines: (source line, start byte, end byte).
    visual: Vec<(usize, usize, usize)>,
    visual_cols: usize,
    top: usize,
    sel: Option<(TextPosition, TextPosition)>,
    hex_sel: Option<(u64, u64)>,
    image: Option<Result<(egui::TextureHandle, [usize; 2]), String>>,
    rich_text: Option<Result<rich_text::Surface, String>>,
    media: Option<Result<media::Player, String>>,
    fit: bool,
    find: String,
    find_open: bool,
    find_focus: bool,
    find_case: bool,
    find_words: bool,
    find_regex: bool,
    find_hex: bool,
    hex_found: Option<Range<u64>>,
    found: Option<(TextPosition, TextPosition)>,
    file_search: Option<TextSearch>,
    message: String,
    open_error: Option<(PathBuf, io::Error)>,
    file: Arc<Mutex<File>>,
    hex_cache: (u64, Vec<u8>),
}

impl Viewer {
    fn new(id: ViewportId, path: PathBuf, source: ViewerFile, pal: Palette) -> Viewer {
        let mut v = Viewer {
            id,
            pal,
            closed: false,
            path,
            sequence: None,
            provider_sequence: None,
            native_parent: None,
            menu_cues: false,
            wlx: Default::default(),
            pending_wlx: None,
            mode: Mode::Text,
            preferences: Preferences::default(),
            size: 0,
            head: Vec::new(),
            paged: false,
            text_page: 0,
            page_offset: 0,
            auto_code_page: 65001,
            auto_encoding: "UTF-8",
            last_rows: 1,
            lines: Vec::new(),
            links: Vec::new(),
            encoding: String::new(),
            code_page: None,
            input: None,
            saving: None,
            printing: None,
            encoding_changed: false,
            top_source: None,
            wrap: true,
            visual: Vec::new(),
            visual_cols: 0,
            top: 0,
            sel: None,
            hex_sel: None,
            image: None,
            rich_text: None,
            media: None,
            fit: true,
            find: String::new(),
            find_open: false,
            find_focus: false,
            find_case: false,
            find_words: false,
            find_regex: false,
            find_hex: false,
            hex_found: None,
            found: None,
            file_search: None,
            message: String::new(),
            open_error: None,
            file: Arc::new(Mutex::new(source.file)),
            hex_cache: (u64::MAX, Vec::new()),
        };
        v.set_preview(source.size, source.head);
        v
    }

    fn load(&mut self, path: PathBuf, source: ViewerFile) {
        self.wlx.next_document(crate::plugins::lister::Document {
            path: &path, size: source.size, bytes: &source.head,
        });
        self.pending_wlx = None;
        self.path = path;
        self.file = Arc::new(Mutex::new(source.file));
        self.set_preview(source.size, source.head);
    }

    fn set_preview(&mut self, size: u64, head: Vec<u8>) {
        self.file_search = None;
        self.size = size;
        self.head = head;
        self.paged = size > TEXT_CAP;
        self.text_page = 0;
        self.page_offset = 0;
        let encoding = encoding_name(&self.head);
        self.auto_encoding = if self.paged && encoding == "ANSI (Windows-1252)"
            && std::str::from_utf8(&self.head).is_err_and(|error| error.error_len().is_none())
        {
            "UTF-8"
        } else {
            encoding
        };
        self.auto_code_page = match self.auto_encoding {
            "UTF-16 LE" => 1200,
            "UTF-16 BE" => 1201,
            "ANSI (Windows-1252)" => 1252,
            _ => 65001,
        };
        self.hex_cache = (u64::MAX, Vec::new());
        self.image = None;
        self.rich_text = None;
        self.media = None;
        self.top = 0;
        self.top_source = None;
        self.sel = None;
        self.hex_sel = None;
        self.found = None;
        self.hex_found = None;
        self.message.clear();
        self.mode = self.preferences.detect(&self.path, &self.head);
        if self.mode == Mode::Image && let Some((mode, _, _)) = self.picture_mode() {
            self.mode = mode;
        }
        let exceeds_view_limit = self.paged && matches!(self.mode, Mode::Html | Mode::RichText);
        if exceeds_view_limit {
            self.mode = Mode::Text;
        }
        if self.paged && self.mode != Mode::Media { self.load_page(0); } else { self.decode_text(); }
        if exceeds_view_limit {
            self.message = "This file exceeds the 32 MiB formatted view limit. Showing paged text.".into();
        }
    }

    fn set_mode(&mut self, mode: Mode) {
        let mode = if mode == Mode::Image { self.picture_mode().map_or(mode, |(mode, _, _)| mode) } else { mode };
        if matches!(mode, Mode::Html | Mode::RichText) && self.paged {
            self.message = "Formatted views support files up to 32 MiB.".into();
            return;
        }
        let rebuild = self.mode != mode && [self.mode, mode].iter().any(|mode| matches!(mode, Mode::Html | Mode::RichText | Mode::Media));
        if mode != Mode::RichText {
            self.rich_text = None;
        }
        if mode != Mode::Media {
            self.media = None;
        }
        let offset = self.byte_row_width().map(|width| self.top as u64 * width);
        self.mode = mode;
        if rebuild {
            self.top = 0;
            self.top_source = None;
            self.sel = None;
            self.found = None;
            self.file_search = None;
            self.message.clear();
            self.decode_text();
        } else if let Some((offset, width)) = offset.zip(self.byte_row_width()) {
            self.top = (offset / width) as usize;
        }
    }

    fn decode_text(&mut self) {
        self.decode_text_at_bookmark(None);
    }

    fn decode_text_at_bookmark(&mut self, bookmark: Option<&str>) {
        if matches!(self.mode, Mode::RichText | Mode::Media) {
            self.lines.clear();
            self.links.clear();
            self.visual.clear();
            self.encoding = if self.mode == Mode::RichText { "RTF" } else { "Media" }.into();
            return;
        }
        let text = if let Some(cp) = self.code_page {
            self.encoding = CODE_PAGES.iter().find(|(code, _)| *code == Some(cp)).map_or_else(|| format!("CP {cp}"), |(_, name)| (*name).into());
            let bom = if self.page_offset == 0 { matching_bom(&self.head, cp) } else { 0 };
            decode_forced(&self.head[bom..], cp).replace("\r\n", "\n").replace('\r', "\n")
        } else if self.paged {
            self.encoding = self.auto_encoding.into();
            let bom = if self.page_offset == 0 { matching_bom(&self.head, self.auto_code_page) } else { 0 };
            decode_forced(&self.head[bom..], self.auto_code_page)
                .replace("\r\n", "\n").replace('\r', "\n")
        } else {
            self.encoding = encoding_name(&self.head).into();
            decode(&self.head)
        };
        self.links.clear();
        let text = if self.mode == Mode::Html {
            let (text, position, links) = html::text(&text, bookmark);
            if !links.is_empty() {
                let starts: Vec<_> = std::iter::once(0).chain(text.match_indices('\n').map(|(byte, _)| byte + 1)).collect();
                let position = |byte: usize| {
                    let line = starts.partition_point(|start| *start <= byte) - 1;
                    TextPosition { line, byte: byte - starts[line] }
                };
                self.links.extend(links.into_iter().filter_map(|link| {
                    let raw = text.get(link.range.start..link.range.end.min(text.len()))?;
                    let trimmed = raw.trim();
                    if trimmed.is_empty() { return None; }
                    let start = link.range.start + raw.len() - raw.trim_start().len();
                    let target = html::target(&self.path, &link.href)?;
                    Some((position(start)..position(start + trimmed.len()), target))
                }));
            }
            if bookmark.is_some() {
                self.top_source = position;
                if position.is_none() { self.message = "HTML bookmark not found.".into(); }
            }
            text
        } else {
            text
        };
        self.lines = text.split('\n').map(str::to_owned).collect();
        self.visual_cols = 0;
    }

    fn load_page(&mut self, index: u64) {
        self.file_search = None;
        let index = index.min(self.size.div_ceil(TEXT_PAGE_BYTES).saturating_sub(1));
        let page = read_text_page(&mut self.file.lock().unwrap(), self.size, index, self.code_page.unwrap_or(self.auto_code_page));
        match page {
            Ok((offset, bytes)) => {
                self.text_page = index;
                self.page_offset = offset;
                self.head = bytes;
                self.top = 0;
                self.top_source = None;
                self.sel = None;
                self.found = None;
                self.decode_text();
                self.message.clear();
            }
            Err(error) => self.message = error.to_string(),
        }
    }

    fn last_text_page(&self) -> u64 {
        let end = self.page_offset + self.head.len() as u64;
        if end == self.size { end.saturating_sub(1) / TEXT_PAGE_BYTES }
        else { (end / TEXT_PAGE_BYTES).saturating_sub(1) }
    }

    fn extend_page(&mut self, before: bool) -> bool {
        if self.head.len() as u64 >= TEXT_CAP {
            self.message = "Selection window limit reached.".into();
            return false;
        }
        let index = if before { self.text_page.saturating_sub(1) } else { self.last_text_page() + 1 };
        let cp = self.code_page.unwrap_or(self.auto_code_page);
        let page = read_text_page(&mut self.file.lock().unwrap(), self.size, index, cp);
        let (offset, mut bytes) = match page {
            Err(e) => { self.message = e.to_string(); return false; }
            Ok(data) => data,
        };
        if bytes.is_empty() { return false; }
        if before {
            let bom = if offset == 0 { matching_bom(&bytes, cp) } else { 0 };
            let prefix = decode_forced(&bytes[bom..], cp).replace("\r\n", "\n").replace('\r', "\n");
            let lines = prefix.matches('\n').count();
            let tail = prefix.rsplit('\n').next().unwrap().len();
            let shift = |mut p: TextPosition| {
                if p.line == 0 { p.byte += tail; }
                p.line += lines;
                p
            };
            self.sel = self.sel.map(|(a,b)| (shift(a), shift(b)));
            self.top_source = Some((lines, tail));
            self.page_offset = offset;
            self.text_page = index;
            bytes.extend_from_slice(&self.head);
            self.head = bytes;
        } else {
            self.head.extend_from_slice(&bytes);
        }
        self.found = None;
        self.decode_text();
        true
    }

    fn goto_percent(&mut self, text: &str) -> bool {
        let Ok(value) = text.trim().replace(',', ".").parse::<f64>() else { return false; };
        if !(0.0..=100.0).contains(&value) { return false; }
        if let Some(host) = self.wlx.host() { return host.command(4, value.round() as i32); }
        let fraction = value / 100.0;
        let offset = (self.size.saturating_sub(1) as f64 * fraction) as u64;
        match self.mode {
            Mode::Hex | Mode::Binary => self.top = (offset / self.byte_row_width().unwrap()) as usize,
            Mode::Text if self.paged => {
                self.load_page(offset / TEXT_PAGE_BYTES);
                let count = offset.saturating_sub(self.page_offset).min(self.head.len() as u64) as usize;
                let cp = self.code_page.unwrap_or(self.auto_code_page);
                let prefix = decode_forced(&self.head[..count], cp).replace("\r\n", "\n").replace('\r', "\n");
                let line = prefix.bytes().filter(|&ch| ch == b'\n').count();
                let column = prefix.rsplit('\n').next().unwrap_or("").len();
                self.top_source = Some((line, column));
            }
            Mode::Text | Mode::Html => self.top = (self.visual.len().saturating_sub(1) as f64 * fraction) as usize,
            Mode::Image | Mode::RichText | Mode::Media => return false,
        }
        true
    }

    fn set_code_page(&mut self, cp: Option<u32>) {
        if self.code_page == cp || cp.is_some_and(|id| !code_page_supported(id)) {
            return;
        }
        self.file_search = None;
        let position = self.mode.is_text().then(|| self.visual.get(self.top)).flatten()
            .map(|&(line, byte, _)| (line, byte));
        self.code_page = cp;
        self.encoding_changed = true;
        self.sel = None;
        self.found = None;
        if self.mode != Mode::Html {
            self.mode = Mode::Text;
        }
        if self.paged { self.load_page(self.text_page); } else { self.decode_text(); }
        self.top_source = position;
    }

    fn next_file(&mut self, ctx: &egui::Context, delta: isize) {
        if let Some(sequence) = &self.provider_sequence {
            if let Some(index) = sequence.index.checked_add_signed(delta).filter(|&index| index < sequence.items.len()) {
                self.load_provider(ctx, index);
            }
            return;
        }
        if let Some(paths) = &self.sequence {
            let next = paths.iter().position(|path| *path == self.path)
                .and_then(|index| index.checked_add_signed(delta)).and_then(|index| paths.get(index)).cloned();
            if let Some(path) = next { self.open_path(ctx, path, false); }
            return;
        }
        let Some(dir) = self.path.parent() else { return };
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
        files.sort_by(|a, b| crate::format::natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
        if let Some(i) = files.iter().position(|p| *p == self.path) {
            let j = i as isize + delta;
            if j >= 0 && (j as usize) < files.len() {
                let path = files.swap_remove(j as usize);
                self.open_path(ctx, path, false);
            }
        }
    }

    fn load_provider(&mut self, ctx: &egui::Context, index: usize) {
        let Some(sequence) = self.provider_sequence.as_mut() else { return };
        let source = sequence.items[index].clone();
        let packers = sequence.packers.clone();
        let (send, result) = mpsc::channel();
        let cancel = Arc::new(crate::remote::Cancellation::default());
        let active = cancel.clone();
        let ctx = ctx.clone();
        let id = self.id;
        sequence.index = index;
        sequence.load = Some(ProviderLoad { result, cancel });
        self.wlx.clear();
        self.pending_wlx = None;
        self.file_search = None;
        self.message = format!("Loading {}…", source.name());
        std::thread::spawn(move || {
            let result = read_provider_file(&source, &active, &packers).map(|file| (provider_display(&source), file));
            let _ = send.send(result);
            ctx.request_repaint_of(id);
            ctx.request_repaint_of(ViewportId::ROOT);
        });
    }

    fn poll_provider(&mut self) {
        let Some(sequence) = self.provider_sequence.as_mut() else { return };
        let Some(load) = sequence.load.as_ref() else { return };
        let result = match load.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(io::Error::other("The viewer stopped before receiving the file.")),
        };
        sequence.load = None;
        match result {
            Ok((path, file)) => self.load(path, file),
            Err(error) => self.message = format!("Could not load {} ({error})", sequence.items[sequence.index].name()),
        }
    }

    fn open_path(&mut self, ctx: &egui::Context, path: PathBuf, reset_sequence: bool) {
        match ViewerFile::open(&path) {
            Ok(file) => {
                if reset_sequence {
                    self.sequence = None;
                    self.provider_sequence = None;
                }
                self.load(path, file);
                ctx.request_repaint_of(ViewportId::ROOT);
            }
            Err(error) => {
                self.open_error = Some((path, error));
                ctx.request_repaint_of(ViewportId::ROOT);
            }
        }
    }

    fn rewrap(&mut self, cols: usize) {
        if cols == self.visual_cols && !self.visual.is_empty() {
            return;
        }
        self.visual_cols = cols;
        self.visual.clear();
        for (line, text) in self.lines.iter().enumerate() {
            let has_tabs = self.wrap && text.contains('\t');
            if !self.wrap || (text.len() <= cols && !has_tabs) {
                self.visual.push((line, 0, text.len()));
                continue;
            }
            if text.is_ascii() && !has_tabs {
                for start in (0..text.len()).step_by(cols) {
                    self.visual.push((line, start, (start + cols).min(text.len())));
                }
                continue;
            }
            let mut start = 0;
            let mut width = 0;
            for (byte, grapheme) in text.grapheme_indices(true) {
                let columns = if grapheme == "\t" { 4 } else { 1 };
                if width + columns > cols {
                    self.visual.push((line, start, byte));
                    start = byte;
                    width = 0;
                }
                width += columns;
            }
            self.visual.push((line, start, text.len()));
        }
        if let Some((line, start)) = self.top_source.take() {
            self.top = self.visual.partition_point(|&(i, s, _)| (i, s) <= (line, start)).saturating_sub(1);
        }
    }

    fn hex_bytes(&mut self, offset: u64, len: usize) -> &[u8] {
        if self.page_offset == 0 && offset.saturating_add(len as u64) <= self.head.len() as u64 {
            return &self.head[offset as usize..offset as usize + len];
        }
        let block = offset / 65536 * 65536;
        if self.hex_cache.0 != block {
            let mut buf = vec![0u8; 65536 + 4096];
            let mut file = self.file.lock().unwrap();
            let n = file.seek(SeekFrom::Start(block)).and_then(|_| file.read(&mut buf)).unwrap_or(0);
            buf.truncate(n);
            self.hex_cache = (block, buf);
        }
        let start = (offset - block) as usize;
        let data = &self.hex_cache.1;
        data.get(start..).map(|data| &data[..len.min(data.len())]).unwrap_or_default()
    }

    #[cfg(test)]
    fn find_next(&mut self, backwards: bool) {
        self.search_next(backwards, None);
    }

    fn search_next(&mut self, backwards: bool, ctx: Option<&egui::Context>) {
        self.file_search = None;
        if self.find.is_empty() {
            return;
        }
        if let Some(host) = self.wlx.host() {
            let flags = i32::from(!self.wlx.searched) | ((self.find_case as i32) << 1)
                | ((self.find_words as i32) << 2) | ((backwards as i32) << 3);
            let found = host.search(&self.find, flags);
            self.wlx.searched = true;
            self.message = if found { String::new() } else { "Plugin search failed.".into() };
            return;
        }
        if self.find_hex {
            if let Err(e) = self.find_hex_next(backwards) {
                self.message = e;
            }
            return;
        }
        let find = if self.find_regex { self.find.clone() } else { regex::escape(&find_escapes(&self.find)) };
        let find = if self.find_words { format!(r"\b(?:{find})\b") } else { find };
        let regex = match crate::tc_regex::build(&find, self.find_case) {
            Ok(regex) => regex,
            Err(error) => { self.message = error.to_string(); return; }
        };
        let start = self.found.map_or_else(|| {
            let (line, byte, _) = self.visual.get(self.top).copied().unwrap_or((0, 0, 0));
            TextPosition { line, byte }
        }, |(first, end)| if backwards { first } else { end });
        if self.paged && let Some(ctx) = ctx {
            let at = self.lines.iter().take(start.line).map(|line| line.len() + 1).sum::<usize>() + start.byte;
            let (send, result) = mpsc::channel();
            let cancel = Arc::new(AtomicBool::new(false));
            let active = cancel.clone();
            let (file, size, page, cp) = (self.file.clone(), self.size, self.text_page, self.code_page.unwrap_or(self.auto_code_page));
            let (ctx, id) = (ctx.clone(), self.id);
            self.file_search = Some(TextSearch { result, cancel });
            self.message = "Searching file…".into();
            std::thread::spawn(move || {
                let _ = send.send(search_text_pages(&file, size, page, cp, at, backwards, &regex, &active));
                ctx.request_repaint_of(id);
            });
            return;
        }
        let matched = if find.contains('\n') || self.find_regex {
            let document = self.lines.join("\n");
            let mut line_start = 0usize;
            for line in self.lines.iter().take(start.line) {
                line_start += line.len() + 1;
            }
            let at = line_start + start.byte;
            let hits = || regex.find_iter(&document).filter_map(Result::ok).filter(|m| m.start() != m.end());
            let hit = if backwards {
                hits().take_while(|m| m.start() < at).last().or_else(|| hits().last())
            } else {
                hits().find(|m| m.start() >= at).or_else(|| hits().next())
            };
            hit.map(|hit| {
                let position = |offset| {
                    let prefix = &document[..offset];
                    let line = prefix.bytes().filter(|&b| b == b'\n').count();
                    let byte = prefix.rsplit('\n').next().unwrap().len();
                    TextPosition { line, byte }
                };
                (position(hit.start()), position(hit.end()))
            })
        } else {
            let n = self.lines.len();
            (0..=n).find_map(|step| {
                let i = if backwards { (start.line + n - step % n) % n } else { (start.line + step) % n };
                let hits = regex.find_iter(&self.lines[i]).filter_map(Result::ok).filter(|m| m.start() != m.end() && (step != 0
                    || if backwards { m.start() < start.byte } else { m.start() >= start.byte }));
                let hit = if backwards { hits.last() } else { hits.into_iter().next() }?;
                Some((TextPosition { line: i, byte: hit.start() }, TextPosition { line: i, byte: hit.end() }))
            })
        };
        if let Some(selection) = matched {
                self.found = Some(selection);
                self.sel = Some(selection);
                if self.mode != Mode::Html {
                    self.set_mode(Mode::Text);
                }
                if let Some(v) = self.visual.iter().position(|&(li, s, e)| li == selection.0.line && (s..e).contains(&selection.0.byte)) {
                    self.top = v.saturating_sub(5);
                }
                self.message.clear();
                return;
        }
        self.message = if self.paged { format!("\"{}\" not found on this page", self.find) }
            else { format!("\"{}\" not found", self.find) };
    }

    fn poll_text_search(&mut self) {
        let Some(search) = &self.file_search else { return };
        let result = match search.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(io::Error::other("The search stopped before returning a result.")),
        };
        self.file_search = None;
        match result {
            Ok(Some((page, hit))) => {
                if page != self.text_page {
                    self.load_page(page);
                }
                if !self.message.is_empty() && self.text_page != page { return; }
                let len = self.lines.iter().map(|line| line.len() + 1).sum::<usize>().saturating_sub(1);
                if hit.end > len && !self.extend_page(false) { return; }
                let position = |mut at: usize| {
                    for (line, text) in self.lines.iter().enumerate() {
                        if at <= text.len() {
                            return TextPosition { line, byte: text.floor_char_boundary(at) };
                        }
                        at -= text.len() + 1;
                    }
                    TextPosition { line: self.lines.len().saturating_sub(1), byte: self.lines.last().map_or(0, String::len) }
                };
                let selection = (position(hit.start), position(hit.end));
                self.sel = Some(selection);
                self.found = Some(selection);
                self.mode = Mode::Text;
                self.top_source = Some((selection.0.line, selection.0.byte));
                self.visual_cols = 0;
                self.message.clear();
            }
            Ok(None) => self.message = format!("\"{}\" not found", self.find),
            Err(error) => self.message = error.to_string(),
        }
    }

    fn find_hex_next(&mut self, backwards: bool) -> Result<(), String> {
        let needle = hex_pattern(&self.find)?;
        let here = self.byte_row_width().map_or(0, |width| self.top as u64 * width);
        let at = self.hex_found.as_ref().map_or(here, |m| if backwards { m.start } else { m.end });
        let mut ranges = if backwards { [0..at, at..self.size] } else { [at..self.size, 0..at] };
        for range in &mut ranges {
            let found = find_bytes(&mut self.file.lock().unwrap(), self.size, &needle, range.clone(), backwards).map_err(|e| e.to_string())?;
            if let Some(start) = found {
                let end = start + needle.len() as u64;
                self.hex_found = Some(start..end);
                self.hex_sel = Some((start, end));
                if self.mode != Mode::Binary {
                    self.set_mode(Mode::Hex);
                }
                self.top = (start / self.byte_row_width().unwrap()) as usize;
                self.message.clear();
                return Ok(());
            }
        }
        Err("Hex pattern not found.".into())
    }

    fn selected_text_range(&self) -> Option<Range<TextPosition>> {
        let (a, b) = self.sel?;
        (a != b).then(|| a.min(b)..a.max(b))
    }

    fn selected_text(&self) -> Option<String> {
        let Range { start, end } = self.selected_text_range()?;
        if start.line == end.line {
            return Some(self.lines[start.line][start.byte..end.byte].to_owned());
        }
        let first = &self.lines[start.line][start.byte..];
        let last = &self.lines[end.line][..end.byte];
        let middle = &self.lines[start.line + 1..end.line];
        let capacity = first.len() + last.len() + middle.iter().map(String::len).sum::<usize>() + 2 * (end.line - start.line);
        let mut text = String::with_capacity(capacity);
        text.push_str(first);
        for line in middle {
            text.push_str("\r\n");
            text.push_str(line);
        }
        text.push_str("\r\n");
        text.push_str(last);
        Some(text)
    }

    fn selected_source_bytes(&self) -> Option<&[u8]> {
        use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1252};

        let Range { start, end } = self.selected_text_range()?;
        let forced = self.code_page.or(self.paged.then_some(self.auto_code_page));
        let (encoding, bytes) = if let Some(code_page) = forced {
            let encoding = match code_page { 65001 => UTF_8, 1200 => UTF_16LE, 1201 => UTF_16BE, _ => WINDOWS_1252 };
            let bom = if self.page_offset == 0 { matching_bom(&self.head, code_page) } else { 0 };
            (encoding, &self.head[bom..])
        } else { match Encoding::for_bom(&self.head) {
            Some((encoding, bom_len)) => {
                let bytes = &self.head[bom_len..];
                if encoding == UTF_8 && std::str::from_utf8(bytes).is_err() {
                    // The text decoder falls back to Windows-1252 after an invalid UTF-8 BOM.
                    let (encoding, bom_len) = Encoding::for_bom(bytes).unwrap_or((WINDOWS_1252, 0));
                    (encoding, &bytes[bom_len..])
                } else {
                    (encoding, bytes)
                }
            }
            None => (if self.encoding == "UTF-8" { UTF_8 } else { WINDOWS_1252 }, self.head.as_slice()),
        } };
        let utf16 = encoding == UTF_16LE || encoding == UTF_16BE;
        let unit_width = if utf16 { 2 } else { 1 };
        let low = usize::from(encoding == UTF_16BE);
        let newline = |unit: &[u8]| {
            if utf16 && unit[1 - low] != 0 { None } else { Some(unit[low]) }
        };

        // Text positions count UTF-8 bytes after decoding and normalizing newlines.
        let mut line = 0;
        let mut line_start = 0;
        let mut source_offset = |position: TextPosition| {
            while line < position.line {
                let separator = bytes[line_start..].chunks_exact(unit_width)
                    .position(|unit| matches!(newline(unit), Some(b'\r' | b'\n')))?;
                line_start += separator * unit_width;
                let is_cr = newline(&bytes[line_start..line_start + unit_width]) == Some(b'\r');
                line_start += unit_width;
                if is_cr && bytes.get(line_start..line_start + unit_width).and_then(newline) == Some(b'\n') {
                    line_start += unit_width;
                }
                line += 1;
            }
            let text = &self.lines[position.line];
            if position.line + 1 == self.lines.len() && position.byte == text.len() {
                return Some(bytes.len());
            }
            let prefix = &text[..position.byte];
            let byte_in_line = if utf16 {
                prefix.encode_utf16().count() * 2
            } else if encoding == UTF_8 {
                position.byte
            } else if let Some(cp) = self.code_page {
                use windows::Win32::Globalization::WideCharToMultiByte;
                let prefix: Vec<_> = prefix.encode_utf16().collect();
                if prefix.is_empty() { 0 } else {
                    let n = unsafe { WideCharToMultiByte(cp, 0, &prefix, None, windows_core::PCSTR::null(), None) };
                    if n <= 0 { return None; }
                    n as usize
                }
            } else {
                prefix.chars().count()
            };
            Some((line_start + byte_in_line).min(bytes.len()))
        };
        bytes.get(source_offset(start)?..source_offset(end)?)
    }

    fn selected_hex_range(&self) -> Option<Range<u64>> {
        let (a, b) = self.hex_sel?;
        (a != b).then(|| a.min(b)..a.max(b))
    }

    fn read_hex_selection(&mut self, range: Range<u64>) -> std::io::Result<Cow<'_, [u8]>> {
        if range.start >= self.page_offset && range.end <= self.page_offset + self.head.len() as u64 {
            let start = (range.start - self.page_offset) as usize;
            let end = (range.end - self.page_offset) as usize;
            return Ok(Cow::Borrowed(&self.head[start..end]));
        }
        let mut file = self.file.lock().unwrap();
        file.seek(SeekFrom::Start(range.start))?;
        let mut bytes = vec![0; (range.end - range.start) as usize];
        file.read_exact(&mut bytes)?;
        Ok(Cow::Owned(bytes))
    }

    fn copy_hex_selection(&mut self, ctx: &egui::Context, format: CopyFormat) {
        let Some(range) = self.selected_hex_range() else { return };
        // The text clipboard requires one contiguous string, up to three times the raw size in Hex.
        if range.end - range.start > TEXT_CAP {
            self.message = "Select up to 32 MiB to copy".into();
            ctx.request_repaint();
            return;
        }
        let (encoding, bom_len) = encoding_rs::Encoding::for_bom(&self.head).unwrap_or_else(|| {
            let encoding = if self.encoding == "UTF-8" { encoding_rs::UTF_8 } else { encoding_rs::WINDOWS_1252 };
            (encoding, 0)
        });
        let starts_at_zero = range.start == 0;
        let cp = self.code_page;
        let bytes = match self.read_hex_selection(range) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.message = format!("Could not copy selection ({error})");
                ctx.request_repaint();
                return;
            }
        };
        let text = match format {
            CopyFormat::Hex => hex_values(&bytes),
            CopyFormat::Text => {
                let start = if !starts_at_zero { 0 } else if let Some(cp) = cp {
                    matching_bom(&bytes, cp)
                } else { bom_len.min(bytes.len()) };
                let bytes = &bytes[start..];
                let decoded = cp.map_or_else(|| encoding.decode_without_bom_handling(bytes).0, |cp| decode_forced(bytes, cp));
                decoded.chars().map(|ch| if ch.is_control() && !matches!(ch, '\r' | '\n' | '\t') { '.' } else { ch }).collect()
            }
        };
        ctx.copy_text(text);
        if !self.message.is_empty() {
            self.message.clear();
            ctx.request_repaint();
        }
    }

    fn copy_selection(&mut self, ctx: &egui::Context, format: CopyFormat) {
        match (self.mode, format) {
            (Mode::Hex | Mode::Binary, format) => self.copy_hex_selection(ctx, format),
            (Mode::RichText, CopyFormat::Text) => {
                if let Some(Ok(surface)) = &self.rich_text {
                    surface.copy();
                }
            }
            (Mode::Media, _) => {}
            (_, CopyFormat::Text) => {
                if let Some(text) = self.selected_text() {
                    ctx.copy_text(text);
                }
            }
            (Mode::Text, CopyFormat::Hex) => {
                if let Some(bytes) = self.selected_source_bytes() {
                    ctx.copy_text(hex_values(bytes));
                }
            }
            (Mode::Image | Mode::Html | Mode::RichText, CopyFormat::Hex) => {}
        }
    }

    fn copy_context_menu(&mut self, response: &egui::Response) {
        let layout = crate::menu::Layout::new(&response.ctx);
        egui::Popup::context_menu(response).frame(layout.frame(&response.ctx)).show(|ui| {
            let has_selection = if self.byte_row_width().is_some() { self.selected_hex_range().is_some() } else { self.selected_text_range().is_some() };
            for (label, shortcut, format) in [
                ("Copy as text", "Ctrl+C", CopyFormat::Text),
                ("Copy as hexadecimal", "Ctrl+Shift+C", CopyFormat::Hex),
            ] {
                if layout.button(ui, has_selection && (self.mode != Mode::Html || matches!(format, CopyFormat::Text)), label, shortcut).clicked() {
                    self.copy_selection(ui.ctx(), format);
                    ui.close();
                }
            }
        });
    }

    fn pick_file(&mut self, ctx: &egui::Context, save: bool) {
        if save && (self.saving.is_some() || self.provider_loading()) {
            return;
        }
        let path = match crate::win::file_dialog::pick(&self.path, save) {
            Ok(Some(path)) => path,
            Ok(None) => return,
            Err(error) => {
                self.message = error.to_string();
                return;
            }
        };
        if save {
            let source = self.file.clone();
            let displayed = self.path.clone();
            let cancel = Arc::new(AtomicBool::new(false));
            let flag = cancel.clone();
            let ctx = ctx.clone();
            let id = self.id;
            let (send, result) = mpsc::channel();
            self.saving = Some(SaveCopy { result, cancel });
            self.message = "Saving copy…".into();
            std::thread::spawn(move || {
                let result = if displayed.canonicalize().ok().zip(path.canonicalize().ok()).is_some_and(|(a, b)| a == b) {
                    Err(io::Error::other("Choose a different destination for the copy."))
                } else {
                    save_file_copy(&source, &path, &flag)
                };
                let _ = send.send(result);
                ctx.request_repaint_of(id);
            });
        } else {
            self.open_path(ctx, path, true);
        }
    }

    fn poll_save(&mut self) {
        let Some(save) = &self.saving else { return };
        let result = match save.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(io::Error::other("The save operation stopped.")),
        };
        self.saving = None;
        self.message = match result {
            Ok(()) => "Copy saved.".into(),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => "Save cancelled.".into(),
            Err(error) => format!("Could not save copy ({error})"),
        };
    }

    fn provider_loading(&self) -> bool {
        self.provider_sequence.as_ref().is_some_and(|sequence| sequence.load.is_some())
    }

    fn action(&mut self, ctx: &egui::Context, action: Action) {
        if let Some(host) = self.wlx.host() {
            let result = match action {
                Action::Print => Some(host.print(&self.path)),
                Action::Copy(_) => Some(host.command(1, 0)),
                Action::SelectAll => Some(host.command(3, 0)),
                Action::Find | Action::FindNext { .. } => {
                    let next = !matches!(action, Action::Find);
                    if host.dialog(next) { return; }
                    if !next || self.find.is_empty() {
                        self.wlx.searched = false;
                        self.find_open = true;
                        self.find_focus = true;
                        return;
                    }
                    None
                }
                Action::Wrap | Action::Fit | Action::Font(_) => {
                    let flags = match action {
                        Action::Wrap => self.wlx.params ^ 1,
                        Action::Fit => (self.wlx.params ^ 2) & !32,
                        Action::Font(font) => (self.wlx.params & !12) | Self::wlx_font(font),
                        _ => unreachable!(),
                    };
                    let ok = host.command(2, flags);
                    if ok {
                        self.wlx.params = flags;
                        self.wrap = flags & 1 != 0;
                        self.fit = flags & 2 != 0;
                        if let Action::Font(font) = action { self.preferences.font = font; }
                    }
                    Some(ok)
                }
                _ => None,
            };
            if let Some(ok) = result {
                self.message = if ok { String::new() } else { "The plugin declined this command.".into() };
                return;
            }
        }
        match action {
            Action::Open => self.pick_file(ctx, false),
            Action::SaveAs => self.pick_file(ctx, true),
            Action::Print if self.mode.is_text() && !self.provider_loading() => {
                let name = self.path.file_name().unwrap_or_default().to_string_lossy();
                let (title, lines) = if let Some(selection) = self.selected_text() {
                    (format!("{name} (selection)"), selection.lines().map(str::to_owned).collect())
                } else if self.paged {
                    (format!("{name} (current Lister page)"), self.lines.clone())
                } else {
                    (name.into_owned(), self.lines.clone())
                };
                self.printing = Some(Box::new(crate::printing::State::text(crate::printing::Document::new(title, lines))));
            }
            Action::Print => {}
            Action::Reload => {
                if let Some(sequence) = &self.provider_sequence {
                    self.load_provider(ctx, sequence.index);
                } else {
                    self.open_path(ctx, self.path.clone(), false);
                }
            }
            Action::NextFile(delta) => self.next_file(ctx, delta),
            Action::Close => self.close(ctx),
            Action::Copy(format) => self.copy_selection(ctx, format),
            Action::SelectAll => match self.mode {
                Mode::Hex | Mode::Binary => self.hex_sel = Some((0, self.size)),
                Mode::Text | Mode::Html => {
                    if let Some(last) = self.lines.last() {
                        self.sel = Some((TextPosition { line: 0, byte: 0 }, TextPosition { line: self.lines.len() - 1, byte: last.len() }));
                    }
                }
                Mode::Image | Mode::Media => {}
                Mode::RichText => {
                    if let Some(Ok(surface)) = &self.rich_text {
                        surface.select_all();
                    }
                }
            },
            Action::Find | Action::FindNext { .. } if matches!(self.mode, Mode::RichText | Mode::Media) => {
                self.message = "Switch to Text to search the file contents.".into();
            }
            Action::Find => {
                self.find_open = true;
                self.find_focus = true;
            }
            Action::FindNext { backwards } => self.search_next(backwards, Some(ctx)),
            Action::Mode(mode) => {
                self.wlx.internal();
                if matches!(mode, Mode::RichText | Mode::Media) {
                    self.find_open = false;
                    self.find_focus = false;
                }
                self.set_mode(mode);
            }
            Action::Font(font) => {
                self.wlx.internal();
                self.preferences.font = font;
                if let Some(code_page) = font.code_page() {
                    self.set_code_page(Some(code_page));
                }
                if self.mode != Mode::Html {
                    self.mode = Mode::Text;
                }
                self.visual_cols = 0;
            }
            Action::Wrap => {
                self.wrap = !self.wrap;
                self.visual_cols = 0;
            }
            Action::Fit => self.fit = !self.fit,
            Action::Encoding(code) => {
                self.wlx.internal();
                if !self.mode.is_text() {
                    self.set_mode(Mode::Text);
                }
                self.set_code_page(code);
                self.message.clear();
                ctx.request_repaint_of(ViewportId::ROOT);
            }
            Action::Plugin(index) => {
                self.find_open = false;
                self.find_focus = false;
                self.pending_wlx = Some(index);
            }
            Action::Internal => {
                self.wlx.internal();
                self.pending_wlx = None;
                self.message.clear();
                ctx.request_repaint_of(ViewportId::ROOT);
            }
            Action::CodePage | Action::Position => {
                let (kind, text) = if matches!(action, Action::CodePage) {
                    (InputKind::CodePage, self.code_page.map_or_else(String::new, |code| code.to_string()))
                } else {
                    (InputKind::Position, String::new())
                };
                self.input = Some(ViewerInput { kind, text, error: None, first: true });
                ctx.request_repaint();
            }
        }
    }

    fn input_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut input) = self.input.take() else { return };
        let (title, label) = match input.kind {
            InputKind::CodePage => ("Other encoding", "Windows code page (for example 866)"),
            InputKind::Position => ("Go to position", "Percent (0–100)"),
        };
        let width = (ctx.content_rect().width() - 48.0).clamp(0.0, 360.0);
        let (choice, escape) = crate::dialogs::modal(ctx, "lister-input", title, &self.pal, width, |ui| {
            ui.label(label);
            let id = ui.make_persistent_id("lister-input-value");
            let first = std::mem::take(&mut input.first);
            crate::dialogs::focus_select_modal(ui, id, first, 0, input.text.chars().count());
            let enter = ui.memory(|mem| mem.has_focus(id)) && crate::dialogs::enter(ui)
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter));
            if ui.add(crate::text_edit::field(&mut input.text, f32::INFINITY).id(id)).changed() {
                input.error = None;
            }
            if let Some(error) = input.error {
                ui.colored_label(self.pal.error, error);
            }
            crate::dialogs::buttons(ui, &["OK", "Cancel"], Some(0)).or_else(|| enter.then_some(0))
        });
        if escape || choice == Some(1) {
            return;
        }
        if choice == Some(0) {
            input.error = match input.kind {
                InputKind::CodePage => {
                    if let Some(code) = input.text.trim().parse::<u32>().ok().filter(|&code| code_page_supported(code)) {
                        self.action(ctx, Action::Encoding(Some(code)));
                        return;
                    }
                    Some("Enter an installed Windows code page.")
                }
                InputKind::Position if self.goto_percent(&input.text) => return,
                InputKind::Position => Some("Enter a position from 0 to 100 percent."),
            };
        }
        self.input = Some(input);
    }

    fn close(&mut self, ctx: &egui::Context) {
        self.wlx.clear();
        self.closed = true;
        // The main window drops the viewport on its next frame.
        ctx.request_repaint_of(ViewportId::ROOT);
    }

    /// Draws the viewer window contents (deferred viewport callback).
    fn ui(&mut self, ui: &mut egui::Ui) {
        let pal = &self.pal.clone();
        {
            let ctx = ui.ctx().clone();
            use crate::win::lister_menu::{self, Input};
            let window = self.native_parent.map(|hwnd| windows::Win32::Foundation::HWND(hwnd as _));
            let menu_enabled = self.input.is_none() && self.printing.is_none();
            let plugins = self.wlx.available();
            let (mut menu_input, native_alt) = window.map_or((None, false), |window| {
                lister_menu::take_input(window, &ctx, menu_enabled.then_some(plugins))
            });
            let alt = native_alt || ctx.input(|i| i.focused && i.modifiers.alt && !i.modifiers.ctrl && !i.modifiers.shift);
            if menu_enabled && menu_input.is_none() {
                menu_input = ctx.input_mut(|input| {
                    let mut heading = None;
                    input.events.retain(|event| {
                        if let egui::Event::Key { key, modifiers, pressed: true, repeat: false, .. } = event
                            && modifiers.alt && !modifiers.ctrl && !modifiers.shift
                            && let Some(menu) = crate::app::letter_of(*key).and_then(|letter| ListerMenu::from_mnemonic(letter, plugins))
                        {
                            heading = Some(menu);
                            return false;
                        }
                        !matches!(event, egui::Event::Text(_) if heading.is_some())
                    });
                    heading.map(Input::Open)
                });
            }
            let popup_open = egui::Popup::is_any_open(&ctx);
            let open_by_key = match menu_input {
                Some(Input::Open(menu)) if menu_enabled && menu.visible(plugins) => Some(menu),
                Some(Input::Toggle) if menu_enabled && !popup_open => Some(ListerMenu::File),
                _ => None,
            };
            self.menu_cues = open_by_key.is_some() || self.menu_cues && popup_open && menu_input.is_none();
            if menu_input.is_some() && popup_open {
                egui::Popup::close_all(&ctx);
            }
            let copy = if menu_input.is_some() || self.input.is_some() || self.printing.is_some() || self.find_focus || ctx.text_edit_focused() || popup_open {
                None
            } else {
                ctx.input(|i| {
                    if i.modifiers.ctrl && i.modifiers.shift && !i.modifiers.alt && i.key_pressed(Key::C) {
                        Some(CopyFormat::Hex)
                    } else if i.events.iter().any(|e| matches!(e, egui::Event::Copy)) {
                        Some(CopyFormat::Text)
                    } else {
                        None
                    }
                })
            };
            if ctx.input(|i| i.viewport().close_requested()) {
                self.close(&ctx);
                return;
            }
            self.poll_text_search();
            self.poll_provider();
            self.poll_save();
            if let Some(host) = self.wlx.host() {
                let updates = host.take_updates();
                if let Some(value) = updates.percent { self.wlx.percent = Some(value); }
                if let Some(value) = updates.wrap { self.wrap = value; }
                if let Some(value) = updates.fit {
                    self.fit = value != 0;
                    if value != 1 { self.wlx.params = (self.wlx.params & !32) | if value == 3 { 32 } else { 0 }; }
                }
                if let Some(value) = updates.center {
                    self.wlx.params = (self.wlx.params & !64) | if value { 64 } else { 0 };
                }
                if let Some(value) = updates.font {
                    self.preferences.font = match value { 4 => TextFont::Ansi, 8 => TextFont::Oem, 12 => TextFont::Variable, _ => self.preferences.font };
                }
                if updates.next { self.action(&ctx, Action::NextFile(1)); }
            }
            if let Some(input) = self.wlx.take_input() {
                use crate::plugins::lister::Input::{DismissPopup, Key};
                match input {
                    DismissPopup => egui::Popup::close_all(&ctx),
                    Key(0x1B) if egui::Popup::is_any_open(&ctx) => egui::Popup::close_all(&ctx),
                    Key(0x1B | 0x51) => self.action(&ctx, Action::Close),
                    Key(0x4E) => self.action(&ctx, Action::NextFile(1)),
                    Key(0x50) => self.action(&ctx, Action::NextFile(-1)),
                    Key(0x241) => self.action(&ctx, Action::SelectAll),
                    Key(0x243) => self.action(&ctx, Action::Copy(CopyFormat::Text)),
                    Key(0x250) => self.action(&ctx, Action::Print),
                    Key(0x76 | 0x246) => self.action(&ctx, Action::Find),
                    Key(key @ (0x72 | 0x172)) => self.action(&ctx, Action::FindNext { backwards: key == 0x172 }),
                    Key(0x71) => self.action(&ctx, Action::Reload),
                    Key(0x31) => self.action(&ctx, Action::Mode(Mode::Text)),
                    Key(0x32) => self.action(&ctx, Action::Mode(Mode::Binary)),
                    Key(0x33) => self.action(&ctx, Action::Mode(Mode::Hex)),
                    Key(0x35) => self.action(&ctx, Action::Mode(Mode::Html)),
                    Key(0x34) => {
                        if let Some(action) = self.next_plugin() { self.action(&ctx, action); }
                    }
                    _ => {}
                }
            }
            if menu_input.is_none() {
                self.handle_keys(&ctx);
            }
            if self.closed {
                return;
            }
            let popup = egui::Panel::top("lister-menu")
                .frame(egui::Frame::new().fill(pal.bar).inner_margin(egui::Margin::symmetric(4, 2)))
                .show(ui, |ui| self.main_menu(ui, open_by_key, menu_enabled && (alt || self.menu_cues))).inner;
            if self.closed {
                return;
            }
            egui::Panel::top("lister-bar")
                .frame(egui::Frame::new().fill(pal.bar).inner_margin(egui::Margin::symmetric(6, 4)))
                .show(ui, |ui| self.top_bar(ui));
            egui::Panel::bottom("lister-status")
                .frame(egui::Frame::new().fill(pal.face).inner_margin(egui::Margin::symmetric(6, 3)))
                .show(ui, |ui| self.status(ui));
            if self.find_open {
                egui::Panel::bottom("lister-find")
                    .frame(egui::Frame::new().fill(pal.face).inner_margin(egui::Margin::symmetric(6, 4)))
                    .show(ui, |ui| self.find_bar(ui));
            }
            egui::CentralPanel::no_frame().show(ui, |ui| {
                let rect = ui.max_rect();
                ui.painter().rect_filled(rect, 0.0, pal.list_bg);
                let showing_plugin = self.draw_wlx(ui, rect, popup);
                if showing_plugin || self.mode != Mode::RichText {
                    self.rich_text = None;
                }
                if showing_plugin || self.mode != Mode::Media {
                    self.media = None;
                }
                if showing_plugin { return; }
                match self.mode {
                    Mode::Text | Mode::Html => self.draw_text(ui, rect, pal),
                    Mode::Hex | Mode::Binary => self.draw_bytes(ui, rect, pal),
                    Mode::Image => self.draw_image(ui, rect, pal),
                    Mode::RichText => self.draw_rich_text(ui, rect, popup.is_none() && menu_enabled),
                    Mode::Media => self.draw_media(ui, rect, popup.is_none() && menu_enabled),
                }
            });
            if let Some(window) = window
                && !egui::Popup::is_any_open(&ctx)
            {
                lister_menu::restore_focus(window);
            }
            if let Some(print) = self.printing.as_mut() {
                if !print.draw(&ctx, pal, None) {
                    self.printing = None;
                }
            } else if self.input.is_some() {
                self.input_dialog(&ctx);
            } else if let Some(format) = copy {
                self.action(&ctx, Action::Copy(format));
            }
        }
    }

    fn wlx_font(font: TextFont) -> i32 {
        match font { TextFont::Oem => 8, TextFont::Variable => 12, _ => 4 }
    }

    fn draw_wlx(&mut self, ui: &egui::Ui, rect: egui::Rect, popup: Option<egui::Rect>) -> bool {
        if ui.ctx().will_discard() {
            return self.wlx.active().is_some();
        }
        if self.input.is_some() || self.printing.is_some() {
            self.wlx.hide();
            return self.wlx.active().is_some();
        }
        let Some(parent) = self.native_parent.filter(|_| self.provider_sequence.is_none()) else { return false };
        let parent = windows::Win32::Foundation::HWND(parent as _);
        let document = || crate::plugins::lister::Document { path: &self.path, size: self.size, bytes: &self.head };
        let before = self.wlx.active();
        let flags = Self::wlx_font(self.preferences.font) | i32::from(self.wrap) | (i32::from(self.fit) << 1)
            | (self.wlx.params & 96) | if ui.visuals().dark_mode { 384 } else { 0 };
        if (flags ^ self.wlx.params) & 384 != 0 && let Some(host) = self.wlx.host() {
            host.command(2, flags);
        }
        self.wlx.params = flags;
        if let Some(index) = self.pending_wlx.take() {
            self.message = self.wlx.select(index, parent, rect, ui.ctx().pixels_per_point(), document())
                .err().map(|error| error.to_string()).unwrap_or_default();
            ui.ctx().request_repaint();
        }
        let auto = self.preferences.startup.is_none() && self.preferences.show_images;
        let shown = self.wlx.update(parent, rect, popup, ui.ctx(), document(), auto, false);
        if self.wlx.active() != before { ui.ctx().request_repaint_of(ViewportId::ROOT); }
        shown
    }

    fn next_plugin(&self) -> Option<Action> {
        let count = self.wlx.plugins().count();
        if count > 0 && self.provider_sequence.is_none() {
            let next = self.wlx.active().map_or(0, |index| index + 1);
            if next < count { Some(Action::Plugin(next)) }
            else { Some(Action::Internal) }
        } else {
            self.picture_mode().map(|(mode, _, _)| Action::Mode(mode))
        }
    }

    fn picture_mode(&self) -> Option<(Mode, &'static str, &'static str)> {
        if !self.paged && rich_text::looks_like_rtf(&self.head) {
            Some((Mode::RichText, "Rich text (RTF)", "4 RTF"))
        } else if media::supports(&self.path) {
            Some((Mode::Media, "Multimedia", "4 Media"))
        } else {
            is_image(&self.path).then_some((Mode::Image, "Image", "4 Image"))
        }
    }

    fn draw_media(&mut self, ui: &mut egui::Ui, rect: Rect, visible: bool) {
        if ui.ctx().will_discard() && self.media.is_none() { return; }
        let parent = self.native_parent.map(|raw| windows::Win32::Foundation::HWND(raw as _));
        let player = self.media.get_or_insert_with(|| media::Player::open(&self.path, ui.ctx()).map_err(|error| error.message()));
        match player {
            Ok(player) => player.ui(ui, rect, parent, visible),
            Err(error) => { ui.centered_and_justified(|ui| ui.label(error.as_str())); }
        }
    }

    fn draw_rich_text(&mut self, ui: &mut egui::Ui, rect: Rect, visible: bool) {
        if ui.ctx().will_discard() { return; }
        let Some(parent) = self.native_parent else { return; };
        let surface = self.rich_text.get_or_insert_with(|| {
            rich_text::Surface::open(windows::Win32::Foundation::HWND(parent as _), &self.head)
                .map_err(|error| error.to_string())
        });
        match surface {
            Ok(surface) => surface.layout(rect, ui.ctx().pixels_per_point(), self.wrap, visible),
            Err(error) => {
                ui.centered_and_justified(|ui| ui.label(error.as_str()));
            }
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        if self.input.is_some() || self.printing.is_some() || self.find_focus || egui::Popup::is_any_open(ctx) {
            return;
        }
        let typing = ctx.text_edit_focused();
        let pressed = |k: Key| ctx.input(|i| i.key_pressed(k));
        let mods = ctx.input(|i| i.modifiers);
        if pressed(Key::Escape) {
            if self.file_search.take().is_some() {
                self.message.clear();
            } else if self.find_open {
                self.find_open = false;
            } else {
                self.action(ctx, Action::Close);
            }
            return;
        }
        if typing {
            return;
        }
        let plain = !mods.any();
        let ctrl = mods.ctrl && !mods.alt && !mods.shift;
        if plain && pressed(Key::Space) && self.mode == Mode::Media {
            if let Some(Ok(player)) = &mut self.media && let Err(error) = player.toggle() {
                self.message = error.message();
            }
            return;
        }
        let action = if plain && pressed(Key::F2) {
            Action::Reload
        } else if plain && pressed(Key::Q) {
            Action::Close
        } else if ctrl && pressed(Key::O) {
            Action::Open
        } else if ctrl && pressed(Key::P) {
            Action::Print
        } else if plain && pressed(Key::Num1) {
            Action::Mode(Mode::Text)
        } else if plain && pressed(Key::Num2) {
            Action::Mode(Mode::Binary)
        } else if plain && pressed(Key::Num3) {
            Action::Mode(Mode::Hex)
        } else if plain && pressed(Key::Num5) {
            Action::Mode(Mode::Html)
        } else if plain && pressed(Key::Num4) {
            let Some(action) = self.next_plugin() else { return };
            action
        } else if plain && pressed(Key::A) {
            Action::Font(TextFont::Ansi)
        } else if plain && pressed(Key::S) {
            Action::Font(TextFont::Oem)
        } else if plain && pressed(Key::V) {
            Action::Font(TextFont::Variable)
        } else if plain && pressed(Key::W) {
            Action::Wrap
        } else if plain && pressed(Key::N) || mods.alt && !mods.ctrl && pressed(Key::ArrowRight) {
            Action::NextFile(1)
        } else if plain && pressed(Key::P) || mods.alt && !mods.ctrl && pressed(Key::ArrowLeft) {
            Action::NextFile(-1)
        } else if plain && pressed(Key::F7) || ctrl && pressed(Key::F) {
            Action::Find
        } else if pressed(Key::F3) || pressed(Key::F5) || mods.shift && pressed(Key::F7) {
            Action::FindNext { backwards: mods.shift && !pressed(Key::F7) || mods.ctrl }
        } else if ctrl && pressed(Key::A) {
            Action::SelectAll
        } else if plain && pressed(Key::F) && self.mode == Mode::Image {
            Action::Fit
        } else {
            return;
        };
        self.action(ctx, action);
    }

    fn main_menu(&mut self, ui: &mut egui::Ui, open_by_key: Option<ListerMenu>, show_cues: bool) -> Option<egui::Rect> {
        use egui::Popup;

        let headings = egui::MenuBar::new().ui(ui, |ui| {
            let font = egui::TextStyle::Body.resolve(ui.style());
            ListerMenu::HEADINGS.map(|(menu, title, mnemonic)| {
                menu.visible(self.wlx.available()).then(|| {
                    let label = crate::menu::accel_title(title, show_cues.then_some(mnemonic), &font, ui.visuals().text_color());
                    (menu, ui.button(label))
                })
            })
        }).inner;
        let ctx = ui.ctx();
        let open = headings.iter().flatten().find(|(_, response)| {
            Popup::is_id_open(ctx, Popup::default_response_id(response))
        });
        let clicked = headings.iter().flatten().find(|(_, response)| response.clicked());
        let moving = ctx.input(|input| input.pointer.delta() != egui::Vec2::ZERO);
        let hovered = open.filter(|_| moving)
            .and_then(|_| headings.iter().flatten().find(|(_, response)| response.hovered()));
        let keyboard = if let Some(heading) = open_by_key {
            headings.iter().flatten().find(|(menu, _)| *menu == heading)
        } else {
            open.and_then(|(_, current)| {
                let offset = ctx.input_mut(|input| {
                    if input.consume_key(egui::Modifiers::NONE, Key::ArrowRight) { Some(1) }
                    else if input.consume_key(egui::Modifiers::NONE, Key::ArrowLeft) { Some(-1) }
                    else { None }
                })?;
                let mut visible = headings.iter().flatten();
                let count = visible.clone().count() as isize;
                let index = visible.clone().position(|(_, response)| response.id == current.id)? as isize;
                visible.nth((index + offset).rem_euclid(count) as usize)
            })
        };
        // Resolve the heading before painting any popup, so only one popup can cover WLX.
        let (menu, response) = keyboard.or(clicked).or(hovered).or(open)?;
        let popup = Popup::menu(response);
        let focus_first = popup.get_id().with("lister-focus-first");
        if keyboard.is_some() {
            ctx.memory_mut(|mem| mem.move_focus(egui::FocusDirection::None));
            ctx.data_mut(|data| data.insert_temp(focus_first, true));
        }
        let popup = if keyboard.is_some() || open.is_some_and(|(_, previous)| previous.id != response.id) {
            popup.open_memory(Some(true.into()))
        } else {
            popup
        };
        let popup = popup.show(|ui| {
            if ui.is_sizing_pass() {
                ui.ctx().request_discard("Measure Lister menu");
            }
            let focus_first = ui.is_visible()
                && ui.data_mut(|data| data.remove_temp::<bool>(focus_first)).unwrap_or(false);
            (self.menu_items(ui, *menu, focus_first), ui.is_visible())
        })?;
        if let Some(action) = popup.inner.0 {
            self.action(ctx, action);
        }
        // The popup is still painted on its closing frame.
        if popup.response.should_close() {
            ctx.request_repaint();
        }
        let rect = popup.response.rect;
        (popup.inner.1 && rect.is_positive()).then_some(rect)
    }

    fn menu_items(&self, ui: &mut egui::Ui, menu: ListerMenu, focus_first: bool) -> Option<Action> {
        let layout = crate::menu::Layout::new(ui.ctx());
        let focus_first = std::cell::Cell::new(focus_first);
        let item = |ui: &mut egui::Ui, label: &str, detail: &str, enabled, checked, action| {
            let row = crate::menu::Row { label, detail, enabled, checked };
            let response = layout.row_button(ui, row);
            if enabled && focus_first.replace(false) {
                response.request_focus();
                ui.request_repaint();
            }
            response.clicked().then(|| {
                ui.close();
                action
            })
        };
        let command = |ui: &mut egui::Ui, label: &str, detail: &str, enabled, action| {
            item(ui, label, detail, enabled, false, action)
        };
        let mut action = None;
        let internal = self.wlx.active().is_none();
        match menu {
            ListerMenu::File => {
                action = command(ui, "Open…", "Ctrl+O", true, Action::Open)
                    .or(command(ui, "Save as…", "", self.saving.is_none() && !self.provider_loading(), Action::SaveAs))
                    .or(command(ui, "Reload file", "F2", true, Action::Reload))
                    .or(command(ui, "Print…", "Ctrl+P", (!internal || self.mode.is_text()) && !self.provider_loading(), Action::Print));
                ui.separator();
                action = action
                    .or(command(ui, "Previous file", "P", true, Action::NextFile(-1)))
                    .or(command(ui, "Next file", "N", true, Action::NextFile(1)));
                ui.separator();
                action = action.or(command(ui, "Close", "Esc", true, Action::Close));
            }
            ListerMenu::Edit => {
                let selected = match self.mode {
                    Mode::Text | Mode::Html => self.selected_text_range().is_some(),
                    Mode::Hex | Mode::Binary => self.selected_hex_range().is_some(),
                    Mode::Image | Mode::Media => false,
                    Mode::RichText => self.rich_text.as_ref().is_some_and(Result::is_ok),
                };
                let select = if self.paged && self.mode == Mode::Text { "Select page" } else { "Select all" };
                action = command(ui, "Copy as text", "Ctrl+C", !internal || selected, Action::Copy(CopyFormat::Text))
                    .or(command(ui, "Copy as hexadecimal", "Ctrl+Shift+C", internal && selected && !matches!(self.mode, Mode::Html | Mode::RichText), Action::Copy(CopyFormat::Hex)))
                    .or(command(ui, select, "Ctrl+A", !internal || !matches!(self.mode, Mode::Image | Mode::Media), Action::SelectAll));
                ui.separator();
                let has_query = !self.find.is_empty();
                action = action.or(command(ui, "Find…", "F7", true, Action::Find))
                    .or(command(ui, "Find next", "F3", !internal || has_query, Action::FindNext { backwards: false }))
                    .or(command(ui, "Find previous", "Shift+F3", !internal || has_query, Action::FindNext { backwards: true }));
            }
            ListerMenu::Options => {
                let (mode_four, label_four, _) = self.picture_mode().unwrap_or((Mode::Image, "Image", "4 Image"));
                for (mode, label, key) in [(Mode::Text, "Text", "1"), (Mode::Binary, "Binary (fixed width)", "2"),
                    (Mode::Hex, "Hex", "3"), (mode_four, label_four, "4"), (Mode::Html, "HTML text", "5")] {
                    let enabled = match mode { Mode::Image => is_image(&self.path), Mode::Html => !self.paged, _ => true };
                    action = action.or(item(ui, label, key, enabled, internal && self.mode == mode, Action::Mode(mode)));
                }
                ui.separator();
                for (font, label, key) in [(TextFont::Ansi, "Windows ANSI", "A"), (TextFont::Oem, "DOS OEM", "S"),
                    (TextFont::Variable, "Variable-width font", "V")] {
                    action = action.or(item(ui, label, key, true, self.preferences.font == font, Action::Font(font)));
                }
                ui.separator();
                action = action.or(item(ui, "Wrap text", "W", !internal || self.mode.is_text() || self.mode == Mode::RichText, self.wrap, Action::Wrap))
                    .or(item(ui, "Fit image to window", "F", !internal || self.mode == Mode::Image, self.fit, Action::Fit))
                    .or(command(ui, "Go to position…", "", !internal || !matches!(self.mode, Mode::Image | Mode::RichText | Mode::Media), Action::Position));
            }
            ListerMenu::Plugins => {
                action = item(ui, "Internal viewer", "", true, internal, Action::Internal);
                ui.separator();
                for (index, plugin) in self.wlx.plugins().enumerate() {
                    action = action.or(item(ui, plugin.name(), "", self.provider_sequence.is_none(),
                        self.wlx.active() == Some(index), Action::Plugin(index)));
                }
            }
            ListerMenu::Encoding => {
                for &(code, name) in CODE_PAGES {
                    action = action.or(item(ui, name, "", true, self.code_page == code, Action::Encoding(code)));
                }
                ui.separator();
                let other = self.code_page.filter(|code| CODE_PAGES.iter().all(|&(choice, _)| choice != Some(*code)));
                let label = other.map_or_else(|| "Other (enter code page…)".into(), |code| format!("Other ({code})…"));
                action = action.or(item(ui, &label, "", true, other.is_some(), Action::CodePage));
            }
        }
        action
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let internal = self.wlx.active().is_none();
            let (mode_four, _, label_four) = self.picture_mode().unwrap_or((Mode::Image, "Image", "4 Image"));
            for (mode, label) in [(Mode::Text, "1 Text"), (Mode::Binary, "2 Binary"), (Mode::Hex, "3 Hex"), (mode_four, label_four)] {
                if (mode != Mode::Image || is_image(&self.path)) && ui.selectable_label(internal && self.mode == mode, label).clicked() {
                    self.action(ui.ctx(), Action::Mode(mode));
                }
            }
            ui.separator();
            if internal {
                if ui.selectable_label(self.wrap, "W Wrap").clicked() {
                    self.action(ui.ctx(), Action::Wrap);
                }
                if ui.button("F7 Find").clicked() {
                    self.action(ui.ctx(), Action::Find);
                }
                ui.separator();
            }
            if ui.button("P Prev file").clicked() {
                self.action(ui.ctx(), Action::NextFile(-1));
            }
            if ui.button("N Next file").clicked() {
                self.action(ui.ctx(), Action::NextFile(1));
            }
            if internal && self.mode == Mode::Image && ui.selectable_label(self.fit, "F Fit").clicked() {
                self.action(ui.ctx(), Action::Fit);
            }
        });
    }

    fn status(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let plugin = self.wlx.active().and_then(|index| self.wlx.plugins().nth(index));
            let internal = plugin.is_none();
            let display = plugin.map(|p| p.name()).unwrap_or_else(|| if self.mode.is_text() { self.encoding.as_str() } else { "" });
            ui.label(format!(
                "{}   {} bytes   {}",
                self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                crate::format::thousands(self.size),
                display
            ));
            if !internal && let Some(percent) = self.wlx.percent && ui.button(format!("{percent}%")).clicked() {
                self.action(ui.ctx(), Action::Position);
            }
            if internal && !matches!(self.mode, Mode::Image | Mode::RichText | Mode::Media) {
                let last = self.top.saturating_add(self.last_rows);
                let size = self.size.max(1);
                let total = self.visual.len().max(1);
                let visible = last.min(total) as f64 / total as f64;
                let percent = match self.mode {
                    Mode::Hex | Mode::Binary => last.saturating_mul(self.byte_row_width().unwrap() as usize).min(self.size as usize) as f64 / size as f64,
                    Mode::Text if self.paged => (self.page_offset as f64 + self.head.len() as f64 * visible) / size as f64,
                    _ => visible,
                } * 100.0;
                if ui.button(format!("{percent:.1}%")).clicked() {
                    self.action(ui.ctx(), Action::Position);
                }
            }
            if internal && self.paged && self.mode == Mode::Text {
                let pages = self.size.div_ceil(TEXT_PAGE_BYTES);
                if ui.add_enabled(self.text_page > 0, egui::Button::new("Previous page")).clicked() {
                    self.load_page(self.text_page - 1);
                }
                ui.label(format!("{}/{}", self.text_page + 1, pages));
                if ui.add_enabled(self.text_page + 1 < pages, egui::Button::new("Next page")).clicked() {
                    self.load_page(self.text_page + 1);
                }
            }
            if !self.message.is_empty() {
                ui.label(egui::RichText::new(&self.message).color(Color32::from_rgb(0xD0, 0x40, 0x30)));
            }
            if let Some(save) = &self.saving && ui.button("Cancel save").clicked() {
                save.cancel.store(true, Ordering::Relaxed);
            }
        });
    }

    fn find_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Find:");
            let resp = ui.add(crate::text_edit::field(&mut self.find, 300.0));
            if self.find_focus {
                resp.request_focus();
                self.find_focus = false;
            }
            let find = crate::dialogs::action_button(ui, "Find next (F3)", 0.0, true);
            let find = ui.add(find);
            let close = ui.button("Close").clicked();
            let mut changed = resp.changed();
            let plugin = self.wlx.active().is_some();
            if !plugin { changed |= ui.checkbox(&mut self.find_hex, "Hex").changed(); }
            if plugin || !self.find_hex {
                changed |= ui.checkbox(&mut self.find_case, "Case").changed();
                changed |= ui.checkbox(&mut self.find_words, "Words").changed();
                if !plugin { changed |= ui.checkbox(&mut self.find_regex, "RegEx").changed(); }
            }
            if changed {
                self.wlx.searched = false;
                if self.file_search.take().is_some() {
                    self.message.clear();
                }
                self.found = None;
                self.hex_found = None;
            }
            if !close && (find.clicked() || crate::dialogs::default_enter(ui)) {
                self.search_next(false, Some(ui.ctx()));
            }
            if close {
                self.find_open = false;
            }
        });
    }

    fn draw_text(&mut self, ui: &mut egui::Ui, rect: Rect, pal: &Palette) {
        let font = self.preferences.font.font_id(ui.ctx(), self.preferences.font_size);
        let (cw, lh) = ui.fonts_mut(|f| (f.glyph_width(&font, 'M'), f.row_height(&font)));
        let inner = rect.shrink2(vec2(6.0, 4.0));
        let cols = ((inner.width() - 14.0) / cw).floor().max(10.0) as usize;
        self.rewrap(if self.preferences.columns == 0 { cols } else { cols.min(self.preferences.columns) });
        let rows = (inner.height() / lh).floor().max(1.0) as usize;
        self.last_rows = rows;
        if self.paged && !ui.ctx().text_edit_focused() && !egui::Popup::is_any_open(ui.ctx()) {
            let wheel = if ui.rect_contains_pointer(rect) { crate::ui::wheel_lines(ui, lh, rows) } else { 0 };
            let (up, down) = ui.input(|input| {
                (wheel > 0 || input.key_pressed(Key::PageUp),
                    wheel < 0 || input.key_pressed(Key::PageDown) || input.key_pressed(Key::Space))
            });
            let (selecting, edge) = ui.input(|input| {
                let drag = input.pointer.primary_down() && self.sel.is_some();
                (drag || input.modifiers.shift, input.pointer.interact_pos().filter(|_| drag))
            });
            let before = (up || edge.is_some_and(|p| p.y < inner.top())) && self.top == 0 && self.text_page > 0;
            let after = (down || edge.is_some_and(|p| p.y > inner.bottom()))
                && self.top >= self.visual.len().saturating_sub(rows) && self.page_offset + (self.head.len() as u64) < self.size;
            if before || after {
                if selecting {
                    if self.extend_page(before) {
                        self.rewrap(cols);
                        if before { self.top = self.top.saturating_sub(rows); }
                    }
                } else {
                    self.load_page(if before { self.text_page - 1 } else { self.last_text_page() + 1 });
                    self.rewrap(cols);
                    if before { self.top = self.visual.len().saturating_sub(rows); }
                }
            }
        }
        let total = self.visual.len();
        let content = self.scroll(ui, rect, rows, total, lh, pal);
        let inner = inner.intersect(content);
        let resp = ui.interact(content, egui::Id::unique(("lister-text", self.id)), Sense::click_and_drag()).on_hover_cursor(egui::CursorIcon::Text);
        self.update_text_selection(ui, &resp, inner, &font, lh);
        self.copy_context_menu(&resp);
        let painter = ui.painter().with_clip_rect(inner);
        let sel = self.sel.map(|(a, b)| (a.min(b), a.max(b)));
        let pointer = resp.hover_pos();
        let mut follow = None;
        for r in 0..=rows {
            let vi = self.top + r;
            let Some(&(line, start, end)) = self.visual.get(vi) else { break };
            let y = inner.top() + r as f32 * lh;
            let text = &self.lines[line][start..end];
            let galley = painter.layout_no_wrap(text.to_owned(), font.clone(), pal.text);
            let row_start = TextPosition { line, byte: start };
            let row_end = TextPosition { line, byte: end };
            for (range, color, extend_newline) in [(sel, pal.cursor_fill, true), (self.found, Color32::from_rgb(0xFF, 0xD8, 0x4A), false)] {
                if let Some((a, b)) = range && a <= row_end && b > row_start {
                    let x = |byte| inner.left() + galley.pos_from_cursor(egui::text::CCursor::new(text[..byte - start].chars().count())).left();
                    let left = x(a.max(row_start).byte);
                    let newline = extend_newline && b.line > line && end == self.lines[line].len();
                    let right = x(b.min(row_end).byte) + if newline { cw } else { 0.0 };
                    if right > left {
                        painter.rect_filled(Rect::from_min_max(pos2(left, y), pos2(right, y + lh)), 0.0, color);
                    }
                }
            }
            let x = |byte| inner.left() + galley.pos_from_cursor(egui::text::CCursor::new(text[..byte - start].chars().count())).left();
            let first_link = self.links.partition_point(|(range, _)| range.end <= row_start);
            for (range, target) in self.links[first_link..].iter().take_while(|(range, _)| range.start < row_end) {
                let link_rect = Rect::from_min_max(pos2(x(range.start.max(row_start).byte), y),
                    pos2(x(range.end.min(row_end).byte), y + lh)).intersect(inner);
                painter.line_segment([link_rect.left_bottom(), link_rect.right_bottom()], egui::Stroke::new(1.0, pal.accent));
                if pointer.is_some_and(|point| link_rect.contains(point)) {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    if resp.clicked_by(PointerButton::Primary) && ui.input(|input| input.modifiers.is_none()) {
                        follow = Some(target.clone());
                    }
                }
            }
            painter.galley(pos2(inner.left(), y), galley, pal.text);
        }
        match follow {
            Some(html::Target::Browser(url)) => ui.ctx().open_url(egui::OpenUrl::new_tab(url)),
            Some(html::Target::Bookmark(bookmark)) => {
                self.message.clear();
                self.decode_text_at_bookmark(Some(&bookmark));
            }
            Some(html::Target::File(path, bookmark)) => match ViewerFile::open(&path) {
                Ok(file) => {
                    self.sequence = None;
                    self.provider_sequence = None;
                    let html = path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext|
                        ["htm", "html", "xhtml"].iter().any(|name| ext.eq_ignore_ascii_case(name)));
                    self.load(path, file);
                    if html && !self.paged {
                        self.mode = Mode::Html;
                        self.decode_text_at_bookmark(bookmark.as_deref());
                    }
                    ui.ctx().request_repaint_of(ViewportId::ROOT);
                }
                Err(error) => self.message = format!("Could not open {}: {error}", path.display()),
            },
            None => {}
        }
    }

    fn update_text_selection(&mut self, ui: &egui::Ui, resp: &egui::Response, inner: Rect, font: &FontId, lh: f32) {
        let primary = PointerButton::Primary;
        let pressed = resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.button_pressed(primary));
        let dragged = resp.dragged_by(primary) || resp.drag_stopped_by(primary);
        let double_clicked = resp.double_clicked_by(primary);
        if !pressed && !dragged && !double_clicked && !resp.clicked_by(primary) {
            return;
        }
        let Some(pointer) = resp.interact_pointer_pos() else { return };
        let Some(current) = self.text_position_at(ui, pointer, inner, font, lh, double_clicked) else { return };
        if double_clicked {
            self.sel = self.lines[current.line].split_word_bound_indices()
                .find(|(s, word)| (*s..*s + word.len()).contains(&current.byte))
                .map(|(byte, word)| (TextPosition { byte, ..current }, TextPosition { byte: byte + word.len(), ..current }));
        } else if pressed || dragged {
            let anchor = if pressed && !ui.input(|i| i.modifiers.shift) {
                let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(pointer);
                if origin == pointer { current } else { self.text_position_at(ui, origin, inner, font, lh, false).unwrap_or(current) }
            } else {
                self.sel.map_or(current, |(anchor, _)| anchor)
            };
            self.sel = Some((anchor, current));
        } else {
            self.sel = None;
        }
    }

    fn text_position_at(&self, ui: &egui::Ui, pointer: egui::Pos2, inner: Rect, font: &FontId, lh: f32, word: bool) -> Option<TextPosition> {
        let row = ((pointer.y - inner.top()).clamp(0.0, inner.height().max(0.0)) / lh) as usize;
        let &(line, start, end) = self.visual.get((self.top + row).min(self.visual.len().saturating_sub(1)))?;
        let text = &self.lines[line][start..end];
        let galley = ui.painter().layout_no_wrap(text.to_owned(), font.clone(), self.pal.text);
        let mut byte = 0;
        if let Some(row) = galley.rows.first() {
            let x = pointer.x - inner.left() - row.pos.x;
            if word && !(0.0..row.size.x).contains(&x) {
                return None;
            }
            let mut column = row.char_at(x);
            if word && row.x_offset(column) > x {
                column.0 = column.0.saturating_sub(1);
            }
            byte = text.char_indices().nth(column.0).map_or(text.len(), |(byte, _)| byte);
            if !word
                && let Some((left, grapheme)) = text.grapheme_indices(true).take_while(|(left, _)| *left < byte).last()
                && byte < left + grapheme.len()
            {
                let right = left + grapheme.len();
                let x_at = |byte| row.x_offset(egui::text::CharIndex(text[..byte].chars().count()));
                byte = if x < (x_at(left) + x_at(right)) / 2.0 { left } else { right };
            }
        }
        Some(TextPosition { line, byte: start + byte })
    }

    fn scroll(&mut self, ui: &mut egui::Ui, rect: Rect, rows: usize, total: usize, lh: f32, pal: &Palette) -> Rect {
        let max_top = total.saturating_sub(rows);
        if ui.rect_contains_pointer(rect) {
            let lines = crate::ui::wheel_lines(ui, lh, rows);
            if lines != 0 {
                let step = lines.unsigned_abs();
                self.top = if lines > 0 { self.top.saturating_sub(step) } else { self.top + step };
            }
        }
        if !ui.ctx().text_edit_focused() && !egui::Popup::is_any_open(ui.ctx()) {
            ui.input(|i| {
                if i.key_pressed(Key::ArrowDown) {
                    self.top += 1;
                }
                if i.key_pressed(Key::ArrowUp) {
                    self.top = self.top.saturating_sub(1);
                }
                if i.key_pressed(Key::PageDown) || i.key_pressed(Key::Space) {
                    self.top += rows.saturating_sub(1).max(1);
                }
                if i.key_pressed(Key::PageUp) {
                    self.top = self.top.saturating_sub(rows.saturating_sub(1).max(1));
                }
                if i.key_pressed(Key::Home) {
                    self.top = 0;
                }
                if i.key_pressed(Key::End) {
                    self.top = max_top;
                }
            });
        }
        self.top = self.top.min(max_top);

        if max_top == 0 {
            return rect;
        }
        let track = Rect::from_min_max(pos2(rect.right() - crate::ui::COMPACT_SCROLL_W, rect.top()), rect.max);
        let id = egui::Id::unique(("lister-scroll", self.id));
        if let Some(top) = crate::ui::scroll_track(ui, pal, id, track, total, rows, true, self.top) {
            self.top = top;
        }
        Rect::from_min_max(rect.min, pos2(track.left(), rect.bottom()))
    }

    fn byte_row_width(&self) -> Option<u64> {
        match self.mode {
            Mode::Hex => Some(HEX_ROW_BYTES),
            Mode::Binary => Some(self.preferences.binary_columns as u64),
            _ => None,
        }
    }

    fn draw_bytes(&mut self, ui: &mut egui::Ui, rect: Rect, pal: &Palette) {
        let hex = self.mode == Mode::Hex;
        let columns = self.byte_row_width().unwrap();
        let font = FontId::monospace(self.preferences.font_size);
        let (cw, lh) = ui.fonts_mut(|f| (f.glyph_width(&font, 'M'), f.row_height(&font)));
        let inner = rect.shrink2(vec2(6.0, 4.0));
        let rows = (inner.height() / lh).floor().max(1.0) as usize;
        self.last_rows = rows;
        let total = self.size.div_ceil(columns) as usize;
        let inner = inner.intersect(self.scroll(ui, rect, rows, total, lh, pal));
        if total == 0 || !inner.is_positive() {
            return;
        }

        let address_width = (u64::BITS - (self.size - 1).leading_zeros()).div_ceil(4).max(8) as usize;
        let hex_column = address_width + 2;
        let ascii_column = if hex { hex_column + columns as usize * 3 + 2 } else { 0 };
        let hex_x = if hex { inner.left() + hex_column as f32 * cw } else { inner.left() };
        let ascii_x = inner.left() + ascii_column as f32 * cw;
        let data_rect = Rect::from_min_max(pos2(hex_x, inner.top()), pos2(ascii_x + columns as f32 * cw, inner.bottom())).intersect(inner);
        if data_rect.is_positive() {
            let response = ui.interact(data_rect, egui::Id::unique(("lister-hex", self.id)), Sense::click_and_drag())
                .on_hover_cursor(egui::CursorIcon::Text);
            let primary = PointerButton::Primary;
            let pressed = response.is_pointer_button_down_on() && ui.input(|i| i.pointer.button_pressed(primary));
            let dragging = response.dragged_by(primary) || response.drag_stopped_by(primary);
            if (pressed || dragging) && let Some(pointer) = response.interact_pointer_pos() {
                let byte_at = |point: egui::Pos2| {
                    let row = ((point.y - inner.top()).clamp(0.0, inner.height()) / lh) as u64;
                    let column = if !hex || point.x >= ascii_x {
                        ((point.x - ascii_x) / cw).round()
                    } else {
                        (((point.x - hex_x) / cw + 2.0) / 3.0).floor()
                    }.clamp(0.0, columns as f32) as u64;
                    ((self.top as u64 + row) * columns).saturating_add(column).min(self.size)
                };
                let end = byte_at(pointer);
                let anchor = if pressed || response.drag_started_by(primary) {
                    byte_at(ui.input(|i| i.pointer.press_origin()).unwrap_or(pointer))
                } else {
                    self.hex_sel.map_or(end, |(anchor, _)| anchor)
                };
                self.hex_sel = Some((anchor, end));
            } else if response.clicked_by(primary) {
                self.hex_sel = None;
            }
            self.copy_context_menu(&response);
        }

        let selection = self.selected_hex_range();
        let painter = ui.painter().with_clip_rect(inner);
        for r in 0..=rows {
            let row = self.top + r;
            if row >= total {
                break;
            }
            let off = row as u64 * columns;
            let bytes = self.hex_bytes(off, columns as usize);
            let mut line = String::with_capacity(ascii_column + bytes.len());
            if hex {
                use std::fmt::Write as _;
                let _ = write!(line, "{off:0address_width$X}  ");
                for (i, b) in bytes.iter().enumerate() {
                    push_hex_byte(&mut line, *b);
                    line.push(if i == 7 { '-' } else { ' ' });
                }
                for _ in bytes.len()..columns as usize {
                    line.push_str("   ");
                }
                line.push_str("  ");
            }
            line.extend(bytes.iter().map(|&b| if (32..127).contains(&b) { b as char } else { '.' }));
            let pos = pos2(inner.left(), inner.top() + r as f32 * lh);
            let galley = painter.layout_no_wrap(line, font.clone(), pal.text);
            if let Some(selected) = &selection {
                let count = bytes.len() as u64;
                let start = selected.start.saturating_sub(off).min(count) as usize;
                let end = selected.end.saturating_sub(off).min(count) as usize;
                if start < end {
                    let x = |ch| pos.x + galley.pos_from_cursor(egui::text::CCursor::new(ch)).left();
                    let highlight = |from, to| painter.rect_filled(
                        Rect::from_min_max(pos2(x(from), pos.y), pos2(x(to), pos.y + lh)), 0.0, pal.cursor_fill,
                    );
                    if hex {
                        for byte in start..end {
                            let col = hex_column + 3 * byte;
                            highlight(col, col + 2);
                        }
                    }
                    highlight(ascii_column + start, ascii_column + end);
                }
            }
            painter.galley(pos, galley, pal.text);
        }
    }

    fn draw_image(&mut self, ui: &mut egui::Ui, rect: Rect, pal: &Palette) {
        if self.image.is_none() {
            let decoded = (|| {
                let mut file = self.file.lock().unwrap();
                file.rewind()?;
                let mut reader = image::ImageReader::new(BufReader::new(&mut *file));
                if let Ok(format) = image::ImageFormat::from_path(&self.path) {
                    reader.set_format(format);
                }
                reader.with_guessed_format()?.decode()
            })();
            self.image = Some(match decoded {
                Ok(img) => {
                    let img = img.to_rgba8();
                    let size = [img.width() as usize, img.height() as usize];
                    let tex = ui.ctx().load_texture(
                        format!("lister:{}", self.path.display()),
                        egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()),
                        egui::TextureOptions::LINEAR,
                    );
                    Ok((tex, size))
                }
                Err(e) => Err(e.to_string()),
            });
        }
        match self.image.as_ref().unwrap() {
            Ok((tex, [w, h])) => {
                let (w, h) = (*w as f32, *h as f32);
                let fit_scale = (rect.width() / w).min(rect.height() / h);
                let scale = if !self.fit { 1.0 } else if self.preferences.image_scale == 1 { fit_scale } else { fit_scale.min(1.0) };
                let size = vec2(w * scale, h * scale);
                let r = if self.preferences.center_images { Rect::from_center_size(rect.center(), size) }
                    else { Rect::from_min_size(rect.min, size) };
                // Checkerboard behind transparent images.
                ui.painter().rect_filled(r, 0.0, if pal.dark { Color32::from_gray(40) } else { Color32::from_gray(235) });
                ui.painter().image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                ui.painter().rect_stroke(r, 0.0, Stroke::new(1.0, pal.border), egui::StrokeKind::Outside);
                ui.painter().text(
                    rect.left_bottom() + vec2(8.0, -8.0),
                    Align2::LEFT_BOTTOM,
                    format!("{} x {}   {:.0}%", w as u32, h as u32, scale * 100.0),
                    FontId::proportional(12.0),
                    pal.text_dim,
                );
            }
            Err(e) => {
                ui.painter().text(rect.center(), Align2::CENTER_CENTER, format!("Cannot display image: {e}"), FontId::proportional(13.0), pal.error);
            }
        }
    }
}

fn find_escapes(input: &str) -> String {
    let mut out = String::new();
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.peek() {
                Some('t' | 'n' | '\\') => {
                    out.push(match chars.next().unwrap() { 't' => '\t', 'n' => '\n', _ => '\\' });
                    continue;
                }
                _ => {}
            }
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_pages_keep_utf8_and_utf16_characters_whole_at_both_sides_of_the_boundary() {
        use std::io::Write;
        let cp = 65001;
        let prefix = "A".repeat(TEXT_PAGE_BYTES as usize - 1);
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(prefix.as_bytes()).unwrap();
        file.write_all("€\r\nСледующая".as_bytes()).unwrap();
        let size = file.metadata().unwrap().len();
        let (_, first) = read_text_page(&mut file, size, 0, cp).unwrap();
        let (offset, second) = read_text_page(&mut file, size, 1, cp).unwrap();
        assert_eq!(offset, TEXT_PAGE_BYTES + 2);
        assert!(std::str::from_utf8(&first).unwrap().ends_with('€'));
        assert_eq!(std::str::from_utf8(&second).unwrap(), "\r\nСледующая");

        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&vec![0; TEXT_PAGE_BYTES as usize - 2]).unwrap();
        for word in "🌲следующий".encode_utf16() {
            file.write_all(&word.to_le_bytes()).unwrap();
        }
        let size = file.metadata().unwrap().len();
        let (_, first) = read_text_page(&mut file, size, 0, 1200).unwrap();
        let (offset, second) = read_text_page(&mut file, size, 1, 1200).unwrap();
        assert_eq!(offset, TEXT_PAGE_BYTES + 2);
        assert!(decode_forced(&first, 1200).ends_with('🌲'));
        assert_eq!(decode_forced(&second, 1200), "следующий");
    }

    #[test]
    fn lister_jumps_beyond_the_old_text_cap_and_keeps_hex_offsets_absolute() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.log");
        let mut file = File::create(&path).unwrap();
        file.write_all(b"first line\r\n").unwrap();
        file.seek(SeekFrom::Start(TEXT_CAP + TEXT_PAGE_BYTES)).unwrap();
        file.write_all("last line — последняя".as_bytes()).unwrap();
        drop(file);
        let source = ViewerFile::open(&path).unwrap();
        assert!(source.head.len() as u64 <= TEXT_PAGE_BYTES);
        let mut viewer = Viewer::new(ViewportId::ROOT, path, source, Palette::light());
        viewer.mode = Mode::Text;
        assert!(viewer.goto_percent("100,0"));
        assert!(viewer.page_offset > TEXT_CAP);
        assert_eq!(viewer.lines, ["last line — последняя"]);
        assert_eq!(viewer.hex_bytes(0, 5), b"first");
        assert!(!viewer.goto_percent("100.01"));
        viewer.mode = Mode::Hex;
        assert!(viewer.goto_percent("100.0"));
        assert_eq!(viewer.top as u64, (viewer.size - 1) / HEX_ROW_BYTES);
    }
    use egui::{Event, Modifiers, RawInput};

    fn frame(viewer: &mut Viewer, ctx: &egui::Context, screen: Rect, scale: f32, events: Vec<Event>) -> egui::FullOutput {
        let mut input = RawInput { screen_rect: Some(screen), events, ..Default::default() };
        input.viewports.get_mut(&ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
        let mut output = ctx.run_ui(input, |ui| viewer.ui(ui));
        output.textures_delta.clear();
        output
    }

    fn char_position(frame: &egui::FullOutput, text: &str, chars: usize) -> egui::Pos2 {
        let shape = frame.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == text => Some(t),
            _ => None,
        }).unwrap();
        let cursor = shape.galley.pos_from_cursor(egui::text::CCursor::new(chars));
        shape.pos + cursor.center().to_vec2()
    }

    fn mouse_button(pos: egui::Pos2, pressed: bool) -> Event {
        Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }
    }

    #[test]
    fn lister_clicks_html_links_and_opens_local_documents_at_the_anchor() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("first.html");
        let next = dir.path().join("next file.html");
        std::fs::write(&path, r#"<a href="next%20file.html#target">Open next</a>"#).unwrap();
        std::fs::write(&next, r#"<h1>Title</h1><p id="target">Destination</p>"#).unwrap();
        let source = ViewerFile::open(&path).unwrap();
        let mut viewer = Viewer::new(ViewportId::ROOT, path, source, Palette::light());
        viewer.set_mode(Mode::Html);
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 420.0));
        let draw = |viewer: &mut Viewer, events| frame(viewer, &ctx, screen, 1.0, events);
        draw(&mut viewer, vec![]);
        let first = draw(&mut viewer, vec![]);
        let point = char_position(&first, "Open next", 4);
        let hover = draw(&mut viewer, vec![Event::PointerMoved(point)]);
        assert_eq!(hover.platform_output.cursor_icon, egui::CursorIcon::PointingHand);
        draw(&mut viewer, vec![mouse_button(point, true)]);
        draw(&mut viewer, vec![mouse_button(point, false)]);
        assert_eq!(viewer.path, next);
        assert_eq!(viewer.mode, Mode::Html);
        assert_eq!(viewer.top_source, Some((1, 0)));
        assert_eq!(viewer.lines, ["Title", "Destination"]);
    }

    fn key_press(key: Key, modifiers: Modifiers) -> Vec<Event> {
        [true, false].into_iter().map(|pressed| Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers }).collect()
    }

    fn click_label(
        viewer: &mut Viewer,
        draw: &impl Fn(&mut Viewer, Vec<Event>) -> egui::FullOutput,
        label: &str,
    ) -> egui::FullOutput {
        let frame = draw(viewer, vec![]);
        let point = frame.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == label => Some(text.pos + text.galley.size() * 0.5),
            _ => None,
        }).unwrap_or_else(|| panic!("Missing control {label}"));
        draw(viewer, vec![Event::PointerMoved(point), mouse_button(point, true)]);
        draw(viewer, vec![mouse_button(point, false)])
    }

    #[test]
    fn lister_alt_opens_menu_and_caption_press_dismisses_it() {
        use crate::plugins::lister::tests::{Parent, fixture};
        use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_MENU;
        use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
        use windows::Win32::UI::WindowsAndMessaging::{
            FindWindowExW, HTCAPTION, PM_REMOVE, PeekMessageW, PostMessageW, SendMessageW,
            WM_NCLBUTTONDOWN, WM_NULL, WM_SYSKEYDOWN, WM_SYSKEYUP,
        };
        use windows::core::w;

        unsafe extern "system" fn stop_move_loop(
            hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _: usize, _: usize,
        ) -> LRESULT {
            if msg == WM_NCLBUTTONDOWN {
                return LRESULT(0);
            }
            unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.wlxtest");
        std::fs::write(&path, "WLX fixture").unwrap();
        let parent = Parent::new();
        assert!(unsafe { SetWindowSubclass(parent.0, Some(stop_move_loop), 1, 0).as_bool() });
        let file = ViewerFile::open(&path).unwrap();
        let mut viewer = Viewer::new(ViewportId::ROOT, path, file, Palette::light());
        viewer.native_parent = Some(parent.0.0 as usize);
        viewer.wlx.configure(&[fixture(dir.path())], &dir.path().join("test.ini"));
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 420.0));
        let draw = |viewer: &mut Viewer, events| frame(viewer, &ctx, screen, 1.5, events);
        let has_item = |frame: &egui::FullOutput, label| frame.shapes.iter().any(|clip| {
            matches!(&clip.shape, egui::Shape::Text(text) if text.galley.text() == label)
        });
        draw(&mut viewer, vec![]);
        let child = unsafe {
            FindWindowExW(Some(parent.container()), None, w!("STATIC"), w!("WLX fixture")).unwrap()
        };
        let alt = WPARAM(VK_MENU.0 as usize);
        let mut message = Default::default();
        for kind in [WM_SYSKEYDOWN, WM_SYSKEYUP] {
            unsafe {
                PostMessageW(Some(child), kind, alt, LPARAM(0)).unwrap();
                assert!(PeekMessageW(&mut message, Some(child), kind, kind, PM_REMOVE).as_bool());
            }
        }
        assert_eq!(message.message, WM_NULL);
        assert!(has_item(&draw(&mut viewer, vec![]), "Open…"));
        for item in ["Find…", "Binary (fixed width)"] {
            let output = draw(&mut viewer, key_press(Key::ArrowRight, Modifiers::NONE));
            assert!(has_item(&output, item));
        }
        unsafe {
            SendMessageW(parent.0, WM_NCLBUTTONDOWN, Some(WPARAM(HTCAPTION as usize)), None);
        }
        draw(&mut viewer, vec![]);
        assert!(!egui::Popup::is_any_open(&ctx));
        assert_eq!(viewer.wlx.active(), Some(0));
        assert!(!viewer.closed);

        for kind in [WM_SYSKEYDOWN, WM_SYSKEYUP] {
            unsafe { SendMessageW(parent.0, kind, Some(alt), None); }
        }
        assert!(has_item(&draw(&mut viewer, vec![]), "Open…"));
        draw(&mut viewer, key_press(Key::Escape, Modifiers::NONE));
        assert!(!egui::Popup::is_any_open(&ctx));
        assert!(!viewer.closed);

        unsafe {
            SendMessageW(parent.0, WM_SYSKEYDOWN, Some(alt), None);
        }
        let held = draw(&mut viewer, vec![]);
        assert_eq!(lister_cue(&held, "Plugins"), Some("P"));
        assert!(!has_item(&held, "Open…"));
        for (msg, key, flags) in [
            (WM_SYSKEYDOWN, b'P' as usize, 1 << 29),
            (WM_SYSKEYUP, alt.0, 0),
        ] {
            unsafe {
                PostMessageW(Some(child), msg, WPARAM(key), LPARAM(flags)).unwrap();
                assert!(PeekMessageW(&mut message, Some(child), msg, msg, PM_REMOVE).as_bool());
            }
        }
        let plugins = draw(&mut viewer, vec![]);
        assert!(has_item(&plugins, "Internal viewer"));
        assert!(!has_item(&plugins, "Open…"));
        assert_eq!(lister_cue(&plugins, "Encoding"), Some("n"));
        assert_eq!(viewer.wlx.active(), Some(0));
    }

    fn lister_cue<'a>(frame: &'a egui::FullOutput, title: &str) -> Option<&'a str> {
        let galley = frame.shapes.iter().find_map(|clip| match &clip.shape {
            egui::Shape::Text(text) if text.galley.text() == title => Some(&text.galley),
            _ => None,
        })?;
        galley.job.sections.iter().find(|section| !section.format.underline.is_empty())
            .map(|section| &galley.text()[section.byte_range.start.0..section.byte_range.end.0])
    }

    #[test]
    fn lister_mnemonics_show_only_on_alt_and_open_the_matching_menu() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.txt");
        std::fs::write(&path, "Test file").unwrap();
        let file = ViewerFile::open(&path).unwrap();
        let mut viewer = Viewer::new(ViewportId::ROOT, path, file, Palette::light());
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 420.0));
        let draw = |viewer: &mut Viewer, events| frame(viewer, &ctx, screen, 1.0, events);
        assert_eq!(lister_cue(&draw(&mut viewer, vec![]), "File"), None);
        let output = draw(&mut viewer, vec![Event::ModifiersChanged(Modifiers::ALT)]);
        for (title, cue) in [("File", "F"), ("Edit", "E"), ("Options", "O"), ("Encoding", "n")] {
            assert_eq!(lister_cue(&output, title), Some(cue));
        }
        assert_eq!(lister_cue(&draw(&mut viewer, vec![Event::ModifiersChanged(Modifiers::NONE)]), "File"), None);
        draw(&mut viewer, key_press(Key::P, Modifiers::ALT));
        assert!(!egui::Popup::is_any_open(&ctx));

        for (key, item) in [
            (Key::F, "Open…"),
            (Key::E, "Find…"),
            (Key::O, "Binary (fixed width)"),
            (Key::N, "Other (enter code page…)"),
        ] {
            let output = draw(&mut viewer, key_press(key, Modifiers::ALT));
            assert!(output.shapes.iter().any(|clip| {
                matches!(&clip.shape, egui::Shape::Text(text) if text.galley.text() == item)
            }), "{item}");
        }
        assert_eq!(lister_cue(&draw(&mut viewer, vec![]), "Encoding"), Some("n"));
        draw(&mut viewer, key_press(Key::Escape, Modifiers::NONE));
        assert!(!egui::Popup::is_any_open(&ctx));
        assert_eq!(lister_cue(&draw(&mut viewer, vec![]), "Encoding"), None);
        assert!(!viewer.closed);
    }

    #[test]
    fn lister_switches_wlx_menus_without_painting_the_previous_menu() {
        use crate::plugins::lister::tests::fixture;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.wlxtest");
        std::fs::write(&path, "WLX fixture").unwrap();
        assert_wlx_menu_switching(path, fixture(dir.path()), dir.path());
    }

    #[test]
    #[ignore = "requires the local x64 PEViewer and LIBDEFLATE64.DLL from Total Commander"]
    fn lister_switches_installed_peviewer_menus_in_one_frame() {
        use crate::plugins::lister::tests::copy_peviewer;

        let installed = Path::new(r"C:\Program Files\totalcmd");
        let dir = tempfile::tempdir().unwrap();
        let plugin = copy_peviewer(installed, dir.path());
        assert_wlx_menu_switching(installed.join("LIBDEFLATE64.DLL"), plugin, dir.path());
    }

    fn assert_wlx_menu_switching(path: PathBuf, plugin: crate::plugins::Plugin, config: &Path) {
        use crate::plugins::lister::tests::Parent;

        let parent = Parent::new();
        let file = ViewerFile::open(&path).unwrap();
        let mut viewer = Viewer::new(ViewportId::ROOT, path, file, Palette::light());
        viewer.native_parent = Some(parent.0.0 as usize);
        viewer.wlx.configure(&[plugin], &config.join("test.ini"));
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 420.0));
        let draw = |viewer: &mut Viewer, events| frame(viewer, &ctx, screen, 1.5, events);
        let menus = [("File", "Open…"), ("Edit", "Find…"), ("Options", "Binary (fixed width)")];
        let headings = draw(&mut viewer, vec![]);
        let has_item = |frame: &egui::FullOutput, item| frame.shapes.iter().any(|clip| {
            matches!(&clip.shape, egui::Shape::Text(text) if text.galley.text() == item)
        });
        assert!(has_item(&click_label(&mut viewer, &draw, menus[0].0), menus[0].1));
        let host = parent.container();
        for index in [1, 2, 0, 1, 2, 1, 0] {
            let (heading, item) = menus[index];
            let position = char_position(&headings, heading, 2);
            let switched = draw(&mut viewer, vec![Event::PointerMoved(position)]);
            for (_, other) in menus.into_iter().filter(|(_, other)| *other != item) {
                assert!(!has_item(&switched, other), "{other} was still painted after switching to {heading}");
            }
            assert!(has_item(&switched, item), "{heading} did not paint its menu in the switch frame");
            assert_eq!(viewer.wlx.active(), Some(0));
            assert_eq!(parent.container(), host);
        }
    }

    #[test]
    fn lister_menus_keep_the_wlx_window_visible_and_clip_only_the_popup() {
        use crate::plugins::lister::tests::{Parent, fixture};
        use windows::Win32::Foundation::{LPARAM, POINT, RECT, WPARAM};
        use windows::Win32::Graphics::Gdi::{
            CreateRectRgn, DeleteObject, GetWindowRgn, MapWindowPoints, PtInRegion, RGN_ERROR,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            GWL_STYLE, GetClientRect, GetWindowLongW, PM_REMOVE, PeekMessageW, PostMessageW,
            WM_KEYDOWN, WM_LBUTTONDOWN, WM_NULL, WS_VISIBLE,
        };

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.wlxtest");
        std::fs::write(&path, "WLX fixture").unwrap();
        let parent = Parent::new();
        let mut viewer = Viewer::new(ViewportId::ROOT, path.clone(), ViewerFile::open(&path).unwrap(), Palette::light());
        viewer.native_parent = Some(parent.0.0 as usize);
        viewer.wlx.configure(&[fixture(dir.path())], &dir.path().join("test.ini"));
        let ctx = egui::Context::default();
        let scale = 1.5;
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640.0, 420.0));
        let draw = |viewer: &mut Viewer, events| frame(viewer, &ctx, screen, scale, events);
        draw(&mut viewer, vec![]);
        let host = parent.container();
        let mut origin = [POINT::default()];
        let mut client = RECT::default();
        unsafe {
            MapWindowPoints(Some(host), Some(parent.0), &mut origin);
            GetClientRect(host, &mut client).unwrap();
        }
        let viewport = Rect::from_min_size(
            egui::pos2(origin[0].x as f32 / scale, origin[0].y as f32 / scale),
            egui::vec2(client.right as f32 / scale, client.bottom as f32 / scale),
        );
        let region = unsafe { CreateRectRgn(0, 0, 0, 0) };
        assert!(!region.is_invalid());
        let native_message = |kind, key| {
            let mut message = Default::default();
            unsafe {
                PostMessageW(Some(host), kind, WPARAM(key), LPARAM(0)).unwrap();
                assert!(PeekMessageW(&mut message, Some(host), kind, kind, PM_REMOVE).as_bool());
            }
            message.message
        };
        for (menu, item) in [("Plugins", "Internal viewer"), ("File", "Open…"), ("Edit", "Find…"),
            ("Options", "Binary (fixed width)"), ("Encoding", CODE_PAGES[0].1)] {
            click_label(&mut viewer, &draw, menu);
            let frame = draw(&mut viewer, vec![]);
            let item_pos = frame.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == item => Some(text.pos + text.galley.size() * 0.5),
                _ => None,
            }).unwrap_or_else(|| panic!("{menu} menu did not paint {item}"));
            let layer = ctx.layer_id_at(item_pos).unwrap();
            let popup = ctx.memory(|memory| memory.area_rect(layer.id)).unwrap();
            let covered = popup.intersect(viewport);
            assert!(covered.is_positive(), "{menu} menu must overlap the WLX window");
            let point = covered.center();
            let x = (point.x * scale).round() as i32 - origin[0].x;
            let y = (point.y * scale).round() as i32 - origin[0].y;
            unsafe {
                assert_ne!(GetWindowLongW(host, GWL_STYLE) as u32 & WS_VISIBLE.0, 0, "{menu} hid WLX");
                assert_ne!(GetWindowRgn(host, region), RGN_ERROR, "{menu} did not clip WLX");
                assert!(!PtInRegion(region, x, y).as_bool(), "{menu} is covered by WLX");
                assert!(PtInRegion(region, client.right - 2, client.bottom - 2).as_bool(), "{menu} clipped the entire viewer");
            }
            if menu == "Plugins" {
                assert_eq!(native_message(WM_LBUTTONDOWN, 0), WM_NULL, "Click on WLX should dismiss the menu");
                draw(&mut viewer, vec![]);
            } else if menu == "File" {
                assert_eq!(native_message(WM_KEYDOWN, 0x1B), WM_NULL, "WLX should forward Escape");
                draw(&mut viewer, vec![]);
            } else {
                draw(&mut viewer, key_press(Key::Escape, Modifiers::NONE));
            }
            assert!(!egui::Popup::is_any_open(&ctx), "{menu} stayed open");
            draw(&mut viewer, vec![]);
            assert_eq!(unsafe { GetWindowRgn(host, region) }, RGN_ERROR, "{menu} left a hole in the viewer");
            assert_eq!(viewer.wlx.active(), Some(0));
            assert_eq!(parent.container(), host);
        }
        assert_eq!(native_message(WM_LBUTTONDOWN, 0), WM_LBUTTONDOWN, "WLX should receive clicks again");
        assert!(viewer.wlx.take_input().is_none());
        unsafe { let _ = DeleteObject(region.into()); }
    }

    #[test]
    fn lister_keeps_font_families_independent_and_switches_them_from_the_keyboard() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.txt");
        std::fs::write(&path, "text").unwrap();
        let ctx = egui::Context::default();
        crate::fonts::set_ui_family(&ctx, "Segoe UI", "0", &["Consolas".into(), "Courier New".into(), "Segoe UI".into()]).unwrap();
        let source = ViewerFile::open(&path).unwrap();
        let mut viewer = Viewer::new(ViewportId::ROOT, path, source, Palette::light());
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(760.0, 360.0));
        let _ = frame(&mut viewer, &ctx, screen, 1.0, vec![]);
        for (index, key, expected) in [(0, Key::A, TextFont::Ansi), (1, Key::S, TextFont::Oem), (2, Key::V, TextFont::Variable)] {
            let output = frame(&mut viewer, &ctx, screen, 1.0, key_press(key, Modifiers::NONE));
            assert_eq!(viewer.preferences.font, expected);
            assert!(output.shapes.iter().any(|clip| match &clip.shape {
                egui::Shape::Text(text) if text.galley.text() == "text" => text.galley.job.sections.first()
                    .is_some_and(|section| section.format.font_id.family == egui::FontFamily::Name(crate::fonts::LISTER_FAMILIES[index].into())),
                _ => false,
            }));
        }
    }

    #[test]
    fn lister_binary_mode_treats_line_breaks_as_bytes_and_preserves_binary_search_offsets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixed.bin");
        std::fs::write(&path, b"ab\r\nc\0d!efgh").unwrap();
        let ctx = egui::Context::default();
        let file = ViewerFile::open(&path).unwrap();
        let mut viewer = Viewer::new(ViewportId::ROOT, path, file, Palette::light());
        viewer.preferences.binary_columns = 4;
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 360.0));
        let _ = frame(&mut viewer, &ctx, screen, 1.0, vec![]);
        let rendered = frame(&mut viewer, &ctx, screen, 1.0, key_press(Key::Num2, Modifiers::NONE));
        assert_eq!(viewer.mode, Mode::Binary);
        assert!(char_position(&rendered, "ab..", 0).y < char_position(&rendered, "c.d!", 0).y);
        viewer.find = "0D 0A 63".into();
        viewer.find_hex_next(false).unwrap();
        assert_eq!(viewer.selected_hex_range(), Some(2..5));
        assert_eq!(viewer.mode, Mode::Binary);
        assert!(viewer.goto_percent("100"));
        assert_eq!(viewer.top, 2);
        let mut ini = crate::ini::Ini::default();
        viewer.preferences.startup = Some(Mode::Binary);
        viewer.preferences.write_ini(&mut ini);
        let mut preferences = Preferences::default();
        preferences.apply_ini(&ini);
        assert_eq!(preferences.startup, Some(Mode::Binary));
        assert_eq!(preferences.binary_columns, 4);
        assert!(preferences.apply_arguments("T2", &mut None).is_ok());
    }

    #[test]
    fn lister_other_encoding_keeps_mouse_focus_validates_and_applies_with_enter() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("oem.txt");
        std::fs::write(&path, [0x8f, 0xe0, 0xa8, 0xa2, 0xa5, 0xe2]).unwrap();
        let ctx = egui::Context::default();
        let file = ViewerFile::open(&path).unwrap();
        let mut viewer = Viewer::new(ViewportId::ROOT, path, file, Palette::light());
        viewer.set_code_page(Some(1251));
        viewer.encoding_changed = false;
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(760.0, 450.0));
        let draw = |viewer: &mut Viewer, events| frame(viewer, &ctx, screen, 1.0, events);

        click_label(&mut viewer, &draw, "Encoding");
        click_label(&mut viewer, &draw, "Other (enter code page…)");
        assert!(viewer.input.is_some());
        click_label(&mut viewer, &draw, "1251");
        assert!(viewer.input.is_some(), "clicking the editor must keep the dialog open");
        let ctrl = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
        let mut events = vec![Event::ModifiersChanged(ctrl)];
        events.extend(key_press(Key::A, ctrl));
        events.extend([Event::ModifiersChanged(Modifiers::NONE), Event::Text("999999".into())]);
        draw(&mut viewer, events);
        draw(&mut viewer, key_press(Key::Enter, Modifiers::NONE));
        assert!(viewer.input.as_ref().unwrap().error.is_some());
        assert_eq!(viewer.input.as_ref().unwrap().text, "999999");
        assert_eq!(viewer.code_page, Some(1251));

        click_label(&mut viewer, &draw, "999999");
        let mut events = vec![Event::ModifiersChanged(ctrl)];
        events.extend(key_press(Key::A, ctrl));
        events.extend([Event::ModifiersChanged(Modifiers::NONE), Event::Text("866".into())]);
        draw(&mut viewer, events);
        draw(&mut viewer, key_press(Key::Enter, Modifiers::NONE));
        assert!(viewer.input.is_none());
        assert_eq!(viewer.code_page, Some(866));
        assert!(viewer.encoding_changed);
        assert_eq!(viewer.lines, ["Привет"]);

        click_label(&mut viewer, &draw, "Encoding");
        click_label(&mut viewer, &draw, "Other (866)…");
        draw(&mut viewer, key_press(Key::Escape, Modifiers::NONE));
        assert!(viewer.input.is_none());
        assert!(!viewer.closed);
        assert_eq!(viewer.code_page, Some(866));
    }

    #[test]
    fn p3_lister_print_shortcut_applies_to_text_and_preserves_selection() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("lister.txt");
        std::fs::write(&path, "first\nsecond line").unwrap();
        let mut viewer = Viewer::new(ViewportId::ROOT, path.clone(), ViewerFile::open(&path).unwrap(), Palette::light());
        let ctx = egui::Context::default();
        viewer.sel = Some((TextPosition { line: 1, byte: 0 }, TextPosition { line: 1, byte: 6 }));
        let mut output = ctx.run_ui(egui::RawInput {
            events: vec![egui::Event::ModifiersChanged(egui::Modifiers::CTRL),
                egui::Event::Key { key: Key::P, physical_key: Some(Key::P),
                    pressed: true, repeat: false, modifiers: egui::Modifiers::CTRL }],
            ..Default::default()
        }, |ui| viewer.handle_keys(ui.ctx()));
        output.textures_delta.clear();
        assert!(viewer.printing.is_some());
        assert_eq!(viewer.selected_text().as_deref(), Some("second"));
        viewer.printing = None;
        viewer.mode = Mode::Hex;
        viewer.action(&ctx, Action::Print);
        assert!(viewer.printing.is_none());
    }

    #[test]
    fn lister_main_menu_reloads_and_uses_the_same_selection_and_view_actions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview.txt");
        std::fs::write(&path, "original").unwrap();
        let ctx = egui::Context::default();
        let file = ViewerFile::open(&path).unwrap();
        let mut viewer = Viewer::new(ViewportId::ROOT, path.clone(), file, Palette::dark());
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(760.0, 450.0));
        let draw = |viewer: &mut Viewer, events| frame(viewer, &ctx, screen, 1.0, events);

        std::fs::write(&path, "новый текст").unwrap();
        click_label(&mut viewer, &draw, "File");
        let popup = draw(&mut viewer, vec![]);
        let text_bounds = |label: &str| popup.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == label => Some(Rect::from_min_size(text.pos, text.galley.size())),
            _ => None,
        }).unwrap();
        let open = text_bounds("Open…");
        let save = text_bounds("Save as…");
        let popup_layer = ctx.layer_id_at(open.center()).unwrap();
        let border = ctx.memory(|memory| memory.area_rect(popup_layer.id)).unwrap();
        let standard_inset = crate::menu::INSET + crate::menu::Layout::new(&ctx).column;
        assert!(open.left() - border.left() >= standard_inset - 1.0);
        assert!((open.left() - save.left()).abs() <= 1.0);
        assert!((text_bounds("Ctrl+O").right() - text_bounds("F2").right()).abs() <= 1.0);
        click_label(&mut viewer, &draw, "Reload file");
        assert_eq!(viewer.lines, ["новый текст"]);
        click_label(&mut viewer, &draw, "Edit");
        click_label(&mut viewer, &draw, "Select all");
        assert_eq!(viewer.selected_text().as_deref(), Some("новый текст"));
        click_label(&mut viewer, &draw, "Edit");
        let copied = click_label(&mut viewer, &draw, "Copy as text");
        assert!(copied.platform_output.commands.iter().any(|command| {
            matches!(command, egui::OutputCommand::CopyText(text) if text == "новый текст")
        }));
        click_label(&mut viewer, &draw, "Options");
        click_label(&mut viewer, &draw, "Hex");
        assert_eq!(viewer.mode, Mode::Hex);
        click_label(&mut viewer, &draw, "Edit");
        click_label(&mut viewer, &draw, "Find…");
        assert!(viewer.find_open);
    }

    #[test]
    fn lister_save_copy_uses_original_bytes_and_cancellation_preserves_the_destination() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("копия с пробелами.txt");
        let source = dir.path().join("source.txt");
        let bytes = b"raw \x8f\xff\r\n".repeat(75_000);
        std::fs::write(&source, &bytes).unwrap();
        let file = Mutex::new(File::open(&source).unwrap());
        file.lock().unwrap().seek(SeekFrom::Start(123)).unwrap();
        let cancel = AtomicBool::new(true);
        std::fs::write(&target, b"existing").unwrap();
        assert_eq!(save_file_copy(&file, &target, &cancel).unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert_eq!(std::fs::read(&target).unwrap(), b"existing");
        cancel.store(false, Ordering::Relaxed);
        save_file_copy(&file, &target, &cancel).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), bytes);
        assert_eq!(std::fs::read(&source).unwrap(), bytes);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn lister_selects_and_copies_the_same_hex_bytes_from_either_column() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview.bin");
        let bytes = b"0123456789abcdefghijklmnopqrstuvwx";
        std::fs::write(&path, bytes).unwrap();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(780.0, 340.0));
        let pal = Palette::light();
        let byte_point = |frame: &egui::FullOutput, offset: usize, ascii: bool| {
            let row = format!("{:08X}  ", offset / 16 * 16);
            let shape = frame.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text().starts_with(&row) => Some(t),
                _ => None,
            }).unwrap();
            let ch = if ascii { 60 + offset % 16 } else { 10 + 3 * (offset % 16) };
            shape.pos + shape.galley.pos_from_cursor(egui::text::CCursor::new(ch)).center().to_vec2()
        };

        for (start_ascii, end_ascii, reverse, scale) in [
            (false, false, false, 1.0), (true, true, true, 1.5), (true, false, false, 2.0), (false, true, true, 1.5),
        ] {
            let ctx = egui::Context::default();
            let file = ViewerFile::open(&path).unwrap();
            let mut viewer = Viewer::new(ViewportId::ROOT, path.clone(), file, pal.clone());
            viewer.mode = Mode::Hex;
            let draw = |viewer: &mut Viewer, events| frame(viewer, &ctx, screen, scale, events);
            let first = draw(&mut viewer, vec![]);
            let (start, end) = if reverse { (22, 6) } else { (6, 22) };
            let anchor = byte_point(&first, start, start_ascii);
            let head = byte_point(&first, end, end_ascii);
            draw(&mut viewer, vec![Event::PointerMoved(anchor), mouse_button(anchor, true)]);
            draw(&mut viewer, vec![Event::PointerMoved(head)]);
            let selected = draw(&mut viewer, vec![mouse_button(head, false)]);
            assert_eq!(viewer.selected_hex_range(), Some(6..22));
            for ascii in [false, true] {
                let point = byte_point(&selected, 8, ascii) + vec2(1.0, 0.0);
                assert!(selected.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                    if r.fill == pal.cursor_fill && r.rect.contains(point))), "selection in ascii={ascii}");
            }

            let copied = draw(&mut viewer, vec![Event::Copy]);
            assert!(copied.platform_output.commands.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(text)
                if text == "6789abcdefghijkl")));
            let mods = Modifiers { ctrl: true, shift: true, ..Modifiers::NONE };
            let copied = draw(&mut viewer, std::iter::once(Event::ModifiersChanged(mods)).chain(key_press(Key::C, mods)).collect());
            assert!(copied.platform_output.commands.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(text)
                if text == "36 37 38 39 61 62 63 64 65 66 67 68 69 6A 6B 6C")));
        }
    }

    #[test]
    fn lister_copies_hex_selection_outside_the_text_preview() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview.bin");
        let offset = 65_534;
        let mut bytes = vec![0; offset];
        bytes.extend(b"caf\xe9\0\r\nLast");
        std::fs::write(&path, &bytes).unwrap();
        let ctx = egui::Context::default();
        let file = ViewerFile::open(&path).unwrap();
        let mut viewer = Viewer::new(ViewportId::ROOT, path, file, Palette::light());
        viewer.head.truncate(16);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(780.0, 340.0));
        viewer.hex_sel = Some((viewer.size, offset as u64));
        let copied = frame(&mut viewer, &ctx, screen, 1.0, vec![Event::Copy]);
        assert!(copied.platform_output.commands.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(text)
            if text == "café.\r\nLast")));

        let select_all = std::iter::once(Event::ModifiersChanged(Modifiers::CTRL)).chain(key_press(Key::A, Modifiers::CTRL)).collect();
        frame(&mut viewer, &ctx, screen, 1.0, select_all);
        assert_eq!(viewer.selected_hex_range(), Some(0..bytes.len() as u64));
    }

    #[test]
    fn lister_selects_partial_lines_and_unicode_words() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview.txt");
        let first = "alpha Привет delta";
        let second = "\tline TWO end";
        std::fs::write(&path, format!("{first}\n{second}\n")).unwrap();
        let ctx = egui::Context::default();
        let pal = Palette::light();
        let file = ViewerFile::open(&path).unwrap();
        let mut viewer = Viewer::new(ViewportId::ROOT, path, file, pal.clone());
        viewer.wrap = false;
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(580.0, 340.0));
        let draw = |viewer: &mut Viewer, events| frame(viewer, &ctx, screen, 1.5, events);
        let output = draw(&mut viewer, vec![]);
        let a = char_position(&output, first, 2);
        let b = char_position(&output, second, 7);

        for (start, end) in [(a, b), (b, a)] {
            draw(&mut viewer, vec![Event::PointerMoved(start), mouse_button(start, true)]);
            draw(&mut viewer, vec![Event::PointerMoved(end)]);
            let selected = draw(&mut viewer, vec![mouse_button(end, false)]);
            let expected = "pha Привет delta\r\n\tline T";
            assert_eq!(viewer.selected_text().as_deref(), Some(expected));
            assert!(selected.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                if r.fill == pal.cursor_fill && (r.rect.left() - a.x).abs() < 0.7 && r.rect.y_range().contains(a.y))));
            assert!(selected.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                if r.fill == pal.cursor_fill && (r.rect.right() - b.x).abs() < 0.7 && r.rect.y_range().contains(b.y))));
            let copied = draw(&mut viewer, vec![Event::Copy]);
            assert!(copied.platform_output.commands.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(text) if text == expected)));
        }
        draw(&mut viewer, vec![Event::PointerMoved(a), mouse_button(a, true), Event::PointerMoved(b)]);
        draw(&mut viewer, vec![mouse_button(b, false)]);
        assert_eq!(viewer.selected_text().as_deref(), Some("pha Привет delta\r\n\tline T"));

        let word = char_position(&output, first, 9);
        for _ in 0..2 {
            draw(&mut viewer, vec![Event::PointerMoved(word), mouse_button(word, true)]);
            draw(&mut viewer, vec![mouse_button(word, false)]);
        }
        assert_eq!(viewer.selected_text().as_deref(), Some("Привет"));

        let copied = draw(&mut viewer, [Event::ModifiersChanged(Modifiers::CTRL)].into_iter().chain(key_press(Key::A, Modifiers::CTRL)).chain([Event::Copy]).collect());
        let expected = format!("{first}\r\n{second}\r\n");
        assert!(copied.platform_output.commands.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(text) if text == &expected)));
    }

    #[test]
    fn lister_copies_across_visual_wraps_without_adding_newlines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wrapped.txt");
        let text: String = (0..12).map(|i| format!("e\u{301}🧪 alpha{i:02} ")).collect();
        std::fs::write(&path, &text).unwrap();
        let ctx = egui::Context::default();
        let file = ViewerFile::open(&path).unwrap();
        let mut viewer = Viewer::new(ViewportId::ROOT, path, file, Palette::light());
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(450.0, 340.0));
        let draw = |viewer: &mut Viewer, events| frame(viewer, &ctx, screen, 2.0, events);
        let output = draw(&mut viewer, vec![]);
        let (_, start, wrap_at) = viewer.visual[0];
        let (_, next_start, next_end) = viewer.visual[1];
        assert_eq!(wrap_at, next_start);
        let first = &text[start..wrap_at];
        let second = &text[next_start..next_end];
        let point = char_position(&output, first, 2);
        let stop = second.grapheme_indices(true).nth(5).unwrap().0;
        let last = char_position(&output, second, second[..stop].chars().count());
        draw(&mut viewer, vec![Event::PointerMoved(point), mouse_button(point, true)]);
        draw(&mut viewer, vec![Event::PointerMoved(last)]);
        draw(&mut viewer, vec![mouse_button(last, false)]);

        let end = next_start + stop;
        assert_eq!(viewer.selected_text().as_deref(), Some(&text["e\u{301}".len()..end]));
        let line = "İ 🧪 Привет";
        assert_eq!(&line[find_match(line, "привет").unwrap()], "Привет");
    }

    #[test]
    fn lister_text_context_menu_copies_text_and_original_hex_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview.txt");
        std::fs::write(&path, b"acaf\xe9\nNextz").unwrap();
        let ctx = egui::Context::default();
        let file = ViewerFile::open(&path).unwrap();
        let mut viewer = Viewer::new(ViewportId::ROOT, path, file, Palette::light());
        viewer.sel = Some((TextPosition { line: 1, byte: 4 }, TextPosition { line: 0, byte: 1 }));
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(580.0, 340.0));
        let draw = |viewer: &mut Viewer, events| frame(viewer, &ctx, screen, 1.0, events);
        let initial = draw(&mut viewer, vec![]);
        let anchor = char_position(&initial, "acafé", 3);

        for (label, expected) in [("Copy as text", "café\r\nNext"), ("Copy as hexadecimal", "63 61 66 E9 0A 4E 65 78 74")] {
            let right_button = |pressed| Event::PointerButton {
                pos: anchor, button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE,
            };
            draw(&mut viewer, vec![Event::PointerMoved(anchor)]);
            draw(&mut viewer, vec![right_button(true)]);
            draw(&mut viewer, vec![right_button(false)]);
            let menu = draw(&mut viewer, vec![]);
            let item = menu.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == label => Some(t.pos + t.galley.size() * 0.5),
                _ => None,
            }).unwrap_or_else(|| panic!("Missing menu item {label}"));
            draw(&mut viewer, vec![Event::PointerMoved(item), mouse_button(item, true)]);
            let copied = draw(&mut viewer, vec![mouse_button(item, false)]);
            assert!(copied.platform_output.commands.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(text)
                if text == expected)), "{label}");
        }

        let mods = Modifiers { ctrl: true, shift: true, ..Modifiers::NONE };
        let copied = draw(&mut viewer, std::iter::once(Event::ModifiersChanged(mods)).chain(key_press(Key::C, mods)).collect());
        assert!(copied.platform_output.commands.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(text)
            if text == "63 61 66 E9 0A 4E 65 78 74")));
    }

    #[test]
    fn lister_text_hex_selection_preserves_utf16_bytes_and_mixed_line_endings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview.txt");
        let selected = "é\r\nx\ry\n🧪";
        for big_endian in [false, true] {
            let encode = |text: &str| text.encode_utf16().flat_map(|unit| if big_endian { unit.to_be_bytes() } else { unit.to_le_bytes() }).collect::<Vec<_>>();
            let mut bytes = if big_endian { vec![0xFE, 0xFF] } else { vec![0xFF, 0xFE] };
            bytes.extend(encode(&format!("🧬{selected}!")));
            std::fs::write(&path, bytes).unwrap();
            let file = ViewerFile::open(&path).unwrap();
            let mut viewer = Viewer::new(ViewportId::ROOT, path.clone(), file, Palette::light());
            viewer.sel = Some((TextPosition { line: 0, byte: "🧬".len() }, TextPosition { line: 3, byte: "🧪".len() }));
            assert_eq!(viewer.selected_source_bytes(), Some(encode(selected).as_slice()));
        }
    }

    #[test]
    fn lister_scrollbar_drags_text_and_hex_without_selecting_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview.txt");
        std::fs::write(&path, "A line in the file\n".repeat(1_000)).unwrap();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(520.0, 340.0));
        let pal = Palette::light();

        for (mode, scale) in [(Mode::Text, 1.0), (Mode::Text, 1.5), (Mode::Hex, 2.0)] {
            let ctx = egui::Context::default();
            let file = ViewerFile::open(&path).unwrap();
            let mut viewer = Viewer::new(ViewportId::ROOT, path.clone(), file, pal.clone());
            viewer.mode = mode;
            let selection = Some((TextPosition { line: 1, byte: 0 }, TextPosition { line: 3, byte: 2 }));
            viewer.sel = selection;
            let hex_selection = Some((12, 32));
            if mode == Mode::Hex {
                viewer.hex_sel = hex_selection;
            }
            let frame = |viewer: &mut Viewer, events| frame(viewer, &ctx, screen, scale, events);
            let key = |key| key_press(key, Modifiers::NONE);
            let button = mouse_button;

            frame(&mut viewer, key(Key::End));
            let last = viewer.top;
            assert!(last > 0);
            let at_top = frame(&mut viewer, key(Key::Home));
            let find_rect = |color| {
                at_top.shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::Rect(r) if r.fill == color && r.rect.width() <= 12.0 => Some(r.rect),
                    _ => None,
                }).unwrap()
            };
            let track = find_rect(pal.scrollbar_track);
            let thumb = find_rect(pal.scrollbar_thumb);
            let start = pos2(track.left() + 2.0, thumb.top() + 2.0);

            frame(&mut viewer, vec![Event::PointerMoved(start), button(start, true)]);
            frame(&mut viewer, vec![button(start, false)]);
            assert_eq!(viewer.top, 0);

            frame(&mut viewer, vec![button(start, true)]);
            frame(&mut viewer, vec![Event::PointerMoved(start + vec2(0.0, 8.0))]);
            let rail_height = track.height() - 2.0 * (thumb.top() - track.top());
            let expected = (8.0 * last as f32 / (rail_height - thumb.height())).round() as usize;
            assert_eq!(viewer.top, expected, "{mode:?} at {scale}x");

            let outside = pos2(track.left() - 50.0, track.bottom() + 10.0);
            frame(&mut viewer, vec![Event::PointerMoved(outside)]);
            assert_eq!(viewer.top, last);
            frame(&mut viewer, vec![button(outside, false)]);
            assert_eq!(viewer.sel, selection);
            assert_eq!(viewer.hex_sel, if mode == Mode::Hex { hex_selection } else { None });

            let wheel_at = track.center();
            frame(&mut viewer, vec![
                Event::PointerMoved(wheel_at),
                Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: vec2(0.0, 1.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    modifiers: Modifiers::NONE,
                },
            ]);
            assert!(viewer.top < last);
        }
    }

    #[test]
    fn caption_uses_both_palette_colors_when_windows_uses_a_different_theme() {
        let light = Palette::light();
        let dark = Palette::dark();
        assert_eq!(caption_colors(&light, Some(egui::Theme::Dark)), Some((light.face, light.text)));
        assert_eq!(caption_colors(&dark, Some(egui::Theme::Light)), Some((dark.face, dark.text)));
        assert_eq!(caption_colors(&light, Some(egui::Theme::Light)), None);
        assert_eq!(caption_colors(&dark, Some(egui::Theme::Dark)), None);
        assert_eq!(caption_colors(&light, None), Some((light.face, light.text)));
    }

    #[test]
    fn lister_selected_file_sequence_skips_unselected_siblings() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ["a.txt", "b.txt", "c.txt"].map(|name| dir.path().join(name));
        for path in &paths { std::fs::write(path, b"text").unwrap(); }
        let mut viewer = Viewer::new(ViewportId::from_hash_of("selection-mode"), paths[0].clone(),
            ViewerFile::open(&paths[0]).unwrap(), Palette::light());
        viewer.sequence = Some(vec![paths[0].clone(), paths[2].clone()]);
        let ctx = egui::Context::default();
        viewer.next_file(&ctx, 1);
        assert_eq!(viewer.path, paths[2]);
        viewer.next_file(&ctx, -1);
        assert_eq!(viewer.path, paths[0]);
    }

    #[test]
    fn lister_provider_sequence_reads_only_chosen_zip_members_and_navigates_both_ways() {
        use std::{io::Write, time::{Duration, Instant}};
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("archive.zip");
        let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
        for name in ["dir/one.txt", "dir/skipped.txt", "dir/two.txt"] {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(name.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        let sequence = ["dir/one.txt", "dir/two.txt"].into_iter().map(|name| Source::Archive {
            archive: archive.clone(), inner: name.into(), is_dir: false,
        }).collect();
        let ctx = egui::Context::default();
        let window = ViewerWindow::open_provider_sequence(&ctx, 7, sequence, &Palette::light(), None, Default::default()).unwrap();
        let mut viewer = window.state.lock().unwrap();
        let wait = |viewer: &mut Viewer| {
            let deadline = Instant::now() + Duration::from_secs(8);
            while viewer.provider_sequence.as_ref().unwrap().load.is_some() {
                viewer.poll_provider();
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        wait(&mut viewer);
        assert_eq!(viewer.lines, ["dir/one.txt"]);
        viewer.next_file(&ctx, 1);
        wait(&mut viewer);
        assert_eq!(viewer.lines, ["dir/two.txt"]);
        viewer.next_file(&ctx, -1);
        wait(&mut viewer);
        assert_eq!(viewer.lines, ["dir/one.txt"]);
    }

    #[test]
    fn binary_detection_and_decoding() {
        assert!(!looks_binary(b"hello\r\nworld\t!"));
        assert!(looks_binary(&[0u8, 1, 2, 3, 0, 0, 5, 6, 7, 0]));
        assert!(!looks_binary(&[0xFF, 0xFE, b'a', 0]));
        assert_eq!(decode(b"a\r\nb\rc"), "a\nb\nc");
        assert_eq!(encoding_name(&[0xEF, 0xBB, 0xBF, b'x']), "UTF-8 (BOM)");
        assert_eq!(encoding_name(b"caf\xe9"), "ANSI (Windows-1252)");
        assert!(is_image(Path::new("a.PNG")));
        assert!(!is_image(Path::new("a.txt")));
    }
    #[test]
    fn find_next_visits_matches_on_the_same_and_next_line_in_both_directions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("text.txt");
        std::fs::write(&path, "Man MAN manager\nlast man").unwrap();
        let mut viewer = Viewer::new(ViewportId::ROOT, path.clone(), ViewerFile::open(&path).unwrap(), Palette::light());
        viewer.find = "man".into();
        viewer.find_words = true;
        viewer.rewrap(80);
        let at = |v: &Viewer| {
            let found = v.found.unwrap().0;
            (found.line, found.byte)
        };
        viewer.find_next(false);
        assert_eq!(at(&viewer), (0, 0));
        viewer.find_next(false);
        assert_eq!(at(&viewer), (0, 4));
        viewer.find_next(false);
        assert_eq!(at(&viewer), (1, 5));
        viewer.find_next(true);
        assert_eq!(at(&viewer), (0, 4));
        viewer.find_case = true;
        viewer.find_regex = true;
        viewer.find = "m[a]n".into();
        viewer.found = None;
        viewer.find_next(false);
        assert_eq!(at(&viewer), (1, 5));
    }

    #[test]
    fn mixed_hex_match_crosses_a_read_block_outside_preview() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bytes.bin");
        let mut bytes = vec![0; 65535];
        bytes.extend_from_slice(b"PK\x01\x02");
        std::fs::write(&path, bytes).unwrap();
        let mut viewer = Viewer::new(ViewportId::ROOT, path.clone(), ViewerFile::open(&path).unwrap(), Palette::light());
        viewer.head.truncate(8);
        viewer.find = "\"PK\"0102".into();
        viewer.find_hex = true;
        viewer.find_next(false);
        assert_eq!(viewer.hex_sel, Some((65535, 65539)));
    }

    #[test]
    fn forced_encoding_switch_keeps_source_line_and_original_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("codepage.txt");
        std::fs::write(&path, b"start\r\n\xCF\xF0\xE8\xE2\xE5\xF2\r\nend").unwrap();
        let mut viewer = Viewer::new(ViewportId::ROOT, path.clone(), ViewerFile::open(&path).unwrap(), Palette::light());
        viewer.rewrap(80);
        viewer.top = 1;
        viewer.set_code_page(Some(1251));
        viewer.rewrap(80);
        assert_eq!(viewer.visual[viewer.top].0, 1);
        assert_eq!(viewer.lines[1], "Привет");
        viewer.sel = Some((TextPosition { line: 1, byte: 0 }, TextPosition { line: 1, byte: 4 }));
        assert_eq!(viewer.selected_source_bytes(), Some(&b"\xCF\xF0"[..]));
        assert_eq!(decode_forced(b"\x1f\x04", 1200), "П");
        assert_eq!(decode_forced(b"\x04\x1f", 1201), "П");
        assert_eq!(decode_forced("П".as_bytes(), 65001), "П");
    }
    #[test]
    fn lister_regex_and_bidirectional_selection_span_text_pages() {
        use std::io::Write;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&vec![b'a'; TEXT_PAGE_BYTES as usize - 3]).unwrap();
        file.write_all("abcЖ\r\nend".as_bytes()).unwrap();
        file.as_file().set_len(TEXT_CAP + 8).unwrap();
        let path = file.path().to_owned();
        let mut viewer = Viewer::new(ViewportId::ROOT, path.clone(), ViewerFile::open(&path).unwrap(), Palette::light());
        viewer.set_code_page(Some(65001));
        let re = crate::tc_regex::build(r"abc.\nend", true).unwrap();
        let start = TEXT_PAGE_BYTES as usize - 3;
        for back in [false, true] {
            let found = search_text_pages(&viewer.file, viewer.size, 0, 65001, if back { start+1 } else { 0 }, back,
                &re, &AtomicBool::new(false)).unwrap();
            assert_eq!(found, Some((0, start..start+9)));
        }
        let re = crate::tc_regex::build(r"end|\x00{3}", true).unwrap();
        let next = search_text_pages(&viewer.file, viewer.size, 0, 65001, start + 9, false, &re, &AtomicBool::new(false)).unwrap();
        assert_eq!(next, Some((1, 6..9)));
        let a = TextPosition { line: 0, byte: start };
        let b = TextPosition { line: 1, byte: 3 };
        assert!(viewer.extend_page(false));
        viewer.sel = Some((a,b));
        assert_eq!(viewer.selected_text().unwrap(), "abcЖ\r\nend");
        viewer.load_page(1);
        viewer.sel = Some((b,b));
        assert!(viewer.extend_page(true));
        viewer.sel.as_mut().unwrap().1 = a;
        assert_eq!(viewer.selected_source_bytes().unwrap(), "abcЖ\r\nend".as_bytes());
    }

    #[test]
    fn lister_searches_later_text_pages_at_offsets_beyond_two_gibibytes() {
        use std::{io::Write, os::windows::io::AsRawHandle, time::{Duration, Instant}};
        use windows::Win32::{Foundation::HANDLE, System::{IO::DeviceIoControl, Ioctl::FSCTL_SET_SPARSE}};
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let mut returned = 0;
        unsafe {
            DeviceIoControl(HANDLE(file.as_file().as_raw_handle()), FSCTL_SET_SPARSE,
                None, 0, None, 0, Some(&mut returned), None).unwrap();
        }
        let page = 2049;
        let address = page * TEXT_PAGE_BYTES;
        file.seek(SeekFrom::Start(address)).unwrap();
        file.write_all("Первая строка\r\nПример найден\r\n".as_bytes()).unwrap();
        file.flush().unwrap();
        let path = file.path().to_owned();
        let ctx = egui::Context::default();
        let mut viewer = Viewer::new(ViewportId::ROOT, path.clone(), ViewerFile::open(&path).unwrap(), Palette::light());
        viewer.mode = Mode::Text;
        viewer.load_page(page - 1);
        viewer.find = "пример найден".into();
        viewer.search_next(false, Some(&ctx));
        let deadline = Instant::now() + Duration::from_secs(8);
        while viewer.file_search.is_some() {
            viewer.poll_text_search();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(viewer.page_offset, address);
        assert_eq!(viewer.selected_text().as_deref(), Some("Пример найден"));
    }
}
