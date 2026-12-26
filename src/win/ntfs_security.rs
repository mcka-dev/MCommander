use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
use std::path::Path;
use windows::Win32::{
    Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_OWNER, ERROR_PRIVILEGE_NOT_HELD,
        GetLastError, HANDLE, HLOCAL, LUID, LocalFree, WIN32_ERROR,
    },
    Security::{self as security, ACL, OBJECT_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID},
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_RENAME_INFO, FILE_RENAME_INFO_0, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FileRenameInfo, GetFileInformationByHandle,
        GetVolumeInformationByHandleW, READ_CONTROL, SetFileInformationByHandle,
    },
    System::{
        SystemServices::{ACCESS_SYSTEM_SECURITY, FILE_PERSISTENT_ACLS, MAXIMUM_ALLOWED},
        Threading::{GetCurrentThread, OpenThreadToken},
    },
};
use windows::core::{BOOL, PCWSTR, PWSTR};

const READ: u32 = READ_CONTROL.0 | FILE_READ_ATTRIBUTES.0;
const ALL_SHARES: u32 = FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0;

pub(crate) struct AuditPrivilege {
    token: HANDLE,
    pub audit: bool,
}

impl AuditPrivilege {
    pub fn enable() -> Option<Self> {
        // Jobs run on dedicated threads. Keep privilege changes out of the process token.
        unsafe { security::ImpersonateSelf(security::SecurityImpersonation) }.ok()?;
        let mut token = HANDLE::default();
        if unsafe {
            OpenThreadToken(
                GetCurrentThread(),
                security::TOKEN_ADJUST_PRIVILEGES | security::TOKEN_QUERY,
                true,
                &mut token,
            )
        }
        .is_err()
        {
            let _ = unsafe { security::RevertToSelf() };
            return None;
        }
        let audit = enable_privilege(token, security::SE_SECURITY_NAME).is_some();
        Some(Self { token, audit })
    }
}

impl Drop for AuditPrivilege {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.token) };
        let _ = unsafe { security::RevertToSelf() };
    }
}

fn enable_privilege(token: HANDLE, name: PCWSTR) -> Option<security::TOKEN_PRIVILEGES> {
    let mut luid = LUID::default();
    unsafe { security::LookupPrivilegeValueW(PCWSTR::null(), name, &mut luid) }.ok()?;
    let requested = security::TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [security::LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: security::SE_PRIVILEGE_ENABLED,
        }],
    };
    let mut previous = security::TOKEN_PRIVILEGES::default();
    let mut size = 0;
    unsafe {
        security::AdjustTokenPrivileges(
            token,
            false,
            Some(&requested),
            size_of::<security::TOKEN_PRIVILEGES>() as u32,
            Some(&mut previous),
            Some(&mut size),
        )
        .ok()?;
        (GetLastError().0 == 0).then_some(previous)
    }
}

fn with_restore_privilege(run: impl FnOnce() -> WIN32_ERROR) -> Option<WIN32_ERROR> {
    let mut token = HANDLE::default();
    unsafe {
        OpenThreadToken(
            GetCurrentThread(),
            security::TOKEN_ADJUST_PRIVILEGES | security::TOKEN_QUERY,
            true,
            &mut token,
        )
    }
    .ok()?;
    let previous = enable_privilege(token, security::SE_RESTORE_NAME);
    let result = previous.map(|previous| {
        let result = run();
        let _ = unsafe {
            security::AdjustTokenPrivileges(token, false, Some(&previous), 0, None, None)
        };
        result
    });
    let _ = unsafe { CloseHandle(token) };
    result
}

fn handle(file: &File) -> HANDLE {
    HANDLE(file.as_raw_handle())
}

fn native(error: windows::core::Error) -> io::Error {
    io::Error::from_raw_os_error((error.code().0 & 0xFFFF) as i32)
}

fn status(error: WIN32_ERROR) -> io::Result<()> {
    if error.0 == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(error.0 as i32))
    }
}

fn open(path: &Path, access: u32, sharing: u32) -> io::Result<File> {
    let file = OpenOptions::new()
        .access_mode(access)
        .share_mode(sharing)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    if crate::safe_output::is_reparse(&file.metadata()?) {
        return Err(io::Error::other(
            "Copying NTFS permissions through a link or reparse point is unavailable.",
        ));
    }
    Ok(file)
}

pub(crate) fn check_volume(file: &File) -> io::Result<()> {
    let mut flags = 0;
    let mut name = [0; 16];
    unsafe {
        GetVolumeInformationByHandleW(
            handle(file),
            None,
            None,
            None,
            Some(&mut flags),
            Some(&mut name),
        )
    }
    .map_err(native)?;
    if flags & FILE_PERSISTENT_ACLS == 0
        || !name
            .into_iter()
            .take_while(|&unit| unit != 0)
            .eq("NTFS".encode_utf16())
    {
        return Err(io::Error::other(
            "Copying permissions requires NTFS on both sides.",
        ));
    }
    Ok(())
}

pub(crate) struct Source {
    pub file: File,
    audit: bool,
}

