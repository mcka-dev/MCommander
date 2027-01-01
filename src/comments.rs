use crate::safe_output::{is_reparse, move_new};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver};
use std::time::Instant;
use windows::Win32::Globalization::{
    GetACP, GetOEMCP, MultiByteToWideChar, WC_NO_BEST_FIT_CHARS, WideCharToMultiByte,
};
use windows::core::PCSTR;

const LIMIT: u64 = 8 * 1024 * 1024;
const MULTILINE: &str = "\u{4}Â";
static WRITE: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Description,
    Bbs,
}

impl Format {
    fn file_name(self) -> &'static str {
        match self {
            Self::Description => "descript.ion",
            Self::Bbs => "files.bbs",
        }
    }

    fn code_page(self) -> u32 {
        unsafe {
            match self {
                Self::Description => GetACP(),
                Self::Bbs => GetOEMCP(),
            }
        }
    }
}

fn read_bytes(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !is_reparse(&meta) => {}
        Ok(_) => return Err(io::Error::other("The comment file must be a regular file.")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(io::Error::other("The comment file exceeds 8 MiB."));
    }
    Ok(Some(bytes))
}

fn decode(bytes: &[u8], format: Format) -> io::Result<(String, Encoding)> {
    if let Some(text) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return std::str::from_utf8(text)
            .map(|s| (s.to_owned(), Encoding::Utf8))
            .map_err(|_| io::Error::other("Invalid UTF-8 comment file."));
    }
    for (bom, encoding, e) in [
        ([0xFF, 0xFE], encoding_rs::UTF_16LE, Encoding::Utf16Le),
        ([0xFE, 0xFF], encoding_rs::UTF_16BE, Encoding::Utf16Be),
    ] {
        if let Some(text) = bytes.strip_prefix(&bom) {
            let (decoded, errors) = encoding.decode_without_bom_handling(text);
            return if errors {
                Err(io::Error::other("Invalid UTF-16 comment file."))
            } else {
                Ok((decoded.into_owned(), e))
            };
        }
    }
    let page = format.code_page();
    let mut wide = vec![0; bytes.len()];
    if bytes.is_empty() {
        return Ok((String::new(), Encoding::Legacy(page)));
    }
    let n = unsafe {
        MultiByteToWideChar(
            page,
            windows::Win32::Globalization::MB_ERR_INVALID_CHARS,
            bytes,
            Some(&mut wide),
        )
    };
    if n == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut text = String::from_utf16(&wide[..n as usize]).map_err(io::Error::other)?;
    if format == Format::Description
        && let Some(marker) = legacy_marker(page)
    {
        text = text.replace(&format!("\u{4}{marker}"), MULTILINE);
    }
    Ok((text, Encoding::Legacy(page)))
}

#[derive(Clone, Copy)]
enum Encoding {
    Legacy(u32),
    Utf8,
    Utf16Le,
    Utf16Be,
}

fn legacy_marker(page: u32) -> Option<char> {
    let mut wide = [0];
    let n = unsafe { MultiByteToWideChar(page, Default::default(), &[0xC2], Some(&mut wide)) };
    (n == 1)
        .then(|| char::from_u32(u32::from(wide[0])))
        .flatten()
}

fn encode(text: &str, encoding: Encoding, format: Format) -> io::Result<Vec<u8>> {
    match encoding {
        Encoding::Legacy(page) => {
            if text.is_empty() || page == 65001 {
                return if text.contains(MULTILINE) {
                    encode(text, Encoding::Utf8, format)
                } else {
                    Ok(text.as_bytes().to_vec())
                };
            }
            let legacy;
            let converted = if format == Format::Description
                && let Some(marker) = legacy_marker(page)
            {
                legacy = text.replace(MULTILINE, &format!("\u{4}{marker}"));
                legacy.as_str()
            } else {
                text
            };
            let wide: Vec<_> = converted.encode_utf16().collect();
            let mut used_default = windows::core::BOOL(0);
            let mut buffer = vec![0; wide.len() * 4];
            let count = unsafe {
                WideCharToMultiByte(
                    page,
                    WC_NO_BEST_FIT_CHARS,
                    &wide,
                    Some(&mut buffer),
                    PCSTR::null(),
                    Some(&mut used_default),
                )
            };
            if count == 0 {
                return Err(io::Error::last_os_error());
            }
            if !used_default.as_bool() {
                buffer.truncate(count as usize);
                return Ok(buffer);
            }
            if format == Format::Bbs {
                return Err(io::Error::other(
                    "This comment contains characters outside the DOS code page.",
                ));
            }
            encode(text, Encoding::Utf8, format)
        }
        Encoding::Utf8 => {
            let mut bytes = Vec::with_capacity(text.len() + 3);
            bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            bytes.extend_from_slice(text.as_bytes());
            Ok(bytes)
        }
        Encoding::Utf16Le => Ok([0xFF, 0xFE]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
            .collect()),
        Encoding::Utf16Be => Ok([0xFE, 0xFF]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_be_bytes))
            .collect()),
    }
}

