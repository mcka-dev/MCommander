use super::session::{Session, cancelled, path_buffer};
use crate::plugins::content::{
    Field, Reference, decode_value,
    operations::{buffer, encode},
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};
use windows::Win32::{Foundation::FILETIME, Graphics::Gdi::HBITMAP};

fn wide(s: &[u16]) -> Option<String> {
    String::from_utf16(&s[..s.iter().position(|v| *v == 0)?]).ok()
}

#[derive(Default, Clone)]
pub(crate) struct Metadata {
    pub fields: Arc<[Field]>,
    pub view: Option<Arc<crate::custom_columns::Set>>,
    pub background: i32,
}

impl Session {
    pub(super) fn metadata(&self) -> Metadata {
        type Int = unsafe extern "system" fn(i32) -> i32;
        type Fields = unsafe extern "system" fn(i32, *mut u8, *mut u8, i32) -> i32;
        type DefaultView = unsafe extern "system" fn(*mut u16, *mut u16, *mut u16, *mut u16, i32) -> i32;
        let mut info = Metadata::default();
        if let Some(f) = self.module.symbol(b"FsGetBackgroundFlags\0") {
            let get: unsafe extern "system" fn() -> i32 = unsafe { std::mem::transmute(f) };
            info.background = unsafe { get() } & 7;
        }
        let Some(f) = self.module.symbol(b"FsContentGetSupportedField\0") else {
            return info;
        };
        let enumerate: Fields = unsafe { std::mem::transmute(f) };
        let sort = self
            .module
            .symbol(b"FsContentGetDefaultSortOrder\0")
            .map(|f| unsafe { std::mem::transmute::<_, Int>(f) });
        let flags = self
            .module
            .symbol(b"FsContentGetSupportedFieldFlags\0")
            .map(|f| unsafe { std::mem::transmute::<_, Int>(f) })
            .filter(|f| unsafe { f(-1) != 0 });
        let mut fields = Vec::new();
        for index in 0..1024 {
            let mut name = [0; 1024];
            let mut units = [0; 1024];
            let kind = unsafe { enumerate(index, name.as_mut_ptr(), units.as_mut_ptr(), 1024) };
            if kind <= 0 {
                break;
            }
            let name = crate::plugins::content::ansi_text(&name);
            let units = crate::plugins::content::ansi_text(&units)
                .split('|')
                .filter(|v| !v.is_empty() && kind != 7)
                .map(str::to_owned)
                .collect();
            fields.push(Field {
                index,
                kind,
                name,
                units,
                operators: vec![],
                descending: sort.is_some_and(|f| unsafe { f(index) == -1 }),
                flags: flags.map_or(0, |f| unsafe { f(index) }),
            });
        }
        info.fields = fields.into();
        if let Some(f) = self.module.symbol(b"FsContentGetDefaultViewW\0") {
            let get: DefaultView = unsafe { std::mem::transmute(f) };
            let mut data = [[0u16; 4096]; 4];
            if unsafe {
                get(
                    data[0].as_mut_ptr(),
                    data[1].as_mut_ptr(),
                    data[2].as_mut_ptr(),
                    data[3].as_mut_ptr(),
                    4096,
                )
            } != 0
            {
                info.view =
                    crate::custom_columns::Set::wfx(data.map(|s| wide(&s).unwrap_or_default())).map(Arc::new);
            }
        }
        info
    }

    pub(super) fn local(&self, name: &str) -> Option<PathBuf> {
        let links: unsafe extern "system" fn() -> i32 =
            unsafe { std::mem::transmute(self.module.symbol(b"FsLinksToLocalFiles\0")?) };
        if unsafe { links() } == 0 {
            return None;
        }
        let get: unsafe extern "system" fn(*mut u16, i32) -> i32 =
            unsafe { std::mem::transmute(self.module.symbol(b"FsGetLocalNameW\0")?) };
        let mut data = path_buffer(name).ok()?;
        if unsafe { get(data.as_mut_ptr(), data.len() as i32) } == 0 {
            return None;
        }
        let path = PathBuf::from(wide(&data)?);
        (path.is_absolute() && path.is_file()).then_some(path)
    }