fn audit_denied(error: &io::Error) -> bool {
    error.raw_os_error().is_some_and(|code| {
        [ERROR_ACCESS_DENIED, ERROR_PRIVILEGE_NOT_HELD].contains(&WIN32_ERROR(code as u32))
    })
}

impl Source {
    pub fn open(path: &Path, audit: bool) -> io::Result<Self> {
        if audit {
            match open(path, READ | ACCESS_SYSTEM_SECURITY, FILE_SHARE_READ.0) {
                Ok(file) => return Ok(Self { file, audit: true }),
                Err(error) if audit_denied(&error) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(Self {
            file: open(path, READ, FILE_SHARE_READ.0)?,
            audit: false,
        })
    }

    pub fn open_for_copy(&self, path: &Path) -> io::Result<(File, bool)> {
        if self.audit {
            match open_staged(path, true) {
                Ok(file) => return Ok((file, true)),
                Err(error) if audit_denied(&error) => {}
                Err(error) => return Err(error),
            }
        }
        Ok((open_staged(path, false)?, false))
    }

    pub fn copy_security_to(&self, file: &File, copy_audit: bool) -> io::Result<()> {
        let mut flags = security::OWNER_SECURITY_INFORMATION | security::DACL_SECURITY_INFORMATION;
        if copy_audit {
            flags |= security::SACL_SECURITY_INFORMATION;
        }
        Descriptor::read(&self.file, flags)?.apply(file, flags)
    }
}

pub(crate) fn existing_directory(path: &Path) -> io::Result<File> {
    open(path, READ, FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
}

pub(crate) fn check_file_replacement(input: &File, target: &Path) -> io::Result<()> {
    let dest = open(target, READ, ALL_SHARES)?;
    let mut source = BY_HANDLE_FILE_INFORMATION::default();
    let mut previous = BY_HANDLE_FILE_INFORMATION::default();
    unsafe {
        GetFileInformationByHandle(handle(input), &mut source).map_err(native)?;
        GetFileInformationByHandle(handle(&dest), &mut previous).map_err(native)?;
    }
    let identity = |info: BY_HANDLE_FILE_INFORMATION| {
        (
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
        )
    };
    if identity(source) == identity(previous) {
        return Err(io::Error::other(
            "The destination is another name for the source file.",
        ));
    }
    if previous.nNumberOfLinks > 1 && dest.metadata()?.permissions().readonly() {
        return Err(io::Error::other(
            "Replacing this read-only file could change attributes on another hard link.",
        ));
    }
    Ok(())
}

pub(crate) fn open_staged(path: &Path, audit: bool) -> io::Result<File> {
    // MAXIMUM_ALLOWED keeps SetSecurityInfo from propagating inheritance to children.
    open(
        path,
        MAXIMUM_ALLOWED | if audit { ACCESS_SYSTEM_SECURITY } else { 0 },
        ALL_SHARES,
    )
}

pub(crate) struct Descriptor(PSECURITY_DESCRIPTOR);

impl Drop for Descriptor {
    fn drop(&mut self) {
        unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
    }
}

impl Descriptor {
    fn read(file: &File, flags: OBJECT_SECURITY_INFORMATION) -> io::Result<Self> {
        use security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
        let mut raw = PSECURITY_DESCRIPTOR::default();
        status(unsafe {
            GetSecurityInfo(
                handle(file),
                SE_FILE_OBJECT,
                flags,
                None,
                None,
                None,
                None,
                Some(&mut raw),
            )
        })?;
        Ok(Self(raw))
    }

    fn owner(&self) -> io::Result<PSID> {
        let mut sid = PSID::default();
        let mut defaulted = BOOL(0);
        unsafe { security::GetSecurityDescriptorOwner(self.0, &mut sid, &mut defaulted) }
            .map_err(native)?;
        Ok(sid)
    }

    fn apply(&self, file: &File, mut flags: OBJECT_SECURITY_INFORMATION) -> io::Result<()> {
        use security::Authorization::{SE_FILE_OBJECT, SetSecurityInfo};
        let owner = if flags.contains(security::OWNER_SECURITY_INFORMATION) {
            Some(self.owner()?)
        } else {
            None
        };
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sacl: *mut ACL = std::ptr::null_mut();
        let (mut present, mut defaulted) = (BOOL(0), BOOL(0));
        if flags.contains(security::DACL_SECURITY_INFORMATION) {
            unsafe {
                security::GetSecurityDescriptorDacl(self.0, &mut present, &mut dacl, &mut defaulted)
            }
            .map_err(native)?;
            // An absent DACL permits access just like a null DACL.
            Self::make_explicit(dacl)?;
            flags |= security::PROTECTED_DACL_SECURITY_INFORMATION;
        }
        if flags.contains(security::SACL_SECURITY_INFORMATION) {
            unsafe {
                security::GetSecurityDescriptorSacl(self.0, &mut present, &mut sacl, &mut defaulted)
            }
            .map_err(native)?;
            Self::make_explicit(sacl)?;
            flags |= security::PROTECTED_SACL_SECURITY_INFORMATION;
        }
        let set = || unsafe {
            SetSecurityInfo(
                handle(file),
                SE_FILE_OBJECT,
                flags,
                owner,
                None,
                Some(dacl),
                Some(sacl),
            )
        };
        let result = set();
        if result == ERROR_INVALID_OWNER && owner.is_some() {
            return status(with_restore_privilege(set).unwrap_or(result));
        }
        status(result)
    }

    fn make_explicit(acl: *mut ACL) -> io::Result<()> {
        if !acl.is_null() {
            // A copied ACL must not be rebuilt from the temporary directory's ACL.
            for index in 0..u32::from(unsafe { (*acl).AceCount }) {
                let mut raw = std::ptr::null_mut();
                unsafe { security::GetAce(acl, index, &mut raw) }.map_err(native)?;
                let ace = unsafe { &mut *raw.cast::<security::ACE_HEADER>() };
                ace.AceFlags &= !(security::INHERITED_ACE.0 as u8);
            }
        }
        Ok(())
    }

    pub(crate) fn private_directory(file: &File) -> io::Result<Self> {
        use security::Authorization::ConvertSidToStringSidW;
        let current = Self::read(file, security::OWNER_SECURITY_INFORMATION)?;
        let mut sid = PWSTR::null();
        unsafe { ConvertSidToStringSidW(current.owner()?, &mut sid) }.map_err(native)?;
        let text = unsafe { sid.to_string() };
        unsafe { LocalFree(Some(HLOCAL(sid.0.cast()))) };
        let dacl = Self::from_sddl(&format!(
            "D:P(A;OICI;FA;;;{})",
            text.map_err(io::Error::other)?
        ))?;
        dacl.restore_access(file)?;
        Ok(dacl)
    }

    fn from_sddl(text: &str) -> io::Result<Self> {
        use security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
        let text = crate::win::wide(text);
        let mut raw = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(text.as_ptr()),
                1,
                &mut raw,
                None,
            )
        }
        .map_err(native)?;
        Ok(Self(raw))
    }

    pub(crate) fn restore_access(&self, file: &File) -> io::Result<()> {
        self.apply(file, security::DACL_SECURITY_INFORMATION)
    }
}

pub(crate) fn rename(file: &File, target: &Path, replace: bool) -> io::Result<()> {
    let absolute = std::path::absolute(target)?;
    let name = crate::win::wide_path(&absolute);
    let offset = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    let bytes = offset + name.len() * size_of::<u16>();
    let mut storage = vec![
        0u64;
        bytes
            .max(size_of::<FILE_RENAME_INFO>())
            .div_ceil(size_of::<u64>())
    ];
    let info = storage.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    unsafe {
        (*info).Anonymous = FILE_RENAME_INFO_0 {
            ReplaceIfExists: replace,
        };
        (*info).FileNameLength = (bytes - offset - size_of::<u16>()) as u32;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            storage.as_mut_ptr().cast::<u8>().add(offset).cast(),
            name.len(),
        );
        SetFileInformationByHandle(handle(file), FileRenameInfo, info.cast(), bytes as u32)
    }
    .map_err(native)
}

