use super::*;
use crate::{
    archive::{self, WcxOutput},
    archive_edit::Stamp,
};
use std::collections::{HashMap, HashSet};
use std::io::{Seek, SeekFrom, Write};

fn check(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(io::ErrorKind::Interrupted.into())
    } else {
        Ok(())
    }
}

fn multisz(buf: &mut Vec<u16>, name: &str, dir: bool) {
    buf.extend(name.replace('/', "\\").encode_utf16());
    if dir {
        buf.push(92);
    }
    buf.push(0);
}

pub(super) fn fingerprint(reader: &mut dyn Read, cancel: &AtomicBool) -> io::Result<blake3::Hash> {
    let mut hash = blake3::Hasher::new();
    let mut block = [0; 32768];
    loop {
        check(cancel)?;
        let n = reader.read(&mut block)?;
        if n == 0 {
            return Ok(hash.finalize());
        }
        hash.update(&block[..n]);
    }
}

struct WriteOptions<'a> {
    encrypt: bool,
    output: WcxOutput,
    choose_media: Option<media::Destinations<'a>>,
}

impl Packers {
    pub fn update(
        &self,
        path: &Path,
        entries: &[AddItem],
        removed: Option<&HashSet<String>>,
        stamp: Option<Stamp>,
        encrypt: bool,
        cancel: &AtomicBool,
    ) -> io::Result<()> {
        STAGED.with(|mode| {
            scoped(mode, volume::Access::Single, || {
                self.update_staged(
                    path,
                    entries,
                    removed,
                    stamp,
                    WriteOptions {
                        encrypt,
                        output: WcxOutput::Archive,
                        choose_media: None,
                    },
                    cancel,
                )
            })
        })
    }

    pub fn create_special(
        &self,
        path: &Path,
        entries: &[AddItem],
        output: WcxOutput,
        encrypt: bool,
        cancel: &AtomicBool,
    ) -> io::Result<()> {
        let access = match output {
            WcxOutput::Volumes => volume::Access::Check,
            WcxOutput::Sfx => volume::Access::Single,
            WcxOutput::Archive | WcxOutput::Media => return Err(io::ErrorKind::InvalidInput.into()),
        };
        STAGED.with(|mode| {
            scoped(mode, access, || {
                self.update_staged(
                    path,
                    entries,
                    None,
                    None,
                    WriteOptions {
                        encrypt,
                        output,
                        choose_media: None,
                    },
                    cancel,
                )
            })
        })
    }

