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
    ListLoadW,
    ListCloseWindow,
);

#[unsafe(no_mangle)]
pub extern "system" fn FsInitW(_: i32, _: *const (), _: *const (), _: *const ()) -> i32 { 0 }

#[repr(C)]
pub struct FindData {
    attrs: u32,
    times_and_sizes: [u32; 10],
    name: [u16; 260],
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsFindFirstW(_: *mut u16, data: *mut FindData) -> *mut usize {
    let pos = Box::into_raw(Box::new(0));
    unsafe { FsFindNextW(pos, data); }
    pos
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn FsFindNextW(pos: *mut usize, data: *mut FindData) -> i32 {
    let i = unsafe { *pos };
    let Some(name) = ["данные.txt", "file.tmp", "secret.txt", "cache"].get(i) else { return 0 };
    let row = unsafe { &mut *data };
    row.attrs = if i == 3 { 16 } else { 0 };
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
