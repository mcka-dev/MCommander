use super::*;
use std::os::windows::fs::MetadataExt;
use windows::Win32::Foundation::HWND;

type Get = unsafe extern "system" fn(*mut u16, i32, i32, *mut u8, i32, i32) -> i32;
type Set = unsafe extern "system" fn(*const u16, i32, i32, i32, *mut u8, i32) -> i32;

#[repr(C)]
struct SearchText {
    ansi: *const u8,
    wide: *const u16,
    lossy: i32,
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidInput.into()
}

pub(crate) fn encode(kind: i32, text: &str, out: &mut [u8]) -> io::Result<()> {
    use chrono::{Datelike, Timelike};
    if text.contains('\0') {
        return Err(invalid());
    }
    let bytes = match kind {
        1 => text.parse::<i32>().map_err(|_| invalid())?.to_ne_bytes().to_vec(),
        2 => text.parse::<i64>().map_err(|_| invalid())?.to_ne_bytes().to_vec(),
        3 => text
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or_else(invalid)?
            .to_ne_bytes()
            .to_vec(),
        4 => {
            let d = chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").map_err(|_| invalid())?;
            [
                u16::try_from(d.year()).map_err(|_| invalid())?,
                d.month() as u16,
                d.day() as u16,
            ]
            .into_iter()
            .flat_map(u16::to_ne_bytes)
            .collect()
        }
        5 => {
            let t = chrono::NaiveTime::parse_from_str(text, "%H:%M:%S").map_err(|_| invalid())?;
            [t.hour() as u16, t.minute() as u16, t.second() as u16]
                .into_iter()
                .flat_map(u16::to_ne_bytes)
                .collect()
        }
        6 => match text.to_ascii_lowercase().as_str() {
            "1" | "true" => 1i32,
            "0" | "false" => 0,
            _ => return Err(invalid()),
        }
        .to_ne_bytes()
        .to_vec(),
        7 | 8 => {
            let mut s = crate::params::legacy_encode(text, false);
            if ansi_text(&s) != text {
                return Err(invalid());
            }
            s.push(0);
            s
        }
        10 => crate::attributes::parse_time(text)
            .map_err(io::Error::other)?
            .to_ne_bytes()
            .to_vec(),
        11 => text
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_ne_bytes)
            .collect(),
        _ => return Err(invalid()),
    };
    out.get_mut(..bytes.len())
        .ok_or_else(invalid)?
        .copy_from_slice(&bytes);
    Ok(())
}

pub(crate) fn buffer(words: &mut [u64; 1024]) -> &mut [u8] {
    unsafe { std::slice::from_raw_parts_mut(words.as_mut_ptr().cast(), 8192) }
}