fn record(line: &str) -> Option<(&str, &str)> {
    let (name, value) = if let Some(quoted) = line.strip_prefix('"') {
        quoted.split_once('"')?
    } else {
        line.split_once([' ', '\t'])?
    };
    (!name.is_empty()).then_some((name, value.strip_prefix([' ', '\t']).unwrap_or(value)))
}

fn value_for(text: &str, name: &str, format: Format) -> Option<String> {
    let name = name.to_lowercase();
    items(text, format).find_map(|(key, value)| (key.to_lowercase() == name).then_some(value))
}

fn items(text: &str, format: Format) -> impl Iterator<Item = (&str, String)> {
    let mut lines = text.lines().peekable();
    std::iter::from_fn(move || {
        loop {
            let line = lines.next()?;
            if let Some((key, raw)) = record(line) {
                let mut value = if format == Format::Description {
                    if let Some((first, rest)) = raw.split_once('\u{4}') {
                        if rest.split('\u{4}').any(|extension| extension == "Â") {
                            first.replace("\\n", "\n")
                        } else {
                            first.to_owned()
                        }
                    } else {
                        raw.to_owned()
                    }
                } else {
                    raw.trim_start().to_owned()
                };
                while format == Format::Bbs
                    && lines
                        .peek()
                        .is_some_and(|line| line.starts_with([' ', '\t']))
                {
                    value.push('\n');
                    value.push_str(lines.next().unwrap().trim_start());
                }
                return Some((key, value));
            }
        }
    })
}

pub(crate) fn list(dir: &Path) -> io::Result<HashMap<String, String>> {
    for format in [Format::Description, Format::Bbs] {
        if let Some(bytes) = read_bytes(&dir.join(format.file_name()))? {
            let (text, _) = decode(&bytes, format)?;
            let mut comments: HashMap<_, _> = items(&text, format)
                .map(|(name, value)| (name.to_lowercase(), value))
                .collect();
            if format == Format::Bbs && !comments.is_empty() {
                for entry in fs::read_dir(dir)?.flatten() {
                    if let Ok(short) = name_for(&entry.path(), format)
                        && let Some(comment) = comments.get(&short.to_lowercase()).cloned()
                    {
                        comments
                            .insert(entry.file_name().to_string_lossy().to_lowercase(), comment);
                    }
                }
            }
            return Ok(comments);
        }
    }
    Ok(HashMap::new())
}

type Comments = HashMap<String, String>;

pub(crate) struct View {
    dir: PathBuf,
    loaded_at: Instant,
    pending: Option<Receiver<io::Result<Comments>>>,
    pub(crate) entries: Comments,
    pub(crate) error: Option<String>,
}

impl View {
    pub(crate) fn update(
        state: &mut Option<Self>,
        ctx: &egui::Context,
        dir: &Path,
        loaded_at: Instant,
    ) {
        if state
            .as_ref()
            .is_none_or(|view| view.dir != dir || view.loaded_at != loaded_at)
        {
            let (send, receive) = mpsc::channel();
            let path = dir.to_owned();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let _ = send.send(list(&path));
                ctx.request_repaint();
            });
            let entries = state
                .take()
                .filter(|view| view.dir == dir)
                .map(|view| view.entries)
                .unwrap_or_default();
            *state = Some(Self {
                dir: dir.to_owned(),
                loaded_at,
                pending: Some(receive),
                entries,
                error: None,
            });
        }
        let view = state.as_mut().unwrap();
        if let Some(result) = view
            .pending
            .as_ref()
            .and_then(|pending| pending.try_recv().ok())
        {
            view.pending = None;
            match result {
                Ok(comments) => view.entries = comments,
                Err(error) => {
                    view.entries.clear();
                    view.error = Some(error.to_string());
                }
            }
        }
    }
}

