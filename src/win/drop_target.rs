//! Receives native Windows file and browser drags on the main window.

use crate::internet_shortcut::InternetShortcut;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::rc::Rc;
use windows::Win32::Foundation::{E_INVALIDARG, HGLOBAL, HWND, POINT, POINTL, S_OK};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, TYMED_HGLOBAL, TYMED_ISTREAM,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{
    CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_NONE,
    IDropTarget, IDropTarget_Impl, OleInitialize, OleUninitialize, RegisterDragDrop,
    ReleaseStgMedium, RevokeDragDrop,
};
use windows::Win32::System::SystemServices::{MK_CONTROL, MK_SHIFT, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_MENU};
use windows::Win32::UI::Shell::{
    CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW, CFSTR_INETURLA, CFSTR_INETURLW, DragQueryFileW,
    FILEDESCRIPTORW, HDROP,
};
use windows::core::{Ref, w};

const MAX_LINK_DATA: usize = 128 * 1024;

pub(crate) enum Payload {
    Files(Vec<PathBuf>),
    Shortcut(InternetShortcut),
}

pub(crate) struct Drop {
    point: POINT,
    pub(crate) payload: Payload,
    pub(crate) modifiers: egui::Modifiers,
}

impl Drop {
    pub(crate) fn position(&self, scale: f32) -> egui::Pos2 {
        position(self.point, scale)
    }
}

enum Offer {
    Files,
    Shortcut(InternetShortcut),
    VirtualShortcut(String),
}

struct Formats {
    moz_url: u16,
    url_w: u16,
    url_a: u16,
    uri_list: u16,
    descriptor: u16,
    contents: u16,
}

impl Formats {
    fn new() -> Self {
        let register = |name| unsafe { RegisterClipboardFormatW(name) as u16 };
        Self {
            moz_url: register(w!("text/x-moz-url")),
            url_w: register(CFSTR_INETURLW),
            url_a: register(CFSTR_INETURLA),
            uri_list: register(w!("text/uri-list")),
            descriptor: register(CFSTR_FILEDESCRIPTORW),
            contents: register(CFSTR_FILECONTENTS),
        }
    }

    fn offer(&self, data: &IDataObject) -> Option<Offer> {
        if unsafe { data.QueryGetData(&format(CF_HDROP.0, -1, TYMED_HGLOBAL.0 as u32)) } == S_OK {
            return Some(Offer::Files);
        }
        let unicode = |id| global_data(data, id).and_then(|medium| medium.read_global(wide_text));
        let direct = unicode(self.moz_url)
            .and_then(|text| {
                let (url, title) = text.split_once('\n').unwrap_or((&text, ""));
                InternetShortcut::new(url, title)
            })
            .or_else(|| InternetShortcut::new(&unicode(self.url_w)?, ""))
            .or_else(|| {
                let medium = global_data(data, self.url_a)?;
                let text = medium.read_global(narrow_text)?;
                InternetShortcut::new(&text, "")
            })
            .or_else(|| {
                let medium = global_data(data, self.uri_list)?;
                let text = medium.read_global(narrow_text)?;
                let mut urls = text
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty() && !line.starts_with('#'));
                let url = urls.next()?;
                if urls.next().is_some() {
                    return None;
                }
                InternetShortcut::new(url, "")
            });
        let name = global_data(data, self.descriptor)
            .and_then(|medium| medium.read_global(shortcut_descriptor));
        if let Some(mut link) = direct {
            if let Some(name) = name {
                link.set_fallback_title(&name);
            }
            return Some(Offer::Shortcut(link));
        }
        if let Some(name) = name
            && unsafe {
                data.QueryGetData(&format(
                    self.contents,
                    0,
                    (TYMED_HGLOBAL.0 | TYMED_ISTREAM.0) as u32,
                ))
            } == S_OK
        {
            return Some(Offer::VirtualShortcut(name));
        }
        InternetShortcut::new(&unicode(CF_UNICODETEXT.0)?, "").map(Offer::Shortcut)
    }

    fn file_contents(&self, data: &IDataObject, title: &str) -> Option<InternetShortcut> {
        let medium = Medium(
            unsafe {
                data.GetData(&format(
                    self.contents,
                    0,
                    (TYMED_HGLOBAL.0 | TYMED_ISTREAM.0) as u32,
                ))
            }
            .ok()?,
        );
        let text = match medium.0.tymed {
            kind if kind == TYMED_HGLOBAL.0 as u32 => medium.read_global(decode_shortcut)?,
            kind if kind == TYMED_ISTREAM.0 as u32 => {
                let stream = unsafe { medium.0.u.pstm.as_ref() }?;
                let mut bytes = Vec::new();
                let mut buffer = [0_u8; 4096];
                loop {
                    let mut read = 0;
                    unsafe {
                        stream
                            .Read(
                                buffer.as_mut_ptr().cast(),
                                buffer.len() as u32,
                                Some(&mut read),
                            )
                            .ok()
                            .ok()?;
                    }
                    if read == 0 {
                        break;
                    }
                    if bytes.len() + read as usize > MAX_LINK_DATA {
                        return None;
                    }
                    bytes.extend_from_slice(buffer.get(..read as usize)?);
                }
                decode_shortcut(&bytes)?
            }
            _ => return None,
        };
        InternetShortcut::from_file(&text, title)
    }
}