    pub fn create_on_media<'a>(
        &self,
        path: &Path,
        entries: &[AddItem],
        encrypt: bool,
        cancel: &AtomicBool,
        choose: &'a mut media::ChooseFolder<'a>,
        written: &'a mut usize,
    ) -> io::Result<()> {
        STAGED.with(|mode| {
            scoped(mode, volume::Access::Check, || {
                self.update_staged(
                    path,
                    entries,
                    None,
                    None,
                    WriteOptions {
                        encrypt,
                        output: WcxOutput::Media,
                        choose_media: Some(media::Destinations { choose, written }),
                    },
                    cancel,
                )
            })
        })
    }

    fn update_staged(
        &self,
        path: &Path,
        entries: &[AddItem],
        removed: Option<&HashSet<String>>,
        stamp: Option<Stamp>,
        options: WriteOptions<'_>,
        cancel: &AtomicBool,
    ) -> io::Result<()> {
        check(cancel)?;
        let WriteOptions {
            encrypt,
            output: format,
            choose_media,
        } = options;
        let special = format != WcxOutput::Archive;
        let volumes = matches!(format, WcxOutput::Volumes | WcxOutput::Media);
        let plugin = if special {
            self.registered(path)
        } else {
            self.find(path)
        }
        .ok_or(io::ErrorKind::Unsupported)?;
        let path = &std::path::absolute(format.destination(path))?;
        if stamp.is_some() && volume::numbered(path).is_some() {
            return Err(io::Error::other(
                "A numbered WCX volume set cannot be updated in place.",
            ));
        }
        if special && choose_media.is_none() {
            match path.symlink_metadata() {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        if volumes {
                            "The volume folder already exists."
                        } else {
                            "The self-extracting archive already exists."
                        },
                    ));
                }
            }
        }
        let verify_target = || -> io::Result<()> {
            if let Some(stamp) = stamp {
                let meta = path.symlink_metadata()?;
                if !meta.is_file()
                    || crate::safe_output::is_reparse(&meta)
                    || Stamp::read(path)? != stamp
                {
                    return Err(io::Error::other(
                        "The archive changed during the operation.",
                    ));
                }
            }
            Ok(())
        };
        verify_target()?;
        archive::validate_tree(entries.iter().map(|e| (e.name.as_str(), e.source.is_dir())))?;
        let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let mut builder = tempfile::Builder::new();
        builder.prefix("mc-wcx-");
        let stage = if choose_media.is_some() {
            // The complete set stays available while destination media are swapped.
            builder.tempdir()?
        } else {
            builder.tempdir_in(parent)?
        };
        let volumes_dir = stage.path().join("volumes");
        let output_dir = if volumes {
            std::fs::create_dir(&volumes_dir)?;
            volumes_dir.as_path()
        } else {
            stage.path()
        };
        let output = output_dir.join(path.file_name().ok_or(io::ErrorKind::InvalidInput)?);
        // Packers that normalize aliases must see the existing archive at the name they update.
        let output = if stamp.is_some() && format == WcxOutput::Archive {
            volume::alias(&output).unwrap_or(output)
        } else {
            output
        };
        let credential =
            super::super::credentials::stage_archive(&plugin.path, &self.ini, &output, path)?;
        if volumes {
            credential.include(&volume::first(&output));
            if let Some(alternate) = volume::alias(&output) {
                credential.include(&alternate);
                credential.include(&volume::first(&alternate));
            }
        }
        let mut archive = crate::win::wide_path(&output);
        let mut expected = HashMap::new();
        let mut files = Vec::new();
        let sources: HashMap<_, _> = entries
            .iter()
            .map(|a| (a.name.as_str(), &a.source))
            .collect();
        let mut retained = HashMap::new();
        if stamp.is_some() {
            std::fs::copy(path, &output)?;
            let original = list_with_cancel(plugin, &self.ini, &output, cancel)?;
            archive::validate_tree(original.iter().map(|e| (e.path.as_str(), e.is_dir)))?;
            let deleted = |name: &str| {
                removed.is_some_and(|set| set.iter().any(|r| archive::within(name, r)))
            };
            // A successful WCX test alone cannot detect an unintended same-size replacement.
            read(
                plugin,
                &self.ini,
                &output,
                &original,
                &|name| !deleted(name) && !sources.contains_key(name),
                &mut |item, reader| {
                    retained.insert(item.path.clone(), fingerprint(reader, cancel)?);
                    Ok(true)
                },
                cancel,
            )?;
            for item in original {
                if deleted(&item.path) {
                    multisz(&mut files, &item.path, item.is_dir);
                } else {
                    expected.insert(item.path, (item.size, item.is_dir));
                }
            }
        }
        let (module, caps) = {
            let _init = CALLS.write().unwrap();
            let module = load(plugin, &self.ini)?;
            let caps = flags(&module, b"GetPackerCaps\0");
            (module, caps)
        };
        let mempack = format != WcxOutput::Sfx
            && path.file_stem().is_some_and(|s| {
                Path::new(s)
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("tar"))
            })
            && caps & 32 != 0;
        let tar = stage
            .path()
            .join(path.file_stem().ok_or(io::ErrorKind::InvalidInput)?);
        if mempack {
            if stamp.is_some() || encrypt || removed.is_some() || volumes {
                return Err(io::ErrorKind::Unsupported.into());
            }
            archive::write_pack_with(
                File::create_new(&tar)?,
                &tar,
                entries,
                &mut |_, _| true,
                cancel,
                &Default::default(),
            )?;
            call(&output, cancel, || pack_tar(&module, &tar, &output, cancel))?;
        } else {
            let _guard = guard(
                &module,
                if removed.is_some() { 0 } else { 2 },
                CALLS.read().unwrap(),
            );
            for (export, cb) in [
                (
                    b"SetProcessDataProcW\0".as_slice(),
                    progress as extern "system" fn(_, _) -> _,
                ),
                (b"SetChangeVolProcW\0", change_volume),
            ] {
                if let Some(f) = module.symbol(export) {
                    let set: SetCallback = unsafe { std::mem::transmute(f) };
                    unsafe { set(windows::Win32::Foundation::INVALID_HANDLE_VALUE.0, cb) };
                }
            }
            if removed.is_some() {
                if caps & 8 == 0 || files.is_empty() {
                    return Err(io::ErrorKind::Unsupported.into());
                }
                files.push(0);
                let delete: unsafe extern "system" fn(*mut u16, *mut u16) -> i32 = unsafe {
                    std::mem::transmute(
                        module
                            .symbol(b"DeleteFilesW\0")
                            .ok_or(io::ErrorKind::Unsupported)?,
                    )
                };
                call(&output, cancel, || {
                    result(unsafe { delete(archive.as_mut_ptr(), files.as_mut_ptr()) })
                })?;
            } else {
                if caps & (if stamp.is_some() { 2 } else { 1 }) == 0 || encrypt && caps & 512 == 0 {
                    return Err(io::Error::other(
                        "The packer does not support this operation.",
                    ));
                }
                let pack: unsafe extern "system" fn(
                    *mut u16,
                    *mut u16,
                    *mut u16,
                    *mut u16,
                    i32,
                ) -> i32 = unsafe {
                    std::mem::transmute(
                        module
                            .symbol(b"PackFilesW\0")
                            .ok_or(io::ErrorKind::Unsupported)?,
                    )
                };
                let inputs = tempfile::tempdir_in(stage.path())?;
                // Special modes let the packer control its options. Isolate its input files.
                let base = entries
                    .first()
                    .and_then(|e| e.source.parent())
                    .filter(|base| {
                        !special && entries.iter().all(|e| base.join(&e.name) == e.source)
                    });
                let mut count = 0;
                for item in entries {
                    check(cancel)?;
                    if !item.name.split('/').all(crate::vfs::valid_file_name) {
                        return Err(io::ErrorKind::InvalidInput.into());
                    }
                    let meta = item.source.symlink_metadata()?;
                    if crate::safe_output::is_reparse(&meta) {
                        return Err(io::Error::other("A WCX input is a link or reparse point."));
                    }
                    if meta.is_dir() && item.source.read_dir()?.next().transpose()?.is_some() {
                        continue;
                    }
                    if base.is_none() {
                        let dest = archive::safe_join(inputs.path(), &item.name)
                            .ok_or(io::ErrorKind::InvalidInput)?;
                        if meta.is_dir() {
                            std::fs::create_dir_all(dest)?;
                        } else {
                            std::fs::create_dir_all(dest.parent().unwrap())?;
                            if special {
                                crate::ops::copy_file_with_progress(
                                    &item.source,
                                    &dest,
                                    cancel,
                                    false,
                                    true,
                                    |_| {},
                                )?;
                            } else {
                                std::fs::copy(&item.source, dest)?;
                            }
                        }
                    }
                    expected.insert(item.name.clone(), (meta.len(), meta.is_dir()));
                    multisz(&mut files, &item.name, meta.is_dir());
                    count += 1;
                }
                if count == 0 || count > 1 && caps & 4 == 0 {
                    return Err(io::ErrorKind::Unsupported.into());
                }
                files.push(0);
                let mut source =
                    crate::win::wide_path(&std::path::absolute(base.unwrap_or(inputs.path()))?);
                if !source.ends_with(&[92, 0]) {
                    source.insert(source.len() - 1, 92);
                }
                let mut run = || {
                    call(&output, cancel, || {
                        result(unsafe {
                            pack(
                                archive.as_mut_ptr(),
                                std::ptr::null_mut(),
                                source.as_mut_ptr(),
                                files.as_mut_ptr(),
                                if encrypt { 6 } else { 2 },
                            )
                        })
                    })
                };
                if volumes {
                    STAGED.with(|mode| scoped(mode, volume::Access::Write, run))?;
                } else {
                    run()?;
                }
            }
        }
        drop(module);
        check(cancel)?;
        let set = if volumes {
            Some(volume::Set::collect(&output, cancel)?)
        } else {
            finish_single_output(&output, stamp.is_none(), mempack.then_some(tar.as_path()))?;
            None
        };
        let primary = set.as_ref().map_or(output.as_path(), volume::Set::primary);
        let sfx_stamp = if format == WcxOutput::Sfx {
            let stamp = Stamp::read(primary)?;
            verify_sfx_executable(primary)?;
            Some(stamp)
        } else {
            None
        };
        let packed = list_with_cancel(plugin, &self.ini, primary, cancel)?;
        archive::validate_tree(packed.iter().map(|e| (e.path.as_str(), e.is_dir)))?;
        if mempack {
            if packed.len() != 1 || packed[0].is_dir || packed[0].size != tar.metadata()?.len() {
                return Err(io::Error::other("The packed TAR stream is incomplete."));
            }
        } else {
            for item in &packed {
                match expected.remove(&item.path) {
                    Some((len, dir)) if dir == item.is_dir && (dir || len == item.size) => {}
                    None if item.is_dir && removed.is_none() => {}
                    _ => {
                        return Err(io::Error::other(
                            "Unexpected member in the staged WCX archive.",
                        ));
                    }
                }
            }
            if !expected.is_empty() {
                return Err(io::Error::other("The packer omitted archive members."));
            }
        }
        test_with_cancel(plugin, &self.ini, primary, cancel)?;
        {
            read(
                plugin,
                &self.ini,
                primary,
                &packed,
                &|_| true,
                &mut |item, reader| {
                    if let Some(hash) = retained.get(&item.path) {
                        if fingerprint(reader, cancel)? != *hash {
                            return Err(io::Error::other("The packer changed an unselected file."));
                        }
                        return Ok(true);
                    }
                    let source = if mempack {
                        &tar
                    } else {
                        *sources
                            .get(item.path.as_str())
                            .ok_or(io::ErrorKind::InvalidData)?
                    };
                    let mut source = File::open(source)?;
                    let mut a = [0u8; 32768];
                    let mut b = [0u8; 32768];
                    loop {
                        check(cancel)?;
                        let n = source.read(&mut a)?;
                        if n == 0 && reader.read(&mut b[..1])? == 0 {
                            break;
                        }
                        reader.read_exact(&mut b[..n])?;
                        if n == 0 || a[..n] != b[..n] {
                            return Err(io::Error::other(
                                "The packed data differs from the original.",
                            ));
                        }
                    }
                    Ok(true)
                },
                cancel,
            )?;
        }
        if let Some(set) = set {
            if let Some(choose) = choose_media {
                let final_archive = media::publish(set, &output, parent, cancel, choose)?;
                return credential.commit_as(Some(&final_archive));
            }
            let final_archive = path.join(set.primary().file_name().unwrap());
            set.publish(&output, path, cancel)?;
            return credential.commit_as(Some(&final_archive));
        }
        File::options().write(true).open(&output)?.sync_all()?;
        if let Some(stamp) = sfx_stamp {
            ordinary(&output)?;
            if Stamp::read(&output)? != stamp {
                return Err(io::Error::other(
                    "The self-extracting archive changed after verification.",
                ));
            }
        }
        check(cancel)?;
        verify_target()?;
        if stamp.is_some() {
            crate::safe_output::replace(&output, path)?;
        } else {
            crate::safe_output::move_new(&output, path).map_err(|error| {
                if format == WcxOutput::Sfx && error.kind() == io::ErrorKind::AlreadyExists {
                    io::Error::new(error.kind(), "The self-extracting archive already exists.")
                } else {
                    error
                }
            })?;
        }
        credential.commit()
    }
}