fn name_for(path: &Path, format: Format) -> io::Result<String> {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return Err(io::Error::other("Select a regular file with a valid name."));
    };
    if name.contains(['"', '\r', '\n', '\u{4}']) || is_sidecar(path) {
        return Err(io::Error::other("This file cannot have a comment."));
    }
    if format == Format::Description {
        return Ok(name.to_owned());
    }
    let path = crate::win::wide_path(path);
    let pointer = windows::core::PCWSTR(path.as_ptr());
    let size = unsafe { windows::Win32::Storage::FileSystem::GetShortPathNameW(pointer, None) };
    if size > 0 {
        let mut buffer = vec![0; size as usize];
        let n = unsafe {
            windows::Win32::Storage::FileSystem::GetShortPathNameW(pointer, Some(&mut buffer))
        };
        if n > 0 && n < size {
            let short = String::from_utf16_lossy(&buffer[..n as usize]);
            let name = short.rsplit('\\').next().unwrap_or(&short);
            let (stem, extension) = name.split_once('.').unwrap_or((name, ""));
            if stem.len() <= 8 && extension.len() <= 3 && !name.contains([' ', '\t']) {
                return Ok(name.to_owned());
            }
        }
    }
    Err(io::Error::other(
        "This folder uses files.bbs and the file has no DOS short name.",
    ))
}

pub(crate) fn is_sidecar(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            ["descript.ion", "files.bbs"]
                .iter()
                .any(|sidecar| name.eq_ignore_ascii_case(sidecar))
        })
}

#[derive(Clone)]
pub(crate) struct Edit {
    path: PathBuf,
    identity: crate::rename::FileIdentity,
    sidecar: PathBuf,
    format: Format,
    name: String,
    original: Option<Vec<u8>>,
    pub comment: String,
}

pub(crate) enum Dialog {
    Loading(Receiver<io::Result<Edit>>),
    Editing {
        edit: Edit,
        save: Option<Receiver<io::Result<()>>>,
        error: Option<String>,
        initial: bool,
    },
}

