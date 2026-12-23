#![allow(non_snake_case)]

// Only the interface checker calls the first eleven exports.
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
    FsInitW,
    FsFindFirstW,
    FsFindNextW,
    FsFindClose,
    ListLoadW,
    ListCloseWindow,
);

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