struct State {
    enabled: bool,
    link_panels: [egui::Rect; 2],
    scale: f32,
    hover: Option<POINT>,
    offer: Option<Offer>,
    drops: VecDeque<Drop>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            enabled: false,
            link_panels: [egui::Rect::NOTHING; 2],
            scale: 1.0,
            hover: None,
            offer: None,
            drops: VecDeque::new(),
        }
    }
}

pub(crate) struct Receiver {
    hwnd: HWND,
    state: Rc<RefCell<State>>,
    #[cfg(test)]
    target: IDropTarget,
}

impl Receiver {
    pub(crate) fn new(hwnd: HWND, context: egui::Context) -> windows::core::Result<Self> {
        unsafe {
            OleInitialize(None)?;
        }
        let state = Rc::new(RefCell::new(State::default()));
        let target: IDropTarget = NativeTarget {
            hwnd,
            context,
            formats: Formats::new(),
            state: state.clone(),
        }
        .into();
        if let Err(error) = unsafe { RegisterDragDrop(hwnd, &target) } {
            unsafe {
                OleUninitialize();
            }
            return Err(error);
        }
        Ok(Self {
            hwnd,
            state,
            #[cfg(test)]
            target,
        })
    }

    pub(crate) fn update(&self, enabled: bool, link_panels: [egui::Rect; 2], scale: f32) {
        let mut state = self.state.borrow_mut();
        state.enabled = enabled;
        state.link_panels = link_panels;
        state.scale = scale;
    }

    pub(crate) fn position(&self, scale: f32) -> Option<egui::Pos2> {
        let state = self.state.borrow();
        Some(position(
            state
                .drops
                .front()
                .map(|event| event.point)
                .or(state.hover)?,
            scale,
        ))
    }

    pub(crate) fn take(&self) -> Option<Drop> {
        self.state.borrow_mut().drops.pop_front()
    }
}

impl std::ops::Drop for Receiver {
    fn drop(&mut self) {
        unsafe {
            let _ = RevokeDragDrop(self.hwnd);
            OleUninitialize();
        }
    }
}

#[windows_core::implement(IDropTarget)]
struct NativeTarget {
    hwnd: HWND,
    context: egui::Context,
    formats: Formats,
    state: Rc<RefCell<State>>,
}

impl NativeTarget_Impl {
    fn client_point(&self, point: &POINTL) -> Option<POINT> {
        let mut point = POINT {
            x: point.x,
            y: point.y,
        };
        unsafe {
            ScreenToClient(self.hwnd, &mut point)
                .as_bool()
                .then_some(point)
        }
    }