impl Reader {
    pub(crate) fn search(
        &self,
        path: &Path,
        p: &Predicate,
        cancel: &AtomicBool,
        mut test: impl FnMut(&str) -> io::Result<bool>,
    ) -> io::Result<Option<bool>> {
        use Comparison::*;
        let f = self
            .fields
            .iter()
            .find(|f| f.name.eq_ignore_ascii_case(&p.field.field))
            .ok_or_else(invalid)?;
        let full = matches!(f.kind, 9 | 12);
        if !full && f.flags & (32 | 64) == 0 {
            return Ok(None);
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if !self.accepts(path)? {
            return Ok(Some(false));
        }
        let mut path = crate::win::wide_path(path);
        let _call = MODULE_CALL.lock().unwrap();
        let module = self.module.as_ref().unwrap();
        let mut data = [0u64; 1024];
        let buf = buffer(&mut data);
        if f.flags & 32 != 0 {
            let op = if let Custom(n) = p.op {
                if n as usize >= f.operators.len() {
                    return Err(invalid());
                }
                n as i32
            } else {
                let ops: &[_] = match f.kind {
                    6 => &[Equal],
                    7 => &[Equal, NotEqual],
                    8 | 11 => &[
                        Contains,
                        NotContains,
                        ContainsCase,
                        NotContainsCase,
                        Equal,
                        NotEqual,
                        EqualCase,
                        NotEqualCase,
                        Regex,
                        NotRegex,
                    ],
                    9 | 12 => &[
                        Contains,
                        NotContains,
                        ContainsCase,
                        NotContainsCase,
                        Regex,
                        NotRegex,
                    ],
                    _ => &[Greater, Less, GreaterEqual, LessEqual, Equal, NotEqual],
                };
                if !f.operators.is_empty() {
                    return Err(invalid());
                }
                ops.iter().position(|op| *op == p.op).ok_or_else(invalid)? as i32
            };
            let unit = match &p.field.unit {
                Some(u) => f
                    .units
                    .iter()
                    .position(|v| v.eq_ignore_ascii_case(u))
                    .ok_or_else(invalid)? as i32,
                None => 0,
            };
            type Find = unsafe extern "system" fn(*mut u16, i32, i32, i32, i32, i32, *mut u8) -> i32;
            let find: Find = unsafe {
                std::mem::transmute(
                    module
                        .symbol(b"ContentFindValueW\0")
                        .ok_or(io::ErrorKind::Unsupported)?,
                )
            };
            let mut ansi;
            let wide;
            let mut text;
            let (kind, ptr) = if matches!(f.kind, 8 | 9 | 11 | 12) {
                if p.value.contains('\0') {
                    return Err(invalid());
                }
                ansi = crate::params::legacy_encode(&p.value, false);
                ansi.push(0);
                wide = p.value.encode_utf16().chain([0]).collect::<Vec<_>>();
                text = SearchText {
                    ansi: ansi.as_ptr(),
                    wide: wide.as_ptr(),
                    lossy: i32::from(ansi_text(&ansi) != p.value),
                };
                (if full { 12 } else { 11 }, std::ptr::addr_of_mut!(text).cast())
            } else {
                encode(f.kind, &p.value, buf)?;
                (f.kind, buf.as_mut_ptr())
            };
            match unsafe { find(path.as_mut_ptr(), f.index, unit, op, kind, 0, ptr) } {
                1 => return Ok(Some(true)),
                -8 | -3 => return Ok(Some(false)),
                -5 => {}
                code => return Err(io::Error::other(format!("Plugin search returned {code}"))),
            }
        }
        if !full && f.flags & 64 == 0 {
            return Ok(None);
        }
        let get: Get = unsafe {
            std::mem::transmute(
                module
                    .symbol(b"ContentGetValueW\0")
                    .ok_or(io::ErrorKind::Unsupported)?,
            )
        };
        let negative = matches!(
            p.op,
            NotContains | NotContainsCase | NotEqual | NotEqualCase | NotRegex
        );
        let mut offset = 0i32;
        let mut window = String::new();
        let overlap = p.value.len().saturating_mul(4).max(8192);
        let mut high = None;
        let result = loop {
            if cancel.load(Ordering::Relaxed) {
                break Err(io::ErrorKind::Interrupted.into());
            }
            buf.fill(0);
            let kind = unsafe {
                get(
                    path.as_mut_ptr(),
                    f.index,
                    offset,
                    buf.as_mut_ptr(),
                    buf.len() as i32,
                    0,
                )
            };
            let n = match kind {
                -3 => return Ok(Some(offset > 0 && negative)),
                9 => {
                    let n = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
                    window.push_str(&ansi_text(&buf[..n]));
                    n
                }
                12 => {
                    let words =
                        unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u16>(), buf.len() / 2) };
                    let n = words.iter().position(|w| *w == 0).unwrap_or(words.len());
                    let take = if n > 0 && (0xd800..=0xdbff).contains(&words[n - 1]) {
                        n - 1
                    } else {
                        n
                    };
                    window.extend(
                        char::decode_utf16(high.take().into_iter().chain(words[..take].iter().copied()))
                            .map(|v| v.unwrap_or(char::REPLACEMENT_CHARACTER)),
                    );
                    high = words.get(take).copied().filter(|_| take < n);
                    n * 2
                }
                _ if !full && kind > 0 => {
                    return decode_value(kind, buf).map(|v| test(&v.to_string())).transpose();
                }
                _ => break Err(io::Error::other(format!("Invalid full text response {kind}"))),
            };
            if n == 0 {
                break Err(io::Error::other("Empty full text block"));
            }
            match test(&window) {
                Ok(hit) if hit != negative => break Ok(Some(hit)),
                Err(e) => break Err(e),
                _ => {}
            }
            if window.len() > overlap {
                let start = window.floor_char_boundary(window.len() - overlap);
                window.drain(..start);
            }
            let Some(next) = offset.checked_add(n as i32) else {
                break Err(invalid());
            };
            offset = next;
        };
        unsafe {
            get(
                path.as_mut_ptr(),
                f.index,
                -1,
                buf.as_mut_ptr(),
                buf.len() as i32,
                0,
            );
        }
        result
    }

    pub(crate) fn state(&self, kind: i32, path: &Path) {
        let _call = MODULE_CALL.lock().unwrap();
        if let Some(symbol) = self
            .module
            .as_ref()
            .unwrap()
            .symbol(b"ContentSendStateInformationW\0")
        {
            let send: unsafe extern "system" fn(i32, *const u16) = unsafe { std::mem::transmute(symbol) };
            unsafe { send(kind, crate::win::wide_path(path).as_ptr()) }
        }
    }

    pub(crate) fn edit(&self, owner: HWND, field: &Field, unit: i32, text: &mut String) -> io::Result<()> {
        let _call = MODULE_CALL.lock().unwrap();
        type Edit = unsafe extern "system" fn(HWND, i32, i32, i32, *mut u8, i32, i32, *const u8) -> i32;
        let edit: Edit = unsafe {
            std::mem::transmute(
                self.module
                    .as_ref()
                    .unwrap()
                    .symbol(b"ContentEditValue\0")
                    .ok_or(io::ErrorKind::Unsupported)?,
            )
        };
        let mut data = [0u64; 1024];
        let buf = buffer(&mut data);
        let init = !text.is_empty();
        if init {
            encode(field.kind, text, buf)?;
        }
        match unsafe {
            edit(
                owner,
                field.index,
                unit,
                field.kind,
                buf.as_mut_ptr(),
                8192,
                init as i32,
                b"eng\0".as_ptr(),
            )
        } {
            0 => *text = decode_value(field.kind, buf).ok_or_else(invalid)?.to_string(),
            -6 => {}
            _ => return Err(invalid()),
        }
        Ok(())
    }

    pub(crate) fn write(
        &self,
        paths: &[PathBuf],
        field: &Field,
        unit: i32,
        text: &str,
        cancel: &AtomicBool,
    ) -> io::Result<()> {
        if field.flags & 1 == 0 || paths.is_empty() {
            return Err(invalid());
        }
        let _call = MODULE_CALL.lock().unwrap();
        let set: Set = unsafe {
            std::mem::transmute(
                self.module
                    .as_ref()
                    .unwrap()
                    .symbol(b"ContentSetValueW\0")
                    .ok_or(io::ErrorKind::Unsupported)?,
            )
        };
        let mut data = [0u64; 1024];
        encode(field.kind, text, buffer(&mut data))?;
        let result = paths.iter().try_for_each(|path| {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if crate::safe_output::is_reparse(&path.symlink_metadata()?) {
                return Err(invalid());
            }
            let name = crate::win::wide_path(path);
            let mut value = data;
            let rc = unsafe {
                set(
                    name.as_ptr(),
                    field.index,
                    unit,
                    field.kind,
                    value.as_mut_ptr().cast(),
                    3,
                )
            };
            if rc == 0 {
                Ok(())
            } else {
                Err(io::Error::other(format!(
                    "{}: plugin write failed ({rc})",
                    path.display()
                )))
            }
        });
        unsafe {
            set(std::ptr::null(), -1, 0, 0, std::ptr::null_mut(), 0);
        }
        result
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Method {
    pub plugin: Plugin,
    pub name: String,
    index: i32,
}
thread_local! { static CANCEL: std::cell::RefCell<Option<Arc<AtomicBool>>>=const {std::cell::RefCell::new(None)}; }
extern "system" fn progress(_: i32) -> i32 {
    CANCEL.with_borrow(|cancel| i32::from(cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed))))
}