impl Dialog {
    pub(crate) fn open(ctx: &egui::Context, path: PathBuf) -> Self {
        let (send, receive) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = send.send(Edit::open(path));
            ctx.request_repaint();
        });
        Self::Loading(receive)
    }

    pub(crate) fn draw(&mut self, app: &mut crate::app::App, ctx: &egui::Context) -> bool {
        use crate::dialogs::{buttons, modal};
        if let Self::Loading(receive) = self {
            match receive.try_recv() {
                Ok(Ok(edit)) => {
                    *self = Self::Editing {
                        edit,
                        save: None,
                        error: None,
                        initial: true,
                    }
                }
                Ok(Err(error)) => {
                    app.error(error.to_string());
                    return false;
                }
                Err(mpsc::TryRecvError::Disconnected) => return false,
                Err(mpsc::TryRecvError::Empty) => {
                    let (cancel, esc) = modal(
                        ctx,
                        "comment-progress",
                        "Edit comment",
                        &app.pal,
                        380.0,
                        |ui| {
                            ui.label("Reading the comment…");
                            buttons(ui, &["Cancel"], None).is_some()
                        },
                    );
                    return !(cancel || esc);
                }
            }
        }
        let Self::Editing {
            edit,
            save,
            error,
            initial,
        } = self
        else {
            return false;
        };
        if let Some(result) = save.as_ref().and_then(|receive| receive.try_recv().ok()) {
            *save = None;
            match result {
                Ok(()) => {
                    for tab in app.panels.iter_mut().flat_map(|panel| &mut panel.tabs) {
                        tab.comments = None;
                    }
                    return false;
                }
                Err(failure) => *error = Some(failure.to_string()),
            }
        }
        let (action, esc) = modal(ctx, "file-comment", "Edit comment", &app.pal, 480.0, |ui| {
            ui.add(
                egui::Label::new(
                    edit.file()
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy(),
                )
                .truncate(),
            );
            if save.is_some() {
                ui.label("Saving the comment…");
                return None;
            }
            let id = egui::Id::unique("file-comment-text");
            let caret = edit.comment.chars().count();
            crate::dialogs::focus_select_modal(ui, id, std::mem::take(initial), caret, caret);
            ui.add(
                egui::TextEdit::multiline(&mut edit.comment)
                    .id(id)
                    .desired_width(f32::INFINITY)
                    .desired_rows(6),
            );
            let length = edit.comment.encode_utf16().count();
            let count = egui::RichText::new(format!("{length} / 4095"));
            ui.label(if length > 511 { count.strong() } else { count });
            if let Some(error) = error {
                ui.colored_label(app.pal.error, error.as_str());
            }
            if ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::F2)) {
                return Some(0);
            }
            buttons(ui, &["F2 Save", "Cancel"], None)
        });
        if save.is_some() {
            return true;
        }
        match (action, esc) {
            (_, true) | (Some(1), _) => false,
            (Some(0), _) => {
                let (send, receive) = mpsc::channel();
                let edit = edit.clone();
                let ctx = ctx.clone();
                std::thread::spawn(move || {
                    let _ = send.send(edit.save());
                    ctx.request_repaint();
                });
                *save = Some(receive);
                true
            }
            _ => true,
        }
    }
}

impl Edit {
    pub(crate) fn open(path: PathBuf) -> io::Result<Self> {
        let metadata = path.symlink_metadata()?;
        if !metadata.is_file() || is_reparse(&metadata) {
            return Err(io::Error::other("Select a regular file."));
        }
        Self::read(path)
    }

    fn read(path: PathBuf) -> io::Result<Self> {
        let identity = crate::rename::file_identity(&path)?;
        let dir = path
            .parent()
            .ok_or_else(|| io::Error::other("The file has no parent folder."))?;
        let primary = dir.join(Format::Description.file_name());
        let (format, sidecar, original) = match read_bytes(&primary)? {
            Some(bytes) => (Format::Description, primary, Some(bytes)),
            None => {
                let legacy = dir.join(Format::Bbs.file_name());
                match read_bytes(&legacy)? {
                    Some(bytes) => (Format::Bbs, legacy, Some(bytes)),
                    None => (Format::Description, primary, None),
                }
            }
        };
        let name = name_for(&path, format)?;
        let comment = original
            .as_deref()
            .map(|bytes| decode(bytes, format))
            .transpose()?
            .and_then(|(text, _)| value_for(&text, &name, format))
            .unwrap_or_default();
        Ok(Self {
            path,
            identity,
            sidecar,
            format,
            name,
            original,
            comment,
        })
    }

    pub(crate) fn file(&self) -> &Path {
        &self.path
    }

    pub(crate) fn save(&self) -> io::Result<()> {
        self.save_checked(true)
    }

