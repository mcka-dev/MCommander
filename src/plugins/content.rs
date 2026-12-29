//! WDX fields and typed plugin operations.
pub(crate) mod operations;
pub(crate) mod sort;
pub(crate) use operations::Method;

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
    pub kind: i32,
    pub flags: i32,
    pub operators: Vec<String>,
    pub descending: bool,
    pub name: String,
    pub units: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, PartialOrd)]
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
                let seconds = (value / 10_000_000) as i64 - 11_644_473_600;
                if let Some(time) = chrono::DateTime::from_timestamp(seconds, 0) {
                    write!(
                        out,
                        "{}",
                        time.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S")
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
        ("name", &[]),
        ("ext", &[]),
        ("fullname", &[]),
        ("path", &[]),
        ("size", Self::SIZE_UNITS),
        ("writedate", &[]),
        ("creationdate", &[]),
        ("accessdate", &[]),
        ("attributes", &[]),
        ("hidden", &[]),
        ("system", &[]),
        ("readonly", &[]),
        ("archive", &[]),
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
            module.enabled && module.kind == Kind::Content && module.name().eq_ignore_ascii_case(&self.plugin)
        })
    }

    pub(crate) fn builtin(&self) -> bool {
        self.plugin.eq_ignore_ascii_case("tc")
    }

    pub(crate) fn expression(&self) -> String {
        match &self.unit {
            Some(unit) => format!("[={}.{}.{unit}]", self.plugin, self.field),
            None => format!("[={}.{}]", self.plugin, self.field),
        }
    }

    pub(crate) fn builtin_field_supported(&self) -> bool {
        Self::BUILTIN_FIELDS.iter().any(|(name, units)| {
            name.eq_ignore_ascii_case(&self.field)
                && self
                    .unit
                    .as_ref()
                    .is_none_or(|unit| units.iter().any(|known| known.eq_ignore_ascii_case(unit)))
        })
    }

    pub(crate) fn builtin_value(&self, path: &Path, metadata: &std::fs::Metadata) -> Option<Value> {
        use std::os::windows::fs::MetadataExt;
        self.builtin_value_with(path, metadata.is_file().then(|| metadata.len()), metadata.file_attributes(), |field| {
            match field {
                "writedate" => metadata.modified().ok(),
                "creationdate" => metadata.created().ok(),
                _ => metadata.accessed().ok(),
            }
        })
    }

    pub(crate) fn builtin_entry_value(&self, path: &Path, entry: &crate::vfs::FileEntry) -> Option<Value> {
        self.builtin_value_with(path, (!entry.is_dir).then_some(entry.size), entry.attrs, |field| {
            match field {
                "writedate" => entry.modified,
                "creationdate" => entry.created,
                _ => None,
            }
        })
    }

    fn builtin_value_with(&self, path: &Path, size: Option<u64>, attrs: u32,
        time: impl FnOnce(&str) -> Option<std::time::SystemTime>,
    ) -> Option<Value> {
        use crate::format::{ATTR_ARCHIVE, ATTR_HIDDEN, ATTR_READONLY, ATTR_SYSTEM};
        let text = |value: &std::ffi::OsStr| Value::Text(value.to_string_lossy().into_owned());
        let flag = |mask| Some(Value::Boolean(attrs & mask != 0));
        match self.field.to_ascii_lowercase().as_str() {
            "name" => path.file_stem().map(text),
            "ext" => Some(Value::Text(
                path.extension()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            )),
            "fullname" => path.file_name().map(text),
            "path" => path.parent().map(|parent| text(parent.as_os_str())),
            "size" => {
                let size = size?;
                let unit = self.unit.as_deref().unwrap_or("bytes");
                let index = Self::SIZE_UNITS
                    .iter()
                    .position(|known| known.eq_ignore_ascii_case(unit))?;
                if index == 0 {
                    i64::try_from(size).ok().map(Value::Number)
                } else {
                    Some(Value::Float(
                        size as f64 / (1024_u64.pow(index as u32)) as f64,
                    ))
                }
            }
            field @ ("writedate" | "creationdate" | "accessdate") =>
                time(field).map(|value| Value::Text(crate::format::datetime_secs(value))),
            "attributes" => Some(Value::Text(crate::format::attr_string(attrs))),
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
    NotRegex,
    Custom(u16),
}

impl Comparison {
    pub(crate) const ALL: [Self; 14] = [
        Self::Equal,
        Self::NotEqual,
        Self::Contains,
        Self::Greater,
        Self::Less,
        Self::EqualCase,
        Self::NotEqualCase,
        Self::GreaterEqual,
        Self::LessEqual,
        Self::NotContains,
        Self::ContainsCase,
        Self::NotContainsCase,
        Self::Regex,
        Self::NotRegex,
    ];

    pub(crate) fn stored(self) -> usize {
        match self {
            Self::Custom(n) => 256 + n as usize,
            op => Self::ALL.iter().position(|v| *v == op).unwrap(),
        }
    }

    pub(crate) fn restore(index: usize) -> Option<Self> {
        Self::ALL
            .get(index)
            .copied()
            .or_else(|| Some(Self::Custom(index.checked_sub(256)?.try_into().ok()?)))
    }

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
            Self::NotRegex => "Does not match regular expression",
            Self::Custom(_) => "Plugin operator",
        }
    }

    pub(crate) fn matches(self, value: &Value, expected: &str) -> bool {
        let ordering = match value {
            Value::Number(number) => expected.parse::<i64>().ok().map(|expected| number.cmp(&expected)),
            Value::Float(number) => expected
                .parse::<f64>()
                .ok()
                .and_then(|expected| number.partial_cmp(&expected)),
            _ => Some(value.to_string().to_lowercase().cmp(&expected.to_lowercase())),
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
            Self::NotContains => !value
                .to_string()
                .to_lowercase()
                .contains(&expected.to_lowercase()),
            Self::ContainsCase => value.to_string().contains(expected),
            Self::NotContainsCase => !value.to_string().contains(expected),
            Self::Regex | Self::NotRegex | Self::Custom(_) => false, // Search prepares and evaluates the expression once per rule.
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

static MODULE_CALL: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

pub(crate) struct Reader {
    module: Option<Module>,
    detect: String,
    pub fields: Vec<Field>,
}

impl Reader {
    pub fn open(plugin: &Plugin) -> io::Result<Self> {
        let mut calls = MODULE_CALL.lock().unwrap();
        if plugin.kind != Kind::Content {
            return Err(io::Error::other("A WDX plugin is required."));
        }
        let module = plugin.load()?;
        type Enumerate = unsafe extern "system" fn(i32, *mut u8, *mut u8, i32) -> i32;
        let symbol = module
            .symbol(b"ContentGetSupportedField\0")
            .ok_or_else(|| io::Error::other("ContentGetSupportedField is unavailable"))?;
        let enumerate: Enumerate = unsafe { std::mem::transmute(symbol) };
        let identity = module.identity();
        if let Some((_, readers)) = calls.iter_mut().find(|(key, _)| *key == identity) {
            *readers += 1;
        } else {
            module.set_defaults(
                b"ContentSetDefaultParams\0",
                &crate::config::default_config_path().with_file_name("wdx.ini"),
                12,
            );
            calls.push((identity, 1));
        }
        let mut detect = [0; 2048];
        if let Some(symbol) = module.symbol(b"ContentGetDetectString\0") {
            let get: unsafe extern "system" fn(*mut u8, i32) = unsafe { std::mem::transmute(symbol) };
            unsafe { get(detect.as_mut_ptr(), detect.len() as i32) };
        }
        let mut fields = Vec::new();
        let flags = module
            .symbol(b"ContentGetSupportedFieldFlags\0")
            .map(|f| unsafe { std::mem::transmute::<_, unsafe extern "system" fn(i32) -> i32>(f) })
            .filter(|f| unsafe { f(-1) != 0 });
        let sort = module
            .symbol(b"ContentGetDefaultSortOrder\0")
            .map(|f| unsafe { std::mem::transmute::<_, unsafe extern "system" fn(i32) -> i32>(f) });
        for index in 0..1024 {
            let mut field = [0; 1024];
            let mut units = [0; 1024];
            let kind =
                unsafe { enumerate(index, field.as_mut_ptr(), units.as_mut_ptr(), field.len() as i32) };
            if kind <= 0 {
                break;
            }
            if matches!(kind, 1..=12) {
                let name = ansi_text(&field);
                let raw = ansi_text(&units);
                let units = if kind == 7 || raw.is_empty() {
                    Vec::new()
                } else {
                    raw.split('|').map(str::to_owned).collect()
                };
                let flags = flags.map_or(0, |f| unsafe { f(index) });
                let descending = sort.is_some_and(|f| unsafe { f(index) == -1 });
                let mut operators = Vec::new();
                if flags & 32 != 0
                    && let Some(symbol) = module.symbol(b"ContentGetSupportedOperators\0")
                {
                    let get: unsafe extern "system" fn(i32, *mut u8, i32) -> i32 =
                        unsafe { std::mem::transmute(symbol) };
                    let mut buf = [0; 4096];
                    if unsafe { get(index, buf.as_mut_ptr(), buf.len() as i32) } > 0 {
                        operators = ansi_text(&buf)
                            .split_ascii_whitespace()
                            .map(str::to_owned)
                            .collect();
                    }
                }
                fields.push(Field {
                    index,
                    name,
                    units,
                    kind,
                    flags,
                    operators,
                    descending,
                });
            }
        }
        Ok(Self {
            module: Some(module),
            fields,
            detect: ansi_text(&detect),
        })
    }

    pub fn get(&self, path: &Path, field: &Reference, cancel: &AtomicBool) -> io::Result<Option<Value>> {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if !self.accepts(path)? {
            return Ok(None);
        }
        self.read_value(path, field, cancel, false)
    }

    fn accepts(&self, path: &Path) -> io::Result<bool> {
        if !self.detect.is_empty() {
            let size = path.metadata()?.len();
            let bytes = if self.detect.contains('[') || self.detect.to_ascii_uppercase().contains("FIND") {
                crate::viewer::read_head(path, 8192)?
            } else {
                Vec::new()
            };
            if !super::lister::detect::matches(
                &self.detect,
                &super::lister::Document {
                    path,
                    size,
                    bytes: &bytes,
                },
            ) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn read_value(
        &self,
        path: &Path,
        field: &Reference,
        cancel: &AtomicBool,
        display: bool,
    ) -> io::Result<Option<Value>> {
        self.read_cached_value(path, field, cancel, display, false, false).map(|(value, _)| value)
    }

    fn read_cached_value(
        &self, path: &Path, field: &Reference, cancel: &AtomicBool, display: bool, probe: bool, force: bool,
    ) -> io::Result<(Option<Value>, bool)> {
        let _call = MODULE_CALL.lock().unwrap();
        let module = self.module.as_ref().unwrap();
        let field_index = self
            .fields
            .iter()
            .find(|value| value.name.eq_ignore_ascii_case(&field.field))
            .ok_or_else(|| io::Error::other(format!("Unknown WDX field {}", field.field)))?;
        if matches!(field_index.kind, 9 | 12) || field_index.flags & 64 != 0 {
            return Err(io::Error::other("This field can only be used in a search."));
        }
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
        let (symbol, stop, wide) = if let Some(symbol) = module.symbol(b"ContentGetValueW\0") {
            (symbol, module.symbol(b"ContentStopGetValueW\0"), true)
        } else {
            (
                module
                    .symbol(b"ContentGetValue\0")
                    .ok_or_else(|| io::Error::other("ContentGetValue is unavailable"))?,
                module.symbol(b"ContentStopGetValue\0"),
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
            std::slice::from_raw_parts_mut(values.as_mut_ptr().cast::<u8>(), std::mem::size_of_val(&values))
        };
        let mut invoke = || {
            let mut read = |flags| unsafe { get(path_ptr, field_index.index, unit, buf.as_mut_ptr(), buf.len() as i32, flags) };
            let result = read(i32::from(probe));
            if probe && (result == 0 || force && result == -4) && !cancel.load(Ordering::Relaxed) {
                read(0)
            } else {
                result
            }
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
            -1 => Err(io::Error::other("The WDX plugin rejected the requested field.")),
            -2 => Err(io::Error::other("The WDX plugin could not read this file.")),
            -4 if probe && !force => {
                let value = decode_display(result, buf, wide)
                    .unwrap_or_else(|| Value::Text("Press Space to load".into()));
                Ok((Some(value), true))
            }
            _ if display => Ok((decode_display(result, buf, wide), false)),
            _ => Ok((decode_value(result, buf), false)),
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        let mut calls = MODULE_CALL.lock().unwrap();
        let module = self.module.take().unwrap();
        let index = calls
            .iter()
            .position(|(key, _)| *key == module.identity())
            .unwrap();
        calls[index].1 -= 1;
        if calls[index].1 == 0 {
            calls.swap_remove(index);
            if let Some(symbol) = module.symbol(b"ContentPluginUnloading\0") {
                let unload: unsafe extern "system" fn() = unsafe { std::mem::transmute(symbol) };
                unsafe { unload() };
            }
        }
        drop(module);
    }
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct Request {
    plugin: Option<PathBuf>,
    path: PathBuf,
    stamp: (u64, Option<std::time::SystemTime>),
    substitute: Option<u32>,
    field: Reference,
}

type Answer = Result<Option<String>, String>;

enum Work {
    Read(Request),
    Demand(Vec<Request>),
    State(i32, PathBuf),
}

struct CacheValue {
    answer: Answer,
    on_demand: bool,
    manual: bool,
}

pub(crate) struct Cache {
    cancel: Arc<AtomicBool>,
    send: Option<mpsc::SyncSender<Work>>,
    receive: Option<mpsc::Receiver<(Request, CacheValue)>>,
    values: HashMap<Request, Option<CacheValue>>,
    waiting: Vec<Request>,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            cancel: Arc::new(AtomicBool::new(false)),
            send: None,
            receive: None,
            values: HashMap::new(),
            waiting: Vec::new(),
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
        let (send, work) = mpsc::sync_channel::<Work>(32);
        let (report, receive) = mpsc::channel();
        let cancel = self.cancel.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let mut readers: HashMap<PathBuf, Reader> = HashMap::new();
            while let Ok(task) = work.recv() {
                let (single, requests, manual) = match task {
                    Work::State(kind, path) => {
                        for reader in readers.values() {
                            reader.state(kind, &path);
                        }
                        continue;
                    }
                    Work::Read(request) => (Some(request), Vec::new(), false),
                    Work::Demand(requests) => (None, requests, true),
                };
                for request in single.into_iter().chain(requests) {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let result = if let Some(plugin) = &request.plugin {
                    let reader = match readers.entry(plugin.clone()) {
                        std::collections::hash_map::Entry::Occupied(slot) => Ok(slot.into_mut()),
                        std::collections::hash_map::Entry::Vacant(slot) => {
                            Reader::open(&Plugin::new(slot.key().clone(), Kind::Content, true))
                                .map(|reader| slot.insert(reader))
                        }
                    };
                    reader.and_then(|reader| {
                        if let Some(attrs) = request.substitute {
                            reader.substitute(
                                &request.path,
                                &request.field,
                                request.stamp.0,
                                request.stamp.1,
                                attrs,
                                true,
                            ).map(|value| (value, false))
                        } else if reader.accepts(&request.path)? {
                            reader.read_cached_value(&request.path, &request.field, &cancel, true, true, manual)
                        } else {
                            Ok((None, false))
                        }
                    })
                } else {
                    request.path.metadata()
                        .map(|metadata| (request.field.builtin_value(&request.path, &metadata), false))
                };
                let result = match result {
                    Ok((found, on_demand)) => CacheValue { answer: Ok(found.map(|value| value.to_string())), on_demand, manual },
                    Err(error) => CacheValue { answer: Err(error.to_string()), on_demand: false, manual },
                };
                if report.send((request, result)).is_err() {
                    return;
                }
                ctx.request_repaint();
                }
            }
        });
        self.send = Some(send);
        self.receive = Some(receive);
    }

    pub(crate) fn state(&mut self, kind: i32, path: &Path) {
        if let Some(send) = &self.send {
            if kind != 4 {
                self.values.clear();
            }
            let _ = send.try_send(Work::State(kind, path.to_owned()));
        }
    }

    pub(crate) fn stop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::default();
        self.send = None;
        self.receive = None;
        self.waiting.clear();
        self.values.retain(|_, value| value.is_some());
    }

    pub(crate) fn poll(&mut self) {
        if let Some(receive) = &self.receive {
            while let Ok((key, answer)) = receive.try_recv() {
                self.values.insert(key, Some(answer));
            }
        }
        if !self.waiting.is_empty() && let Some(send) = &self.send
            && let Err(mpsc::TrySendError::Full(Work::Demand(waiting))) =
                send.try_send(Work::Demand(std::mem::take(&mut self.waiting)))
        {
            self.waiting = waiting;
        }
    }

    pub(crate) fn load_on_demand<'a>(
        &mut self, ctx: &egui::Context, plugins: &[Plugin], fields: &[Reference],
        files: impl IntoIterator<Item = (PathBuf, &'a crate::vfs::FileEntry)>,
    ) {
        self.poll();
        let fields = fields.iter().filter_map(|field| Some((field.resolve(plugins)?.path.clone(), field)));
        let fields: Vec<_> = fields.collect();
        for (path, entry) in files {
            for (plugin, field) in &fields {
                let key = Request { plugin: Some(plugin.clone()), path: path.clone(),
                    stamp: (entry.size, entry.modified), substitute: None, field: (*field).clone() };
                if self.values.get(&key).is_some_and(|value| value.as_ref().is_some_and(|value| !value.on_demand)) {
                    continue;
                }
                self.waiting.push(key);
            }
        }
        if !self.waiting.is_empty() && self.send.is_none() { self.start(ctx); }
        self.poll();
    }

    pub(crate) fn value(
        &mut self,
        ctx: &egui::Context,
        plugins: &[Plugin],
        path: &Path,
        entry: &crate::vfs::FileEntry,
        field: Reference,
    ) -> Option<Answer> {
        self.lookup(ctx, plugins, path, entry, field, false)
    }

    pub(crate) fn lookup(
        &mut self,
        ctx: &egui::Context,
        plugins: &[Plugin],
        path: &Path,
        entry: &crate::vfs::FileEntry,
        field: Reference,
        substitute: bool,
    ) -> Option<Answer> {
        let plugin = if field.builtin() {
            if substitute { return Some(Ok(None)); }
            None
        } else {
            let Some(plugin) = field.resolve(plugins) else {
                return Some(Err(format!("Content plugin {} is unavailable.", field.plugin)));
            };
            Some(plugin.path.clone())
        };
        if self.send.is_none() {
            self.start(ctx);
        }
        let key = Request {
            plugin,
            path: path.into(),
            stamp: (entry.size, entry.modified),
            substitute: substitute.then_some(entry.attrs),
            field,
        };
        self.poll();
        if let Some(value) = self.values.get(&key) {
            return value.as_ref().map(|value| value.answer.clone());
        }
        if self.values.len() >= 4096 {
            self.values.retain(|_, value| value.as_ref().is_none_or(|value| value.manual));
        }
        if self
            .send
            .as_ref()
            .unwrap()
            .try_send(Work::Read(key.clone()))
            .is_ok()
        {
            self.values.insert(key, None);
        }
        None
    }
}

pub(super) fn ansi_text(buffer: &[u8]) -> String {
    use windows::Win32::Globalization::{CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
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

pub(super) fn decode_display(kind: i32, bytes: &[u8], wide: bool) -> Option<Value> {
    let extra = match kind {
        3 => bytes.get(8..)?,
        0 | -4 => bytes,
        _ => return decode_value(kind, bytes),
    };
    if (extra.first().copied().unwrap_or_default() != 0
        || wide && extra.get(1).copied().unwrap_or_default() != 0)
        && let Some(text) = decode_value(if wide { 11 } else { 8 }, extra)
    {
        return Some(text);
    }
    decode_value(kind, bytes)
}

pub(super) fn decode_value(kind: i32, bytes: &[u8]) -> Option<Value> {
    let first = bytes.get(..4)?;
    let wide = || -> Option<[u8; 8]> { Some(bytes.get(..8)?.try_into().ok()?) };
    let triple = || -> Option<[u16; 3]> {
        let bytes = bytes.get(..6)?;
        Some([0, 2, 4].map(|i| u16::from_le_bytes([bytes[i], bytes[i + 1]])))
    };
    match kind {
        1 => Some(Value::Number(i32::from_le_bytes(first.try_into().ok()?) as i64)),
        2 => Some(Value::Number(i64::from_le_bytes(wide()?))),
        3 => Some(Value::Float(f64::from_le_bytes(wide()?))),
        4 => Some(Value::Date(triple()?)),
        5 => Some(Value::Time(triple()?)),
        6 => Some(Value::Boolean(u32::from_le_bytes(first.try_into().ok()?) != 0)),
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

#[test]
fn wdx_search_blocks_custom_operator_compare_edit_flush_and_state() {
    let dir = tempfile::tempdir().unwrap();
    let plugin = Plugin::new(
        crate::plugins::tests::build_fixture(dir.path()),
        Kind::Content,
        true,
    );
    let r = Reader::open(&plugin).unwrap();
    let a = dir.path().join("한글.txt");
    let b = dir.path().join("а.txt");
    std::fs::write(&a, b"abc").unwrap();
    std::fs::write(&b, b"abcd").unwrap();
    let cancel = Arc::<AtomicBool>::default();
    let mut p = Predicate {
        plugin: Some(plugin.clone()),
        field: Reference::parse("[=fixture.Direct]").unwrap(),
        op: Comparison::Custom(1),
        value: "한글".into(),
    };
    assert_eq!(r.fields[1].operators, ["is", "begins"]);
    assert_eq!(r.search(&a, &p, &cancel, |_| unreachable!()).unwrap(), Some(true));
    p.op = Comparison::Contains;
    p.field.field = "Full".into();
    assert_eq!(
        r.search(&a, &p, &cancel, |s| Ok(s.contains("hello"))).unwrap(),
        Some(true)
    );
    assert_eq!(r.search(&a, &p, &cancel, |_| Ok(false)).unwrap(), Some(false));
    p.op = Comparison::NotRegex;
    assert_eq!(Comparison::restore(p.op.stored()), Some(p.op));
    assert_eq!(
        r.search(&a, &p, &cancel, |s| Ok(!s.contains("hello"))).unwrap(),
        Some(false)
    );
    assert_eq!(
        r.search(&a, &p, &cancel, |s| Ok(!s.contains("missing"))).unwrap(),
        Some(true)
    );
    let f = &r.fields[0];
    assert!(f.descending);
    let mut text = "test".to_owned();
    r.edit(Default::default(), f, 1, &mut text).unwrap();
    assert_eq!(text, "я");
    r.write(std::slice::from_ref(&a), f, 1, &text, &cancel).unwrap();
    for state in [1, 2, 4] {
        r.state(state, &a);
    }
    let events = r.module.as_ref().unwrap().symbol(b"FixtureEvents\0").unwrap();
    assert_eq!(unsafe { events() } as u32, 31);
    let compare = Method::choices(&plugin).unwrap().pop().unwrap();
    assert_eq!(compare.compare(&a, &b, &cancel).unwrap(), Some(true));
    assert_eq!(compare.compare(&b, &a, &cancel).unwrap(), None);
    cancel.store(true, Ordering::Relaxed);
    assert!(r.write(&[a.clone()], f, 1, &text, &cancel).is_err());
    assert!(compare.compare(&a, &b, &cancel).is_err());
}

#[test]
fn wdx_initializes_filters_files_and_unloads_after_the_last_reader() {
    let dir = tempfile::tempdir().unwrap();
    let path = crate::plugins::tests::build_fixture(dir.path());
    let plugin = Plugin::new(path, Kind::Content, true);
    let module = plugin.load().unwrap();
    let event_count: unsafe extern "system" fn() -> u32 =
        unsafe { std::mem::transmute(module.symbol(b"FixtureWdxUnloads\0").unwrap()) };
    let first = Reader::open(&plugin).unwrap();
    let second = Reader::open(&plugin).unwrap();
    let field = Reference::parse("[=fixture.Label.long]").unwrap();
    let normal = dir.path().join("тест.txt");
    let skipped = dir.path().join("skip.wdxskip");
    std::fs::write(&normal, []).unwrap();
    std::fs::write(&skipped, []).unwrap();
    let cancel = AtomicBool::new(false);
    assert_eq!(
        first.get(&normal, &field, &cancel).unwrap(),
        Some(Value::Text("Пример".into()))
    );
    assert_eq!(first.get(&skipped, &field, &cancel).unwrap(), None);
    let state = module.symbol(b"FixtureStopState\0").unwrap();
    let slow = dir.path().join("stop.txt");
    std::fs::write(&slow, []).unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for _ in 0..500 {
                if unsafe { state() } == 1 {
                    cancel.store(true, Ordering::Release);
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        assert_eq!(
            first.get(&slow, &field, &cancel).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
    });
    assert_eq!(unsafe { state() }, 2);
    cancel.store(false, Ordering::Release);
    drop(first);
    assert_eq!(unsafe { event_count() }, 0);
    drop(second);
    assert_eq!(unsafe { event_count() }, 1);
}
