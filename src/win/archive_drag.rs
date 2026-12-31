//! Delayed file-drop data for dragging archive entries into Windows applications.

use crate::ops::{CopyPolicy, Dest, Job, OpKind, OpRequest, OverwriteMode, Source, TransferBehavior};
use crate::plugins::packer::Packers;
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, atomic::{AtomicBool, Ordering}};
use std::time::Duration;
use tempfile::TempDir;
use windows::Win32::{
    Foundation::{DV_E_FORMATETC, DV_E_TYMED, E_FAIL, E_NOTIMPL, E_OUTOFMEMORY, HWND, OLE_E_ADVISENOTSUPPORTED, S_OK},
    System::{
        Com::{DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IDataObject, IDataObject_Impl,
            IEnumFORMATETC, IEnumSTATDATA, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL},
        Ole::CF_HDROP,
    },
    UI::{Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE}, Shell::SHCreateStdEnumFmtEtc},
};
use windows_core::{BOOL, HRESULT, Ref};

struct Prepared {
    directory: TempDir,
    bytes: Vec<u8>,
}

struct State {
    sources: Vec<Source>,
    packers: Packers,
    temp: PathBuf,
    prepared: OnceLock<io::Result<Prepared>>,
    accepted: AtomicBool,
}

impl Drop for State {
    fn drop(&mut self) {
        if self.accepted.load(Ordering::Relaxed) && let Some(Ok(prepared)) = self.prepared.take() {
            // A receiving editor may open the paths after OLE has returned.
            let _ = prepared.directory.keep();
        }
    }
}

pub(crate) fn start(hwnd: HWND, sources: Vec<Source>, packers: Packers, right: bool) -> Result<u32, String> {
    let Some(Source::Archive { archive, .. }) = sources.first() else { return Ok(0) };
    if !sources.iter().all(|source| matches!(source, Source::Archive { archive: path, .. } if path == archive)) {
        return Err("Select entries from one archive.".into());
    }
    let state = Arc::new(State {
        sources, packers, temp: std::env::temp_dir(), prepared: OnceLock::new(), accepted: AtomicBool::new(false),
    });
    let data: IDataObject = FileDrop(state.clone()).into();
    let result = super::drag_data_out(hwnd, &data, right, super::DROPEFFECT_COPY);
    state.accepted.store(matches!(result, Ok(super::DROPEFFECT_COPY)), Ordering::Relaxed);
    match state.prepared.get() {
        Some(Err(error)) if error.kind() == io::ErrorKind::Interrupted => Ok(0),
        Some(Err(error)) => Err(error.to_string()),
        _ => result,
    }
}

