//! Remote file systems: FTP, FTPS (explicit and implicit TLS) and SFTP.
//!
//! A [`Connection`] owns one logged-in session that panels list through; file
//! operations open their own extra sessions so browsing stays responsive
//! while a transfer runs. All calls block, so they run on worker threads.

mod cancellation;
pub(crate) mod download_list;
pub mod ftp;
pub(crate) mod ftp_listing;
pub(crate) mod ftp_proxy;
#[cfg(test)]
pub mod live_tests;
pub mod sftp;
pub mod sites;
pub mod trust;
pub(crate) mod web_download;

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

pub use cancellation::Cancellation;
pub use trust::TrustStore;

#[derive(Debug)]
struct SourceOpenError(io::Error);

impl std::fmt::Display for SourceOpenError {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(output)
    }
}

impl std::error::Error for SourceOpenError {}

fn source_open_error(error: io::Error) -> io::Error {
    if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied) {
        io::Error::new(error.kind(), SourceOpenError(error))
    } else {
        error
    }
}

pub(crate) fn source_cannot_be_opened(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|error| error.is::<SourceOpenError>())
}

/// How long to wait for a server before giving up (connect, replies, data).
pub const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Protocol {
    Ftp,
    /// FTP with explicit TLS (`AUTH TLS` on the normal port).
    Ftps,
    /// FTP with implicit TLS (encrypted from the start, usually port 990).
    FtpsImplicit,
    Sftp,
}

impl Protocol {
    pub const ALL: [Protocol; 4] = [Protocol::Ftp, Protocol::Ftps, Protocol::FtpsImplicit, Protocol::Sftp];

    pub fn default_port(self) -> u16 {
        match self {
            Protocol::Ftp | Protocol::Ftps => 21,
            Protocol::FtpsImplicit => 990,
            Protocol::Sftp => 22,
        }
    }

    /// URL scheme, as Total Commander spells them.
    pub fn scheme(self) -> &'static str {
        match self {
            Protocol::Ftp => "ftp",
            Protocol::Ftps => "ftps",
            Protocol::FtpsImplicit => "ftpis",
            Protocol::Sftp => "sftp",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Protocol::Ftp => "FTP",
            Protocol::Ftps => "FTPS (explicit TLS)",
            Protocol::FtpsImplicit => "FTPS (implicit TLS)",
            Protocol::Sftp => "SFTP (SSH)",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Protocol::Ftp => "FTP",
            Protocol::Ftps | Protocol::FtpsImplicit => "FTPS",
            Protocol::Sftp => "SFTP",
        }
    }

    pub fn is_ftp(self) -> bool {
        self != Protocol::Sftp
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TransferMode {
    #[default]
    Binary,
    Ascii,
    Auto,
}

impl TransferMode {
    pub(crate) fn label(self) -> &'static str {
        match self { Self::Binary => "Binary", Self::Ascii => "Text (ASCII)", Self::Auto => "Automatic" }
    }

    pub fn from_code(value: &str) -> Self {
        match value.trim().to_ascii_uppercase().as_str() {
            "A" => Self::Ascii,
            "X" => Self::Auto,
            _ => Self::Binary,
        }
    }

    pub fn code(self) -> &'static str {
        match self { Self::Binary => "I", Self::Ascii => "A", Self::Auto => "X" }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct FtpDefaults {
    pub passive: bool,
    pub mode: TransferMode,
    pub ascii_masks: String,
    pub hidden: bool,
}

impl Default for FtpDefaults {
    fn default() -> Self {
        Self { passive: true, mode: TransferMode::Binary, ascii_masks: "*.txt *.htm*".into(), hidden: false }
    }
}

impl FtpDefaults {
    pub(crate) fn read(ini: &crate::ini::Ini) -> Self {
        Self {
            passive: ini.get_bool("FtpDefaults", "Passive", true),
            mode: TransferMode::from_code(ini.get_or("FtpDefaults", "TransferMode", "I")),
            ascii_masks: ini.get_or("FtpDefaults", "AsciiMasks", "*.txt *.htm*").into(),
            hidden: ini.get_bool("FtpDefaults", "ShowHidden", false),
        }
    }

    pub(crate) fn write(&self, ini: &mut crate::ini::Ini) {
        ini.set("FtpDefaults", "Passive", u8::from(self.passive));
        ini.set("FtpDefaults", "TransferMode", self.mode.code());
        ini.set("FtpDefaults", "AsciiMasks", &self.ascii_masks);
        ini.set("FtpDefaults", "ShowHidden", u8::from(self.hidden));
    }

    pub(crate) fn apply(&self, params: &mut ConnParams) {
        if params.protocol.is_ftp() {
            params.passive = self.passive;
            params.transfer_mode = self.mode;
            params.ascii_masks.clone_from(&self.ascii_masks);
        }
    }
}

/// A password that is never printed by `Debug`.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_empty() { "\"\"" } else { "\"***\"" })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FtpListing {
    #[default]
    Auto,
    Mlsd,
    List,
}

