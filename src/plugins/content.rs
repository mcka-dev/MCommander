//! Read-only WDX ABI. Values are decoded before they leave the module call.

use super::{Kind, Module, Plugin};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Field {
    pub index: i32,
    pub name: String,
    pub units: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Value {
    Number(i64),
    Float(f64),
    Boolean(bool),
    Text(String),
    Date([u16; 3]),
    Time([u16; 3]),
    Timestamp(u64),
}

impl std::fmt::Display for Value {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Number(value) => write!(out, "{value}"),
            Self::Float(value) => write!(out, "{value}"),
            Self::Boolean(value) => write!(out, "{value}"),
            Self::Text(value) => out.write_str(value),
            Self::Date([year, month, day]) => write!(out, "{year:04}-{month:02}-{day:02}"),
            Self::Time([hour, minute, second]) => write!(out, "{hour:02}:{minute:02}:{second:02}"),
            Self::Timestamp(value) => {
                let ft = windows::Win32::Foundation::FILETIME {
                    dwLowDateTime: *value as u32,
                    dwHighDateTime: (*value >> 32) as u32,
                };
                let mut time = windows::Win32::Foundation::SYSTEMTIME::default();
                use windows::Win32::System::Time::FileTimeToSystemTime;
                if unsafe { FileTimeToSystemTime(&ft, &mut time) }.is_ok() {
                    write!(
                        out,
                        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                        time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute, time.wSecond
                    )
                } else {
                    Ok(())
                }
            }
        }
    }
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(crate) struct Reference {
    pub plugin: String,
    pub field: String,
    pub unit: Option<String>,
}

impl Reference {
    const SIZE_UNITS: &[&str] = &["bytes", "kbytes", "Mbytes", "Gbytes"];
    pub(crate) const BUILTIN_FIELDS: &[(&str, &[&str])] = &[
        ("name", &[]), ("ext", &[]), ("fullname", &[]), ("path", &[]),
        ("size", Self::SIZE_UNITS),
        ("writedate", &[]), ("creationdate", &[]), ("accessdate", &[]),
        ("attributes", &[]), ("hidden", &[]), ("system", &[]), ("readonly", &[]), ("archive", &[]),
    ];

