use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
use std::path::Path;
use windows::Win32::Foundation::{E_NOTIMPL, E_POINTER, HANDLE, HWND};
use windows::Win32::Security::{self as security, ACE_FLAGS, ACL, GENERIC_MAPPING, OBJECT_SECURITY_INFORMATION,
    OWNER_SECURITY_INFORMATION, PROTECTED_SACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SACL_SECURITY_INFORMATION, UNPROTECTED_SACL_SECURITY_INFORMATION};
use windows::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT, SetSecurityInfo, UI::*};
use windows::Win32::Storage::FileSystem::{FILE_ALL_ACCESS, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, READ_CONTROL, WRITE_OWNER};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::SystemServices::ACCESS_SYSTEM_SECURITY;
use windows::Win32::UI::Controls::PSPCB_MESSAGE;
use windows::core::{BOOL, GUID, PCWSTR, PWSTR, Result, implement, w};

#[derive(Clone, Copy)]
pub(crate) enum Page { Owner, Audit }

impl Page {
    fn writable(self, requested: OBJECT_SECURITY_INFORMATION) -> OBJECT_SECURITY_INFORMATION {
        let allowed = match self {
            Self::Owner => OWNER_SECURITY_INFORMATION,
            Self::Audit => SACL_SECURITY_INFORMATION | PROTECTED_SACL_SECURITY_INFORMATION | UNPROTECTED_SACL_SECURITY_INFORMATION,
        };
        OBJECT_SECURITY_INFORMATION(requested.0 & allowed.0)
    }
}

#[implement(ISecurityInformation)]
struct SecurityInformation {
    file: File,
    name: Vec<u16>,
    directory: bool,
    page: Page,
    access: [SI_ACCESS; 4],
    inheritance: [SI_INHERIT_TYPE; 3],
}

impl ISecurityInformation_Impl for SecurityInformation_Impl {
    fn GetObjectInformation(&self, out: *mut SI_OBJECT_INFO) -> Result<()> {
        if out.is_null() { return Err(E_POINTER.into()); }
        let mode = match self.page { Page::Owner => SI_EDIT_OWNER as u32, Page::Audit => SI_EDIT_AUDITS.0 };
        let flags = SI_ADVANCED.0 | SI_NO_TREE_APPLY as u32 | mode | if self.directory { SI_CONTAINER as u32 } else { 0 };
        unsafe {
            out.write(SI_OBJECT_INFO {
                dwFlags: SI_OBJECT_INFO_FLAGS(flags),
                pszObjectName: PWSTR(self.name.as_ptr().cast_mut()),
                ..Default::default()
            });
        }
        Ok(())
    }

    fn GetSecurity(&self, requested: OBJECT_SECURITY_INFORMATION, descriptor: *mut PSECURITY_DESCRIPTOR, default: BOOL) -> Result<()> {
        if descriptor.is_null() { return Err(E_POINTER.into()); }
        if default.as_bool() { return Err(E_NOTIMPL.into()); }
        // ACLUI owns the descriptor returned by GetSecurityInfo.
        unsafe { GetSecurityInfo(HANDLE(self.file.as_raw_handle()), SE_FILE_OBJECT, requested,
            None, None, None, None, Some(descriptor)) }.ok()
    }

    fn SetSecurity(&self, requested: OBJECT_SECURITY_INFORMATION, descriptor: PSECURITY_DESCRIPTOR) -> Result<()> {
        let flags = self.page.writable(requested);
        if flags.0 == 0 { return Err(windows::Win32::Foundation::E_ACCESSDENIED.into()); }
        let handle = HANDLE(self.file.as_raw_handle());
        let mut default = BOOL(0);
        match self.page {
            Page::Owner => {
                let mut owner = PSID::default();
                unsafe { security::GetSecurityDescriptorOwner(descriptor, &mut owner, &mut default)?; }
                if owner.0.is_null() { return Err(windows::Win32::Foundation::E_INVALIDARG.into()); }
                unsafe { SetSecurityInfo(handle, SE_FILE_OBJECT, flags, Some(owner), None, None, None) }.ok()
            }
            Page::Audit => {
                let mut present = BOOL(0);
                let mut audit = std::ptr::null_mut::<ACL>();
                unsafe { security::GetSecurityDescriptorSacl(descriptor, &mut present, &mut audit, &mut default)?; }
                if !present.as_bool() && flags.0 & SACL_SECURITY_INFORMATION.0 != 0 {
                    return Err(windows::Win32::Foundation::E_INVALIDARG.into());
                }
                unsafe { SetSecurityInfo(handle, SE_FILE_OBJECT, flags, None, None, None, Some(audit)) }.ok()
            }
        }
    }

