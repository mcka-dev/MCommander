//! Text printing via the Windows print dialog and a printer device context.

use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
};
use windows::Win32::{
    Foundation::{GlobalFree, HWND, SIZE},
    Graphics::{Gdi::*, Printing::GetDefaultPrinterW},
    Storage::Xps::{AbortDoc, DOCINFOW, EndDoc, EndPage, StartDocW, StartPage},
    UI::{Controls::Dialogs::*, Input::KeyboardAndMouse::GetActiveWindow},
};
use windows::core::{PCWSTR, PWSTR, w};

const MAX_LIST_ROWS: usize = 100_000;

#[derive(Clone, Copy)]
struct Settings {
    margin_mm: u32,
    point_size: u32,
    header: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            margin_mm: 12,
            point_size: 10,
            header: true,
        }
    }
}

pub(crate) struct Document {
    title: String,
    lines: Vec<String>,
}

impl Document {
    pub fn new(title: String, lines: Vec<String>) -> Self {
        Self { title, lines }
    }
}

enum PrintPhase {
    Setup,
    Preparing(Receiver<io::Result<Document>>),
    Spooling(Receiver<io::Result<u32>>),
    Done(String),
}

pub(crate) struct State {
    document: Option<Document>,
    phase: PrintPhase,
    cancel: Arc<AtomicBool>,
    settings: Settings,
    folder_list: Option<FolderList>,
}

impl Drop for State {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

struct FolderList {
    path: PathBuf,
    selected: Vec<PathBuf>,
    opts: crate::vfs::ListOptions,
    mask: String,
    depth: i32,
    details: bool,
    ignore: Arc<crate::ignore_list::IgnoreList>,
}

impl State {
    pub fn text(document: Document) -> Self {
        Self {
            document: Some(document),
            phase: PrintPhase::Setup,
            cancel: Arc::default(),
            settings: Settings::default(),
            folder_list: None,
        }
    }

    pub fn folder(
        path: PathBuf,
        selected: Vec<PathBuf>,
        opts: crate::vfs::ListOptions,
        details: bool,
        ignore: Arc<crate::ignore_list::IgnoreList>,
    ) -> Self {
        Self {
            document: None,
            phase: PrintPhase::Setup,
            cancel: Arc::default(),
            settings: Settings::default(),
            folder_list: Some(FolderList {
                path,
                selected,
                opts,
                mask: "*.*".into(),
                depth: 1,
                details,
                ignore,
            }),
        }
    }