impl Method {
    pub fn choices(plugin: &Plugin) -> io::Result<Vec<Self>> {
        let reader = Reader::open(plugin)?;
        let _call = MODULE_CALL.lock().unwrap();
        let module = reader.module.as_ref().unwrap();
        let mut methods = Vec::new();
        if module.symbol(b"ContentCompareFilesW\0").is_some() {
            let enumerate: unsafe extern "system" fn(i32, *mut u8, *mut u8, i32) -> i32 =
                unsafe { std::mem::transmute(module.symbol(b"ContentGetSupportedField\0").unwrap()) };
            for index in 10000..11024 {
                let mut name = [0; 1024];
                let mut units = [0; 1024];
                if unsafe { enumerate(index, name.as_mut_ptr(), units.as_mut_ptr(), 1024) } != 100 {
                    break;
                }
                methods.push(Self {
                    plugin: plugin.clone(),
                    name: ansi_text(&name),
                    index,
                });
            }
        }
        Ok(methods)
    }

    pub fn compare(&self, left: &Path, right: &Path, cancel: &Arc<AtomicBool>) -> io::Result<Option<bool>> {
        #[repr(C)]
        struct Details {
            sizes: [u64; 2],
            times: [u64; 2],
            attrs: [u32; 2],
        }
        type Compare = unsafe extern "system" fn(
            extern "system" fn(i32) -> i32,
            i32,
            *const u16,
            *const u16,
            *mut Details,
        ) -> i32;
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let reader = Reader::open(&self.plugin)?;
        let _call = MODULE_CALL.lock().unwrap();
        let call: Compare = unsafe {
            std::mem::transmute(
                reader
                    .module
                    .as_ref()
                    .unwrap()
                    .symbol(b"ContentCompareFilesW\0")
                    .ok_or(io::ErrorKind::Unsupported)?,
            )
        };
        let a = left.metadata()?;
        let b = right.metadata()?;
        let mut info = Details {
            sizes: [a.len(), b.len()],
            times: [a.last_write_time(), b.last_write_time()],
            attrs: [a.file_attributes() & 0x4827, b.file_attributes() & 0x4827],
        };
        CANCEL.with(|slot| slot.replace(Some(cancel.clone())));
        let result = unsafe {
            call(
                progress,
                self.index,
                crate::win::wide_path(left).as_ptr(),
                crate::win::wide_path(right).as_ptr(),
                &mut info,
            )
        };
        CANCEL.with(|slot| slot.replace(None));
        match result {
            1 | 2 | 100.. => Ok(Some(true)),
            0 => Ok(Some(false)),
            -3 => Ok(None),
            -2 => Err(io::ErrorKind::Interrupted.into()),
            _ => Err(io::Error::other("Plugin comparison failed")),
        }
    }
}