    pub(crate) fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let inner = text.strip_prefix("[=")?.strip_suffix(']')?;
        let mut fields = inner.splitn(3, '.');
        let plugin = fields.next()?.trim();
        let field = fields.next()?.trim();
        let unit = fields.next().map(|text| text.trim().to_owned());
        if plugin.is_empty() || field.is_empty() {
            return None;
        }
        Some(Self {
            plugin: plugin.into(),
            field: field.into(),
            unit,
        })
    }

    pub(crate) fn resolve<'a>(&self, plugins: &'a [Plugin]) -> Option<&'a Plugin> {
        plugins.iter().find(|module| {
            module.enabled
                && module.kind == Kind::Content
                && module.name().eq_ignore_ascii_case(&self.plugin)
        })
    }

    pub(crate) fn builtin(&self) -> bool {
        self.plugin.eq_ignore_ascii_case("tc")
    }

    pub(crate) fn builtin_field_supported(&self) -> bool {
        Self::BUILTIN_FIELDS.iter().any(|(name, units)| name.eq_ignore_ascii_case(&self.field)
            && self.unit.as_ref().is_none_or(|unit| units.iter().any(|known| known.eq_ignore_ascii_case(unit))))
    }

    pub(crate) fn builtin_value(&self, path: &Path, metadata: &std::fs::Metadata) -> Option<Value> {
        use crate::format::{ATTR_ARCHIVE, ATTR_HIDDEN, ATTR_READONLY, ATTR_SYSTEM};
        use std::os::windows::fs::MetadataExt;
        let text = |value: &std::ffi::OsStr| Value::Text(value.to_string_lossy().into_owned());
        let flag = |mask| Some(Value::Boolean(metadata.file_attributes() & mask != 0));
        match self.field.to_ascii_lowercase().as_str() {
            "name" => path.file_stem().map(text),
            "ext" => Some(Value::Text(path.extension().unwrap_or_default().to_string_lossy().into_owned())),
            "fullname" => path.file_name().map(text),
            "path" => path.parent().map(|parent| text(parent.as_os_str())),
            "size" if metadata.is_file() => {
                let unit = self.unit.as_deref().unwrap_or("bytes");
                let index = Self::SIZE_UNITS.iter().position(|known| known.eq_ignore_ascii_case(unit))?;
                if index == 0 { i64::try_from(metadata.len()).ok().map(Value::Number) }
                else { Some(Value::Float(metadata.len() as f64 / (1024_u64.pow(index as u32)) as f64)) }
            }
            "writedate" => metadata.modified().ok().map(|time| Value::Text(crate::format::datetime_secs(time))),
            "creationdate" => metadata.created().ok().map(|time| Value::Text(crate::format::datetime_secs(time))),
            "accessdate" => metadata.accessed().ok().map(|time| Value::Text(crate::format::datetime_secs(time))),
            "attributes" => Some(Value::Text(crate::format::attr_string(metadata.file_attributes()))),
            "hidden" => flag(ATTR_HIDDEN),
            "system" => flag(ATTR_SYSTEM),
            "readonly" => flag(ATTR_READONLY),
            "archive" => flag(ATTR_ARCHIVE),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Comparison {
    #[default]
    Equal,
    NotEqual,
    Contains,
    Greater,
    Less,
    EqualCase,
    NotEqualCase,
    GreaterEqual,
    LessEqual,
    NotContains,
    ContainsCase,
    NotContainsCase,
    Regex,
}

impl Comparison {
    pub(crate) const ALL: [Self; 13] = [
        Self::Equal,
        Self::NotEqual,
        Self::Contains,
        Self::Greater,
        Self::Less,
        Self::EqualCase, Self::NotEqualCase, Self::GreaterEqual, Self::LessEqual,
        Self::NotContains, Self::ContainsCase, Self::NotContainsCase, Self::Regex,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Equal => "Equals",
            Self::NotEqual => "Does not equal",
            Self::Contains => "Contains",
            Self::Greater => "Greater than",
            Self::Less => "Less than",
            Self::EqualCase => "Equals (case sensitive)",
            Self::NotEqualCase => "Does not equal (case sensitive)",
            Self::GreaterEqual => "Greater than or equal",
            Self::LessEqual => "Less than or equal",
            Self::NotContains => "Does not contain",
            Self::ContainsCase => "Contains (case sensitive)",
            Self::NotContainsCase => "Does not contain (case sensitive)",
            Self::Regex => "Regular expression",
        }
    }

    pub(crate) fn matches(self, value: &Value, expected: &str) -> bool {
        let ordering = match value {
            Value::Number(number) => expected
                .parse::<i64>()
                .ok()
                .map(|expected| number.cmp(&expected)),
            Value::Float(number) => expected
                .parse::<f64>()
                .ok()
                .and_then(|expected| number.partial_cmp(&expected)),
            _ => Some(
                value
                    .to_string()
                    .to_lowercase()
                    .cmp(&expected.to_lowercase()),
            ),
        };
        use std::cmp::Ordering::*;
        match self {
            Self::Equal => ordering == Some(Equal),
            Self::NotEqual => matches!(ordering, Some(Less | Greater)),
            Self::Contains => value
                .to_string()
                .to_lowercase()
                .contains(&expected.to_lowercase()),
            Self::Greater => ordering == Some(Greater),
            Self::Less => ordering == Some(Less),
            Self::EqualCase => value.to_string() == expected,
            Self::NotEqualCase => value.to_string() != expected,
            Self::GreaterEqual => matches!(ordering, Some(Greater | Equal)),
            Self::LessEqual => matches!(ordering, Some(Less | Equal)),
            Self::NotContains => !value.to_string().to_lowercase().contains(&expected.to_lowercase()),
            Self::ContainsCase => value.to_string().contains(expected),
            Self::NotContainsCase => !value.to_string().contains(expected),
            Self::Regex => false, // Search prepares and evaluates the expression once per rule.
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Predicate {
    pub plugin: Option<Plugin>,
    pub field: Reference,
    pub op: Comparison,
    pub value: String,
}

static MODULE_CALL: Mutex<()> = Mutex::new(());

pub(crate) struct Reader {
    module: Module,
    pub fields: Vec<Field>,
}

impl Reader {
    pub fn open(plugin: &Plugin) -> io::Result<Self> {
        let _call = MODULE_CALL.lock().unwrap();
        if plugin.kind != Kind::Content {
            return Err(io::Error::other("A WDX plugin is required."));
        }
        let module = plugin.load()?;
        type Enumerate = unsafe extern "system" fn(i32, *mut u8, *mut u8, i32) -> i32;
        let symbol = module
            .symbol(b"ContentGetSupportedField\0")
            .ok_or_else(|| io::Error::other("ContentGetSupportedField is unavailable"))?;
        let enumerate: Enumerate = unsafe { std::mem::transmute(symbol) };
        let mut fields = Vec::new();
        for index in 0..1024 {
            let mut field = [0; 1024];
            let mut units = [0; 1024];
            let kind = unsafe {
                enumerate(
                    index,
                    field.as_mut_ptr(),
                    units.as_mut_ptr(),
                    field.len() as i32,
                )
            };
            if kind <= 0 {
                break;
            }
            if matches!(kind, 1..=8 | 10 | 11) {
                let name = ansi_text(&field);
                let raw = ansi_text(&units);
                let units = if kind == 7 || raw.is_empty() {
                    Vec::new()
                } else {
                    raw.split('|').map(str::to_owned).collect()
                };
                fields.push(Field { index, name, units });
            }
        }
        Ok(Self { module, fields })
    }

    pub fn get(
        &self,
        path: &Path,
        field: &Reference,
        cancel: &AtomicBool,
    ) -> io::Result<Option<Value>> {
        let _call = MODULE_CALL.lock().unwrap();
        let field_index = self
            .fields
            .iter()
            .find(|value| value.name.eq_ignore_ascii_case(&field.field))
            .ok_or_else(|| io::Error::other(format!("Unknown WDX field {}", field.field)))?;
        let unit = match &field.unit {
            Some(unit) => field_index
                .units
                .iter()
                .position(|name| name.eq_ignore_ascii_case(unit))
                .ok_or_else(|| io::Error::other(format!("Unknown WDX unit {unit}")))?
                as i32,
            None => 0,
        };
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        type ReadValue =
            unsafe extern "system" fn(*const std::ffi::c_void, i32, i32, *mut u8, i32, i32) -> i32;
        type Stop = unsafe extern "system" fn(*const std::ffi::c_void);
        let (symbol, stop, wide) = if let Some(symbol) = self.module.symbol(b"ContentGetValueW\0") {
            (symbol, self.module.symbol(b"ContentStopGetValueW\0"), true)
        } else {
            (
                self.module
                    .symbol(b"ContentGetValue\0")
                    .ok_or_else(|| io::Error::other("ContentGetValue is unavailable"))?,
                self.module.symbol(b"ContentStopGetValue\0"),
                false,
            )
        };
        let get: ReadValue = unsafe { std::mem::transmute(symbol) };
        let wide_path;
        let ansi_path;
        let path_ptr = if wide {
            wide_path = crate::win::wide_path(path);
            wide_path.as_ptr().cast()
        } else {
            let text = path.to_string_lossy();
            let mut bytes = crate::params::legacy_encode(&text, false);
            if ansi_text(&bytes) != text {
                return Err(io::Error::other(
                    "The ANSI-only plugin cannot represent this path.",
                ));
            }
            bytes.push(0);
            ansi_path = bytes;
            ansi_path.as_ptr().cast()
        };
        // Native fields include 64-bit numbers. Back the buffer with aligned storage.
        let mut values = [0u64; 1024];
        let buf = unsafe {
            std::slice::from_raw_parts_mut(
                values.as_mut_ptr().cast::<u8>(),
                std::mem::size_of_val(&values),
            )
        };
        let mut invoke = || unsafe {
            get(
                path_ptr,
                field_index.index,
                unit,
                buf.as_mut_ptr(),
                buf.len() as i32,
                0,
            )
        };
        let result = if let Some(stop) = stop {
            let stop: Stop = unsafe { std::mem::transmute(stop) };
            let address = path_ptr as usize;
            let done = AtomicBool::new(false);
            std::thread::scope(|scope| {
                let watcher = scope.spawn(|| {
                    while !done.load(Ordering::Acquire) {
                        if cancel.load(Ordering::Relaxed) {
                            if !done.load(Ordering::Acquire) {
                                unsafe { stop(address as *const _) };
                            }
                            break;
                        }
                        std::thread::park_timeout(Duration::from_millis(25));
                    }
                });
                let result = invoke();
                done.store(true, Ordering::Release);
                watcher.thread().unpark();
                result
            })
        } else {
            invoke()
        };
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        match result {
            -2 => Err(io::Error::other("The WDX plugin could not read this file.")),
            _ => Ok(decode_value(result, buf)),
        }
    }
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct Request {
    plugin: PathBuf,
    path: PathBuf,
    stamp: (u64, Option<std::time::SystemTime>),
    field: Reference,
}

type Answer = Result<Option<String>, String>;

pub(crate) struct Cache {
    cancel: Arc<AtomicBool>,
    send: Option<mpsc::SyncSender<Request>>,
    receive: Option<mpsc::Receiver<(Request, Answer)>>,
    values: HashMap<Request, Option<Answer>>,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            cancel: Arc::new(AtomicBool::new(false)),
            send: None,
            receive: None,
            values: HashMap::new(),
        }
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Cache {
    fn start(&mut self, ctx: &egui::Context) {
        let (send, work) = mpsc::sync_channel::<Request>(32);
        let (report, receive) = mpsc::channel();
        let cancel = self.cancel.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            while let Ok(request) = work.recv() {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let plugin = Plugin {
                    path: request.plugin.clone(),
                    kind: Kind::Content,
                    enabled: true,
                };
                let answer = Reader::open(&plugin)
                    .and_then(|reader| reader.get(&request.path, &request.field, &cancel))
                    .map(|found| found.map(|value| value.to_string()))
                    .map_err(|error| error.to_string());
                if report.send((request, answer)).is_err() {
                    break;
                }
                ctx.request_repaint();
            }
        });
        self.send = Some(send);
        self.receive = Some(receive);
    }

    pub(crate) fn value(
        &mut self,
        ctx: &egui::Context,
        plugins: &[Plugin],
        path: &Path,
        entry: &crate::vfs::FileEntry,
        field: Reference,
    ) -> Option<Answer> {
        let Some(plugin) = field.resolve(plugins) else {
            return Some(Err(format!(
                "Content plugin {} is unavailable.",
                field.plugin
            )));
        };
        if self.send.is_none() {
            self.start(ctx);
        }
        let key = Request {
            plugin: plugin.path.clone(),
            path: path.into(),
            stamp: (entry.size, entry.modified),
            field,
        };
        let receive = self.receive.as_ref().unwrap();
        while let Ok((key, answer)) = receive.try_recv() {
            self.values.insert(key, Some(answer));
        }
        if let Some(value) = self.values.get(&key) {
            return value.clone();
        }
        if self.values.len() >= 4096 {
            self.values.retain(|_, value| value.is_none());
        }
        if self.send.as_ref().unwrap().try_send(key.clone()).is_ok() {
            self.values.insert(key, None);
        }
        None
    }
}

pub(super) fn ansi_text(buffer: &[u8]) -> String {
    use windows::Win32::Globalization::{
        CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar,
    };
    let bytes = &buffer[..buffer.iter().position(|&b| b == 0).unwrap_or(buffer.len())];
    if bytes.is_empty() {
        return String::new();
    }
    let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
    let count = unsafe { MultiByteToWideChar(CP_ACP, flags, bytes, None) };
    if count <= 0 {
        return String::new();
    }
    let mut result = vec![0; count as usize];
    let written = unsafe { MultiByteToWideChar(CP_ACP, flags, bytes, Some(&mut result)) };
    String::from_utf16_lossy(&result[..written.max(0) as usize])
}

fn decode_value(kind: i32, bytes: &[u8]) -> Option<Value> {
    let first = bytes.get(..4)?;
    let wide = || -> Option<[u8; 8]> { Some(bytes.get(..8)?.try_into().ok()?) };
    let triple = || -> Option<[u16; 3]> {
        let bytes = bytes.get(..6)?;
        Some([0, 2, 4].map(|i| u16::from_le_bytes([bytes[i], bytes[i + 1]])))
    };
    match kind {
        1 => Some(Value::Number(
            i32::from_le_bytes(first.try_into().ok()?) as i64
        )),
        2 => Some(Value::Number(i64::from_le_bytes(wide()?))),
        3 => Some(Value::Float(f64::from_le_bytes(wide()?))),
        4 => Some(Value::Date(triple()?)),
        5 => Some(Value::Time(triple()?)),
        6 => Some(Value::Boolean(
            u32::from_le_bytes(first.try_into().ok()?) != 0,
        )),
        7 | 8 => Some(Value::Text(ansi_text(bytes))),
        10 => Some(Value::Timestamp(u64::from_le_bytes(wide()?))),
        11 => Some(Value::Text(String::from_utf16_lossy(
            &bytes
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .take_while(|&word| word != 0)
                .collect::<Vec<_>>(),
        ))),
        _ => None,
    }
}