    fn GetAccessRights(&self, _: *const GUID, _: SECURITY_INFO_PAGE_FLAGS,
        out: *mut *mut SI_ACCESS, count: *mut u32, default: *mut u32,
    ) -> Result<()> {
        if out.is_null() || count.is_null() || default.is_null() { return Err(E_POINTER.into()); }
        unsafe {
            out.write(self.access.as_ptr().cast_mut());
            count.write(self.access.len() as u32);
            default.write(0);
        }
        Ok(())
    }

    fn MapGeneric(&self, _: *const GUID, _: *mut u8, mask: *mut u32) -> Result<()> {
        if mask.is_null() { return Err(E_POINTER.into()); }
        let mapping = GENERIC_MAPPING { GenericRead: FILE_GENERIC_READ.0, GenericWrite: FILE_GENERIC_WRITE.0,
            GenericExecute: FILE_GENERIC_EXECUTE.0, GenericAll: FILE_ALL_ACCESS.0 };
        unsafe { security::MapGenericMask(mask, &mapping); }
        Ok(())
    }

    fn GetInheritTypes(&self, out: *mut *mut SI_INHERIT_TYPE, count: *mut u32) -> Result<()> {
        if out.is_null() || count.is_null() { return Err(E_POINTER.into()); }
        unsafe {
            out.write(if self.directory { self.inheritance.as_ptr().cast_mut() } else { std::ptr::null_mut() });
            count.write(if self.directory { self.inheritance.len() as u32 } else { 0 });
        }
        Ok(())
    }

    fn PropertySheetPageCallback(&self, _: HWND, _: PSPCB_MESSAGE, _: SI_PAGE_TYPE) -> Result<()> { Ok(()) }
}

pub(crate) fn edit(owner: usize, path: &Path, page: Page) -> io::Result<()> {
    struct Com;
    impl Drop for Com {
        fn drop(&mut self) { unsafe { CoUninitialize() }; }
    }
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() }.map_err(io::Error::other)?;
    let _com = Com;
    let _privilege = match page {
        Page::Owner => None,
        Page::Audit => Some(super::ntfs_security::AuditPrivilege::enable().filter(|privilege| privilege.audit)
            .ok_or_else(|| io::Error::new(io::ErrorKind::PermissionDenied, "Windows did not grant access to NTFS auditing."))?),
    };
    let target_access = match page { Page::Owner => WRITE_OWNER.0, Page::Audit => ACCESS_SYSTEM_SECURITY };
    let file = OpenOptions::new().access_mode(READ_CONTROL.0 | target_access)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0).open(path)?;
    let metadata = file.metadata()?;
    if crate::safe_output::is_reparse(&metadata) {
        return Err(io::Error::other("Select a regular NTFS file or folder."));
    }
    let access = [(FILE_ALL_ACCESS.0, w!("Full control")), (FILE_GENERIC_READ.0, w!("Read")),
        (FILE_GENERIC_WRITE.0, w!("Write")), (FILE_GENERIC_EXECUTE.0, w!("Execute"))]
        .map(|(mask, name)| SI_ACCESS { pguid: std::ptr::null(), mask, pszName: name,
            dwFlags: (SI_ACCESS_GENERAL | SI_ACCESS_SPECIFIC) as u32 });
    let inheritance = [(security::CONTAINER_INHERIT_ACE | security::OBJECT_INHERIT_ACE, w!("This folder, subfolders and files")),
        (security::CONTAINER_INHERIT_ACE, w!("This folder and subfolders")),
        (security::OBJECT_INHERIT_ACE, w!("This folder and files"))]
        .map(|(flags, name): (ACE_FLAGS, PCWSTR)| SI_INHERIT_TYPE { pguid: std::ptr::null(), dwFlags: flags, pszName: name });
    let info: ISecurityInformation = SecurityInformation { file, name: super::wide_path(path),
        directory: metadata.is_dir(), page, access, inheritance }.into();
    let page = match page { Page::Owner => SI_PAGE_OWNER, Page::Audit => SI_PAGE_AUDIT };
    unsafe { EditSecurityAdvanced(HWND(owner as *mut _), &info, page) }.map_err(io::Error::other)
}

#[test]
fn advanced_security_actions_do_not_apply_unrelated_descriptor_fields() {
    let requested = OWNER_SECURITY_INFORMATION | SACL_SECURITY_INFORMATION | PROTECTED_SACL_SECURITY_INFORMATION
        | security::DACL_SECURITY_INFORMATION;
    assert_eq!(Page::Owner.writable(requested), OWNER_SECURITY_INFORMATION);
    assert_eq!(Page::Audit.writable(requested), SACL_SECURITY_INFORMATION | PROTECTED_SACL_SECURITY_INFORMATION);
}