    fn feedback(&self, point: &POINTL, effect: &mut DROPEFFECT) {
        let mut state = self.state.borrow_mut();
        let point = self.client_point(point);
        *effect = effect_at(&state, point, *effect);
        let hover = if *effect != DROPEFFECT_NONE {
            point
        } else {
            None
        };
        if state.hover != hover {
            state.hover = hover;
            drop(state);
            self.context.request_repaint();
        }
    }
}

impl IDropTarget_Impl for NativeTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let effect = unsafe { effect.as_mut() }.ok_or(E_INVALIDARG)?;
        let offer = data.as_ref().and_then(|data| self.formats.offer(data));
        self.state.borrow_mut().offer = offer;
        self.feedback(point, effect);
        Ok(())
    }

    fn DragOver(
        &self,
        _: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let effect = unsafe { effect.as_mut() }.ok_or(E_INVALIDARG)?;
        self.feedback(point, effect);
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        let mut state = self.state.borrow_mut();
        state.offer = None;
        state.hover = None;
        drop(state);
        self.context.request_repaint();
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let effect = unsafe { effect.as_mut() }.ok_or(E_INVALIDARG)?;
        let point = self.client_point(point);
        let mut state = self.state.borrow_mut();
        *effect = effect_at(&state, point, *effect);
        state.hover = None;
        let offer = state.offer.take();
        drop(state);
        if let (Some(point), Some(data), Some(offer), true) =
            (point, data.as_ref(), offer, *effect != DROPEFFECT_NONE)
        {
            let payload = match offer {
                Offer::Files => dropped_files(data).map(Payload::Files),
                Offer::Shortcut(link) => Some(Payload::Shortcut(link)),
                Offer::VirtualShortcut(title) => self
                    .formats
                    .file_contents(data, &title)
                    .map(Payload::Shortcut),
            };
            if let Some(payload) = payload {
                let ctrl = keys.contains(MK_CONTROL);
                let modifiers = egui::Modifiers {
                    ctrl,
                    command: ctrl,
                    shift: keys.contains(MK_SHIFT),
                    alt: unsafe { GetKeyState(VK_MENU.0.into()) < 0 },
                    mac_cmd: false,
                };
                self.state.borrow_mut().drops.push_back(Drop {
                    point,
                    payload,
                    modifiers,
                });
            } else {
                *effect = DROPEFFECT_NONE;
            }
        } else {
            *effect = DROPEFFECT_NONE;
        }
        self.context.request_repaint();
        Ok(())
    }
}

fn effect_at(state: &State, point: Option<POINT>, available: DROPEFFECT) -> DROPEFFECT {
    if !state.enabled || state.drops.len() >= 16 {
        return DROPEFFECT_NONE;
    }
    match (point, state.offer.as_ref()) {
        (Some(_), Some(Offer::Files)) if available.0 & DROPEFFECT_COPY.0 != 0 => DROPEFFECT_COPY,
        (Some(point), Some(Offer::Shortcut(_) | Offer::VirtualShortcut(_)))
            if state
                .link_panels
                .iter()
                .any(|area| area.contains(position(point, state.scale))) =>
        {
            if available.0 & DROPEFFECT_LINK.0 != 0 {
                DROPEFFECT_LINK
            } else if available.0 & DROPEFFECT_COPY.0 != 0 {
                DROPEFFECT_COPY
            } else {
                DROPEFFECT_NONE
            }
        }
        _ => DROPEFFECT_NONE,
    }
}

fn position(point: POINT, scale: f32) -> egui::Pos2 {
    egui::pos2(point.x as f32 / scale, point.y as f32 / scale)
}

fn format(id: u16, index: i32, medium: u32) -> FORMATETC {
    FORMATETC {
        cfFormat: id,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0 as u32,
        lindex: index,
        tymed: medium,
    }
}

struct Medium(STGMEDIUM);