impl Reader {
    pub(crate) fn substitute(
        &self,
        path: &Path,
        r: &Reference,
        size: u64,
        time: Option<std::time::SystemTime>,
        attrs: u32,
        display: bool,
    ) -> io::Result<Option<Value>> {
        let Some(field) = self.fields.iter().find(|f| f.name.eq_ignore_ascii_case(&r.field)) else {
            return Ok(None);
        };
        let mode = field.flags & 14;
        Ok(match mode {
            2 => Some(Value::Number(size as i64)),
            4 | 6 | 8 => time.map(|t| {
                let dt: chrono::DateTime<chrono::Local> = t.into();
                Value::Text(
                    dt.format(match mode {
                        6 => "%Y-%m-%d",
                        8 => "%H:%M:%S",
                        _ => "%Y-%m-%d %H:%M:%S",
                    })
                    .to_string(),
                )
            }),
            10 => Some(Value::Number(attrs as i64)),
            12 => Some(Value::Text(crate::format::attr_string(attrs))),
            14 => {
                let _lock = MODULE_CALL.lock().unwrap();
                let get: Get = unsafe {
                    std::mem::transmute(
                        self.module
                            .as_ref()
                            .unwrap()
                            .symbol(b"ContentGetValueW\0")
                            .ok_or(io::ErrorKind::Unsupported)?,
                    )
                };
                let unit = match &r.unit {
                    Some(u) => field
                        .units
                        .iter()
                        .position(|v| v.eq_ignore_ascii_case(u))
                        .ok_or_else(invalid)? as i32,
                    None => 0,
                };
                let mut data = [0u64; 1024];
                data[0] = (size as f64).to_bits();
                let data = buffer(&mut data);
                let mut path = crate::win::wide_path(path);
                let kind = unsafe { get(path.as_mut_ptr(), field.index, unit, data.as_mut_ptr(), 8192, 2) };
                if display {
                    decode_display(kind, data, true)
                } else {
                    decode_value(kind, data)
                }
            }
            _ => None,
        })
    }
}

#[test]
fn wdx_filetime_edit_uses_the_same_local_time_as_display() {
    for text in ["2026-01-08 13:15:16", "2026-07-08 13:15:16"] {
        let mut buf = [0; 8];
        encode(10, text, &mut buf).unwrap();
        assert_eq!(decode_value(10, &buf).unwrap().to_string(), text);
    }
}