    fn save_checked(&self, require_file: bool) -> io::Result<()> {
        let value = self.comment.replace("\r\n", "\n").replace('\r', "\n");
        if value.encode_utf16().count() > 4095 || value.contains(['\0', '\u{4}']) {
            return Err(io::Error::other(
                "Enter up to 4095 characters without control codes.",
            ));
        }
        if self.format == Format::Description && value.contains('\n') && value.contains("\\n") {
            return Err(io::Error::other(
                "A multiline descript.ion comment cannot contain a literal \\n.",
            ));
        }
        let _lock = WRITE.lock().unwrap();
        if (require_file
            && !crate::rename::file_identity(&self.path).is_ok_and(|id| id == self.identity))
            || read_bytes(&self.sidecar)? != self.original
        {
            return Err(io::Error::other(
                "The file or its comments changed. Reopen the comment and try again.",
            ));
        }
        if self.original.is_none() && value.is_empty() {
            return Ok(());
        }
        let (original, encoding) = self
            .original
            .as_deref()
            .map(|bytes| decode(bytes, self.format))
            .transpose()?
            .unwrap_or_else(|| (String::new(), Encoding::Legacy(self.format.code_page())));
        if value_for(&original, &self.name, self.format)
            .as_deref()
            .unwrap_or_default()
            == value
        {
            return Ok(());
        }
        let output = replace_record(&original, &self.name, &value, self.format);
        if output == original {
            return Ok(());
        }
        let bytes = encode(&output, encoding, self.format)?;
        if bytes.len() as u64 > LIMIT {
            return Err(io::Error::other("The comment file would exceed 8 MiB."));
        }
        let mut staged = tempfile::NamedTempFile::new_in(self.sidecar.parent().unwrap())?;
        staged.write_all(&bytes)?;
        staged.as_file().sync_all()?;
        if read_bytes(&self.sidecar)? != self.original {
            return Err(io::Error::other("The comments changed before saving."));
        }
        let path = staged.into_temp_path();
        if self.original.is_some() {
            fs::rename(&path, &self.sidecar)
        } else {
            move_new(&path, &self.sidecar)
        }
    }
}

pub(crate) struct Transfer(Edit);

impl Transfer {
    pub(crate) fn read(source: &Path) -> io::Result<Option<Self>> {
        if is_sidecar(source)
            || !source
                .symlink_metadata()
                .is_ok_and(|metadata| metadata.is_file() && !is_reparse(&metadata))
        {
            return Ok(None);
        }
        let edit = Edit::read(source.to_owned())?;
        Ok((!edit.comment.is_empty()).then_some(Self(edit)))
    }

    pub(crate) fn finish(self, target: &Path, moving: bool) -> io::Result<()> {
        let source = self.0;
        let mut destination = Edit::open(target.to_owned())?;
        if source.sidecar == destination.sidecar
            && source.name.to_lowercase() == destination.name.to_lowercase()
        {
            return Ok(());
        }
        destination.comment.clone_from(&source.comment);
        destination.save()?;
        if moving
            && matches!(source.path.symlink_metadata(), Err(error) if error.kind() == io::ErrorKind::NotFound)
        {
            let current = read_bytes(&source.sidecar)?;
            let latest = current
                .as_deref()
                .map(|bytes| decode(bytes, source.format))
                .transpose()?
                .and_then(|(text, _)| value_for(&text, &source.name, source.format));
            if latest.as_deref() == Some(source.comment.as_str()) {
                let pending = Edit {
                    original: current,
                    comment: String::new(),
                    ..source
                };
                pending.save_checked(false)?;
            }
        }
        Ok(())
    }
}

fn replace_record(original: &str, name: &str, value: &str, format: Format) -> String {
    let key = name.to_lowercase();
    let mut output = String::with_capacity(original.len() + value.len() + name.len() + 12);
    keep_records(original, format, &mut output, |name| name.to_lowercase() != key);
    append_record(&mut output, name, value, format);
    output
}

fn keep_records(original: &str, format: Format, output: &mut String, keep: impl Fn(&str) -> bool) {
    let mut remove = false;
    for line in original.split_inclusive('\n') {
        if format != Format::Bbs || !line.starts_with([' ', '\t']) {
            remove = record(line).is_some_and(|(name, _)| !keep(name));
        }
        if !remove {
            output.push_str(line);
        }
    }
}

fn append_record(output: &mut String, name: &str, value: &str, format: Format) {
    if !value.is_empty() {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push_str("\r\n");
        }
        if name.contains([' ', '\t']) {
            output.push('"');
            output.push_str(name);
            output.push('"');
        } else {
            output.push_str(name);
        }
        output.push(' ');
        if format == Format::Bbs {
            output.push_str(&value.replace('\n', "\r\n "));
        } else if value.contains('\n') {
            output.push_str(&value.replace('\n', "\\n"));
            output.push_str(MULTILINE);
        } else {
            output.push_str(value);
        }
        output.push_str("\r\n");
    }
}

pub(crate) struct RenameComments {
    _lock: std::sync::MutexGuard<'static, ()>,
    updates: Vec<RenamedRecords>,
}

