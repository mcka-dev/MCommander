//! WFX and WCX share the host credential store. Scope names by module and profile.
use super::Module;
use crate::remote::sites::{delete_credential, read_credential, write_credential};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::Mutex;

type Pk = extern "system" fn(i32, i32, *const u16, *mut u16, i32) -> i32;
type Fs = extern "system" fn(i32, i32, i32, *const u16, *mut u16, i32) -> i32;
static SCOPES: Mutex<Vec<[u8; 32]>> = Mutex::new(Vec::new());

fn scope(plugin: &Path, ini: &Path) -> i32 {
    let mut hash = Sha256::new();
    for path in [plugin, ini] {
        hash.update(path.as_os_str().as_encoded_bytes());
        hash.update([0]);
    }
    let id: [u8; 32] = hash.finalize().into();
    let mut ids = SCOPES.lock().unwrap();
    if let Some(i) = ids.iter().position(|v| *v == id) {
        return i as i32 + 1;
    }
    ids.push(id);
    ids.len() as i32
}

pub(super) fn register(module: &Module, plugin: &Path, ini: &Path, packer: bool) {
    if packer {
        if let Some(f) = module.symbol(b"PkSetCryptCallbackW\0") {
            let set: unsafe extern "system" fn(Pk, i32, i32) = unsafe { std::mem::transmute(f) };
            unsafe { set(pack, scope(plugin, ini), 0) }
        }
    } else if let Some(f) = module.symbol(b"FsSetCryptCallbackW\0") {
        let set: unsafe extern "system" fn(Fs, i32, i32) = unsafe { std::mem::transmute(f) };
        unsafe { set(filesystem, scope(plugin, ini), 0) }
    }
}

extern "system" fn pack(id: i32, mode: i32, key: *const u16, password: *mut u16, len: i32) -> i32 {
    match filesystem(0, id, mode, key, password, len) {
        0 => 0,
        3 => 18,
        4 => 19,
        _ => 16,
    }
}

fn text(ptr: *const u16) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SDK inputs are nul-terminated. maxlen only applies to load requests.
    let len = (0..32768).find(|i| unsafe { *ptr.add(*i) == 0 })?;
    String::from_utf16(unsafe { std::slice::from_raw_parts(ptr, len) }).ok()
}

extern "system" fn filesystem(
    _: i32,
    id: i32,
    mode: i32,
    key: *const u16,
    password: *mut u16,
    len: i32,
) -> i32 {
    if id <= 0 {
        return 6;
    }
    let Some(scope) = SCOPES.lock().unwrap().get(id as usize - 1).copied() else {
        return 6;
    };
    let target = |ptr| {
        let name = text(ptr).filter(|s| !s.is_empty())?;
        let hash = Sha256::new()
            .chain_update(scope)
            .chain_update(name.as_bytes())
            .finalize();
        Some(format!("MCommander/Plugin/{hash:x}"))
    };
    let Some(key) = target(key) else {
        return 6;
    };
    let remove = || {
        delete_credential(&key);
        if read_credential(&key).is_some() { 4 } else { 0 }
    };
    match mode {
        1 => match text(password) {
            Some(secret) if !secret.is_empty() && write_credential(&key, "MCommander", &secret).is_ok() => 0,
            _ => 4,
        },
        2 | 3 => {
            let Some(secret) = read_credential(&key) else {
                return 3;
            };
            if password.is_null() || len <= 0 || secret.encode_utf16().count() >= len as usize {
                return 3;
            }
            for (i, c) in secret.encode_utf16().chain([0]).enumerate() {
                unsafe {
                    *password.add(i) = c;
                }
            }
            0
        }
        4 | 5 => {
            let Some(dest) = target(password) else {
                return 6;
            };
            let Some(secret) = read_credential(&key) else {
                return 3;
            };
            if dest == key {
                return 0;
            }
            if write_credential(&dest, "MCommander", &secret).is_err() {
                return 4;
            }
            if mode == 5 { remove() } else { 0 }
        }
        6 => remove(),
        _ => 6,
    }
}

#[test]
#[ignore = "uses Windows Credential Manager"]
fn wfx_wcx_password_scope_capacity_copy_move_delete() {
    let tmp = tempfile::tempdir().unwrap();
    let id = scope(tmp.path(), Path::new("one.ini"));
    let other = scope(tmp.path(), Path::new("two.ini"));
    let a = crate::win::wide("a");
    let mut b = crate::win::wide("b");
    let mut c = crate::win::wide("c");
    let mut secret = crate::win::wide("test 한글");
    let mut out = [42u16; 32];
    assert_eq!(filesystem(0, id, 1, a.as_ptr(), secret.as_mut_ptr(), 0), 0);
    assert_eq!(pack(other, 2, a.as_ptr(), out.as_mut_ptr(), 32), 18);
    assert_eq!(pack(id, 3, a.as_ptr(), out.as_mut_ptr(), 2), 18);
    assert_eq!(out[0], 42);
    assert_eq!(pack(id, 4, a.as_ptr(), b.as_mut_ptr(), 0), 0);
    assert_eq!(pack(id, 5, b.as_ptr(), c.as_mut_ptr(), 0), 0);
    assert_eq!(pack(id, 2, b.as_ptr(), out.as_mut_ptr(), 32), 18);
    assert_eq!(pack(id, 2, c.as_ptr(), out.as_mut_ptr(), 32), 0);
    assert_eq!(&out[..secret.len()], secret.as_slice());
    for name in [&a, &c] {
        assert_eq!(pack(id, 6, name.as_ptr(), std::ptr::null_mut(), 0), 0);
    }
}
