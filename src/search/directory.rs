//! Identify directory targets while walking filesystem search roots.

use std::fs::{Metadata, OpenOptions};
use std::os::windows::{
    fs::{MetadataExt, OpenOptionsExt},
    io::AsRawHandle,
};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_INFO, FILE_READ_ATTRIBUTES,
    FileIdInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
};

pub(super) fn is_directory_link(meta: &Metadata) -> bool {
    use crate::format::{ATTR_DIRECTORY, ATTR_REPARSE};
    let flags = ATTR_DIRECTORY | ATTR_REPARSE;
    meta.file_attributes() & flags == flags
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) enum Identity {
    FileId { volume: u64, file: [u8; 16] },
    Legacy { volume: u32, file: u64 },
    Canonical(PathBuf),
}

impl Identity {
    pub(super) fn read(path: &Path) -> Option<Self> {
        // Opening without FILE_FLAG_OPEN_REPARSE_POINT identifies the target volume.
        if let Ok(file) = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES.0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
            .open(path)
        {
            let handle = HANDLE(file.as_raw_handle());
            let mut info = FILE_ID_INFO::default();
            if unsafe {
                GetFileInformationByHandleEx(
                    handle,
                    FileIdInfo,
                    (&mut info as *mut FILE_ID_INFO).cast(),
                    size_of::<FILE_ID_INFO>() as u32,
                )
            }
            .is_ok()
                && info.FileId.Identifier != [0; 16]
            {
                return Some(Self::FileId {
                    volume: info.VolumeSerialNumber,
                    file: info.FileId.Identifier,
                });
            }
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            if unsafe { GetFileInformationByHandle(handle, &mut info) }.is_ok() {
                let file = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
                if file != 0 {
                    return Some(Self::Legacy {
                        volume: info.dwVolumeSerialNumber,
                        file,
                    });
                }
            }
        }
        path.canonicalize().ok().map(Self::Canonical)
    }
}