#[cfg(test)]
pub(crate) fn test_dacl(path: &Path, sddl: &str) -> io::Result<File> {
    let file = open_staged(path, false)?;
    Descriptor::from_sddl(sddl)?.restore_access(&file)?;
    Ok(file)
}

#[cfg(test)]
pub(crate) fn test_restore_handle(path: &Path) -> io::Result<File> {
    use windows::Win32::Storage::FileSystem::WRITE_DAC;
    open(path, READ | WRITE_DAC.0, ALL_SHARES)
}

#[cfg(test)]
pub(crate) fn test_sddl(path: &Path) -> io::Result<String> {
    test_sddl_with_audit(path, false)
}

#[cfg(test)]
pub(crate) fn test_sddl_with_audit(path: &Path, audit: bool) -> io::Result<String> {
    use security::Authorization::ConvertSecurityDescriptorToStringSecurityDescriptorW;
    let mut flags = security::OWNER_SECURITY_INFORMATION | security::DACL_SECURITY_INFORMATION;
    if audit {
        flags |= security::SACL_SECURITY_INFORMATION;
    }
    let file = Source::open(path, audit)?.file;
    let descriptor = Descriptor::read(&file, flags)?;
    let mut raw = PWSTR::null();
    unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(descriptor.0, 1, flags, &mut raw, None)
    }
    .map_err(native)?;
    let result = unsafe { raw.to_string() };
    unsafe { LocalFree(Some(HLOCAL(raw.0.cast()))) };
    result.map_err(io::Error::other)
}

#[cfg(test)]
pub(crate) fn test_owner_and_audit(path: &Path) -> io::Result<()> {
    let file = open_staged(path, true)?;
    Descriptor::from_sddl("O:BAD:P(A;;FA;;;AU)S:P(AU;SAFA;FR;;;AU)")?.apply(
        &file,
        security::OWNER_SECURITY_INFORMATION
            | security::DACL_SECURITY_INFORMATION
            | security::SACL_SECURITY_INFORMATION,
    )
}