impl FtpListing {
    pub fn from_code(code: &str) -> Self {
        match code {
            "mlsd" => Self::Mlsd,
            "list" => Self::List,
            _ => Self::Auto,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Mlsd => "mlsd",
            Self::List => "list",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Automatic (MLSD when advertised)",
            Self::Mlsd => "Try MLSD first",
            Self::List => "LIST only",
        }
    }
}

pub const FTP_LIST_UTC_OFFSET_RANGE: std::ops::RangeInclusive<i16> = -14 * 60..=14 * 60;

/// Everything needed to log in to a server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnParams {
    pub protocol: Protocol,
    pub host: String,
    pub port: u16,
    /// Empty means anonymous (FTP).
    pub user: String,
    pub password: Option<Secret>,
    /// Private key for SFTP public-key login (OpenSSH or PuTTY format).
    pub key_file: Option<PathBuf>,
    /// Passive mode for FTP data connections (active mode otherwise).
    pub passive: bool,
    pub ftp_listing: FtpListing,
    /// Minutes east of UTC reported by LIST, e.g. +120 for UTC+02:00.
    pub ftp_list_utc_offset: i16,
    /// Optional pattern for nonstandard data returned by LIST.
    pub ftp_list_pattern: String,
    pub(crate) ftp_proxy: ftp_proxy::Proxy,
    pub timeout_seconds: u16,
    pub transfer_mode: TransferMode,
    pub ascii_masks: String,
    /// Directory to open after connecting; empty for the login directory.
    pub remote_dir: String,
}

impl ConnParams {
    fn ascii_for_mode(&self, mode: TransferMode, path: &str) -> bool {
        self.protocol.is_ftp() && match mode {
            TransferMode::Binary => false,
            TransferMode::Ascii => true,
            TransferMode::Auto => {
                let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
                !self.ascii_masks.trim().is_empty() && crate::mask::MaskSet::parse(&self.ascii_masks).matches(name, false)
            }
        }
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_secs(u64::from(self.timeout_seconds.clamp(1, 3600)))
    }

    pub fn new(protocol: Protocol, host: &str) -> ConnParams {
        ConnParams {
            protocol,
            host: host.to_string(),
            port: protocol.default_port(),
            user: String::new(),
            password: None,
            key_file: None,
            passive: true,
            ftp_listing: FtpListing::Auto,
            ftp_list_utc_offset: 0,
            ftp_list_pattern: String::new(),
            ftp_proxy: ftp_proxy::Proxy::default(),
            timeout_seconds: TIMEOUT.as_secs() as u16,
            transfer_mode: TransferMode::Binary,
            ascii_masks: "*.txt *.htm*".into(),
            remote_dir: String::new(),
        }
    }

    /// `ftp://user@host:port` (the port only when it isn't the default).
    pub fn url_prefix(&self) -> String {
        let user = if self.user.is_empty() { String::new() } else { format!("{}@", self.user) };
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        let port = if self.port == self.protocol.default_port() { String::new() } else { format!(":{}", self.port) };
        format!("{}://{user}{host}{port}", self.protocol.scheme())
    }

