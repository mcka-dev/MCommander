#![allow(non_snake_case)]

// Exports used only by the interface checker.
macro_rules! marker_exports {
    ($($name:ident),+ $(,)?) => {$(
        #[unsafe(no_mangle)]
        pub extern "system" fn $name() {}
    )+};
}

marker_exports!(
    OpenArchiveW,
    ReadHeaderExW,
    ProcessFileW,
    CloseArchive,
);

type Hwnd = *mut core::ffi::c_void;

#[link(name = "user32")]
unsafe extern "system" {
    fn CreateWindowExW(ex: u32, class: *const u16, title: *const u16, style: u32,
        x: i32, y: i32, width: i32, height: i32, parent: Hwnd,
        menu: Hwnd, instance: Hwnd, param: Hwnd) -> Hwnd;
    fn DestroyWindow(window: Hwnd) -> i32;
    fn LoadIconW(instance: Hwnd, name: *const u16) -> Hwnd;
}

static WLX_CLOSED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[unsafe(no_mangle)]
pub unsafe extern "system" fn ListLoadW(parent: Hwnd, path: *const u16, _: i32) -> Hwnd {
    use std::os::windows::ffi::OsStringExt;
    let length = (0..32768).find(|&index| unsafe { *path.add(index) == 0 });
    let Some(length) = length else { return core::ptr::null_mut() };
    let path = std::ffi::OsString::from_wide(unsafe { core::slice::from_raw_parts(path, length) });
    if std::fs::read(path).is_ok_and(|bytes| bytes.starts_with(b"WLX")) {
        let class: Vec<_> = "STATIC\0".encode_utf16().collect();
        let caption: Vec<_> = "WLX fixture\0".encode_utf16().collect();
        let no = core::ptr::null_mut();
        unsafe { CreateWindowExW(0, class.as_ptr(), caption.as_ptr(), 0x50000000, 0, 0, 32, 24, parent, no, no, no) }
    } else {
        core::ptr::null_mut()
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn ListGetDetectString(out: *mut u8, capacity: i32) {
    let filter = b"EXT=\"WLXTEST\"\0";
    if capacity as usize >= filter.len() {
        unsafe { std::ptr::copy_nonoverlapping(filter.as_ptr(), out, filter.len()) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn ListCloseWindow(window: Hwnd) {
    WLX_CLOSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    unsafe { DestroyWindow(window); }
}

#[unsafe(no_mangle)]
pub extern "system" fn FixtureClosed() -> u32 {
    WLX_CLOSED.load(std::sync::atomic::Ordering::Relaxed)
}

type WfxRequest<T> = extern "system" fn(i32, i32, *mut T, *mut T, *mut T, i32) -> i32;
type WfxProgress = extern "system" fn(i32, *mut u8, *mut u8, i32) -> i32;
static WFX_REQUEST: std::sync::OnceLock<WfxRequest<u16>> = std::sync::OnceLock::new();
static WFX_LOG: std::sync::OnceLock<extern "system" fn(i32, i32, *mut u16)> = std::sync::OnceLock::new();
static WFX_NARROW: std::sync::OnceLock<(WfxProgress, WfxRequest<u8>)> = std::sync::OnceLock::new();
static WFX_CREATED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static WFX_SAVED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[repr(C)]
pub struct DefaultParams {
    size: i32,
    version: [u32; 2],
    ini: [u8; 260],
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsSetDefaultParams(params: *const DefaultParams) {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetPrivateProfileStringA(section: *const u8, key: *const u8, default: *const u8,
            result: *mut u8, size: u32, file: *const u8) -> u32;
    }
    let params = unsafe { &*params };
    let Some(end) = params.ini.iter().position(|&b| b == 0) else { return };
    let Some(index) = params.ini[..end].iter().rposition(|&b| b == b'\\') else { return };
    let mut path = params.ini[..=index].to_vec();
    path.extend_from_slice(b"sftpplug.ini\0");
    let mut server = [0; 64];
    let len = unsafe { GetPrivateProfileStringA(b"Server.andrei\0".as_ptr(), b"server\0".as_ptr(),
        b"\0".as_ptr(), server.as_mut_ptr(), server.len() as u32, path.as_ptr()) };
    WFX_SAVED.store(&server[..len as usize] == b"example.invalid", std::sync::atomic::Ordering::Relaxed);
}

#[unsafe(no_mangle)]
pub extern "system" fn FsInit(_: i32, progress: WfxProgress, _: *const (), request: WfxRequest<u8>) -> i32 {
    let _ = WFX_NARROW.set((progress, request));
    0
}

#[unsafe(no_mangle)]
pub extern "system" fn FsInitW(_: i32, _: *const (), log: extern "system" fn(i32, i32, *mut u16), request: WfxRequest<u16>) -> i32 {
    let _ = WFX_REQUEST.set(request);
    let _ = WFX_LOG.set(log);
    0
}

unsafe fn wfx_string(path: *const u16) -> String {
    let length = (0..1024).find(|&index| unsafe { *path.add(index) == 0 }).unwrap_or(1024);
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(path, length) })
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsExtractCustomIconW(path: *const u16, _: i32, icon: *mut Hwnd) -> i32 {
    if unsafe { wfx_string(path) } != "\\Server.andrei" { return 0; }
    // IDI_APPLICATION is shared, just like the profile icons of Secure FTP.
    unsafe { *icon = LoadIconW(core::ptr::null_mut(), 32512 as *const u16); }
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsMkDirW(path: *mut u16) -> i32 {
    if unsafe { wfx_string(path) } != "\\New connection" { return 0; }
    WFX_CREATED.store(true, std::sync::atomic::Ordering::Relaxed);
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsExecuteFileW(_: Hwnd, name: *mut u16, verb: *mut u16) -> i32 {
    if unsafe { wfx_string(verb) } != "open" { return -1; }
    match unsafe { wfx_string(name) }.as_str() {
        "\\file.tmp" => {
            let mut title: Vec<_> = "Quick Connection".encode_utf16().chain([0]).collect();
            let mut label: Vec<_> = "Host".encode_utf16().chain([0]).collect();
            let mut answer = [0; 128];
            let Some(request) = WFX_REQUEST.get() else { return 1; };
            if request(0, 7, title.as_mut_ptr(), label.as_mut_ptr(), answer.as_mut_ptr(), answer.len() as i32) == 0 {
                return 1;
            }
        }
        "\\Server.andrei" => {
            let Some((progress, request)) = WFX_NARROW.get() else { return 1; };
            if progress(0, b"Local\0".as_ptr().cast_mut(), b"temp\0".as_ptr().cast_mut(), 0) != 0 { return 1; }
            let mut answer = [0; 128];
            answer[0] = b'?';
            if request(0, 2, b"SFTP password\0".as_ptr().cast_mut(), b"Password\0".as_ptr().cast_mut(),
                answer.as_mut_ptr(), answer.len() as i32) == 0 || !answer.starts_with(b"fixture.invalid\0") {
                return 1;
            }
        }
        _ => return -1,
    };
    if let Some(log) = WFX_LOG.get() {
        let mut message: Vec<_> = "CONNECT \\cache\0".encode_utf16().collect();
        log(0, 1, message.as_mut_ptr());
    }
    for (index, word) in "\\cache".encode_utf16().chain([0]).enumerate() {
        unsafe { *name.add(index) = word; }
    }
    -2
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsDisconnect(path: *const u8) -> i32 {
    i32::from(unsafe { std::ffi::CStr::from_ptr(path.cast()) }.to_bytes() == b"\\cache")
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsGetFileW(_: *mut u16, local: *mut u16, flags: i32, _: *mut ()) -> i32 {
    if flags != 0 { return 6; }
    if std::fs::write(unsafe { wfx_string(local) }, b"fixture").is_ok() { 0 } else { 4 }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsPutFileW(local: *mut u16, remote: *mut u16, flags: i32) -> i32 {
    if flags != 0 || unsafe { wfx_string(remote) } != "\\New connection\\received.txt" { return 6; }
    if std::fs::read(unsafe { wfx_string(local) }).is_ok_and(|bytes| bytes == b"upload") { 0 } else { 3 }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsGetDefRootName(out: *mut u8, capacity: i32) {
    let name = b"Fixture filesystem\0";
    if capacity >= name.len() as i32 {
        unsafe { std::ptr::copy_nonoverlapping(name.as_ptr(), out, name.len()) };
    }
}

#[repr(C)]
pub struct FindData {
    attrs: u32,
    times_and_sizes: [u32; 10],
    name: [u16; 260],
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsFindFirstW(path: *mut u16, data: *mut FindData) -> *mut usize {
    let root = unsafe { *path.add(1) } == 0;
    let pos = Box::into_raw(Box::new(if root { 0 } else { 100 }));
    unsafe { FsFindNextW(pos, data); }
    pos
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsFindNextW(pos: *mut usize, data: *mut FindData) -> i32 {
    let i = unsafe { *pos };
    let name = match i {
        0..=3 => ["данные.txt", "file.tmp", "secret.txt", "cache"][i],
        4 if WFX_SAVED.load(std::sync::atomic::Ordering::Relaxed) => "Server.andrei",
        4 | 5 if WFX_CREATED.load(std::sync::atomic::Ordering::Relaxed) &&
            i == 4 + usize::from(WFX_SAVED.load(std::sync::atomic::Ordering::Relaxed)) => "New connection",
        100 => "вложенный.txt",
        _ => return 0,
    };
    let row = unsafe { &mut *data };
    row.attrs = if matches!(name, "cache" | "New connection") { 16 } else { 0 };
    row.times_and_sizes[7] = if row.attrs == 0 { 7 } else { 0 };
    for (field, ch) in row.name.iter_mut().zip(name.encode_utf16().chain([0])) { *field = ch; }
    unsafe { *pos += 1; }
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsFindClose(pos: *mut usize) -> i32 {
    unsafe { drop(Box::from_raw(pos)); }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn ContentGetSupportedField(
    index: i32,
    name: *mut u8,
    unit: *mut u8,
    max: i32,
) -> i32 {
    if index != 0 || max < 11 {
        return 0;
    }
    let field = b"Label\0";
    let units = b"short|long\0";
    unsafe {
        std::ptr::copy_nonoverlapping(field.as_ptr(), name, field.len());
        std::ptr::copy_nonoverlapping(units.as_ptr(), unit, units.len());
    }
    11
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn ContentGetValueW(
    path: *const u16,
    index: i32,
    unit: i32,
    out: *mut u16,
    max: i32,
    _: i32,
) -> i32 {
    if index != 0 || !(0..=1).contains(&unit) || max < 16 || unsafe { *path } == 0 {
        return -2;
    }
    let value = if unit == 0 {
        "Образец"
    } else {
        "Пример"
    };
    for (i, code) in value.encode_utf16().chain([0]).enumerate() {
        unsafe { *out.add(i) = code };
    }
    11
}