    pub fn draw(
        &mut self,
        ctx: &egui::Context,
        pal: &crate::theme::Palette,
        owner: Option<HWND>,
    ) -> bool {
        match &self.phase {
            PrintPhase::Preparing(result) => match result.try_recv() {
                Ok(Ok(document)) => {
                    self.document = Some(document);
                    self.folder_list = None;
                    self.phase = PrintPhase::Setup;
                }
                Ok(Err(error)) => self.phase = PrintPhase::Done(error.to_string()),
                Err(TryRecvError::Disconnected) => {
                    self.phase = PrintPhase::Done("Unable to read the folder list.".into())
                }
                Err(TryRecvError::Empty) => {}
            },
            PrintPhase::Spooling(result) => match result.try_recv() {
                Ok(Ok(pages)) => self.phase = PrintPhase::Done(format!("Queued {pages} page(s).")),
                Ok(Err(error)) => self.phase = PrintPhase::Done(error.to_string()),
                Err(TryRecvError::Disconnected) => {
                    self.phase = PrintPhase::Done("The print job stopped.".into())
                }
                Err(TryRecvError::Empty) => {}
            },
            _ => {}
        }
        let width = (ctx.content_rect().width() - 48.0).clamp(240.0, 620.0);
        let (action, escape) =
            crate::dialogs::modal(ctx, "print-text", "Print", pal, width, |ui| {
                match &self.phase {
                    PrintPhase::Done(message) => {
                        ui.label(message);
                        crate::dialogs::buttons(ui, &["Close"], Some(0)).map(|_| 1)
                    }
                    PrintPhase::Preparing(_) | PrintPhase::Spooling(_) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(if matches!(self.phase, PrintPhase::Preparing(_)) {
                                "Reading folders…"
                            } else {
                                "Sending to the printer…"
                            });
                        });
                        crate::dialogs::buttons(ui, &["Cancel"], None).map(|_| 1)
                    }
                    PrintPhase::Setup if self.folder_list.is_some() => {
                        let list = self.folder_list.as_mut().unwrap();
                        ui.label("File mask");
                        ui.add(crate::text_edit::field(&mut list.mask, f32::INFINITY));
                        ui.horizontal(|ui| {
                            ui.label("Subfolder depth");
                            ui.add(egui::DragValue::new(&mut list.depth).range(-1..=999));
                            ui.label("−1 includes all levels");
                        });
                        crate::dialogs::buttons(ui, &["Preview", "Cancel"], Some(0))
                    }
                    PrintPhase::Setup => {
                        let document = self.document.as_ref().unwrap();
                        ui.label(&document.title);
                        ui.horizontal(|ui| {
                            ui.label("Font size (pt)");
                            ui.add(
                                egui::DragValue::new(&mut self.settings.point_size).range(6..=32),
                            );
                            ui.label("Margins (mm)");
                            ui.add(
                                egui::DragValue::new(&mut self.settings.margin_mm).range(0..=50),
                            );
                            ui.checkbox(&mut self.settings.header, "Page header");
                        });
                        ui.label(format!("{} line(s)", document.lines.len()));
                        crate::dialogs::scroll_panel(ui, pal, "print-preview", 245.0, |ui| {
                            for line in document.lines.iter().take(250) {
                                ui.add(
                                    egui::Label::new(egui::RichText::new(line).monospace()).wrap(),
                                );
                            }
                            if document.lines.len() > 250 {
                                ui.label("Preview shows the first 250 lines.");
                            }
                        });
                        crate::dialogs::buttons(ui, &["Print…", "Cancel"], Some(0))
                    }
                }
            });
        if escape || action == Some(1) {
            return false;
        }
        if action != Some(0) {
            return true;
        }
        let flag = self.cancel.clone();
        let ctx = ctx.clone();
        if let Some(list) = self.folder_list.take() {
            let (sender, receiver) = mpsc::channel();
            std::thread::spawn(move || {
                let _ = sender.send(list.collect(&flag));
                ctx.request_repaint();
            });
            self.phase = PrintPhase::Preparing(receiver);
            return true;
        }
        let (dc, range) = match choose_printer(owner) {
            Ok(Some(selected)) => selected,
            Ok(None) => return true,
            Err(error) => {
                self.phase = PrintPhase::Done(error.to_string());
                return true;
            }
        };
        let document = self.document.take().unwrap();
        let settings = self.settings;
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(dc.print(&document, settings, range, None, &flag));
            ctx.request_repaint();
        });
        self.phase = PrintPhase::Spooling(receiver);
        true
    }
}

pub(crate) fn list_row(
    name: &str,
    directory: bool,
    size: u64,
    date: Option<std::time::SystemTime>,
    details: bool,
) -> String {
    if !details {
        return name.to_owned();
    }
    let size = if directory {
        "<DIR>".to_owned()
    } else {
        crate::format::thousands(size)
    };
    let date = date.map(crate::format::datetime).unwrap_or_default();
    format!("{size:>12}  {date:16}  {name}")
}