    /// Whether a password must be asked for before connecting.
    pub fn needs_password(&self) -> bool {
        let anonymous = self.protocol.is_ftp() && (self.user.is_empty() || self.user.eq_ignore_ascii_case("anonymous"));
        self.password.is_none() && !anonymous && self.key_file.is_none()
    }

    fn login_user(&self) -> &str {
        if self.user.is_empty() { "anonymous" } else { &self.user }
    }

    fn login_password(&self) -> &str {
        match &self.password {
            Some(p) => &p.0,
            None if self.protocol.is_ftp() && self.login_user() == "anonymous" => "mcommander@",
            None => "",
        }
    }
}

/// Parses what the user typed into "new connection": a host name, `host:port`,
/// `user@host` or a URL like `sftp://user@host:2222/path`.
pub fn parse_url(text: &str) -> Result<ConnParams, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("Enter a host name or URL.".into());
    }
    let (scheme, rest) = match text.split_once("://") {
        Some((s, r)) => (Some(s.to_ascii_lowercase()), r),
        None => (None, text),
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let (userinfo, hostport) = match authority.rfind('@') {
        Some(i) => (Some(&authority[..i]), &authority[i + 1..]),
        None => (None, authority),
    };
    let (host, port) = if let Some(inner) = hostport.strip_prefix('[') {
        // [IPv6]:port
        let end = inner.find(']').ok_or("Missing ] in IPv6 address.")?;
        let port = inner[end + 1..].strip_prefix(':').map(str::to_string);
        (inner[..end].to_string(), port)
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) if !h.contains(':') => (h.to_string(), Some(p.to_string())),
            _ => (hostport.to_string(), None),
        }
    };
    if host.is_empty() {
        return Err("The host name is missing.".into());
    }
    let port: Option<u16> = match port {
        Some(p) if !p.is_empty() => Some(p.parse().map_err(|_| format!("Invalid port: {p}"))?),
        _ => None,
    };
    let protocol = match scheme.as_deref() {
        None | Some("ftp") => Protocol::Ftp,
        Some("ftps") if port == Some(990) => Protocol::FtpsImplicit,
        Some("ftps") | Some("ftpes") => Protocol::Ftps,
        Some("ftpis") => Protocol::FtpsImplicit,
        Some("sftp") | Some("ssh") | Some("scp") => Protocol::Sftp,
        Some(other) => return Err(format!("Unsupported protocol: {other}://")),
    };
    let mut p = ConnParams::new(protocol, &host);
    if let Some(port) = port {
        p.port = port;
    }
    if let Some(ui) = userinfo {
        match ui.split_once(':') {
            Some((u, pw)) => {
                p.user = percent_decode(u);
                p.password = Some(Secret(percent_decode(pw)));
            }
            None => p.user = percent_decode(ui),
        }
    }
    p.remote_dir = percent_decode(path);
    Ok(p)
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push(h << 4 | l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// One directory entry on a server.
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteEntry {
    pub name: String,
    pub is_dir: bool,
    pub is_link: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// Unix permission bits, when the server reports them.
    pub mode: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteKind {
    File,
    Directory,
    Symlink,
    CharacterDevice,
    BlockDevice,
    Pipe,
    Socket,
}

#[derive(Debug, Default)]
pub struct RemoteProperties {
    pub kind: Option<RemoteKind>,
    pub owner: Option<String>,
    pub group: Option<String>,
    pub mode: Option<u32>,
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
    pub created: Option<SystemTime>,
    pub details: Option<(&'static str, String)>,
}

fn identity(id: Option<&str>, name: Option<&str>) -> Option<String> {
    match (id, name) {
        (Some(id), Some(name)) => Some(format!("{id} / {name}")),
        (id, name) => id.or(name).map(str::to_owned),
    }
}

/// Called with the bytes transferred so far; returning false cancels.
pub type Progress<'a> = &'a mut dyn FnMut(u64) -> bool;

/// A logged-in session. Paths are absolute and use `/`.
pub trait RemoteFs: Send {
    fn control_reply(&mut self, _dir: &str, _command: &str) -> io::Result<(u32, String)> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn set_download_cancellation(&mut self, _cancel: Option<Arc<Cancellation>>) -> io::Result<()> {
        Ok(())
    }

    /// The directory the server put us in after login.
    fn home(&mut self) -> io::Result<String>;
    fn list(&mut self, dir: &str) -> io::Result<Vec<RemoteEntry>>;
    fn list_for_sync(&mut self, dir: &str) -> io::Result<(Vec<RemoteEntry>, std::time::Duration)> {
        self.list(dir).map(|entries| (entries, std::time::Duration::from_secs(2)))
    }
    fn ftp_show_hidden(&mut self, _enabled: bool) {}
    fn properties(&mut self, path: &str) -> io::Result<RemoteProperties>;
    fn permission_entries(&mut self, dir: &str) -> io::Result<Vec<RemoteEntry>> {
        self.list(dir)
    }
    fn set_permissions(&mut self, path: &str, mode: u32) -> io::Result<()>;
    fn download(&mut self, path: &str, out: &mut dyn Write, progress: Progress) -> io::Result<()>;
    fn download_ascii(&mut self, _path: &str, _out: &mut dyn Write, _progress: Progress) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn upload_ascii(&mut self, _path: &str, _input: &mut dyn Read, _progress: Progress) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn download_from(&mut self, path: &str, offset: u64, out: &mut dyn Write, progress: Progress) -> io::Result<()> {
        if offset == 0 { self.download(path, out, progress) }
        else { Err(io::Error::new(io::ErrorKind::Unsupported, "This protocol cannot resume a download.")) }
    }
    fn upload(&mut self, path: &str, input: &mut dyn Read, progress: Progress) -> io::Result<()>;
    fn append_upload(&mut self, _path: &str, _offset: u64, _input: &mut dyn Read, _progress: Progress) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn mkdir(&mut self, path: &str) -> io::Result<()>;
    fn remove_file(&mut self, path: &str) -> io::Result<()>;
    fn remove_dir(&mut self, path: &str) -> io::Result<()>;
    fn rename(&mut self, from: &str, to: &str) -> io::Result<()>;
    /// Best effort: servers without a way to set times return an error.
    fn set_modified(&mut self, path: &str, time: SystemTime) -> io::Result<()>;
}

/// Why a connection attempt failed.
#[derive(Clone, Debug)]
pub enum ConnectError {
    /// SFTP: the server's host key isn't trusted yet (or changed).
    HostKey(HostKeyInfo),
    /// FTPS: the certificate isn't trusted by Windows and wasn't accepted before.
    Certificate(CertInfo),
    /// Login was refused.
    Auth(String),
    Other(String),
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConnectError::HostKey(k) if k.changed => write!(f, "The host key of {} has CHANGED ({})", k.host, k.fingerprint),
            ConnectError::HostKey(k) => write!(f, "Unknown host key for {} ({})", k.host, k.fingerprint),
            ConnectError::Certificate(c) => write!(f, "Untrusted certificate for {}: {}", c.host, c.reason),
            ConnectError::Auth(m) => write!(f, "Login failed: {m}"),
            ConnectError::Other(m) => f.write_str(m),
        }
    }
}

impl From<ConnectError> for io::Error {
    fn from(e: ConnectError) -> io::Error {
        let kind = match e {
            ConnectError::Auth(_) => io::ErrorKind::PermissionDenied,
            _ => io::ErrorKind::ConnectionRefused,
        };
        io::Error::new(kind, e.to_string())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostKeyInfo {
    pub host: String,
    pub port: u16,
    pub algorithm: String,
    /// `SHA256:...` as printed by OpenSSH.
    pub fingerprint: String,
    /// A different key is on record for this host.
    pub changed: bool,
    /// The key in OpenSSH public key format (to save it).
    pub openssh: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CertInfo {
    pub host: String,
    pub port: u16,
    /// SHA-256 of the server certificate, hex with colons.
    pub fingerprint: String,
    pub reason: String,
}

/// Trust decisions for one connection attempt: the persistent store plus
/// fingerprints the user accepted for this session only.
#[derive(Clone, Debug, Default)]
pub struct Trust {
    pub store: TrustStore,
    pub accepted: Vec<String>,
}

impl Trust {
    pub fn accepts(&self, fingerprint: &str) -> bool {
        self.accepted.iter().any(|a| a == fingerprint)
    }
}

/// Opens and logs in a new session.
pub fn connect(params: &ConnParams, trust: &Trust) -> Result<Box<dyn RemoteFs>, ConnectError> {
    connect_for_download(params, trust, None)
}

fn connect_for_download(params: &ConnParams, trust: &Trust, cancel: Option<Arc<Cancellation>>) -> Result<Box<dyn RemoteFs>, ConnectError> {
    if params.protocol.is_ftp() {
        Ok(Box::new(ftp::FtpFs::connect(params, trust, cancel)?))
    } else {
        Ok(Box::new(sftp::SftpFs::connect(params, trust)?))
    }
}

static NEXT_CONN_ID: AtomicU64 = AtomicU64::new(1);

/// A server connection shared by the panels (and tabs) that show it.
pub struct Connection {
    pub id: u64,
    pub params: ConnParams,
    /// Saved connection name, or the host for ad-hoc connections.
    pub name: String,
    trust: Mutex<Trust>,
    session: Mutex<Option<Box<dyn RemoteFs>>>,
    transfer_mode: AtomicU8,
    ftp_hidden: AtomicU8,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Connection#{}({})", self.id, self.params.url_prefix())
    }
}

impl PartialEq for Connection {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for Connection {}

impl std::hash::Hash for Connection {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl Connection {
    pub fn new(params: ConnParams, name: String, trust: Trust, session: Box<dyn RemoteFs>) -> Arc<Connection> {
        let transfer_mode = AtomicU8::new(params.transfer_mode as u8);
        Arc::new(Connection {
            id: NEXT_CONN_ID.fetch_add(1, Ordering::Relaxed),
            params,
            name,
            trust: Mutex::new(trust),
            session: Mutex::new(Some(session)),
            transfer_mode,
            ftp_hidden: AtomicU8::new(0),
        })
    }

    pub fn url_prefix(&self) -> String {
        self.params.url_prefix()
    }

    pub(crate) fn transfer_mode(&self) -> TransferMode {
        match self.transfer_mode.load(Ordering::Relaxed) {
            code if code == TransferMode::Ascii as u8 => TransferMode::Ascii,
            code if code == TransferMode::Auto as u8 => TransferMode::Auto,
            _ => TransferMode::Binary,
        }
    }

    pub(crate) fn set_transfer_mode(&self, mode: TransferMode) {
        self.transfer_mode.store(mode as u8, Ordering::Relaxed);
    }

    pub(crate) fn ascii_transfer(&self, path: &str) -> bool {
        self.params.ascii_for_mode(self.transfer_mode(), path)
    }

    pub(crate) fn set_ftp_hidden(&self, show: bool) {
        self.ftp_hidden.store(if show { 2 } else { 1 }, Ordering::Relaxed);
    }

    pub(crate) fn show_hidden(&self, default: bool) -> bool {
        match self.ftp_hidden.load(Ordering::Relaxed) {
            1 => false,
            2 => true,
            _ => default,
        }
    }

    fn apply_ftp_listing(&self, fs: &mut dyn RemoteFs) {
        fs.ftp_show_hidden(self.show_hidden(false));
    }

    pub(crate) fn trust(&self) -> Trust {
        self.trust.lock().unwrap().clone()
    }

    /// Runs `f` on the shared session, reconnecting once when the server
    /// dropped the connection (idle timeouts are common on FTP).
    pub fn with<T>(&self, mut f: impl FnMut(&mut dyn RemoteFs) -> io::Result<T>) -> io::Result<T> {
        let mut guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = Some(connect(&self.params, &self.trust())?);
        }
        let session = guard.as_mut().unwrap().as_mut();
        self.apply_ftp_listing(session);
        match f(session) {
            Err(e) if is_disconnect(&e) => {
                *guard = None;
                let mut fresh = connect(&self.params, &self.trust())?;
                self.apply_ftp_listing(fresh.as_mut());
                let r = f(fresh.as_mut());
                *guard = Some(fresh);
                r
            }
            r => r,
        }
    }

    /// Mutating commands can have succeeded before a connection error arrived.
    pub(crate) fn with_once<T>(&self, f: impl FnOnce(&mut dyn RemoteFs) -> io::Result<T>) -> io::Result<T> {
        let mut session = self.session.lock().unwrap_or_else(|error| error.into_inner());
        if session.is_none() {
            *session = Some(connect(&self.params, &self.trust())?);
        }
        let fs = session.as_mut().unwrap().as_mut();
        self.apply_ftp_listing(fs);
        let result = f(fs);
        if result.as_ref().is_err_and(is_disconnect) {
            *session = None;
        }
        result
    }

    /// A session for a file operation: a new connection so the panels stay
    /// usable, or the shared one when the server allows only one login.
    pub fn borrow_session(&self) -> io::Result<Box<dyn RemoteFs>> {
        self.borrow_download_session(None)
    }

    fn borrow_download_session(&self, cancel: Option<Arc<Cancellation>>) -> io::Result<Box<dyn RemoteFs>> {
        let result = connect_for_download(&self.params, &self.trust(), cancel.clone());
        if let Some(cancel) = &cancel {
            cancel.check()?;
        }
        match result {
            Ok(mut s) => { self.apply_ftp_listing(s.as_mut()); Ok(s) }
            Err(e) => {
                let mut guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
                let session = guard.as_mut().ok_or_else(|| io::Error::from(e))?;
                session.set_download_cancellation(cancel)?;
                self.apply_ftp_listing(session.as_mut());
                Ok(guard.take().unwrap())
            }
        }
    }

    /// Returns a borrowed session; it becomes the shared one if that is gone.
    pub fn give_back(&self, mut session: Box<dyn RemoteFs>) {
        let mut guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() && session.set_download_cancellation(None).is_ok() {
            *guard = Some(session);
        }
    }

    /// Logs out; later calls reconnect on demand.
    pub fn close(&self) {
        let mut guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
        *guard = None;
    }
}

/// The session of a file operation: reconnects once when the server dropped
/// the connection, and is handed back to the [`Connection`] when done.
pub struct JobSession {
    conn: Arc<Connection>,
    fs: Option<Box<dyn RemoteFs>>,
    cancel: Option<Arc<Cancellation>>,
}

impl JobSession {
    pub fn open(conn: &Arc<Connection>) -> io::Result<JobSession> {
        Ok(JobSession { conn: conn.clone(), fs: Some(conn.borrow_session()?), cancel: None })
    }

    pub(crate) fn open_cancellable(conn: &Arc<Connection>, cancel: Arc<Cancellation>) -> io::Result<JobSession> {
        cancel.check()?;
        let fs = conn.borrow_download_session(Some(cancel.clone()))?;
        Ok(JobSession { conn: conn.clone(), fs: Some(fs), cancel: Some(cancel) })
    }

    fn check_cancel(&self) -> io::Result<()> {
        self.cancel.as_ref().map_or(Ok(()), |cancel| cancel.check())
    }

    fn reconnect(&self) -> io::Result<Box<dyn RemoteFs>> {
        self.check_cancel()?;
        let result = connect_for_download(&self.conn.params, &self.conn.trust(), self.cancel.clone());
        self.check_cancel()?;
        let mut session = result.map_err(io::Error::from)?;
        self.conn.apply_ftp_listing(session.as_mut());
        Ok(session)
    }

    pub fn call<T>(&mut self, mut f: impl FnMut(&mut dyn RemoteFs) -> io::Result<T>) -> io::Result<T> {
        self.check_cancel()?;
        if self.fs.is_none() {
            self.fs = Some(self.reconnect()?);
        }
        let result = f(self.fs.as_mut().unwrap().as_mut());
        self.check_cancel()?;
        match result {
            Err(e) if is_disconnect(&e) => {
                self.fs = None;
                let mut fresh = self.reconnect()?;
                let r = f(fresh.as_mut());
                self.fs = Some(fresh);
                self.check_cancel()?;
                r
            }
            r => r,
        }
    }

    /// A mutation with an unknown outcome must be inspected before retrying.
    pub fn call_once<T>(&mut self, f: impl FnOnce(&mut dyn RemoteFs) -> io::Result<T>) -> io::Result<T> {
        self.check_cancel()?;
        if self.fs.is_none() {
            self.fs = Some(self.reconnect()?);
        }
        let result = f(self.fs.as_mut().unwrap().as_mut());
        if result.as_ref().is_err_and(is_disconnect) {
            self.fs = None;
        }
        result
    }
}

impl Drop for JobSession {
    fn drop(&mut self) {
        if let Some(fs) = self.fs.take()
            && self.check_cancel().is_ok()
        {
            self.conn.give_back(fs);
        }
    }
}

pub(crate) fn directory_bytes(session: &mut JobSession, conn: &Connection, root: &str, ignored: &crate::ignore_list::IgnoreList) -> io::Result<u64> {
    let mut total = 0u64;
    let mut stack = vec![(root.to_owned(), 0)];
    while let Some((path, depth)) = stack.pop() {
        if depth >= 256 {
            return Err(io::Error::other(format!("{path}: Directory nesting limit reached")));
        }
        let entries = session.call(|fs| fs.list(&path)).map_err(|error| {
            io::Error::new(error.kind(), format!("{path}: {error}"))
        })?;
        for entry in entries {
            if entry.is_link || matches!(entry.name.as_str(), "" | "." | "..")
                || entry.name.contains(['/', '\r', '\n', '\0'])
            {
                continue;
            }
            let child = join(&path, &entry.name);
            if ignored.hides_remote_below(conn, &child, entry.is_dir, Some(root)) { continue; }
            if entry.is_dir {
                stack.push((child, depth + 1));
            } else {
                total = total.saturating_add(entry.size);
            }
        }
    }
    Ok(total)
}

/// Errors that mean the session is gone (worth one reconnect).
pub fn is_disconnect(e: &io::Error) -> bool {
    use io::ErrorKind::*;
    matches!(e.kind(), ConnectionAborted | ConnectionReset | BrokenPipe | NotConnected | UnexpectedEof | TimedOut)
        || e.to_string().contains("421")
}

// ---- remote paths ------------------------------------------------------------------

/// `dir` + `name` with exactly one `/` between them.
pub fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() || dir == "/" {
        format!("/{name}")
    } else {
        format!("{}/{name}", dir.trim_end_matches('/'))
    }
}

/// The parent directory and the last component of an absolute path.
pub fn split(path: &str) -> Option<(String, String)> {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let i = trimmed.rfind('/')?;
    let parent = if i == 0 { "/".to_string() } else { trimmed[..i].to_string() };
    Some((parent, trimmed[i + 1..].to_string()))
}

/// Makes a server path absolute and canonical (`/a/b`, `/` for the root).
pub fn normalize(path: &str, base: &str) -> String {
    let joined = if path.starts_with('/') { path.to_string() } else { format!("{base}/{path}") };
    let mut parts: Vec<&str> = Vec::new();
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    format!("/{}", parts.join("/"))
}

/// `rwxr-xr-x` for Unix permission bits.
pub fn mode_string(mode: u32) -> String {
    let mut s = String::with_capacity(9);
    for (shift, special, lower, upper) in [(6, 0o4000, 's', 'S'), (3, 0o2000, 's', 'S'), (0, 0o1000, 't', 'T')] {
        let bits = (mode >> shift) & 7;
        s.push(if bits & 4 != 0 { 'r' } else { '-' });
        s.push(if bits & 2 != 0 { 'w' } else { '-' });
        s.push(match (bits & 1 != 0, mode & special != 0) {
            (true, true) => lower,
            (false, true) => upper,
            (true, false) => 'x',
            (false, false) => '-',
        });
    }
    s
}

/// Converts listing entries to panel entries.
pub fn to_file_entries(list: Vec<RemoteEntry>, show_hidden: bool) -> Vec<crate::vfs::FileEntry> {
    use crate::format::{ATTR_DIRECTORY, ATTR_HIDDEN, ATTR_REPARSE};
    list.into_iter()
        .filter(|e| e.name != "." && e.name != ".." && !e.name.is_empty())
        .filter(|e| show_hidden || !e.name.starts_with('.'))
        .map(|e| {
            let mut attrs = 0;
            if e.is_dir {
                attrs |= ATTR_DIRECTORY;
            }
            if e.is_link {
                attrs |= ATTR_REPARSE;
            }
            if e.name.starts_with('.') {
                attrs |= ATTR_HIDDEN;
            }
            crate::vfs::FileEntry {
                name: e.name,
                is_dir: e.is_dir,
                is_parent: false,
                size: if e.is_dir { 0 } else { e.size },
                modified: e.modified,
                created: None,
                attrs,
                selected: Default::default(),
                dir_size: None,
                shell: None,
                wsl_link: None,
                full_path: None,
                display: None,
                mode: e.mode,
            }
        })
        .collect()
}

/// Shared multi-threaded runtime for FTP and SSH.
pub(crate) fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("mc-network")
            .enable_all()
            .build()
            .expect("tokio runtime")
    })
}