fn verify_sfx_executable(path: &Path) -> io::Result<()> {
    use windows::Win32::Storage::FileSystem::GetBinaryTypeW;
    use windows::Win32::System::WindowsProgramming::{SCS_32BIT_BINARY, SCS_64BIT_BINARY};
    use windows::core::PCWSTR;

    let path = crate::win::wide_path(&path.canonicalize()?);
    let mut binary_type = 0;
    if unsafe { GetBinaryTypeW(PCWSTR(path.as_ptr()), &mut binary_type) }.is_ok()
        && matches!(binary_type, SCS_32BIT_BINARY | SCS_64BIT_BINARY)
    {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "The packer did not create a Windows self-extracting executable.",
    ))
}

fn finish_single_output(output: &Path, is_new: bool, tar: Option<&Path>) -> io::Result<()> {
    // Some WCX modules replace an extension such as "7zip_zip" with "zip".
    let alias_output = volume::alias(output);
    let mut alternate = None;
    for child in output.parent().unwrap().read_dir()? {
        let path = child?.path();
        if path == output || tar == Some(path.as_path()) {
            continue;
        }
        if is_new && tar.is_none() && alias_output.as_ref() == Some(&path) {
            alternate = Some(path);
        } else {
            return Err(io::Error::other(
                "The packer produced additional files. The archive was not replaced.",
            ));
        }
    }
    if let Some(alternate) = alternate {
        ordinary(&alternate)?;
        crate::safe_output::move_new(&alternate, output)?;
    }
    ordinary(output)
}