impl Medium {
    fn read_global<T>(&self, read: impl FnOnce(&[u8]) -> Option<T>) -> Option<T> {
        if self.0.tymed != TYMED_HGLOBAL.0 as u32 {
            return None;
        }
        unsafe {
            let handle = self.0.u.hGlobal;
            let size = GlobalSize(handle);
            if size == 0 || size > MAX_LINK_DATA {
                return None;
            }
            let bytes = GlobalLock(handle).cast::<u8>();
            if bytes.is_null() {
                return None;
            }
            let result = read(std::slice::from_raw_parts(bytes, size));
            let _ = GlobalUnlock(handle);
            result
        }
    }
}

impl std::ops::Drop for Medium {
    fn drop(&mut self) {
        unsafe {
            ReleaseStgMedium(&mut self.0);
        }
    }
}

fn global_data(data: &IDataObject, id: u16) -> Option<Medium> {
    if id == 0 {
        return None;
    }
    unsafe {
        data.GetData(&format(id, -1, TYMED_HGLOBAL.0 as u32))
            .ok()
            .map(Medium)
    }
}

fn dropped_files(data: &IDataObject) -> Option<Vec<PathBuf>> {
    let medium = global_data(data, CF_HDROP.0)?;
    if medium.0.tymed != TYMED_HGLOBAL.0 as u32 {
        return None;
    }
    let HGLOBAL(raw) = unsafe { medium.0.u.hGlobal };
    let handle = HDROP(raw);
    let count = unsafe { DragQueryFileW(handle, u32::MAX, None) };
    if count == 0 {
        return None;
    }
    let mut paths = Vec::new();
    for index in 0..count {
        let size = unsafe { DragQueryFileW(handle, index, None) };
        if size == 0 {
            return None;
        }
        let mut path = vec![0_u16; size as usize + 1];
        if unsafe { DragQueryFileW(handle, index, Some(&mut path)) } != size {
            return None;
        }
        paths.push(PathBuf::from(OsString::from_wide(&path[..size as usize])));
    }
    Some(paths)
}

fn wide_text(bytes: &[u8]) -> Option<String> {
    let units: Vec<_> = bytes
        .chunks_exact(2)
        .map(|p| u16::from_le_bytes([p[0], p[1]]))
        .take_while(|&unit| unit != 0)
        .collect();
    String::from_utf16(&units).ok()
}

fn narrow_text(bytes: &[u8]) -> Option<String> {
    let bytes = bytes.split(|&byte| byte == 0).next()?;
    Some(crate::ini::decode_tc_text(
        bytes,
        windows::Win32::Globalization::CP_ACP,
    ))
}

fn decode_shortcut(bytes: &[u8]) -> Option<String> {
    match bytes {
        [0xff, 0xfe, rest @ ..] => wide_text(rest),
        [0xfe, 0xff, ..] => Some(crate::ini::decode_tc_text(
            bytes,
            windows::Win32::Globalization::CP_ACP,
        )),
        _ => narrow_text(bytes),
    }
}