struct RenamedRecords {
    sidecar: PathBuf,
    format: Format,
    original: Vec<u8>,
    text: String,
    encoding: Encoding,
    sources: HashSet<String>,
    moves: Vec<(PathBuf, String)>,
}

impl RenameComments {
    pub(crate) fn prepare<'a>(moves: impl IntoIterator<Item = (&'a Path, &'a Path)>) -> io::Result<Self> {
        let lock = WRITE.lock().unwrap();
        let mut directories = BTreeMap::<_, Vec<_>>::new();
        for (from, to) in moves {
            directories.entry(from.parent().unwrap()).or_default().push((from, to));
        }
        let mut updates = Vec::new();
        for (dir, moves) in directories {
            let mut active = None;
            for format in [Format::Description, Format::Bbs] {
                let path = dir.join(format.file_name());
                if let Some(bytes) = read_bytes(&path)? {
                    active = Some((format, path, bytes));
                    break;
                }
            }
            let Some((format, sidecar, original)) = active else { continue; };
            let (text, encoding) = decode(&original, format)?;
            let values: HashMap<_, _> = items(&text, format)
                .map(|(name, value)| (name.to_lowercase(), value)).collect();
            let mut sources = HashSet::new();
            let mut entries = Vec::new();
            for (from, to) in &moves {
                let meta = from.symlink_metadata()?;
                if !meta.is_file() || is_reparse(&meta) || is_sidecar(from) { continue; }
                let Ok(name) = name_for(from, format) else { continue; };
                let key = name.to_lowercase();
                if let Some(value) = values.get(&key) {
                    sources.insert(key);
                    entries.push((to.to_path_buf(), value.clone()));
                }
            }
            if entries.is_empty() { continue; }
            if moves.iter().any(|(from, to)| is_sidecar(from) || is_sidecar(to)) {
                return Err(io::Error::other("Rename the comment file separately from files with comments."));
            }
            updates.push(RenamedRecords { sidecar, format, original, text, encoding, sources, moves: entries });
        }
        Ok(Self { _lock: lock, updates })
    }

    pub(crate) fn commit(self) -> io::Result<()> {
        let mut staged = Vec::with_capacity(self.updates.len());
        for update in &self.updates {
            let existing: HashSet<_> = items(&update.text, update.format)
                .map(|(name, _)| name.to_lowercase()).collect();
            let mut destinations = HashSet::with_capacity(update.moves.len());
            let mut output = String::with_capacity(update.text.len());
            keep_records(&update.text, update.format, &mut output, |name| !update.sources.contains(&name.to_lowercase()));
            for (path, value) in &update.moves {
                let name = name_for(path, update.format)?;
                let key = name.to_lowercase();
                if (existing.contains(&key) && !update.sources.contains(&key)) || !destinations.insert(key) {
                    return Err(io::Error::other(format!("Comment destination already exists: {}", path.display())));
                }
                append_record(&mut output, &name, value, update.format);
            }
            let bytes = encode(&output, update.encoding, update.format)?;
            if bytes.len() as u64 > LIMIT {
                return Err(io::Error::other("The comment file would exceed 8 MiB."));
            }
            let file = stage_renamed_comments(&update.sidecar, &bytes)?;
            let backup = stage_renamed_comments(&update.sidecar, &update.original)?;
            staged.push((update, file, Some(backup), bytes));
        }
        for index in 0..staged.len() {
            let (done_updates, current) = staged.split_at_mut(index);
            let (update, file, _, _) = &current[0];
            if let Err(error) = publish_renamed_comments(&update.sidecar, &update.original, file) {
                let mut message = format!("{}: {error}", update.sidecar.display());
                for (done, _, backup, output) in done_updates.iter_mut().rev() {
                    let backup = backup.take().unwrap();
                    if let Err(error) = publish_renamed_comments(&done.sidecar, output, &backup) {
                        message.push_str(&format!("\nCould not restore comments in {}: {error}", done.sidecar.display()));
                        if let Ok(path) = backup.keep() {
                            message.push_str(&format!("\nPrevious comments were kept at {}", path.display()));
                        }
                    }
                }
                return Err(io::Error::other(message));
            }
        }
        Ok(())
    }
}