fn ordinary(path: &Path) -> io::Result<()> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || crate::safe_output::is_reparse(&meta) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(())
}

fn pack_tar(module: &Module, tar: &Path, output: &Path, cancel: &AtomicBool) -> io::Result<()> {
    type Pump = unsafe extern "system" fn(
        Handle,
        *mut u8,
        i32,
        *mut i32,
        *mut u8,
        i32,
        *mut i32,
        *mut i32,
    ) -> i32;
    let _guard = guard(module, 4, CALLS.read().unwrap());
    let symbol = |name| module.symbol(name).ok_or(io::ErrorKind::Unsupported);
    let start: unsafe extern "system" fn(i32, *mut u16) -> Handle =
        unsafe { std::mem::transmute(symbol(b"StartMemPackW\0")?) };
    let pump: Pump = unsafe { std::mem::transmute(symbol(b"PackToMem\0")?) };
    let done: unsafe extern "system" fn(Handle) -> i32 =
        unsafe { std::mem::transmute(symbol(b"DoneMemPack\0")?) };
    let mut source = File::open(tar)?;
    let mut target = File::create_new(output)?;
    let handle = unsafe {
        start(
            1,
            crate::win::wide_path(Path::new(tar.file_name().unwrap())).as_mut_ptr(),
        )
    };
    if handle.is_null() {
        return Err(io::Error::other("StartMemPackW failed."));
    }
    let run = (|| -> io::Result<()> {
        let mut input = [0u8; 32768];
        let mut out = [0u8; 32768];
        let (mut offset, mut end, mut stalled) = (0usize, 0usize, 0);
        loop {
            check(cancel)?;
            if offset == end {
                end = source.read(&mut input)?;
                offset = 0;
            }
            let (mut taken, mut written, mut seek) = (0, 0, 0);
            let len = (end - offset) as i32;
            let rc = unsafe {
                pump(
                    handle,
                    input[offset..].as_mut_ptr(),
                    len,
                    &mut taken,
                    out.as_mut_ptr(),
                    out.len() as i32,
                    &mut written,
                    &mut seek,
                )
            };
            if rc != 1 {
                result(rc)?;
            }
            if !(0..=len).contains(&taken) || !(0..=out.len() as i32).contains(&written) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            offset += taken as usize;
            if seek != 0 {
                target.seek(SeekFrom::Current(seek as i64))?;
            }
            target.write_all(&out[..written as usize])?;
            if rc == 1 {
                if offset != end || source.read(&mut input[..1])? != 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                return Ok(());
            }
            if taken == 0 && written == 0 {
                stalled += 1;
            } else {
                stalled = 0;
            }
            if stalled > 1024 {
                return Err(io::Error::other("PackToMem made no progress."));
            }
        }
    })();
    let closed = unsafe { done(handle) };
    run.and(result(closed))
}