fn shortcut_descriptor(bytes: &[u8]) -> Option<String> {
    let count = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?);
    if count != 1 {
        return None;
    }
    // FILEGROUPDESCRIPTORW starts with a count followed by packed descriptors.
    let bytes = bytes.get(4..4 + size_of::<FILEDESCRIPTORW>())?;
    let descriptor = unsafe { bytes.as_ptr().cast::<FILEDESCRIPTORW>().read_unaligned() };
    let name = descriptor.cFileName;
    let end = name.iter().position(|&unit| unit == 0)?;
    let name = String::from_utf16(&name[..end]).ok()?;
    let (stem, extension) = name.rsplit_once('.')?;
    extension
        .eq_ignore_ascii_case("url")
        .then(|| stem.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::UI::Shell::SHCreateDataObject;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP,
    };

    fn receiver_test(run: impl FnOnce(HWND, &Receiver)) {
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("MCommander drop test"),
                WS_POPUP,
                40,
                50,
                220,
                220,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        let receiver = Receiver::new(window, egui::Context::default()).unwrap();
        receiver.update(
            true,
            [
                egui::Rect::from_min_max(egui::pos2(10.0, 10.0), egui::pos2(75.0, 75.0)),
                egui::Rect::NOTHING,
            ],
            2.0,
        );
        run(window, &receiver);
        drop(receiver);
        unsafe {
            DestroyWindow(window).unwrap();
        }
    }

    fn screen_point(window: HWND, x: i32, y: i32) -> POINTL {
        let mut point = POINT { x, y };
        assert!(unsafe { ClientToScreen(window, &mut point) }.as_bool());
        POINTL {
            x: point.x,
            y: point.y,
        }
    }

    fn empty_data() -> IDataObject {
        unsafe { SHCreateDataObject(None, None, None::<&IDataObject>).unwrap() }
    }

    fn put(data: &IDataObject, id: u16, index: i32, bytes: &[u8]) {
        unsafe {
            let handle = super::super::global_from_bytes(bytes).unwrap();
            let med = STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: windows::Win32::System::Com::STGMEDIUM_0 { hGlobal: handle },
                ..Default::default()
            };
            if let Err(error) = data.SetData(&format(id, index, med.tymed), &med, true) {
                drop(Medium(med));
                panic!("{error}");
            }
        }
    }

    fn put_unicode(data: &IDataObject, id: u16, text: &str) {
        let bytes: Vec<_> = text
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        put(data, id, -1, &bytes);
    }

    fn put_descriptor(data: &IDataObject, id: u16, title: &str) {
        let mut bytes = vec![0_u8; 4 + size_of::<FILEDESCRIPTORW>()];
        bytes[0] = 1;
        let offset = 4 + std::mem::offset_of!(FILEDESCRIPTORW, cFileName);
        let name: Vec<_> = title.encode_utf16().flat_map(u16::to_le_bytes).collect();
        bytes[offset..offset + name.len()].copy_from_slice(&name);
        put(data, id, -1, &bytes);
    }

    #[test]
    fn native_browser_drop_uses_the_link_title_and_accepts_only_the_list() {
        receiver_test(|window, receiver| {
            let data = empty_data();
            let formats = Formats::new();
            let title = "Тест 한글 Ⅳ";
            let text = format!("https://example.test/article?q=1#item\n{title}");
            put_unicode(&data, formats.moz_url, &text);
            let outside = screen_point(window, 155, 30);
            let inside = screen_point(window, 40, 60);
            let keys = MODIFIERKEYS_FLAGS(0);
            let available = DROPEFFECT(DROPEFFECT_LINK.0 | DROPEFFECT_COPY.0);
            let mut effect = available;
            unsafe {
                receiver
                    .target
                    .DragEnter(&data, keys, outside, &mut effect)
                    .unwrap();
                assert_eq!(effect, DROPEFFECT_NONE);
                effect = available;
                receiver.target.DragOver(keys, inside, &mut effect).unwrap();
                assert_eq!(effect, DROPEFFECT_LINK);
                assert_eq!(receiver.position(2.0), Some(egui::pos2(20.0, 30.0)));
                receiver.target.DragLeave().unwrap();
                assert_eq!(receiver.position(2.0), None);
                assert!(receiver.take().is_none());
                effect = DROPEFFECT_COPY;
                receiver
                    .target
                    .DragEnter(&data, keys, inside, &mut effect)
                    .unwrap();
                assert_eq!(effect, DROPEFFECT_COPY);
                receiver
                    .target
                    .Drop(&data, keys, inside, &mut effect)
                    .unwrap();
                assert_eq!(effect, DROPEFFECT_COPY);
            }
            let event = receiver.take().unwrap();
            assert_eq!(event.position(2.0), egui::pos2(20.0, 30.0));
            let Payload::Shortcut(link) = event.payload else {
                panic!("Expected an Internet shortcut")
            };
            let directory = tempfile::tempdir().unwrap();
            let path = link.save(directory.path()).unwrap();
            assert_eq!(path.file_name().unwrap(), format!("{title}.url").as_str());
            assert_eq!(
                std::fs::read_to_string(path).unwrap(),
                "[InternetShortcut]\r\nURL=https://example.test/article?q=1#item\r\n"
            );
        });
    }

    #[test]
    fn native_browser_drop_uses_the_firefox_unicode_url_and_descriptor_title() {
        receiver_test(|window, receiver| {
            let data = empty_data();
            let formats = Formats::new();
            let title = "Заголовок страницы Firefox";
            let url = "https://example.test/firefox";
            put_unicode(&data, formats.url_w, url);
            put_descriptor(&data, formats.descriptor, &format!("{title}.url"));
            let point = screen_point(window, 44, 66);
            let keys = MODIFIERKEYS_FLAGS(0);
            let mut effect = DROPEFFECT_LINK;
            unsafe {
                receiver
                    .target
                    .DragEnter(&data, keys, point, &mut effect)
                    .unwrap();
                assert_eq!(effect, DROPEFFECT_LINK);
                receiver
                    .target
                    .Drop(&data, keys, point, &mut effect)
                    .unwrap();
                assert_eq!(effect, DROPEFFECT_LINK);
            }
            let Payload::Shortcut(link) = receiver.take().unwrap().payload else {
                panic!("Expected an Internet shortcut")
            };
            assert_eq!(link, InternetShortcut::new(url, title).unwrap());
        });
    }

    #[test]
    fn native_browser_drop_reads_a_virtual_shortcut_descriptor() {
        receiver_test(|window, receiver| {
            let data = empty_data();
            let formats = Formats::new();
            put_descriptor(&data, formats.descriptor, "Virtual browser shortcut.url");
            put(
                &data,
                formats.contents,
                0,
                b"[InternetShortcut]\r\nURL=https://example.test/virtual\r\n",
            );
            let point = screen_point(window, 40, 60);
            let keys = MODIFIERKEYS_FLAGS(0);
            let mut effect = DROPEFFECT_LINK;
            unsafe {
                receiver
                    .target
                    .DragEnter(&data, keys, point, &mut effect)
                    .unwrap();
                assert_eq!(effect, DROPEFFECT_LINK);
                receiver
                    .target
                    .Drop(&data, keys, point, &mut effect)
                    .unwrap();
                assert_eq!(effect, DROPEFFECT_LINK);
            }
            let Payload::Shortcut(link) = receiver.take().unwrap().payload else {
                panic!("Expected a virtual Internet shortcut")
            };
            let directory = tempfile::tempdir().unwrap();
            let path = link.save(directory.path()).unwrap();
            assert_eq!(path.file_name().unwrap(), "Virtual browser shortcut.url");
        });
    }

    #[test]
    fn native_browser_drop_still_passes_through_explorer_files() {
        receiver_test(|window, receiver| {
            let directory = tempfile::tempdir().unwrap();
            let source = directory.path().join("Корейский 한글.txt");
            std::fs::write(&source, b"source").unwrap();
            let data = super::super::drag_data(window, std::slice::from_ref(&source)).unwrap();
            let point = screen_point(window, 155, 30);
            let mut effect = DROPEFFECT_COPY;
            unsafe {
                receiver
                    .target
                    .DragEnter(&data, MK_SHIFT, point, &mut effect)
                    .unwrap();
                assert_eq!(effect, DROPEFFECT_COPY);
                receiver
                    .target
                    .Drop(&data, MK_SHIFT, point, &mut effect)
                    .unwrap();
                assert_eq!(effect, DROPEFFECT_COPY);
            }
            let event = receiver.take().unwrap();
            assert!(event.modifiers.shift);
            let Payload::Files(paths) = event.payload else {
                panic!("Expected an Explorer file")
            };
            assert_eq!(paths.len(), 1);
            assert_eq!(
                paths[0].canonicalize().unwrap(),
                source.canonicalize().unwrap()
            );
        });
    }
}