    pub(super) fn preview(&self, name: &str, size: i32) -> Option<crate::win::IconImage> {
        type Preview = unsafe extern "system" fn(*mut u16, i32, i32, *mut HBITMAP) -> i32;
        let mut path = path_buffer(name).ok()?;
        let mut bitmap = HBITMAP::default();
        if let Some(f) = self.module.symbol(b"FsGetPreviewBitmapW\0") {
            let get: Preview = unsafe { std::mem::transmute(f) };
            match unsafe { get(path.as_mut_ptr(), size, size, &mut bitmap) } & !256 {
                1 => return crate::win::take_thumbnail(bitmap),
                code @ (2 | 3) => {
                    let name = wide(&path)?;
                    let file = Path::new(&name);
                    if !file.is_absolute() {
                        return None;
                    }
                    let image = crate::win::shell_thumbnail(file, size);
                    if code == 3
                        && let Ok(temp) = std::env::temp_dir().canonicalize()
                        && let Ok(real) = file.canonicalize()
                        && real.starts_with(temp)
                        && file
                            .symlink_metadata()
                            .is_ok_and(|m| m.is_file() && !crate::safe_output::is_reparse(&m))
                    {
                        let _ = std::fs::remove_file(file);
                    }
                    return image;
                }
                _ => {}
            }
        }
        crate::win::shell_thumbnail(&self.local(name)?, size)
    }

    pub(super) fn content(&self, name: &str, r: &Reference) -> Option<String> {
        self.field_value(name, r, true).map(|v| v.to_string())
    }

    pub(crate) fn field_value(
        &self,
        name: &str,
        r: &Reference,
        display: bool,
    ) -> Option<crate::plugins::content::Value> {
        type Get = unsafe extern "system" fn(*mut u16, i32, i32, *mut u8, i32, i32) -> i32;
        let f = self
            .info
            .fields
            .iter()
            .find(|f| f.name.eq_ignore_ascii_case(&r.field))?;
        let unit = match &r.unit {
            Some(u) => f.units.iter().position(|v| v.eq_ignore_ascii_case(u))? as i32,
            None => 0,
        };
        let get: Get = unsafe { std::mem::transmute(self.module.symbol(b"FsContentGetValueW\0")?) };
        let mut path = path_buffer(name).ok()?;
        let mut data = [0u64; 1024];
        let buf = buffer(&mut data);
        let rc = unsafe { get(path.as_mut_ptr(), f.index, unit, buf.as_mut_ptr(), 8192, 0) };
        if cancelled() || rc == 0 {
            if let Some(stop) = self.module.symbol(b"FsContentStopGetValueW\0") {
                let stop: unsafe extern "system" fn(*mut u16) = unsafe { std::mem::transmute(stop) };
                unsafe { stop(path.as_mut_ptr()) };
            }
            return None;
        }
        if display {
            crate::plugins::content::decode_display(rc, buf, true)
        } else {
            decode_value(rc, buf)
        }
    }

    pub(crate) fn attributes(&self, name: &str, attr: Option<u32>, modified: Option<i64>) -> io::Result<()> {
        type Attr = unsafe extern "system" fn(*mut u16, u32) -> i32;
        type Time =
            unsafe extern "system" fn(*mut u16, *const FILETIME, *const FILETIME, *const FILETIME) -> i32;
        let set_attr = attr
            .map(|_| self.symbol(b"FsSetAttrW\0"))
            .transpose()?
            .map(|f| unsafe { std::mem::transmute::<_, Attr>(f) });
        let set_time = modified
            .map(|_| self.symbol(b"FsSetTimeW\0"))
            .transpose()?
            .map(|f| unsafe { std::mem::transmute::<_, Time>(f) });
        let mut path = path_buffer(name)?;
        if let Some((set, t)) = set_time.zip(modified) {
            let t = FILETIME {
                dwHighDateTime: (t >> 32) as u32,
                dwLowDateTime: t as u32,
            };
            if unsafe { set(path.as_mut_ptr(), std::ptr::null(), std::ptr::null(), &t) } == 0 {
                return Err(io::Error::other("Could not change modification time."));
            }
        }
        if let Some((set, a)) = set_attr.zip(attr)
            && unsafe { set(path.as_mut_ptr(), a) } == 0
        {
            return Err(io::Error::other("Could not change attributes."));
        }
        Ok(())
    }

    pub(crate) fn write_content(
        &self,
        names: &[String],
        index: i32,
        unit: i32,
        text: &str,
    ) -> io::Result<()> {
        type Set = unsafe extern "system" fn(*mut u16, i32, i32, i32, *mut u8, i32) -> i32;
        let f = self
            .info
            .fields
            .iter()
            .find(|f| f.index == index && f.flags & 1 != 0)
            .ok_or(io::ErrorKind::Unsupported)?;
        let set: Set = unsafe { std::mem::transmute(self.symbol(b"FsContentSetValueW\0")?) };
        let mut words = [0; 1024];
        encode(f.kind, text, buffer(&mut words))?;
        let result = names.iter().try_for_each(|name| {
            if cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let mut path = path_buffer(name)?;
            let mut copy = words;
            let rc = unsafe {
                set(
                    path.as_mut_ptr(),
                    index,
                    unit,
                    f.kind,
                    buffer(&mut copy).as_mut_ptr(),
                    3,
                )
            };
            if rc == 0 {
                Ok(())
            } else {
                Err(io::Error::other(format!("{name}: WFX write failed ({rc})")))
            }
        });
        unsafe {
            set(std::ptr::null_mut(), -1, 0, 0, std::ptr::null_mut(), 0);
        }
        result
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.background {
            return;
        }
        if let Some(f) = self.module.symbol(b"FsContentPluginUnloading\0") {
            let unload: unsafe extern "system" fn() = unsafe { std::mem::transmute(f) };
            unsafe { unload() };
        }
    }
}