/// Resolves `host:port`, preferring IPv4 like most clients.
pub(crate) fn resolve(host: &str, port: u16) -> Result<std::net::SocketAddr, ConnectError> {
    use std::net::ToSocketAddrs;
    let addrs: Vec<_> = (host, port)
        .to_socket_addrs()
        .map_err(|e| ConnectError::Other(format!("Cannot resolve {host}: {e}")))?
        .collect();
    addrs
        .iter()
        .find(|a| a.is_ipv4())
        .or(addrs.first())
        .copied()
        .ok_or_else(|| ConnectError::Other(format!("Cannot resolve {host}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_urls_and_host_names() {
        let p = parse_url("ftp.example.com").unwrap();
        assert_eq!((p.protocol, p.host.as_str(), p.port), (Protocol::Ftp, "ftp.example.com", 21));
        assert!(!p.needs_password(), "anonymous FTP needs no password");

        let p = parse_url("sftp://me@nas.local:2222/home/me/").unwrap();
        assert_eq!((p.protocol, p.host.as_str(), p.port, p.user.as_str()), (Protocol::Sftp, "nas.local", 2222, "me"));
        assert_eq!(p.remote_dir, "/home/me/");
        assert!(p.needs_password());
        assert_eq!(p.url_prefix(), "sftp://me@nas.local:2222");

        let p = parse_url("ftps://u:p%40ss@host").unwrap();
        assert_eq!((p.protocol, p.password.clone().unwrap().0.as_str()), (Protocol::Ftps, "p@ss"));
        assert_eq!(parse_url("ftps://host:990").unwrap().protocol, Protocol::FtpsImplicit);
        assert_eq!(parse_url("ftpis://host").unwrap().port, 990);
        assert_eq!(parse_url("ftpes://host").unwrap().protocol, Protocol::Ftps);
        let p = parse_url("ftp://[::1]:2121/x").unwrap();
        assert_eq!((p.host.as_str(), p.port), ("::1", 2121));
        assert_eq!(p.url_prefix(), "ftp://[::1]:2121");
        assert!(parse_url("http://x").is_err());
        assert!(parse_url("ftp://host:99999").is_err());
        assert!(parse_url("  ").is_err());
        assert!(format!("{:?}", parse_url("ftp://a:secret@b").unwrap()).contains("***"));
    }

    #[test]
    fn remote_paths() {
        assert_eq!(join("/", "a"), "/a");
        assert_eq!(join("/a/", "b"), "/a/b");
        assert_eq!(split("/a/b"), Some(("/a".into(), "b".into())));
        assert_eq!(split("/a"), Some(("/".into(), "a".into())));
        assert_eq!(split("/"), None);
        assert_eq!(normalize("../c/./d", "/a/b"), "/a/c/d");
        assert_eq!(normalize("/", "/x"), "/");
        assert_eq!(normalize("..", "/"), "/");
        assert_eq!(mode_string(0o754), "rwxr-xr--");
    }
}
