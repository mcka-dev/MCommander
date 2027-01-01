use std::{io, sync::OnceLock};
use windows::Win32::{
    Foundation::{E_ACCESSDENIED, E_NOTIMPL, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM},
    System::{
        Com::{IDataObject, StructuredStorage::IStorage},
        LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
        Ole::{DROPEFFECT, IOleInPlaceFrame, IOleInPlaceUIWindow, IOleObject, OLEINPLACEFRAMEINFO},
        SystemServices::{MODIFIERKEYS_FLAGS, RECO_FLAGS},
    },
    UI::{
        Controls::{EM_SETSEL, RichEdit::*},
        Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL},
        Shell::{DefSubclassProc, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};
use windows::core::{BOOL, GUID, Interface, OutRef, Ref, implement, w};

const SUBCLASS: usize = 0x4D435254;

pub(super) fn looks_like_rtf(data: &[u8]) -> bool {
    data.starts_with(b"{\\rtf1")
        && data
            .get(6)
            .is_some_and(|byte| matches!(byte, b' ' | b'\\' | b'\r' | b'\n' | b'{'))
}

pub(super) struct Surface {
    handle: usize,
    area: [i32; 4],
    wrap: Option<bool>,
    visible: bool,
}

impl Surface {
    pub(super) fn open(parent: HWND, data: &[u8]) -> io::Result<Self> {
        static MODULE: OnceLock<bool> = OnceLock::new();
        if !*MODULE.get_or_init(|| unsafe {
            LoadLibraryExW(w!("Msftedit.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).is_ok()
        }) {
            return Err(io::Error::other("Windows Rich Edit is unavailable."));
        }
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                MSFTEDIT_CLASS,
                w!(""),
                WS_CHILD
                    | WS_VSCROLL
                    | WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_NOHIDESEL) as u32),
                0,
                0,
                0,
                0,
                Some(parent),
                None,
                None,
                None,
            )
        }
        .map_err(io::Error::other)?;
        let surface = Self {
            handle: window.0 as usize,
            area: [0; 4],
            wrap: None,
            visible: false,
        };
        let callback: IRichEditOleCallback = NoObjects.into();
        if unsafe {
            SendMessageW(
                window,
                EM_SETOLECALLBACK,
                None,
                Some(LPARAM(callback.as_raw() as isize)),
            )
            .0
        } == 0
        {
            return Err(io::Error::other(
                "Could not disable embedded objects in the preview.",
            ));
        }
        if !unsafe {
            SetWindowSubclass(window, Some(child_proc), SUBCLASS, parent.0 as usize).as_bool()
        } {
            return Err(io::Error::last_os_error());
        }
        let mut bytes = data;
        let mut stream = EDITSTREAM {
            dwCookie: (&mut bytes as *mut &[u8]) as usize,
            pfnCallback: Some(read),
            ..Default::default()
        };
        unsafe {
            SendMessageW(
                window,
                EM_EXLIMITTEXT,
                None,
                Some(LPARAM(data.len() as isize)),
            );
            SendMessageW(
                window,
                EM_STREAMIN,
                Some(WPARAM(SF_RTF as usize)),
                Some(LPARAM((&mut stream as *mut EDITSTREAM) as isize)),
            );
        }
        if stream.dwError != 0 {
            return Err(io::Error::other("Could not read the RTF document."));
        }
        Ok(surface)
    }

    fn window(&self) -> HWND {
        HWND(self.handle as _)
    }

    pub(super) fn layout(&mut self, rect: egui::Rect, scale: f32, wrap: bool, show: bool) {
        let [x, y, w, h] = [rect.left(), rect.top(), rect.width(), rect.height()]
            .map(|v| (v * scale).round() as i32);
        let window = self.window();
        if show && w > 0 && h > 0 {
            if self.area != [x, y, w, h] {
                self.area = [x, y, w, h];
                let _ = unsafe {
                    SetWindowPos(window, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE)
                };
            }
            if self.wrap != Some(wrap) {
                self.wrap = Some(wrap);
                unsafe {
                    SendMessageW(
                        window,
                        EM_SETTARGETDEVICE,
                        None,
                        Some(LPARAM(isize::from(!wrap))),
                    );
                }
            }
        }
        let visible = show && w > 0 && h > 0;
        if self.visible != visible {
            self.visible = visible;
            let _ = unsafe { ShowWindow(window, if visible { SW_SHOWNA } else { SW_HIDE }) };
        }
    }

    pub(super) fn copy(&self) {
        unsafe {
            SendMessageW(self.window(), WM_COPY, None, None);
        }
    }

    pub(super) fn select_all(&self) {
        unsafe {
            SendMessageW(self.window(), EM_SETSEL, None, Some(LPARAM(-1)));
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.window()) };
    }
}