impl FolderList {
    fn collect(&self, cancel: &AtomicBool) -> io::Result<Document> {
        use std::{fs, os::windows::fs::MetadataExt};
        let mask = crate::mask::MaskSet::parse(&self.mask);
        let mut pending: Vec<_> = self
            .selected
            .iter()
            .rev()
            .map(|path| (path.clone(), 0))
            .collect();
        let mut rows = Vec::new();
        while let Some((path, depth)) = pending.pop() {
            check_cancel(cancel)?;
            let info = fs::symlink_metadata(&path)?;
            let directory = info.is_dir();
            if !self.opts.shows(info.file_attributes())
                || self.ignore.hides_below(&path, directory, Some(&self.path))
            {
                continue;
            }
            let name = path
                .strip_prefix(&self.path)
                .unwrap_or(&path)
                .to_string_lossy();
            let basename = path.file_name().unwrap_or_default().to_string_lossy();
            if directory && !mask.allows_directory(&basename) {
                continue;
            }
            if directory || mask.matches(&basename, false) {
                if rows.len() == MAX_LIST_ROWS {
                    return Err(io::Error::other(
                        "The file list exceeds 100,000 rows. Narrow the mask or choose fewer folders.",
                    ));
                }
                rows.push(list_row(
                    &name,
                    directory,
                    info.len(),
                    info.modified().ok(),
                    self.details,
                ));
            }
            if directory
                && (self.depth < 0 || depth < self.depth)
                && !crate::safe_output::is_reparse(&info)
            {
                let mut children = Vec::new();
                for child in fs::read_dir(path)? {
                    check_cancel(cancel)?;
                    children.push(child?.path());
                    if pending.len() + children.len() > MAX_LIST_ROWS {
                        return Err(io::Error::other(
                            "Too many entries to enumerate for printing. Choose fewer folders.",
                        ));
                    }
                }
                children.sort();
                pending.extend(children.into_iter().rev().map(|child| (child, depth + 1)));
            }
        }
        if rows.is_empty() {
            return Err(io::Error::other("No files match the print selection."));
        }
        Ok(Document::new(self.path.display().to_string(), rows))
    }
}

fn check_cancel(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(io::ErrorKind::Interrupted.into())
    } else {
        Ok(())
    }
}

pub(crate) fn print_file(path: &Path) -> Result<(), String> {
    crate::win::shell_execute("print", &path.to_string_lossy(), "", path.parent())
}

pub(crate) fn default_printer() -> Option<String> {
    let mut count = 0u32;
    unsafe {
        let _ = GetDefaultPrinterW(None, &mut count);
    }
    if count == 0 || count > 32768 {
        return None;
    }
    let mut data = vec![0u16; count as usize];
    if !unsafe { GetDefaultPrinterW(Some(PWSTR(data.as_mut_ptr())), &mut count) }.as_bool() {
        return None;
    }
    Some(String::from_utf16_lossy(
        data.split(|&unit| unit == 0).next()?,
    ))
}

struct DeviceContext(HDC);

// The GDI context is transferred once and subsequently used only by the print worker.
unsafe impl Send for DeviceContext {}

impl Drop for DeviceContext {
    fn drop(&mut self) {
        let _ = unsafe { DeleteDC(self.0) };
    }
}

fn choose_printer(
    owner: Option<HWND>,
) -> io::Result<Option<(DeviceContext, Option<std::ops::RangeInclusive<u32>>)>> {
    let owner = owner.unwrap_or_else(|| unsafe { GetActiveWindow() });
    if owner.0.is_null() {
        return Err(io::Error::other("The print dialog needs an active window."));
    }
    let mut range = PRINTPAGERANGE {
        nFromPage: 1,
        nToPage: 1,
    };
    let mut info = PRINTDLGEXW {
        lStructSize: size_of::<PRINTDLGEXW>() as u32,
        hwndOwner: owner,
        Flags: PD_RETURNDC | PD_NOSELECTION | PD_NOCURRENTPAGE | PD_USEDEVMODECOPIESANDCOLLATE,
        nMaxPageRanges: 1,
        lpPageRanges: &mut range,
        nMinPage: 1,
        nMaxPage: 100_000,
        nStartPage: START_PAGE_GENERAL,
        ..Default::default()
    };
    let result = unsafe { PrintDlgExW(&mut info) };
    for memory in [info.hDevMode, info.hDevNames] {
        if !memory.0.is_null() {
            let _ = unsafe { GlobalFree(Some(memory)) };
        }
    }
    let device = (!info.hDC.0.is_null()).then(|| DeviceContext(info.hDC));
    result?;
    if info.dwResultAction != PD_RESULT_PRINT {
        return Ok(None);
    }
    let dc = device.ok_or_else(|| io::Error::other("Windows did not return a printer."))?;
    let range = (info.Flags.contains(PD_PAGENUMS) && info.nPageRanges == 1)
        .then_some(range.nFromPage..=range.nToPage);
    Ok(Some((dc, range)))
}

fn positive(value: i32, action: &str) -> io::Result<()> {
    if value > 0 {
        Ok(())
    } else {
        Err(io::Error::other(format!("{action} failed.")))
    }
}

