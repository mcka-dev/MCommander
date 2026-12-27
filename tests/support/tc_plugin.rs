#![allow(non_snake_case)]

type Hwnd = *mut core::ffi::c_void;

#[link(name = "user32")]
unsafe extern "system" {
    fn CreateWindowExW(
        ex: u32,
        class: *const u16,
        title: *const u16,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: Hwnd,
        menu: Hwnd,
        instance: Hwnd,
        param: Hwnd,
    ) -> Hwnd;
    fn DestroyWindow(window: Hwnd) -> i32;
    fn LoadIconW(instance: Hwnd, name: *const u16) -> Hwnd;
    fn SetWindowTextW(window: Hwnd, text: *const u16) -> i32;
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateBitmap(width: i32, height: i32, planes: u32, bits: u32, bytes: *const u8) -> Hwnd;
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn ListGetPreviewBitmapW(
    path: *const u16,
    w: i32,
    h: i32,
    bytes: *const u8,
    len: i32,
) -> Hwnd {
    if len != 8192
        || w != 96
        || h != 96
        || !unsafe { wfx_string(path) }.ends_with("한글.wlxtest")
        || unsafe { *bytes.add(8191) } != 42
    {
        return std::ptr::null_mut();
    }
    unsafe { CreateBitmap(1, 1, 1, 32, [0, 0, 255, 255].as_ptr()) }
}

#[unsafe(no_mangle)]
pub extern "system" fn ListSendCommand(_: Hwnd, op: i32, arg: i32) -> i32 {
    i32::from(!matches!((op, arg), (1 | 3, 0) | (2, 7) | (4, 67)))
}
#[unsafe(no_mangle)]
pub extern "system" fn ListNotificationReceived(_: Hwnd, msg: u32, w: usize, l: isize) -> i32 {
    if msg == 0x111 && w == 23 && l == 42 { 71 } else { 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "system" fn ListSearchTextW(_: Hwnd, query: *const u16, flags: i32) -> i32 {
    i32::from(unsafe { wfx_string(query) } != "слово" || flags != 15)
}
#[unsafe(no_mangle)]
pub extern "system" fn ListSearchDialog(_: Hwnd, next: i32) -> i32 {
    1 - next
}
#[unsafe(no_mangle)]
pub unsafe extern "system" fn ListPrintW(
    _: Hwnd,
    path: *const u16,
    printer: *const u16,
    flags: i32,
    margins: *const i32,
) -> i32 {
    i32::from(
        !unsafe { wfx_string(path) }.ends_with("первый.wlxtest")
            || !printer.is_null()
            || flags != 0
            || unsafe { *margins } != 100,
    )
}

static WLX_CLOSED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[unsafe(no_mangle)]
pub unsafe extern "system" fn ListLoadW(parent: Hwnd, path: *const u16, _: i32) -> Hwnd {
    if !LIST_READY.load(std::sync::atomic::Ordering::Relaxed) {
        return std::ptr::null_mut();
    }
    use std::os::windows::ffi::OsStringExt;
    let length = (0..32768).find(|&index| unsafe { *path.add(index) == 0 });
    let Some(length) = length else {
        return core::ptr::null_mut();
    };
    let path = std::ffi::OsString::from_wide(unsafe { core::slice::from_raw_parts(path, length) });
    if std::fs::read(path).is_ok_and(|bytes| bytes.starts_with(b"WLX")) {
        let class: Vec<_> = "STATIC\0".encode_utf16().collect();
        let caption: Vec<_> = "WLX fixture\0".encode_utf16().collect();
        let no = core::ptr::null_mut();
        unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                caption.as_ptr(),
                0x50000000,
                0,
                0,
                32,
                24,
                parent,
                no,
                no,
                no,
            )
        }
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
pub unsafe extern "system" fn ListLoadNextW(_: Hwnd, view: Hwnd, path: *const u16, _: i32) -> i32 {
    let path = unsafe { wfx_string(path) };
    if std::fs::read(path).is_ok_and(|bytes| bytes == b"WLX NEXT") {
        let text: Vec<_> = "WLX next document\0".encode_utf16().collect();
        return i32::from(unsafe { SetWindowTextW(view, text.as_ptr()) } == 0);
    }
    1
}

#[cfg(not(no_close))]
#[unsafe(no_mangle)]
pub unsafe extern "system" fn ListCloseWindow(window: Hwnd) {
    WLX_CLOSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    unsafe {
        DestroyWindow(window);
    }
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
        fn GetPrivateProfileStringA(
            section: *const u8,
            key: *const u8,
            default: *const u8,
            result: *mut u8,
            size: u32,
            file: *const u8,
        ) -> u32;
    }
    let params = unsafe { &*params };
    let Some(end) = params.ini.iter().position(|&b| b == 0) else {
        return;
    };
    let Some(index) = params.ini[..end].iter().rposition(|&b| b == b'\\') else {
        return;
    };
    let mut path = params.ini[..=index].to_vec();
    path.extend_from_slice(b"sftpplug.ini\0");
    let mut server = [0; 64];
    let len = unsafe {
        GetPrivateProfileStringA(
            b"Server.andrei\0".as_ptr(),
            b"server\0".as_ptr(),
            b"\0".as_ptr(),
            server.as_mut_ptr(),
            server.len() as u32,
            path.as_ptr(),
        )
    };
    WFX_SAVED.store(
        &server[..len as usize] == b"example.invalid",
        std::sync::atomic::Ordering::Relaxed,
    );
}

#[unsafe(no_mangle)]
pub extern "system" fn FsInit(_: i32, progress: WfxProgress, _: *const (), request: WfxRequest<u8>) -> i32 {
    let _ = WFX_NARROW.set((progress, request));
    0
}

#[unsafe(no_mangle)]
pub extern "system" fn FsInitW(
    _: i32,
    _: *const (),
    log: extern "system" fn(i32, i32, *mut u16),
    request: WfxRequest<u16>,
) -> i32 {
    let _ = WFX_REQUEST.set(request);
    let _ = WFX_LOG.set(log);
    0
}

unsafe fn wfx_string(path: *const u16) -> String {
    let length = (0..1024)
        .find(|&index| unsafe { *path.add(index) == 0 })
        .unwrap_or(1024);
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(path, length) })
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsExtractCustomIconW(path: *const u16, _: i32, icon: *mut Hwnd) -> i32 {
    if unsafe { wfx_string(path) } != "\\Server.andrei" {
        return 0;
    }
    // IDI_APPLICATION is shared, just like the profile icons of Secure FTP.
    unsafe {
        *icon = LoadIconW(core::ptr::null_mut(), 32512 as *const u16);
    }
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsMkDirW(path: *mut u16) -> i32 {
    if unsafe { wfx_string(path) } != "\\New connection" {
        return 0;
    }
    WFX_CREATED.store(true, std::sync::atomic::Ordering::Relaxed);
    1
}

#[cfg(not(wfx_narrow_execute))]
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsExecuteFileW(_: Hwnd, name: *mut u16, verb: *mut u16) -> i32 {
    if unsafe { wfx_string(verb) } != "open" {
        return -1;
    }
    match unsafe { wfx_string(name) }.as_str() {
        "\\file.tmp" => {
            let mut title: Vec<_> = "Quick Connection".encode_utf16().chain([0]).collect();
            let mut label: Vec<_> = "Host".encode_utf16().chain([0]).collect();
            let mut answer = [0; 128];
            let Some(request) = WFX_REQUEST.get() else {
                return 1;
            };
            if request(
                0,
                7,
                title.as_mut_ptr(),
                label.as_mut_ptr(),
                answer.as_mut_ptr(),
                answer.len() as i32,
            ) == 0
            {
                return 1;
            }
        }
        "\\Server.andrei" => {
            let Some((progress, request)) = WFX_NARROW.get() else {
                return 1;
            };
            if progress(
                0,
                b"Local\0".as_ptr().cast_mut(),
                b"temp\0".as_ptr().cast_mut(),
                0,
            ) != 0
            {
                return 1;
            }
            let mut answer = [0; 128];
            answer[0] = b'?';
            if request(
                0,
                2,
                b"SFTP password\0".as_ptr().cast_mut(),
                b"Password\0".as_ptr().cast_mut(),
                answer.as_mut_ptr(),
                answer.len() as i32,
            ) == 0
                || !answer.starts_with(b"fixture.invalid\0")
            {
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
        unsafe {
            *name.add(index) = word;
        }
    }
    -2
}

#[cfg(wfx_narrow_execute)]
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsExecuteFile(_: Hwnd, name: *mut u8, verb: *mut u8) -> i32 {
    let name_matches = unsafe { std::ffi::CStr::from_ptr(name.cast()) }.to_bytes() == b"\\file.tmp";
    let verb_matches = unsafe { std::ffi::CStr::from_ptr(verb.cast()) }.to_bytes() == b"open";
    if !name_matches || !verb_matches {
        return 1;
    }
    unsafe { std::ptr::copy_nonoverlapping(b"\\cache\0".as_ptr(), name, 7) };
    -2
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsDisconnect(path: *const u8) -> i32 {
    i32::from(unsafe { std::ffi::CStr::from_ptr(path.cast()) }.to_bytes() == b"\\cache")
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsGetFileW(_: *mut u16, local: *mut u16, flags: i32, _: *mut ()) -> i32 {
    if flags != 0 {
        return 6;
    }
    if std::fs::write(unsafe { wfx_string(local) }, b"fixture").is_ok() {
        0
    } else {
        4
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsPutFileW(local: *mut u16, remote: *mut u16, flags: i32) -> i32 {
    if flags != 0 || unsafe { wfx_string(remote) } != "\\New connection\\received.txt" {
        return 6;
    }
    if std::fs::read(unsafe { wfx_string(local) }).is_ok_and(|bytes| bytes == b"upload") {
        0
    } else {
        3
    }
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
    unsafe {
        next_row(pos, data);
    }
    pos
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsFindNextW(pos: *mut usize, data: *mut FindData) -> i32 {
    unsafe { next_row(pos, data) }
}

unsafe fn next_row(pos: *mut usize, data: *mut FindData) -> i32 {
    let i = unsafe { *pos };
    let name = match i {
        0..=3 => ["данные.txt", "file.tmp", "secret.txt", "cache"][i],
        4 if WFX_SAVED.load(std::sync::atomic::Ordering::Relaxed) => "Server.andrei",
        4 | 5
            if WFX_CREATED.load(std::sync::atomic::Ordering::Relaxed)
                && i == 4 + usize::from(WFX_SAVED.load(std::sync::atomic::Ordering::Relaxed)) =>
        {
            "New connection"
        }
        100 => "вложенный.txt",
        _ => return 0,
    };
    let row = unsafe { &mut *data };
    row.attrs = if matches!(name, "cache" | "New connection") {
        16
    } else {
        0
    };
    row.times_and_sizes[7] = if row.attrs == 0 { 7 } else { 0 };
    for (field, ch) in row.name.iter_mut().zip(name.encode_utf16().chain([0])) {
        *field = ch;
    }
    unsafe {
        *pos += 1;
    }
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsFindClose(pos: *mut usize) -> i32 {
    unsafe {
        drop(Box::from_raw(pos));
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn ContentGetSupportedField(
    index: i32,
    name: *mut u8,
    unit: *mut u8,
    max: i32,
) -> i32 {
    if max >= 11 && matches!(index, 1 | 2 | 10000) {
        let (s, k): (&[u8], i32) = match index {
            1 => (b"Direct\0", 11),
            2 => (b"Full\0", 12),
            _ => (b"Lines\0", 100),
        };
        unsafe {
            std::ptr::copy_nonoverlapping(s.as_ptr(), name, s.len());
        }
        return k;
    }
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

static WDX_EVENTS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
#[unsafe(no_mangle)]
pub extern "system" fn FixtureEvents() -> u32 {
    WDX_EVENTS.load(std::sync::atomic::Ordering::Relaxed)
}
#[unsafe(no_mangle)]
pub extern "system" fn ContentGetSupportedFieldFlags(i: i32) -> i32 {
    match i {
        -1 => 113,
        0 => 17,
        1 => 96,
        _ => 0,
    }
}
#[unsafe(no_mangle)]
pub extern "system" fn ContentGetDefaultSortOrder(i: i32) -> i32 {
    if i == 0 { -1 } else { 1 }
}
#[unsafe(no_mangle)]
pub unsafe extern "system" fn ContentGetSupportedOperators(i: i32, out: *mut u8, len: i32) -> i32 {
    if i != 1 || len < 10 {
        return 0;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(b"is begins\0".as_ptr(), out, 10);
    }
    2
}
#[unsafe(no_mangle)]
pub unsafe extern "system" fn ContentFindValueW(
    _: *const u16,
    i: i32,
    u: i32,
    op: i32,
    k: i32,
    _: i32,
    data: *const *const u16,
) -> i32 {
    if (i, u, op, k) == (1, 0, 1, 11) && unsafe { wfx_string(*data.add(1)) } == "한글" {
        1
    } else {
        -8
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "system" fn ContentSendStateInformationW(state: i32, _: *const u16) {
    WDX_EVENTS.fetch_or(state as u32, std::sync::atomic::Ordering::Relaxed);
}
#[unsafe(no_mangle)]
pub unsafe extern "system" fn ContentEditValue(
    _: Hwnd,
    i: i32,
    u: i32,
    k: i32,
    data: *mut u16,
    len: i32,
    init: i32,
    _: *const u8,
) -> i32 {
    if (i, u, k, len, init) != (0, 1, 11, 8192, 1) || unsafe { wfx_string(data) } != "test" {
        return -6;
    }
    unsafe {
        *data = 0x44f;
        *data.add(1) = 0;
    }
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "system" fn ContentSetValueW(
    path: *const u16,
    i: i32,
    u: i32,
    k: i32,
    data: *const u16,
    flags: i32,
) -> i32 {
    if path.is_null() && i == -1 {
        WDX_EVENTS.fetch_or(8, std::sync::atomic::Ordering::Relaxed);
        return 0;
    }
    if (i, u, k, flags) == (0, 1, 11, 3) && unsafe { wfx_string(data) } == "я" {
        0
    } else {
        -2
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "system" fn ContentCompareFilesW(
    progress: extern "system" fn(i32) -> i32,
    i: i32,
    _: *const u16,
    _: *const u16,
    info: *const u64,
) -> i32 {
    if progress(5) != 0 {
        return -2;
    }
    if i == 10000 && unsafe { *info == 3 && *info.add(1) == 4 } {
        2
    } else {
        -3
    }
}
static WDX_INITIALIZED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static WDX_UNLOADS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[unsafe(no_mangle)]
pub unsafe extern "system" fn ContentSetDefaultParams(params: *const DefaultParams) {
    let data = unsafe { &*params };
    let len = data.ini.iter().position(|&b| b == 0).unwrap();
    WDX_INITIALIZED.store(
        data.ini[..len].ends_with(b"wdx.ini"),
        std::sync::atomic::Ordering::Relaxed,
    );
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn ContentGetDetectString(out: *mut u8, max: i32) {
    let expression = b"EXT!=\"WDXSKIP\"\0";
    if max as usize >= expression.len() {
        unsafe { std::ptr::copy_nonoverlapping(expression.as_ptr(), out, expression.len()) };
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn ContentPluginUnloading() {
    WDX_UNLOADS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[unsafe(no_mangle)]
pub extern "system" fn FixtureWdxUnloads() -> u32 {
    WDX_UNLOADS.load(std::sync::atomic::Ordering::Relaxed)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn ContentGetValueW(
    path: *const u16,
    index: i32,
    unit: i32,
    out: *mut u16,
    max: i32,
    flags: i32,
) -> i32 {
    if index == 0 && unsafe { wfx_string(path) }.ends_with("demand.txt") {
        let text = if flags & 1 != 0 { "Load this value" } else { "Calculated value" };
        for (i, c) in text.encode_utf16().chain([0]).enumerate() {
            unsafe { *out.add(i) = c; }
        }
        return if flags & 1 != 0 { -4 } else { 11 };
    }
    if unsafe { wfx_string(path) }.ends_with("stop.txt") {
        WDX_STOP.store(1, std::sync::atomic::Ordering::Release);
        for _ in 0..500 {
            if FixtureStopState() == 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    if index == 2 {
        let s = match unit {
            0 => "hel",
            6 => "lo",
            -1 => {
                WDX_EVENTS.fetch_or(16, std::sync::atomic::Ordering::Relaxed);
                return -3;
            }
            _ => return -3,
        };
        for (i, c) in s.encode_utf16().chain([0]).enumerate() {
            unsafe {
                *out.add(i) = c;
            }
        }
        return 12;
    }
    if index != 0
        || !(0..=1).contains(&unit)
        || max < 16
        || unsafe { *path } == 0
        || !WDX_INITIALIZED.load(std::sync::atomic::Ordering::Relaxed)
    {
        return -2;
    }
    let value = if unsafe { wfx_string(path) }.ends_with("sort-low.txt") {
        "A"
    } else if unit == 0 {
        "Образец"
    } else {
        "Пример"
    };
    for (i, code) in value.encode_utf16().chain([0]).enumerate() {
        unsafe { *out.add(i) = code };
    }
    11
}

#[repr(C)]
pub struct WcxOpen {
    name: *mut u16,
    mode: i32,
    result: i32,
    annotation: *mut u16,
    annotation_limit: i32,
    annotation_size: i32,
    annotation_state: i32,
}

#[repr(C)]
pub struct WcxHeader {
    archive: [u16; 1024],
    file: [u16; 1024],
    attributes_and_sizes: [u32; 11],
    comment: *mut u16,
    rest: [u8; 1036],
}

pub struct WcxCursor {
    items: Vec<String>,
    position: usize,
    pending: Vec<String>,
    tar: Option<String>,
    #[cfg(wcx_volumes)]
    next_volume: Option<VolumeCallback>,
    #[cfg(wcx_volumes)]
    split: Option<String>,
}

#[cfg(wcx_volumes)]
type VolumeCallback = extern "system" fn(*mut u16, i32) -> i32;

#[cfg(wcx_volumes)]
static PACK_VOLUME: std::sync::OnceLock<VolumeCallback> = std::sync::OnceLock::new();

#[cfg(wcx_volumes)]
fn volume_path(callback: VolumeCallback, name: &str) -> Option<String> {
    let mut buffer = [0u16; 260];
    for (out, unit) in buffer.iter_mut().zip(name.encode_utf16()) {
        *out = unit;
    }
    (callback(buffer.as_mut_ptr(), 0) == 1 && callback(buffer.as_mut_ptr(), 1) == 1)
        .then(|| unsafe { wfx_string(buffer.as_ptr()) })
}

#[cfg(wcx_volumes)]
fn write_volumes(path: &std::path::Path, inputs: &std::path::Path, files: &[String]) -> i32 {
    use std::{fs, time::{Duration, Instant}};
    let Some((first, rest)) = files.split_first() else { return 15 };
    if rest.is_empty() { return 15; }
    let base = path.file_name().unwrap().to_string_lossy();
    let contains = |wanted: &str| files.iter().any(|name| {
        std::path::Path::new(name).file_name().is_some_and(|name| name == wanted)
    });
    let first_path = path.with_file_name(format!("{base}.001"));
    if fs::write(&first_path, first).is_err() { return 19; }
    let staging = path.parent().unwrap().parent().unwrap();
    if contains("wait.txt") {
        if fs::write(staging.join("fixture-ready"), b"").is_err() { return 19; }
        let start = Instant::now();
        while !staging.join("fixture-continue").exists() {
            if WCX_PROGRESS.get().unwrap()(std::ptr::null_mut(), 1) == 0 { return 21; }
            if start.elapsed() > Duration::from_secs(8) { return 19; }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let next_name = if contains("gap.txt") {
        format!("{base}.003")
    } else if contains("redirect.txt") {
        format!("..\\{base}.002")
    } else {
        format!("{base}.001")
    };
    let Some(next) = PACK_VOLUME.get().and_then(|callback| volume_path(*callback, &next_name)) else { return 19 };
    if contains("write-error.txt") && fs::create_dir(&next).is_err() {
        return 19;
    }
    if contains("write-error.txt") && fs::remove_file(inputs.join(first)).is_err() {
        return 15;
    }
    if fs::write(next, rest.join("\n")).is_err() { return 19; }
    0
}

#[cfg(wcx_sfx)]
const SFX_STUB: &[u8] = include_bytes!(env!("MCOMMANDER_WCX_TEST_SFX_STUB"));

#[cfg(wcx_sfx)]
fn write_sfx(path: &std::path::Path, inputs: &std::path::Path, files: &[String]) -> i32 {
    use std::{fs, io::Write, path::Path, time::{Duration, Instant}};
    let contains = |wanted: &str| files.iter().any(|name| {
        Path::new(name).file_name().is_some_and(|name| name == wanted)
    });
    if contains("plain.txt") {
        return if fs::write(path, files.join("\n")).is_ok() { 0 } else { 19 };
    }

    // The fixture uses a real PE followed by the synthetic WCX file list.
    if fs::write(path, SFX_STUB).is_err() { return 19; }

    if contains("wait.txt") {
        let stage = path.parent().unwrap();
        let ready = stage.join("fixture-ready");
        let resume = stage.join("fixture-continue");
        if fs::write(&ready, b"").is_err() { return 19; }
        let start = Instant::now();
        while !resume.exists() {
            if WCX_PROGRESS.get().unwrap()(std::ptr::null_mut(), 1) == 0 { return 21; }
            if start.elapsed() > Duration::from_secs(8) { return 19; }
            std::thread::sleep(Duration::from_millis(5));
        }
        if fs::remove_file(ready).and_then(|_| fs::remove_file(resume)).is_err() {
            return 19;
        }
    }
    let mut output = match fs::OpenOptions::new().append(true).open(path) {
        Ok(file) => file,
        Err(_) => return 19,
    };
    if let Some(name) = files.iter().find(|name| {
        Path::new(name).file_name().is_some_and(|name| name == "write-error.txt")
    }) {
        if fs::remove_file(inputs.join(name)).is_err() { return 15; }
        drop(output);
        // The plugin cannot finish writing its already incomplete output.
        use std::os::windows::fs::OpenOptionsExt;
        let Ok(_lock) = fs::OpenOptions::new().read(true).share_mode(1).open(path) else { return 15 };
        return if fs::OpenOptions::new().append(true).open(path).is_err() { 19 } else { 15 };
    }
    if output.write_all(files.join("\n").as_bytes()).is_ok() { 0 } else { 19 }
}

fn read_wcx_list(path: &str) -> std::io::Result<String> {
    #[cfg(wcx_sfx)]
    if path.ends_with(".exe") {
        let bytes = std::fs::read(path)?;
        return String::from_utf8(if let Some(contents) = bytes.strip_prefix(SFX_STUB) {
            contents.to_vec()
        } else {
            bytes
        }).map_err(std::io::Error::other);
    }
    std::fs::read_to_string(path)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn OpenArchiveW(data: *mut WcxOpen) -> *mut WcxCursor {
    let data = unsafe { &mut *data };
    let path = unsafe { wfx_string(data.name) };
    if cfg!(extended) && path.ends_with(".tar.mcd") && std::path::Path::new(&path).is_file() {
        return Box::into_raw(Box::new(WcxCursor {
            items: vec!["archive.tar".into()],
            position: 0,
            pending: Vec::new(),
            tar: Some(path),
            #[cfg(wcx_volumes)]
            next_volume: None,
            #[cfg(wcx_volumes)]
            split: None,
        }));
    }
    match read_wcx_list(&path) {
        Ok(text) => Box::into_raw(Box::new(WcxCursor {
            items: text.lines().map(str::to_owned).collect(),
            position: 0,
            pending: Vec::new(),
            tar: None,
            #[cfg(wcx_volumes)]
            next_volume: None,
            #[cfg(wcx_volumes)]
            split: if path.ends_with(".seg") {
                Some("данные.vol2".into())
            } else if path.ends_with(".mvol.001") || path.ends_with(".7z.001") {
                Some(std::path::Path::new(&path).with_extension("002").file_name().unwrap().to_string_lossy().into_owned())
            } else { None },
        })),
        Err(_) => {
            data.result = 15;
            std::ptr::null_mut()
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn ReadHeaderExW(handle: *mut WcxCursor, header: *mut WcxHeader) -> i32 {
    let cursor = unsafe { &mut *handle };
    #[cfg(wcx_volumes)]
    if cursor.position == cursor.items.len() && let Some(next) = cursor.split.take() {
        let Some(text) = cursor.next_volume.and_then(|callback| volume_path(callback, &next))
            .and_then(|path| std::fs::read_to_string(path).ok()) else {
            return 18;
        };
        cursor.items.extend(text.lines().map(str::to_owned));
    }
    let Some(name) = cursor.items.get(cursor.position) else {
        return 10;
    };
    let header = unsafe { &mut *header };
    for (out, word) in header.file.iter_mut().zip(name.encode_utf16().chain([0])) {
        *out = word;
    }
    let folder = name.ends_with('\\');
    header.attributes_and_sizes[3] = if let Some(tar) = &cursor.tar {
        std::fs::metadata(tar).unwrap().len() as u32
    } else if folder {
        0
    } else {
        6
    };
    header.attributes_and_sizes[10] = if folder { 0x10 } else { 0 };
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn ProcessFileW(
    handle: *mut WcxCursor,
    mode: i32,
    _: *mut u16,
    dest: *mut u16,
) -> i32 {
    let cursor = unsafe { &mut *handle };
    if mode == 2 {
        let dest = unsafe { wfx_string(dest) };
        if let Some(tar) = &cursor.tar {
            if std::fs::copy(tar, dest).is_err() {
                return 19;
            }
        } else if cursor
            .items
            .get(cursor.position)
            .is_some_and(|name| name.ends_with("deferred.txt"))
        {
            cursor.pending.push(dest);
        } else {
            let corrupt = cursor.items[cursor.position] == "keep.txt"
                && cursor.items.iter().any(|s| s == "corrupt-other.txt");
            if std::fs::write(dest, if corrupt { b"broken" } else { b"sample" }).is_err() {
                return 19;
            }
        }
    }
    cursor.position += 1;
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CloseArchive(handle: *mut WcxCursor) -> i32 {
    let cursor = unsafe { Box::from_raw(handle) };
    for dest in &cursor.pending {
        if std::fs::write(dest, b"sample").is_err() {
            return 19;
        }
    }
    0
}

#[unsafe(no_mangle)]
pub extern "system" fn GetPackerCaps() -> i32 {
    if cfg!(wcx_volumes) { 1023 & !256 } else if cfg!(extended) { 1023 } else { 1 | 4 }
}

static WCX_PROGRESS: std::sync::OnceLock<extern "system" fn(*mut u16, i32) -> i32> =
    std::sync::OnceLock::new();

#[unsafe(no_mangle)]
pub extern "system" fn SetProcessDataProcW(handle: Hwnd, progress: extern "system" fn(*mut u16, i32) -> i32) {
    if handle as isize == -1 {
        let _ = WCX_PROGRESS.set(progress);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn PackFilesW(
    archive: *mut u16,
    sub: *mut u16,
    base: *mut u16,
    files: *mut u16,
    flags: i32,
) -> i32 {
    if !(flags == 2 || cfg!(extended) && flags == 6) || !sub.is_null() || WCX_PROGRESS.get().is_none() {
        return 24;
    }
    let base = unsafe { wfx_string(base) };
    if !base.ends_with('\\') {
        return 15;
    }
    let mut list = Vec::new();
    let mut offset = 0;
    for _ in 0..1024 {
        if unsafe { *files.add(offset) } == 0 {
            break;
        }
        let member = unsafe { wfx_string(files.add(offset)) };
        offset += member.encode_utf16().count() + 1;
        if !std::path::Path::new(&base).join(&member).exists() {
            return 15;
        }
        list.push(member);
    }
    if list.is_empty() {
        return 15;
    }
    let path = unsafe { wfx_string(archive) };
    #[cfg(wcx_sfx)]
    if path.ends_with(".exe") {
        return write_sfx(std::path::Path::new(&path), std::path::Path::new(&base), &list);
    }
    #[cfg(wcx_volumes)]
    if path.ends_with(".seg") {
        let _ = PACK_VOLUME.get().copied().and_then(|callback| volume_path(callback, "данные.vol2"));
    }
    #[cfg(wcx_volumes)]
    if path.ends_with(".mvol") || path.ends_with(".7z") {
        return write_volumes(std::path::Path::new(&path), std::path::Path::new(&base), &list);
    }
    if cfg!(extended)
        && let Ok(old) = std::fs::read_to_string(&path)
    {
        for line in old.lines() {
            if !list.iter().any(|entry| entry == line) {
                list.push(line.to_owned());
            }
        }
    }
    #[cfg(wcx_volumes)]
    if path.ends_with(".plugin_zip") {
        let output = std::path::Path::new(&path).with_extension("zip");
        if list.iter().any(|name| name == "extra.txt")
            && std::fs::write(output.with_extension("z01"), b"additional volume").is_err()
        {
            return 19;
        }
        return if std::fs::write(output, list.join("\n")).is_ok() { 0 } else { 19 };
    }
    if std::fs::write(path, list.join("\n")).is_ok() {
        0
    } else {
        19
    }
}

static WDX_STOP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[unsafe(no_mangle)]
pub extern "system" fn FixtureStopState() -> isize {
    WDX_STOP.load(std::sync::atomic::Ordering::Acquire) as isize
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn ContentStopGetValueW(p: *const u16) {
    if unsafe { wfx_string(p) }.ends_with("stop.txt") {
        WDX_STOP.store(2, std::sync::atomic::Ordering::Release);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn ListSetDefaultParams(p: *const DefaultParams) {
    let p = unsafe { &*p };
    LIST_READY.store(
        p.version == [13, 2] && p.ini[0] != 0,
        std::sync::atomic::Ordering::Relaxed,
    );
}
static LIST_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(extended)]
mod extended {
    use std::sync::atomic::{AtomicU32, Ordering};
    static EVENTS: AtomicU32 = AtomicU32::new(0);
    #[unsafe(no_mangle)]
    pub extern "system" fn FixtureCallbacks() -> isize {
        EVENTS.load(Ordering::Relaxed) as isize
    }
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn PackSetDefaultParams(p: *const DefaultParams) {
        let p = unsafe { &*p };
        if p.version == [21, 2] && p.ini[0] != 0 {
            EVENTS.fetch_or(1, Ordering::Relaxed);
        }
    }
    #[unsafe(no_mangle)]
    pub extern "system" fn PkSetCryptCallbackW(
        cb: extern "system" fn(i32, i32, *const u16, *mut u16, i32) -> i32,
        id: i32,
        flags: i32,
    ) {
        if flags == 0 && id > 0 && cb(id, 0, std::ptr::null(), std::ptr::null_mut(), 0) == 16 {
            EVENTS.fetch_or(2, Ordering::Relaxed);
        }
    }
    #[unsafe(no_mangle)]
    pub extern "system" fn SetChangeVolProcW(handle: Hwnd, cb: extern "system" fn(*mut u16, i32) -> i32) {
        if cb(std::ptr::null_mut(), 1) == 1 {
            EVENTS.fetch_or(4, Ordering::Relaxed);
        }
        #[cfg(wcx_volumes)]
        if handle as isize == -1 {
            let _ = PACK_VOLUME.set(cb);
        } else {
            unsafe { (*handle.cast::<WcxCursor>()).next_volume = Some(cb) };
        }
        #[cfg(not(wcx_volumes))]
        let _ = handle;
    }
    #[unsafe(no_mangle)]
    pub extern "system" fn FsSetCryptCallbackW(
        cb: extern "system" fn(i32, i32, i32, *const u16, *mut u16, i32) -> i32,
        id: i32,
        flags: i32,
    ) {
        if flags == 0 && id > 0 && cb(0, id, 0, std::ptr::null(), std::ptr::null_mut(), 0) == 6 {
            EVENTS.fetch_or(8, Ordering::Relaxed);
        }
    }
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn FsStatusInfoW(dir: *const u16, phase: i32, op: i32) {
        if op == 6 && (0..=1).contains(&phase) && unsafe { wfx_string(dir) } == "\\" {
            EVENTS.fetch_or(16 << phase, Ordering::Relaxed);
        }
    }
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn FsRenMovFileW(
        from: *const u16,
        to: *const u16,
        moving: i32,
        overwrite: i32,
        info: *const u32,
    ) -> i32 {
        if unsafe { wfx_string(from) } == "\\данные.txt"
            && unsafe { wfx_string(to) } == "\\新.txt"
            && moving == 1
            && overwrite == 0
            && unsafe { *info } == 7
        {
            0
        } else {
            6
        }
    }
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn FsDisconnectW(name: *const u16) -> i32 {
        i32::from(unsafe { wfx_string(name) } == "\\сервер")
    }
    #[unsafe(no_mangle)]
    pub extern "system" fn FsContentPluginUnloading() {
        EVENTS.fetch_or(64, Ordering::Relaxed);
    }
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn FsContentStopGetValueW(name: *const u16) {
        if unsafe { wfx_string(name) } == "\\slow" {
            EVENTS.fetch_or(128, Ordering::Relaxed);
        }
    }
    use super::*;
    #[unsafe(no_mangle)]
    pub extern "system" fn GetBackgroundFlags() -> i32 {
        7
    }
    #[unsafe(no_mangle)]
    pub extern "system" fn ConfigurePacker(_: Hwnd, _: Hwnd) {}
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn CanYouHandleThisFileW(path: *const u16) -> i32 {
        let path = unsafe { wfx_string(path) };
        i32::from(path.ends_with(".unknown") || cfg!(wcx_sfx) && path.ends_with(".exe"))
    }
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn DeleteFilesW(path: *const u16, files: *const u16) -> i32 {
        let path = unsafe { wfx_string(path) };
        let name = unsafe { wfx_string(files) };
        if unsafe { *files.add(name.encode_utf16().count() + 1) } != 0 {
            return 15;
        }
        let old = std::fs::read_to_string(&path).unwrap();
        let new = old.lines().filter(|s| *s != name).collect::<Vec<_>>().join("\n");
        if std::fs::write(path, new).is_ok() { 0 } else { 19 }
    }
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn StartMemPackW(options: i32, name: *const u16) -> usize {
        usize::from(options == 1 && unsafe { wfx_string(name) }.ends_with(".tar"))
    }
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn PackToMem(
        handle: usize,
        input: *mut u8,
        len: i32,
        taken: *mut i32,
        out: *mut u8,
        _: i32,
        written: *mut i32,
        seek: *mut i32,
    ) -> i32 {
        if handle != 1 {
            return 15;
        }
        if len == 0 {
            return 1;
        }
        unsafe {
            *taken = len.min(317);
            *written = *taken;
            *seek = 0;
            std::ptr::copy_nonoverlapping(input, out, *taken as usize);
        }
        0
    }
    #[unsafe(no_mangle)]
    pub extern "system" fn DoneMemPack(handle: usize) -> i32 {
        if handle == 1 { 0 } else { 15 }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn FsGetBackgroundFlags() -> i32 {
        7
    }
    #[unsafe(no_mangle)]
    pub extern "system" fn FsLinksToLocalFiles() -> i32 {
        1
    }
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn FsGetLocalNameW(path: *mut u16, n: i32) -> i32 {
        if unsafe { wfx_string(path) } != "\\mapped" {
            return 0;
        }
        let name = std::env::current_exe().unwrap();
        let name: Vec<_> = name.to_string_lossy().encode_utf16().chain([0]).collect();
        if name.len() > n as usize {
            return 0;
        }
        unsafe { std::ptr::copy_nonoverlapping(name.as_ptr(), path, name.len()) };
        1
    }
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn FsGetPreviewBitmapW(_: *mut u16, w: i32, h: i32, out: *mut Hwnd) -> i32 {
        if w != h || w != 32 {
            return 0;
        }
        unsafe { *out = CreateBitmap(2, 2, 1, 32, [255; 16].as_ptr()) };
        257
    }
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn FsContentGetSupportedField(
        i: i32,
        name: *mut u8,
        _: *mut u8,
        _: i32,
    ) -> i32 {
        if i != 0 {
            return 0;
        }
        unsafe { std::ptr::copy_nonoverlapping(b"Info\0".as_ptr(), name, 5) };
        11
    }
    #[unsafe(no_mangle)]
    pub extern "system" fn FsContentGetDefaultSortOrder(_: i32) -> i32 {
        -1
    }
    #[unsafe(no_mangle)]
    pub extern "system" fn FsContentGetSupportedFieldFlags(_: i32) -> i32 {
        1
    }
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn FsContentGetDefaultViewW(
        fields: *mut u16,
        titles: *mut u16,
        widths: *mut u16,
        options: *mut u16,
        _: i32,
    ) -> i32 {
        for (out, text) in [
            (fields, "[=<fs>.Info]"),
            (titles, "Details"),
            (widths, "40,12,24"),
            (options, "-1|1"),
        ] {
            for (i, c) in text.encode_utf16().chain([0]).enumerate() {
                unsafe {
                    *out.add(i) = c;
                }
            }
        }
        1
    }
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn FsContentGetValueW(
        p: *mut u16,
        i: i32,
        u: i32,
        out: *mut u16,
        len: i32,
        _: i32,
    ) -> i32 {
        if unsafe { wfx_string(p) } == "\\slow" {
            return 0;
        }
        if i != 0 || u != 0 || len < 16 || unsafe { wfx_string(p) } != "\\данные.txt" {
            return -2;
        }
        for (i, c) in "Пример".encode_utf16().chain([0]).enumerate() {
            unsafe {
                *out.add(i) = c;
            }
        }
        11
    }
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn FsContentSetValueW(
        p: *mut u16,
        i: i32,
        u: i32,
        t: i32,
        value: *mut u16,
        flags: i32,
    ) -> i32 {
        if p.is_null() {
            return 0;
        }
        if i == 0 && u == 0 && t == 11 && flags == 3 && unsafe { wfx_string(value) } == "Образец" {
            0
        } else {
            -2
        }
    }
    #[unsafe(no_mangle)]
    pub extern "system" fn FsSetAttrW(_: *mut u16, a: u32) -> i32 {
        i32::from(a == 32)
    }
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn FsSetTimeW(
        _: *mut u16,
        c: *const u32,
        a: *const u32,
        m: *const u32,
    ) -> i32 {
        i32::from(c.is_null() && a.is_null() && !m.is_null() && unsafe { *m == 77 })
    }
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn FsDeleteFileW(p: *mut u16) -> i32 {
        i32::from(matches!(
            unsafe { wfx_string(p) }.as_str(),
            "\\данные.txt" | "\\cache\\вложенный.txt"
        ))
    }
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn FsRemoveDirW(p: *mut u16) -> i32 {
        i32::from(unsafe { wfx_string(p) } == "\\cache")
    }
}
