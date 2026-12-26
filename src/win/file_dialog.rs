use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::ERROR_CANCELLED;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::Win32::UI::Shell::{FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, FileSaveDialog, IFileDialog, IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH};
use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use windows::core::PCWSTR;

pub(crate) fn pick(current: &Path, save: bool) -> windows::core::Result<Option<PathBuf>> {
    pick_path(current, save, false)
}

pub(crate) fn pick_folder(current: &Path) -> windows::core::Result<Option<PathBuf>> {
    pick_path(current, false, true)
}

fn pick_path(current: &Path, save: bool, folder_only: bool) -> windows::core::Result<Option<PathBuf>> {
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let _apartment = Apartment;
        let class = if save { FileSaveDialog } else { FileOpenDialog };
        let dialog: IFileDialog = CoCreateInstance(&class, None, CLSCTX_INPROC_SERVER)?;
        let options = dialog.GetOptions()? | FOS_FORCEFILESYSTEM;
        dialog.SetOptions(if folder_only { options | FOS_PICKFOLDERS } else { options })?;
        let parent = if folder_only { Some(current) } else { current.parent() };
        if let Some(parent) = parent.filter(|path| path.is_absolute()) {
            let folder = super::wide_path(parent);
            if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(folder.as_ptr()), None) {
                let _ = dialog.SetDefaultFolder(&item);
            }
        }
        if save && let Some(name) = current.file_name() {
            let name: Vec<_> = name.encode_wide().chain([0]).collect();
            dialog.SetFileName(PCWSTR(name.as_ptr()))?;
        }
        match dialog.Show(Some(GetActiveWindow())) {
            Err(error) if error.code() == ERROR_CANCELLED.to_hresult() => return Ok(None),
            result => result?,
        }
        let path = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let value = OsString::from_wide(path.as_wide());
        CoTaskMemFree(Some(path.0.cast()));
        Ok(Some(PathBuf::from(value)))
    }
}