impl DeviceContext {
    fn print(
        &self,
        document: &Document,
        settings: Settings,
        range: Option<std::ops::RangeInclusive<u32>>,
        output: Option<&Path>,
        cancel: &AtomicBool,
    ) -> io::Result<u32> {
        check_cancel(cancel)?;
        let dc = self.0;
        let caps = |index| unsafe { GetDeviceCaps(Some(dc), index) };
        let x_dpi = caps(LOGPIXELSX);
        let y_dpi = caps(LOGPIXELSY);
        let margin = |dpi| settings.margin_mm as i32 * dpi * 10 / 254;
        let left = margin(x_dpi);
        let top = margin(y_dpi);
        let width = caps(HORZRES) - 2 * left;
        let height = caps(VERTRES) - 2 * top;
        if x_dpi <= 0 || y_dpi <= 0 || width <= 0 || height <= 0 {
            return Err(io::Error::other("The margins exceed the printable page."));
        }
        let font = unsafe {
            CreateFontW(
                -(settings.point_size as i32 * y_dpi / 72),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                DEFAULT_QUALITY,
                u32::from(FIXED_PITCH.0 | FF_MODERN.0),
                w!("Consolas"),
            )
        };
        if font.0.is_null() {
            return Err(io::Error::other("Unable to create the printing font."));
        }
        let previous = unsafe { SelectObject(dc, HGDIOBJ(font.0)) };
        if previous.0.is_null() || previous.0 as isize == -1 {
            let _ = unsafe { DeleteObject(HGDIOBJ(font.0)) };
            return Err(io::Error::other("Unable to select the printing font."));
        }
        let result = (|| {
            let mut metric = TEXTMETRICW::default();
            unsafe { GetTextMetricsW(dc, &mut metric).ok()? };
            let advance = (metric.tmHeight + metric.tmExternalLeading).max(1);
            let rows = height / advance - i32::from(settings.header);
            if rows <= 0 {
                return Err(io::Error::other(
                    "The printer page is too small for the selected font.",
                ));
            }

            let name = crate::win::wide(&document.title);
            let output = output.map(crate::win::wide_path);
            let job = DOCINFOW {
                cbSize: size_of::<DOCINFOW>() as i32,
                lpszDocName: PCWSTR(name.as_ptr()),
                lpszOutput: output
                    .as_ref()
                    .map_or(PCWSTR::null(), |value| PCWSTR(value.as_ptr())),
                ..Default::default()
            };
            positive(unsafe { StartDocW(dc, &job) }, "Start print job")?;
            let result = self
                .pages(
                    document,
                    settings.header,
                    range,
                    left,
                    top,
                    width,
                    advance,
                    rows,
                    cancel,
                )
                .and_then(|pages| {
                    check_cancel(cancel)?;
                    Ok(pages)
                });
            match result {
                Ok(pages) => {
                    positive(unsafe { EndDoc(dc) }, "Finish print job")?;
                    Ok(pages)
                }
                Err(error) => {
                    unsafe {
                        AbortDoc(dc);
                    }
                    Err(error)
                }
            }
        })();
        unsafe {
            SelectObject(dc, previous);
            let _ = DeleteObject(HGDIOBJ(font.0));
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn pages(
        &self,
        document: &Document,
        header: bool,
        range: Option<std::ops::RangeInclusive<u32>>,
        left: i32,
        top: i32,
        width: i32,
        advance: i32,
        rows: i32,
        cancel: &AtomicBool,
    ) -> io::Result<u32> {
        let dc = self.0;
        let range = range.unwrap_or(1..=u32::MAX);
        let mut page = 1u32;
        let mut row = 0;
        let mut printed = 0;
        let mut line = Vec::new();
        let fits = |text: &[u16]| -> io::Result<usize> {
            let mut fit = 0;
            let mut measured = SIZE::default();
            unsafe {
                GetTextExtentExPointW(
                    dc,
                    PCWSTR(text.as_ptr()),
                    text.len() as i32,
                    width,
                    Some(&mut fit),
                    None,
                    &mut measured,
                )
                .ok()?
            };
            Ok(fit as usize)
        };
        for source in &document.lines {
            line.clear();
            for char in source.chars() {
                if char == '\t' {
                    line.extend([u16::from(b' '); 4]);
                } else if !char.is_control() {
                    line.extend_from_slice(char.encode_utf16(&mut [0u16; 2]));
                }
            }
            let mut tail = line.as_slice();
            loop {
                check_cancel(cancel)?;
                if page > *range.end() {
                    return Ok(printed);
                }
                // Measuring a bounded prefix prevents quadratic scans of very long lines.
                let cap = safe_break(tail, tail.len().min(4096));
                let count = if cap == 0 {
                    0
                } else {
                    safe_break(tail, fits(&tail[..cap])?)
                };
                if range.contains(&page) {
                    if row == 0 {
                        positive(unsafe { StartPage(dc) }, "Start print page")?;
                        printed += 1;
                        if header {
                            let heading: Vec<_> = format!("{page}  {}", document.title)
                                .encode_utf16()
                                .collect();
                            let count = safe_break(&heading, fits(&heading)?);
                            unsafe { TextOutW(dc, left, top, &heading[..count]).ok()? };
                        }
                    }
                    if count > 0 {
                        unsafe {
                            TextOutW(
                                dc,
                                left,
                                top + (row + i32::from(header)) * advance,
                                &tail[..count],
                            )
                            .ok()?
                        };
                    }
                }
                row += 1;
                if row == rows {
                    if range.contains(&page) {
                        positive(unsafe { EndPage(dc) }, "Finish print page")?;
                    }
                    page += 1;
                    row = 0;
                }
                tail = &tail[count..];
                if tail.is_empty() {
                    break;
                }
            }
        }
        if row != 0 && range.contains(&page) {
            positive(unsafe { EndPage(dc) }, "Finish print page")?;
        }
        if printed == 0 {
            return Err(io::Error::other("The selected page range is empty."));
        }
        Ok(printed)
    }
}

fn safe_break(text: &[u16], count: usize) -> usize {
    if text.is_empty() {
        return 0;
    }
    let limit = count.max(1).min(text.len());
    if let Some(&next) = text.get(limit)
        && (0xDC00..=0xDFFF).contains(&next)
    {
        if limit == 1 { 2 } else { limit - 1 }
    } else {
        limit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p3_print_folder_list_keeps_depth_mask_and_selection() {
        let dir = tempfile::tempdir().unwrap();
        let selected = dir.path().join("ñ folder");
        std::fs::create_dir_all(selected.join("child/deeper")).unwrap();
        for path in [
            "ñ folder/yes.txt",
            "ñ folder/no.tmp",
            "ñ folder/child/deeper/too-far.txt",
            "unselected.txt",
        ] {
            std::fs::write(dir.path().join(path), b"data").unwrap();
        }
        let list = FolderList {
            path: dir.path().into(),
            selected: vec![selected],
            opts: Default::default(),
            mask: "*.txt".into(),
            depth: 1,
            details: false,
            ignore: Arc::default(),
        };
        let text = list
            .collect(&AtomicBool::new(false))
            .unwrap()
            .lines
            .join("\n");
        assert!(text.contains("yes.txt"));
        assert!(
            !text.contains("no.tmp") && !text.contains("too-far") && !text.contains("unselected")
        );
        assert_eq!(
            list.collect(&AtomicBool::new(true)).err().unwrap().kind(),
            io::ErrorKind::Interrupted
        );
        let units: Vec<_> = "A📄B".encode_utf16().collect();
        assert_eq!(safe_break(&units, 2), 1);
    }

    #[test]
    #[ignore = "requires Microsoft Print to PDF in the Windows print spooler"]
    fn p3_live_print_paginates_and_writes_a_pdf() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("printed.pdf");
        let raw = unsafe {
            CreateDCW(
                w!("WINSPOOL"),
                w!("Microsoft Print to PDF"),
                PCWSTR::null(),
                None,
            )
        };
        assert!(!raw.0.is_null());
        let document = Document::new(
            "MCommander print test".into(),
            (1..=155)
                .map(|n| format!("{n}: Unicode — Кириллица"))
                .collect(),
        );
        let pages = DeviceContext(raw)
            .print(
                &document,
                Settings::default(),
                Some(2..=3),
                Some(&output),
                &AtomicBool::new(false),
            )
            .unwrap();
        assert_eq!(pages, 2);
        let pdf = std::fs::read(output).unwrap();
        assert!(pdf.starts_with(b"%PDF-"));
    }
}
