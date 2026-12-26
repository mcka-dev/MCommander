//! WFX and WCX share the host credential store. Scope names by module and profile.
use super::Module;
use crate::remote::sites::{delete_credential, read_credential, write_credential};
use sha2::{Digest, Sha256};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

type Pk = extern "system" fn(i32, i32, *const u16, *mut u16, i32) -> i32;
type Fs = extern "system" fn(i32, i32, i32, *const u16, *mut u16, i32) -> i32;
static SCOPES: Mutex<Vec<[u8; 32]>> = Mutex::new(Vec::new());
static STAGED: Mutex<Vec<Arc<ArchiveCredential>>> = Mutex::new(Vec::new());

enum Change {
    Unchanged,
    Save(String),
    Delete,
}

struct ArchiveCredential {
    id: i32,
    staged: Mutex<Vec<PathBuf>>,
    target: String,
    change: Mutex<Change>,
}

pub(super) struct StagedCredential(Arc<ArchiveCredential>);

pub(super) fn stage_archive(
    plugin: &Path,
    ini: &Path,
    staged: &Path,
    archive: &Path,
) -> io::Result<StagedCredential> {
    let id = scope(plugin, ini);
    let name = archive.to_str().ok_or(io::ErrorKind::InvalidInput)?;
    let entry = Arc::new(ArchiveCredential {
        id,
        staged: Mutex::new(vec![std::path::absolute(staged)?]),
        target: target_name(scope_hash(id).unwrap(), name),
        change: Mutex::new(Change::Unchanged),
    });
    STAGED.lock().unwrap().push(entry.clone());
    Ok(StagedCredential(entry))
}

impl StagedCredential {
    pub(super) fn include(&self, alias: &Path) {
        self.0.staged.lock().unwrap().push(alias.to_owned());
    }

    pub(super) fn commit(self) -> io::Result<()> {
        self.commit_as(None)
    }

    pub(super) fn commit_as(self, path: Option<&Path>) -> io::Result<()> {
        let change = std::mem::replace(&mut *self.0.change.lock().unwrap(), Change::Unchanged);
        let name = path
            .and_then(Path::to_str)
            .map(|name| target_name(scope_hash(self.0.id).unwrap(), name));
        let target = name.as_deref().unwrap_or(&self.0.target);
        let ok = match change {
            Change::Unchanged => true,
            Change::Save(secret) => write_credential(target, "MCommander", &secret).is_ok(),
            Change::Delete => remove_credential(target),
        };
        if ok {
            Ok(())
        } else {
            Err(io::Error::other(
                "The archive was saved, but Windows could not update its stored password.",
            ))
        }
    }
}

impl Drop for StagedCredential {
    fn drop(&mut self) {
        STAGED
            .lock()
            .unwrap()
            .retain(|entry| !Arc::ptr_eq(entry, &self.0));
    }
}

fn scope_hash(id: i32) -> Option<[u8; 32]> {
    (id > 0)
        .then(|| SCOPES.lock().unwrap().get(id as usize - 1).copied())
        .flatten()
}

fn target_name(scope: [u8; 32], name: &str) -> String {
    let hash = Sha256::new()
        .chain_update(scope)
        .chain_update(name.as_bytes())
        .finalize();
    format!("MCommander/Plugin/{hash:x}")
}

fn remove_credential(target: &str) -> bool {
    delete_credential(target);
    read_credential(target).is_none()
}

struct Credential {
    name: String,
    staged: Option<Arc<ArchiveCredential>>,
}

impl Credential {
    fn new(id: i32, hash: [u8; 32], name: &str, packer: bool) -> Self {
        let staged = if packer {
            let entries = STAGED.lock().unwrap();
            if !entries.is_empty()
                && let Ok(path) = std::path::absolute(name)
            {
                entries
                    .iter()
                    .find(|entry| entry.id == id && entry.staged.lock().unwrap().contains(&path))
                    .cloned()
            } else {
                None
            }
        } else {
            None
        };
        let name = staged
            .as_ref()
            .map_or_else(|| target_name(hash, name), |entry| entry.target.clone());
        Self { name, staged }
    }