#[test]
fn wfx_default_view_preview_attributes_edit_move_and_delete() -> io::Result<()> {
    use crate::plugins::{
        Kind, Plugin,
        filesystem::{Execution, Transfer},
        tests::build_fixture_with,
    };
    use crate::vfs::Location;
    let tmp = tempfile::tempdir()?;
    let path = build_fixture_with(tmp.path(), &["--cfg", "extended"]);
    let plugin = Plugin::new(path.clone(), Kind::FileSystem, true);
    let session = Session::open(&plugin, &tmp.path().join("mc.ini"))?;
    assert_eq!(session.info.background, 7);
    assert!(session.info.view.is_some() && session.info.fields[0].descending);
    let name = "\\данные.txt";
    let column = Reference {
        plugin: "<fs>".into(),
        field: "Info".into(),
        unit: None,
    };
    assert_eq!(session.content(name, &column).as_deref(), Some("Пример"));
    session.attributes(name, Some(32), Some(77))?;
    assert!(session.attributes(name, Some(1), None).is_err());
    session.write_content(&[name.into()], 0, 0, "Образец")?;
    assert!(session.write_content(&[name.into()], 0, 0, "bad").is_err());
    assert_eq!(session.local("\\mapped"), Some(std::env::current_exe()?));
    assert_eq!(session.preview(name, 32).unwrap().width, 2);
    let rows = super::list_session(&session, "fixture", "\\", &Default::default())?;
    let entry = rows.iter().find(|r| r.name == "данные.txt").unwrap().clone();
    assert!(matches!(
        session.fetch_temp("\\mapped", &entry, Some(true))?,
        Execution::MappedFile { .. }
    ));
    session.rename(name, "\\新.txt", &entry, true)?;
    assert!(session.rename(name, "\\新.txt", &entry, false).is_err());
    session.disconnect("\\сервер")?;
    assert_eq!(session.content("\\slow", &column), None);
    let folder = rows.iter().find(|r| r.name == "cache").unwrap();
    let ignore = crate::ignore_list::IgnoreList::parse("fixture:*.txt");
    assert!(session.delete_tree("fixture", "\\", folder, &ignore, 0).is_err());
    session.delete_tree("fixture", "\\", folder, &Default::default(), 0)?;
    let remote = Location::Wfx {
        module: Arc::new(path),
        title: Arc::from("Demo"),
        dir: "\\".into(),
    };
    let local = Location::fs(tmp.path());
    let transfer = Transfer {
        source: remote.clone(),
        target: local.clone(),
        moving: true,
        entries: vec![entry.clone()],
        ignore: Arc::default(),
        options: Default::default(),
    };
    assert_eq!(transfer.background_mode(7), Some(false));
    assert_eq!(transfer.background_mode(2), None);
    assert_eq!(transfer.background_mode(1), Some(true));
    transfer.start(&session, true)?;
    assert_eq!(std::fs::read(tmp.path().join(entry.name))?, b"fixture");
    let mut file = folder.clone();
    file.is_dir = false;
    file.name = "received.txt".into();
    let dest = tmp.path().join(&file.name);
    std::fs::write(&dest, b"upload")?;
    let mut target = remote;
    if let Location::Wfx { dir, .. } = &mut target {
        *dir = "\\New connection\\".into();
    }
    assert!(
        Transfer {
            source: local,
            target,
            moving: true,
            entries: vec![file],
            ignore: Arc::default(),
            options: Default::default(),
        }
        .run(&session)
        .is_err()
    );
    assert_eq!(std::fs::read(dest)?, b"upload");
    let probe = plugin.load()?;
    let events = probe.symbol(b"FixtureCallbacks\0").unwrap();
    assert_eq!(unsafe { events() }, 8 | 16 | 32 | 128);
    drop(session);
    assert_eq!(unsafe { events() }, 8 | 16 | 32 | 64 | 128);
    Ok(())
}