fn stage_renamed_comments(sidecar: &Path, bytes: &[u8]) -> io::Result<tempfile::TempPath> {
    let mut temporary = tempfile::NamedTempFile::new_in(sidecar.parent().unwrap())?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    Ok(temporary.into_temp_path())
}

fn publish_renamed_comments(sidecar: &Path, expected: &[u8], stage: &Path) -> io::Result<()> {
    if read_bytes(sidecar)?.as_deref() != Some(expected) {
        return Err(io::Error::other("The comments changed during the rename."));
    }
    fs::rename(stage, sidecar)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn description_round_trips_unicode_multiline_and_preserves_unrelated_records() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("보고서 Ⅳ.txt");
        fs::write(&file, b"file data").unwrap();
        let sidecar = dir.path().join("descript.ion");
        let original = "other.txt keep\u{4}Q\r\n; raw line\r\n";
        fs::write(
            &sidecar,
            encode(original, Encoding::Utf16Be, Format::Description).unwrap(),
        )
        .unwrap();

        let mut edit = Edit::open(file.clone()).unwrap();
        edit.comment = "Первый\n第二".into();
        edit.save().unwrap();
        let bytes = fs::read(&sidecar).unwrap();
        assert!(bytes.starts_with(&[0xFE, 0xFF]));
        let (stored, _) = decode(&bytes, Format::Description).unwrap();
        assert!(stored.starts_with(original));
        assert!(stored.ends_with("\"보고서 Ⅳ.txt\" Первый\\n第二\u{4}Â\r\n"));
        assert_eq!(list(dir.path()).unwrap()["보고서 ⅳ.txt"], "Первый\n第二");
        let mut edit = Edit::open(file).unwrap();
        edit.comment.clear();
        edit.save().unwrap();
        assert_eq!(
            decode(&fs::read(&sidecar).unwrap(), Format::Description)
                .unwrap()
                .0,
            original
        );
    }

    #[test]
    fn files_bbs_updates_only_the_selected_dos_record_and_its_continuation() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("REPORT.TXT");
        fs::write(&file, b"file").unwrap();
        let bbs = dir.path().join("files.bbs");
        fs::write(
            &bbs,
            b"REPORT.TXT    current\r\n more\r\nOTHER.ZIP intact\r\n another\r\n",
        )
        .unwrap();
        let mut edit = Edit::open(file).unwrap();
        assert_eq!(edit.comment, "current\nmore");
        edit.comment = "updated\ncontinued".into();
        edit.save().unwrap();
        assert_eq!(
            fs::read(&bbs).unwrap(),
            b"OTHER.ZIP intact\r\n another\r\nREPORT.TXT updated\r\n continued\r\n"
        );
        assert!(!dir.path().join("descript.ion").exists());
    }

    #[test]
    fn comment_cancel_conflict_and_locked_destination_leave_existing_data_intact() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file.txt");
        fs::write(&file, b"file data").unwrap();
        let sidecar = dir.path().join("descript.ion");
        fs::write(&sidecar, b"file.txt original\r\nother.txt keep\r\n").unwrap();
        let mut edit = Edit::open(file.clone()).unwrap();
        edit.comment = "cancelled".into();
        drop(edit);
        assert_eq!(
            fs::read(&sidecar).unwrap(),
            b"file.txt original\r\nother.txt keep\r\n"
        );

        let mut edit = Edit::open(file.clone()).unwrap();
        edit.comment = "local".into();
        let changed = b"file.txt external edit\r\nother.txt kept by editor\r\n";
        fs::write(&sidecar, changed).unwrap();
        assert!(edit.save().is_err());
        assert_eq!(fs::read(&sidecar).unwrap(), changed);

        let mut edit = Edit::open(file.clone()).unwrap();
        edit.comment = "new".into();
        let locked = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&sidecar)
            .unwrap();
        assert!(edit.save().is_err());
        assert_eq!(fs::read(&sidecar).unwrap(), changed);
        assert_eq!(fs::read(file).unwrap(), b"file data");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
        drop(locked);
    }
}