#[test]
fn wcx_optional_exports_search_modify_delete_and_partial_memory_input() -> io::Result<()> {
    use crate::plugins::tests::build_fixture_with;
    let dir = tempfile::tempdir()?;
    let mut plugin = Plugin::new(
        build_fixture_with(dir.path(), &["--cfg", "extended"]),
        Kind::Packer,
        true,
    );
    plugin.archive_extension = "mcd".into();
    let ini = dir.path().join("config.ini");
    let packers = Packers::new(std::slice::from_ref(&plugin), &ini);
    let probe = plugin.load()?;
    configure(&plugin, &ini)?;
    let path = dir.path().join("пример.mcd");
    let other = dir.path().join("test.unknown");
    std::fs::write(&path, "keep.txt")?;
    std::fs::copy(&path, &other)?;
    assert!(!packers.can_enter(&path));
    assert_eq!(packers.open(&other, None)?.items[0].path, "keep.txt");
    let file = dir.path().join("input");
    std::fs::write(&file, b"sample")?;
    let add = AddItem {
        source: file.clone(),
        name: "new/中文.txt".into(),
    };
    let cancel = AtomicBool::new(false);
    let stamp = Stamp::read(&path)?;
    packers.update(&path, &[add], None, Some(stamp), true, &cancel)?;
    assert_eq!(packers.open(&path, None)?.items.len(), 2);
    let mut q = crate::search::Criteria::default().query().unwrap();
    q.packers = std::sync::Arc::new(packers.clone());
    q.text = Some("sample".into());
    let (hits, errors) =
        crate::search::scan_archive_members(&path, &q, &cancel, &Default::default());
    assert_eq!((hits.len(), errors), (2, 0));
    hits[0].read(&cancel)?;
    let removed = HashSet::from(["new".to_owned()]);
    assert!(
        packers
            .update(&path, &[], Some(&removed), Some(stamp), false, &cancel)
            .is_err()
    );
    packers.update(
        &path,
        &[],
        Some(&removed),
        Some(Stamp::read(&path)?),
        false,
        &cancel,
    )?;
    assert_eq!(std::fs::read_to_string(&path)?, "keep.txt");
    let bad = dir.path().join("bad");
    std::fs::write(&bad, b"broken")?;
    let add = AddItem {
        source: bad,
        name: "keep.txt".into(),
    };
    assert!(
        packers
            .update(
                &path,
                &[add],
                None,
                Some(Stamp::read(&path)?),
                false,
                &cancel
            )
            .is_err()
    );
    assert_eq!(std::fs::read_to_string(&path)?, "keep.txt");
    let add = AddItem {
        source: file.clone(),
        name: "corrupt-other.txt".into(),
    };
    let error = packers
        .update(
            &path,
            &[add],
            None,
            Some(Stamp::read(&path)?),
            false,
            &cancel,
        )
        .unwrap_err();
    assert!(error.to_string().contains("unselected"));
    assert_eq!(std::fs::read_to_string(&path)?, "keep.txt");
    let tar = dir.path().join("data.tar");
    let compressed = dir.path().join("data.tar.mcd");
    std::fs::write(&tar, vec![42u8; 70000])?;
    pack_tar(&plugin.load()?, &tar, &compressed, &cancel)?;
    assert_eq!(std::fs::read(tar)?, std::fs::read(compressed)?);
    let output = dir.path().join("unicode.tar.mcd");
    let add = AddItem {
        source: file,
        name: "данные.txt".into(),
    };
    packers.update(&output, &[add], None, None, false, &cancel)?;
    assert_eq!(packers.test(&output)?, 1);
    let tar = dir.path().join("unwrapped.tar");
    std::fs::copy(&output, &tar)?;
    assert_eq!(
        crate::archive::ArchiveIndex::open(&tar)?.items[0].path,
        "данные.txt"
    );
    let events = probe.symbol(b"FixtureCallbacks\0").unwrap();
    assert_eq!(unsafe { events() }, 1 | 2 | 4);
    Ok(())
}