fn prepare(sources: Vec<Source>, packers: Packers, temp: &Path, cancelled: impl Fn() -> bool) -> io::Result<Prepared> {
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let directory = tempfile::Builder::new().prefix("mcommander-drag-").tempdir_in(temp)?;
    let mut names = HashSet::with_capacity(sources.len());
    let mut paths = Vec::with_capacity(sources.len());
    for source in &sources {
        let name = source.name();
        if !names.insert(name.to_lowercase()) {
            return Err(io::Error::other(format!("Multiple archive entries have the name {name}.")));
        }
        let path = crate::archive::safe_join(directory.path(), &name)
            .ok_or_else(|| io::Error::other(format!("Unsafe archive entry name: {name}")))?;
        paths.push(path);
    }
    let job = Job::start_controlled(0, OpRequest {
        kind: OpKind::Copy, sources, dest: Some(Dest::Dir(directory.path().to_owned())), mask: "*.*".into(),
    }, egui::Context::default(), None, None, CopyPolicy {
        packers, transfer: TransferBehavior { overwrite: Some(OverwriteMode::Skip), ..Default::default() }, ..Default::default()
    });
    let mut interaction_required = false;
    loop {
        let progress = job.progress();
        if progress.finished {
            if interaction_required {
                return Err(io::Error::other("Extract these entries in MCommander before dragging them out."));
            }
            if let Some(error) = progress.errors.into_iter().next() {
                return Err(io::Error::other(error));
            }
            if progress.cancelled || cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if progress.transfer_skipped || paths.iter().any(|path| !path.exists()) {
                return Err(io::Error::other("Some of the selected archive entries could not be extracted."));
            }
            break;
        }
        interaction_required |= progress.admin_request.is_some() || progress.conflict.is_some()
            || progress.confirmation.is_some() || progress.volume.is_some();
        if interaction_required || cancelled() {
            job.cancel();
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    Ok(Prepared { bytes: super::file_drop_bytes(&paths), directory })
}

fn format() -> FORMATETC {
    FORMATETC { cfFormat: CF_HDROP.0, lindex: -1, dwAspect: DVASPECT_CONTENT.0,
        tymed: TYMED_HGLOBAL.0 as u32, ..Default::default() }
}

#[windows_core::implement(IDataObject)]
struct FileDrop(Arc<State>);

impl IDataObject_Impl for FileDrop_Impl {
    fn GetData(&self, requested: *const FORMATETC) -> windows_core::Result<STGMEDIUM> {
        self.QueryGetData(requested).ok()?;
        let prepared = self.0.prepared.get_or_init(|| prepare(
            self.0.sources.clone(), self.0.packers.clone(), &self.0.temp,
            || unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) < 0 },
        )).as_ref().map_err(|_| E_FAIL)?;
        let memory = unsafe { super::global_from_bytes(&prepared.bytes) }.ok_or(E_OUTOFMEMORY)?;
        Ok(STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: memory }, ..Default::default() })
    }

    fn QueryGetData(&self, requested: *const FORMATETC) -> HRESULT {
        let Some(requested) = (unsafe { requested.as_ref() }) else { return DV_E_FORMATETC };
        let offered = format();
        if requested.cfFormat != offered.cfFormat || requested.dwAspect != offered.dwAspect || requested.lindex != offered.lindex {
            DV_E_FORMATETC
        } else if requested.tymed & offered.tymed == 0 {
            DV_E_TYMED
        } else {
            S_OK
        }
    }

    fn EnumFormatEtc(&self, direction: u32) -> windows_core::Result<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        unsafe { SHCreateStdEnumFmtEtc(&[format()]) }
    }

    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> windows_core::Result<()> {
        Err(DV_E_TYMED.into())
    }
    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, _: *mut FORMATETC) -> HRESULT { E_NOTIMPL }
    fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> windows_core::Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn DUnadvise(&self, _: u32) -> windows_core::Result<()> { Err(OLE_E_ADVISENOTSUPPORTED.into()) }
    fn EnumDAdvise(&self) -> windows_core::Result<IEnumSTATDATA> { Err(OLE_E_ADVISENOTSUPPORTED.into()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Write, os::windows::ffi::OsStringExt, time::Instant};
    use windows::Win32::{
        Foundation::POINTL,
        System::{
            Ole::{DROPEFFECT, IDropTarget, OleInitialize, OleUninitialize, ReleaseStgMedium},
            SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS},
        },
        UI::Shell::{DragQueryFileW, HDROP},
    };

    fn fixture(base: &Path) -> PathBuf {
        let archive = base.join("пример.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        for (name, bytes) in [
            ("внутри/первый файл.txt", b"first".as_slice()),
            ("внутри/second.txt", b"second"),
            ("внутри/папка/child.txt", b"nested"),
            ("внутри/unselected.txt", b"unselected"),
        ] {
            zip.start_file(name, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.add_directory("внутри/папка/empty/", options).unwrap();
        zip.finish().unwrap();
        archive
    }

    fn source(archive: &Path, inner: &str, is_dir: bool) -> Source {
        Source::Archive { archive: archive.to_owned(), inner: inner.into(), is_dir }
    }

    fn object(archive: &Path, temp: &Path) -> (Arc<State>, IDataObject) {
        let state = Arc::new(State {
            sources: vec![
                source(archive, "внутри/первый файл.txt", false),
                source(archive, "внутри/second.txt", false),
                source(archive, "внутри/папка", true),
            ],
            packers: Packers::default(),
            temp: temp.to_owned(),
            prepared: OnceLock::new(),
            accepted: AtomicBool::new(false),
        });
        let data = FileDrop(state.clone()).into();
        (state, data)
    }

    fn paths(data: &IDataObject) -> Vec<PathBuf> {
        unsafe {
            let mut medium = data.GetData(&format()).unwrap();
            let drop = HDROP(medium.u.hGlobal.0);
            let paths = (0..DragQueryFileW(drop, u32::MAX, None)).map(|index| {
                let mut wide = vec![0; DragQueryFileW(drop, index, None) as usize + 1];
                let length = DragQueryFileW(drop, index, Some(&mut wide)) as usize;
                PathBuf::from(std::ffi::OsString::from_wide(&wide[..length]))
            }).collect();
            ReleaseStgMedium(&mut medium);
            paths
        }
    }

    #[test]
    fn archive_drag_delays_extraction_and_keeps_paths_for_the_receiving_program() {
        let dir = tempfile::tempdir().unwrap();
        let archive = fixture(dir.path());
        let original = fs::read(&archive).unwrap();
        let (state, data) = object(&archive, dir.path());
        unsafe { data.QueryGetData(&format()).ok().unwrap() };
        assert!(state.prepared.get().is_none());
        let files = paths(&data);
        assert_eq!(files, paths(&data));
        assert_eq!(files.len(), 3);
        assert_eq!(files[0].file_name().unwrap(), "первый файл.txt");
        assert_eq!(fs::read(&files[0]).unwrap(), b"first");
        assert_eq!(fs::read(&files[1]).unwrap(), b"second");
        assert_eq!(fs::read(files[2].join("child.txt")).unwrap(), b"nested");
        assert!(files[2].join("empty").is_dir());
        assert!(!files[0].with_file_name("unselected.txt").exists());
        state.accepted.store(true, Ordering::Relaxed);
        drop(data);
        drop(state);
        assert_eq!(fs::read(&files[0]).unwrap(), b"first");
        assert_eq!(fs::read(archive).unwrap(), original);
    }

    #[test]
    fn archive_drag_cleans_up_on_cancel_or_incomplete_extraction() {
        let dir = tempfile::tempdir().unwrap();
        let temp = tempfile::tempdir_in(dir.path()).unwrap();
        let archive = fixture(dir.path());
        let original = fs::read(&archive).unwrap();
        let (state, data) = object(&archive, temp.path());
        let staged = paths(&data);
        assert!(staged.iter().all(|path| path.exists()));
        drop(data);
        drop(state);
        assert!(staged.iter().all(|path| !path.exists()));

        let member = source(&archive, "внутри/second.txt", false);
        let cancelled = std::cell::Cell::new(false);
        let result = prepare(vec![member.clone()], Packers::default(), temp.path(), || cancelled.replace(true));
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::Interrupted));
        let result = prepare(vec![member, source(&archive, "absent.txt", false)], Packers::default(), temp.path(), || false);
        assert!(result.is_err());
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
        assert_eq!(fs::read(archive).unwrap(), original);
    }

    #[test]
    fn archive_drag_delivers_multiple_members_to_the_explorer_drop_target() {
        let dir = tempfile::tempdir().unwrap();
        let archive = fixture(dir.path());
        let original = fs::read(&archive).unwrap();
        let target_path = dir.path().join("destination");
        fs::create_dir(&target_path).unwrap();
        fs::write(target_path.join("keep.txt"), b"keep").unwrap();
        let (state, data) = object(&archive, dir.path());
        unsafe {
            OleInitialize(None).unwrap();
            let result = super::super::with_shell_items(std::slice::from_ref(&target_path), |folder, ids| {
                let target: IDropTarget = folder.GetUIObjectOf(HWND::default(), ids, None)?;
                let mut effect = DROPEFFECT(super::super::DROPEFFECT_COPY);
                target.DragEnter(&data, MK_LBUTTON, POINTL::default(), &mut effect)?;
                assert_eq!(effect.0, super::super::DROPEFFECT_COPY);
                target.Drop(&data, MODIFIERKEYS_FLAGS::default(), POINTL::default(), &mut effect)?;
                assert_eq!(effect.0, super::super::DROPEFFECT_COPY);
                Ok(())
            });
            OleUninitialize();
            result.unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(8);
        for (name, bytes) in [
            ("первый файл.txt", b"first".as_slice()),
            ("second.txt", b"second"),
            ("папка/child.txt", b"nested"),
            ("keep.txt", b"keep"),
        ] {
            while !fs::read(target_path.join(name)).is_ok_and(|data| data == bytes) {
                assert!(Instant::now() < deadline, "Expected copied fixture {name}");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        assert!(!target_path.join("unselected.txt").exists());
        assert_eq!(fs::read(archive).unwrap(), original);
        drop(data);
        drop(state);
    }
}