    fn same(&self, other: &Self) -> bool {
        match (&self.staged, &other.staged) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => self.name == other.name,
            _ => false,
        }
    }

    fn read(&self) -> Option<String> {
        if let Some(staged) = &self.staged {
            match &*staged.change.lock().unwrap() {
                Change::Save(secret) => return Some(secret.clone()),
                Change::Delete => return None,
                Change::Unchanged => {}
            }
        }
        read_credential(&self.name)
    }

    fn write(&self, secret: String) -> bool {
        if let Some(staged) = &self.staged {
            *staged.change.lock().unwrap() = Change::Save(secret);
            true
        } else {
            write_credential(&self.name, "MCommander", &secret).is_ok()
        }
    }

    fn remove(&self) -> i32 {
        let removed = if let Some(staged) = &self.staged {
            *staged.change.lock().unwrap() = Change::Delete;
            true
        } else {
            remove_credential(&self.name)
        };
        if removed { 0 } else { 4 }
    }
}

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
    match callback(id, mode, key, password, len, true) {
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
    callback(id, mode, key, password, len, false)
}

fn callback(
    id: i32,
    mode: i32,
    key: *const u16,
    password: *mut u16,
    len: i32,
    packer: bool,
) -> i32 {
    let Some(scope) = scope_hash(id) else {
        return 6;
    };
    let target = |ptr| {
        let name = text(ptr).filter(|s| !s.is_empty())?;
        Some(Credential::new(id, scope, &name, packer))
    };
    let Some(key) = target(key) else {
        return 6;
    };
    match mode {
        1 => {
            if text(password).is_some_and(|secret| !secret.is_empty() && key.write(secret)) {
                0
            } else {
                4
            }
        }
        2 | 3 => {
            let Some(secret) = key.read() else {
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
            let Some(secret) = key.read() else {
                return 3;
            };
            if dest.same(&key) {
                return 0;
            }
            if !dest.write(secret) {
                return 4;
            }
            if mode == 5 { key.remove() } else { 0 }
        }
        6 => key.remove(),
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

#[test]
#[ignore = "uses Windows Credential Manager"]
fn wcx_staged_password_rollback_and_commit() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let plugin = dir.path().join("sample.wcx64");
    let ini = dir.path().join("wcx.ini");
    let archive = dir.path().join("данные.enc");
    let staged = dir.path().join("stage").join("данные.enc");
    let id = scope(&plugin, &ini);
    let archive_key = crate::win::wide_path(&archive);
    let staged_key = crate::win::wide_path(&staged);
    let store = |key: &[u16], value| {
        let mut secret = crate::win::wide(value);
        assert_eq!(pack(id, 1, key.as_ptr(), secret.as_mut_ptr(), 0), 0);
    };
    let load = |key: &[u16]| {
        let mut value = [0; 32];
        let rc = pack(id, 3, key.as_ptr(), value.as_mut_ptr(), value.len() as i32);
        match rc {
            0 => text(value.as_ptr()),
            18 => None,
            _ => panic!("unexpected callback result {rc}"),
        }
    };
    struct RemoveOnDrop(String);
    impl Drop for RemoveOnDrop {
        fn drop(&mut self) {
            delete_credential(&self.0);
        }
    }
    let hash = scope_hash(id).unwrap();
    let _archive_cleanup = RemoveOnDrop(target_name(hash, archive.to_str().unwrap()));
    let _staged_cleanup = RemoveOnDrop(target_name(hash, staged.to_str().unwrap()));
    store(&archive_key, "first");
    {
        let _pending = stage_archive(&plugin, &ini, &staged, &archive)?;
        assert_eq!(load(&staged_key).as_deref(), Some("first"));
        store(&staged_key, "second 한글");
        assert_eq!(load(&staged_key).as_deref(), Some("second 한글"));
        assert_eq!(load(&archive_key).as_deref(), Some("first"));
    }
    assert_eq!(load(&staged_key), None);
    assert_eq!(load(&archive_key).as_deref(), Some("first"));
    let pending = stage_archive(&plugin, &ini, &staged, &archive)?;
    store(&staged_key, "second 한글");
    pending.commit()?;
    assert_eq!(load(&staged_key), None);
    assert_eq!(load(&archive_key).as_deref(), Some("second 한글"));

    let first = staged.with_extension("enc.001");
    let first_key = crate::win::wide_path(&first);
    let published = archive.join("данные.enc.001");
    let published_key = crate::win::wide_path(&published);
    let _published_cleanup = RemoveOnDrop(target_name(hash, published.to_str().unwrap()));
    let pending = stage_archive(&plugin, &ini, &staged, &archive)?;
    pending.include(&first);
    store(&staged_key, "volumes");
    assert_eq!(load(&first_key).as_deref(), Some("volumes"));
    assert_eq!(load(&published_key), None);
    pending.commit_as(Some(&published))?;
    assert_eq!(load(&first_key), None);
    assert_eq!(load(&published_key).as_deref(), Some("volumes"));
    assert_eq!(load(&archive_key).as_deref(), Some("second 한글"));
    Ok(())
}