unsafe extern "system" fn read(
    cookie: usize,
    buffer: *mut u8,
    capacity: i32,
    written: *mut i32,
) -> u32 {
    let remaining = unsafe { &mut *(cookie as *mut &[u8]) };
    let count = (capacity.max(0) as usize).min(remaining.len());
    if count > 0 {
        unsafe {
            std::ptr::copy_nonoverlapping(remaining.as_ptr(), buffer, count);
        }
        *remaining = &remaining[count..];
    }
    unsafe {
        written.write(count as i32);
    }
    0
}

unsafe extern "system" fn child_proc(
    window: HWND,
    message: u32,
    key: WPARAM,
    flags: LPARAM,
    _: usize,
    parent: usize,
) -> LRESULT {
    let parent = HWND(parent as _);
    if crate::win::lister_menu::handle_message(parent, message, key, flags) {
        return LRESULT(0);
    }
    let control = (unsafe { GetKeyState(VK_CONTROL.0 as i32) } as u16 & 0x8000) != 0;
    let shortcut = if control {
        matches!(key.0, 0x4F | 0x50 | 0x46)
    } else {
        matches!(
            key.0,
            0x1B | 0x31..=0x35 | 0x4E | 0x50 | 0x57 | 0x71 | 0x72 | 0x76
        )
    };
    if shortcut && matches!(message, WM_KEYDOWN | WM_KEYUP) {
        let _ = unsafe { PostMessageW(Some(parent), message, key, flags) };
        return LRESULT(0);
    }
    unsafe { DefSubclassProc(window, message, key, flags) }
}

#[implement(IRichEditOleCallback)]
struct NoObjects;

impl IRichEditOleCallback_Impl for NoObjects_Impl {
    fn GetNewStorage(&self) -> windows::core::Result<IStorage> {
        Err(E_ACCESSDENIED.into())
    }
    fn QueryInsertObject(
        &self,
        _: *mut GUID,
        _: Ref<IStorage>,
        _: i32,
    ) -> windows::core::Result<()> {
        Err(E_ACCESSDENIED.into())
    }
    fn QueryAcceptData(
        &self,
        _: Ref<IDataObject>,
        _: *mut u16,
        _: RECO_FLAGS,
        _: BOOL,
        _: HGLOBAL,
    ) -> windows::core::Result<()> {
        Err(E_ACCESSDENIED.into())
    }
    fn GetInPlaceContext(
        &self,
        _: OutRef<IOleInPlaceFrame>,
        _: OutRef<IOleInPlaceUIWindow>,
        _: *mut OLEINPLACEFRAMEINFO,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn ShowContainerUI(&self, _: BOOL) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn DeleteObject(&self, _: Ref<IOleObject>) -> windows::core::Result<()> {
        Ok(())
    }
    fn ContextSensitiveHelp(&self, _: BOOL) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetClipboardData(
        &self,
        _: *mut CHARRANGE,
        _: u32,
        _: OutRef<IDataObject>,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetDragDropEffect(
        &self,
        _: BOOL,
        _: MODIFIERKEYS_FLAGS,
        _: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetContextMenu(
        &self,
        _: RICH_EDIT_GET_CONTEXT_MENU_SEL_TYPE,
        _: Ref<IOleObject>,
        _: *mut CHARRANGE,
        _: *mut HMENU,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
}

#[test]
fn rich_edit_renders_rtf_text_and_bold_formatting() {
    let parent = crate::plugins::lister::tests::Parent::new();
    let document = br"{\rtf1\ansi first \b bold\b0  last}";
    assert!(looks_like_rtf(document));
    let surface = Surface::open(parent.0, document).unwrap();
    let window = surface.window();
    let mut text = [0u16; 64];
    let len = unsafe { GetWindowTextW(window, &mut text) } as usize;
    assert_eq!(String::from_utf16_lossy(&text[..len]), "first bold last");
    unsafe {
        SendMessageW(window, EM_SETSEL, Some(WPARAM(6)), Some(LPARAM(10)));
    }
    let mut format = CHARFORMAT2W::default();
    format.Base.cbSize = std::mem::size_of::<CHARFORMAT2W>() as u32;
    unsafe {
        SendMessageW(
            window,
            EM_GETCHARFORMAT,
            Some(WPARAM(SCF_SELECTION as usize)),
            Some(LPARAM((&mut format as *mut CHARFORMAT2W) as isize)),
        );
    }
    assert_eq!(format.Base.dwEffects & CFE_BOLD, CFE_BOLD);
}
