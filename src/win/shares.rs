use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, atomic::{AtomicBool, Ordering}};
use windows::ApplicationModel::DataTransfer::{DataRequestedEventArgs, DataTransferManager};
use windows::Foundation::TypedEventHandler;
use windows::Storage::{IStorageItem, StorageFile};
use windows::Win32::Foundation::{ERROR_MORE_DATA, HWND, RPC_E_CHANGED_MODE};
use windows::Win32::NetworkManagement::NetManagement::NetApiBufferFree;
use windows::Win32::Storage::FileSystem::{FILE_INFO_3, NetFileEnum};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RO_INIT_SINGLETHREADED, RO_INIT_TYPE, RoInitialize, RoUninitialize};
use windows::Win32::UI::Shell::IDataTransferManagerInterop;
use windows::core::{HSTRING, Interface, PCWSTR};

struct NetBuffer(*mut u8);

impl Drop for NetBuffer {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { NetApiBufferFree(Some(self.0.cast())) };
        }
    }
}

pub(crate) fn file_users(path: &Path, cancel: &AtomicBool) -> io::Result<Vec<String>> {
    let path = crate::vfs::normalize_dir(path);
    let basepath = super::wide_path(&path);
    let mut resume = 0;
    let mut users = BTreeSet::new();
    loop {
        if cancel.load(Ordering::Relaxed) { return Err(io::ErrorKind::Interrupted.into()); }
        let mut buffer = NetBuffer(std::ptr::null_mut());
        let mut entries = 0;
        let mut remaining = 0;
        let previous = resume;
        let status = unsafe { NetFileEnum(PCWSTR::null(), PCWSTR(basepath.as_ptr()), PCWSTR::null(), 3,
            &mut buffer.0, 64 * 1024, &mut entries, &mut remaining, Some(&mut resume)) };
        if status != 0 && status != ERROR_MORE_DATA.0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        if entries != 0 {
            if buffer.0.is_null() { return Err(io::ErrorKind::InvalidData.into()); }
            let rows = unsafe { std::slice::from_raw_parts(buffer.0.cast::<FILE_INFO_3>(), entries as usize) };
            for row in rows {
                if row.fi3_pathname.is_null() || row.fi3_username.is_null() { continue; }
                let name = unsafe { row.fi3_pathname.to_string() }.map_err(io::Error::other)?;
                if same_file_name(&path, Path::new(&name)) {
                    users.insert(unsafe { row.fi3_username.to_string() }.map_err(io::Error::other)?);
                }
            }
        }
        if status == 0 { return Ok(users.into_iter().collect()); }
        if resume == previous { return Err(io::Error::other("Windows did not advance the open file list.")); }
    }
}

fn same_file_name(first: &Path, second: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
    let first: Vec<_> = first.as_os_str().encode_wide().collect();
    let second = crate::vfs::normalize_dir(second);
    let second: Vec<_> = second.as_os_str().encode_wide().collect();
    unsafe { CompareStringOrdinal(&first, &second, true) == CSTR_EQUAL }
}

struct Apartment(bool);

impl Apartment {
    fn enter(mode: RO_INIT_TYPE) -> windows::core::Result<Self> {
        match unsafe { RoInitialize(mode) } {
            Ok(()) => Ok(Self(true)),
            Err(error) if error.code() == RPC_E_CHANGED_MODE => Ok(Self(false)),
            Err(error) => Err(error),
        }
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 { unsafe { RoUninitialize() }; }
    }
}

pub(crate) struct ShareSession {
    manager: DataTransferManager,
    token: i64,
    _apartment: Apartment,
}

impl Drop for ShareSession {
    fn drop(&mut self) {
        let _ = self.manager.RemoveDataRequested(self.token);
    }
}

impl ShareSession {
    pub(crate) fn show(owner: HWND, paths: Vec<PathBuf>) -> windows::core::Result<Self> {
        let apartment = Apartment::enter(RO_INIT_SINGLETHREADED)?;
        let interop = windows::core::factory::<DataTransferManager, IDataTransferManagerInterop>()?;
        let manager: DataTransferManager = unsafe { interop.GetForWindow(owner) }?;
        let paths = Mutex::new(Some(paths));
        let token = manager.DataRequested(&TypedEventHandler::<DataTransferManager, DataRequestedEventArgs>::new(move |_, args| {
            let Some(args) = args.as_ref() else { return Ok(()); };
            let request = args.Request()?;
            let Some(paths) = paths.lock().unwrap().take() else { return Ok(()); };
            let deferral = request.GetDeferral()?;
            let deferral_for_error = deferral.clone();
            let request_for_error = request.clone();
            if let Err(error) = std::thread::Builder::new().name("prepare-windows-share".into()).spawn(move || {
                let result = (|| {
                    let _apartment = Apartment::enter(RO_INIT_MULTITHREADED)?;
                    let files = paths.iter().map(|path| {
                        StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_os_str()))?.join()?.cast::<IStorageItem>()
                    }).collect::<windows::core::Result<Vec<_>>>()?;
                    let items = windows_collections::IIterable::<IStorageItem>::from(
                        files.into_iter().map(Some).collect::<Vec<_>>(),
                    );
                    let data = request.Data()?;
                    data.Properties()?.SetTitle(&HSTRING::from("Files from MCommander"))?;
                    data.SetStorageItemsReadOnly(&items)
                })();
                if let Err(error) = result { let _ = request.FailWithDisplayText(&HSTRING::from(error.message())); }
                let _ = deferral.Complete();
            }) {
                request_for_error.FailWithDisplayText(&HSTRING::from(error.to_string()))?;
                deferral_for_error.Complete()?;
            }
            Ok(())
        }))?;
        let session = Self { manager, token, _apartment: apartment };
        unsafe { interop.ShowShareUIForWindow(owner) }?;
        Ok(session)
    }
}

#[test]
fn shared_file_names_compare_using_windows_case_rules() {
    assert!(same_file_name(Path::new(r"C:\Share\Отчет.txt"), Path::new(r"c:\share\отчет.TXT")));
    assert!(!same_file_name(Path::new(r"C:\Share\file"), Path::new(r"C:\Share\file.txt")));
}
