use super::{Connection, RemoteKind, parse_url};
use crate::ops::{Dest, OpKind, OpRequest, OverwriteMode, Source, TransferBehavior, valid_renamed_component};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const MAX_BYTES: u64 = 1024 * 1024;
const MAX_ENTRIES: usize = 500;

#[test]
fn download_list_keeps_directive_order_and_scopes_headers() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let entries = parse_entries(concat!(
        "copyflags: 6\ncopy: input.txt -> first.txt\n",
        "sleep: 120\nheader: Referer: https://example.invalid/page\nhttps://example.invalid/archive.zip\n",
        "copyflags: 3\nheader:\nmove: first.txt -> final.txt\n"
    ), root).unwrap();
    assert_eq!(entries.len(), 4);
    assert_eq!(entries[0].overwrite, Some(OverwriteMode::RenameTarget));
    assert!(matches!(entries[0].operation, Operation::Local { moving: false, .. }));
    assert!(matches!(entries[1].operation, Operation::Delay(120)));
    let Operation::Web(web) = &entries[2].operation else { panic!("expected a web download") };
    assert!(format!("{web:?}").contains("Referer: https://example.invalid/page"));
    assert!(matches!(entries[3].operation, Operation::Local { moving: true, .. }));
    assert_eq!(entries[3].overwrite, Some(OverwriteMode::Skip));
    assert!(parse_entries("header: Authorization: hidden\nhttps://example.invalid/test", root).is_err());
}

#[test]
fn append_preserves_existing_downloads_and_their_encoding() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("downloads.txt");
    let first = "ftp://example.invalid/%D1%84%D0%B0%D0%B9%D0%BB.txt";
    let second = "ftps://example.invalid/new.txt";
    let old = format!("; Existing entries\r\n{first}");
    let utf16: Vec<_> = [0xFF, 0xFE].into_iter().chain(old.encode_utf16().flat_map(u16::to_le_bytes)).collect();
    std::fs::write(&path, &utf16).unwrap();
    append(&path, &[first.into(), second.into(), second.into()]).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert!(bytes.starts_with(&utf16));
    assert_eq!(crate::ini::decode_tc_text(&bytes, 1252), format!("{old}\r\n{second}\r\n"));
    append(&path, &[second.into()]).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

pub(crate) fn item_url(connection: &Connection, path: &str) -> Result<String, String> {
    let mut params = connection.params.clone();
    if path.contains(['\r', '\n', '\0']) || params.host.contains(['@', '/', '\r', '\n', '\0']) {
        return Err("The FTP item does not have a valid download URL.".into());
    }
    let encode = |text: &str, path: bool| {
        let mut output = String::new();
        for byte in text.bytes() {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) || path && byte == b'/' {
                output.push(byte as char);
            } else {
                use std::fmt::Write as _;
                let _ = write!(output, "%{byte:02X}");
            }
        }
        output
    };
    params.user = encode(&params.user, false);
    Ok(format!("{}{}", params.url_prefix(), encode(path, true)))
}

pub(crate) fn append(path: &Path, urls: &[String]) -> io::Result<()> {
    use crate::{archive_edit::Stamp, safe_output};

    let mut previous = Vec::new();
    let stamp = match path.symlink_metadata() {
        Ok(meta) if meta.is_file() && !safe_output::is_reparse(&meta) => {
            let stamp = Stamp::read(path)?;
            std::fs::File::open(path)?.take(MAX_BYTES + 1).read_to_end(&mut previous)?;
            Some(stamp)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
        Ok(_) => return Err(io::Error::other("Choose an ordinary download list file.")),
    };
    if previous.len() as u64 > MAX_BYTES {
        return Err(io::Error::other("The download list exceeds 1 MiB."));
    }
    let encoding = if previous.starts_with(&[0xFF, 0xFE]) { Some(true) }
        else if previous.starts_with(&[0xFE, 0xFF]) { Some(false) } else { None };
    let text = crate::ini::decode_tc_text(&previous, windows::Win32::Globalization::CP_ACP);
    let existing: std::collections::HashSet<_> = text.lines().map(str::trim).collect();
    let mut added = std::collections::HashSet::new();
    let mut suffix = String::new();
    if !text.is_empty() && !text.ends_with('\n') { suffix.push_str("\r\n"); }
    for url in urls.iter().filter(|url| !existing.contains(url.as_str()) && added.insert(url.as_str())) {
        suffix.push_str(url);
        suffix.push_str("\r\n");
    }
    if added.is_empty() { return Ok(()); }
    if existing.iter().filter(|line| !line.is_empty() && !line.starts_with(['#', ';'])).count()
        + added.len() > MAX_ENTRIES
    {
        return Err(io::Error::other("The download list exceeds 500 entries."));
    }
    if previous.is_empty() { previous.extend_from_slice(&[0xEF, 0xBB, 0xBF]); }
    if let Some(little) = encoding {
        for unit in suffix.encode_utf16() {
            previous.extend_from_slice(&if little { unit.to_le_bytes() } else { unit.to_be_bytes() });
        }
    } else {
        previous.extend_from_slice(suffix.as_bytes());
    }
    if previous.len() as u64 > MAX_BYTES {
        return Err(io::Error::other("The download list exceeds 1 MiB."));
    }
    let parent = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    staged.write_all(&previous)?;
    staged.as_file().sync_all()?;
    let staged = staged.into_temp_path();
    if let Some(expected) = stamp {
        if !path.symlink_metadata().is_ok_and(|meta| meta.is_file() && !safe_output::is_reparse(&meta))
            || Stamp::read(path)? != expected
        {
            return Err(io::Error::other("The download list changed and was kept."));
        }
        safe_output::replace(&staged, path)
    } else {
        safe_output::move_new(&staged, path)
    }
}

pub(crate) fn is_sensitive_control(line: &str) -> bool {
    let verb = line.split_whitespace().next().unwrap_or("");
    ["USER", "PASS", "ACCT", "ADAT"]
        .iter()
        .any(|name| verb.eq_ignore_ascii_case(name))
}

pub(crate) fn simple_control(line: &str) -> Option<String> {
    if line.len() > 4096 || line.contains(['\r', '\n', '\0']) {
        return None;
    }
    let verb = line.split_whitespace().next()?;
    let args = line[verb.len()..].trim_start();
    let verb = verb.to_ascii_uppercase();
    match (verb.as_str(), args.is_empty()) {
        ("PWD" | "SYST" | "FEAT" | "NOOP", true) | ("STAT" | "HELP", _) => {}
        ("SIZE" | "MDTM" | "MLST", false) => {}
        _ => return None,
    }
    Some(if args.is_empty() {
        verb
    } else {
        format!("{verb} {args}")
    })
}

#[cfg(test)]
pub(crate) fn prepare_file(
    list: &Path,
    base: &Path,
    connections: &[Arc<Connection>],
) -> Result<Vec<OpRequest>, String> {
    prepare(list, base, connections, None).map(|jobs| jobs.into_iter().map(|(request, _)| request).collect())
}

pub(crate) type PreparedJob = (OpRequest, TransferBehavior);

#[cfg(test)]
pub(crate) struct SiteOptions<'a> {
    pub sites: &'a [super::sites::Site],
    pub defaults: &'a super::FtpDefaults,
    pub trust: super::Trust,
}

#[cfg(test)]
pub(crate) fn prepare(
    list: &Path,
    base: &Path,
    connections: &[Arc<Connection>],
    sites: Option<SiteOptions<'_>>,
) -> Result<Vec<PreparedJob>, String> {
    let text = list_text(list)?;
    let mut connections = connections.to_vec();
    prepare_entries(&text, base, |params| resolve_endpoint(params, &mut connections, sites.as_ref())
        .map_err(PrepareError::Message)).map_err(|error| match error {
            PrepareError::Message(error) => error,
            PrepareError::Connect { .. } => unreachable!(),
        })
}

fn list_text(list: &Path) -> Result<String, String> {
    let mut bytes = Vec::new();
    std::fs::File::open(list)
        .and_then(|file| file.take(MAX_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|error| format!("{} · {error}", list.display()))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("The download list exceeds 1 MiB.".into());
    }
    Ok(crate::ini::decode_tc_text(&bytes, windows::Win32::Globalization::CP_ACP))
}

#[derive(Clone)]
pub(crate) struct ListWork {
    pub(crate) text: Arc<str>,
    pub(crate) base: PathBuf,
    pub(crate) connections: Vec<Arc<Connection>>,
}

impl std::fmt::Debug for ListWork {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ListWork").field("connections", &self.connections.len()).finish_non_exhaustive()
    }
}

pub(crate) enum PrepareError {
    Message(String),
    Connect { params: Box<super::ConnParams>, name: String, site: Option<usize> },
}

impl ListWork {
    pub(crate) fn new(list: &Path, base: PathBuf, connections: Vec<Arc<Connection>>) -> Result<Self, String> {
        Ok(Self { text: list_text(list)?.into(), base, connections })
    }

    pub(crate) fn prepare(&self, sites: &[super::sites::Site], defaults: &super::FtpDefaults) -> Result<Vec<PreparedJob>, PrepareError> {
        prepare_entries(&self.text, &self.base, |params| {
            if let Some(conn) = self.connections.iter().find(|conn| same_endpoint(&conn.params, params)) {
                return Ok(conn.clone());
            }
            let (mut params, name, site) = find_site(params, sites, defaults);
            params.remote_dir.clear();
            Err(PrepareError::Connect { params: Box::new(params), name, site })
        })
    }
}

fn prepare_entries(text: &str, base: &Path, mut resolve: impl FnMut(&super::ConnParams) -> Result<Arc<Connection>, PrepareError>)
    -> Result<Vec<PreparedJob>, PrepareError> {
    let lines = parse_entries(text, base).map_err(PrepareError::Message)?;
    lines
        .into_iter()
        .map(|entry| {
            let result = match entry.operation {
                Operation::Ftp { params, path, target } => resolve(&params)
                    .and_then(|conn| request(conn, path, Some(target)).map_err(PrepareError::Message)),
                Operation::Web(download) => Ok(OpRequest {
                    kind: OpKind::WebDownload(download), sources: Vec::new(), dest: None, mask: String::new(),
                }),
                Operation::Delay(time) => Ok(OpRequest {
                    kind: OpKind::QueueDelay(time), sources: Vec::new(), dest: None, mask: String::new(),
                }),
                Operation::Local { source, target, moving } => {
                    let (dir, mask) = local_destination(target);
                    Ok(OpRequest { kind: if moving { OpKind::Move } else { OpKind::Copy },
                        sources: vec![Source::Fs(source)], dest: Some(Dest::Dir(dir)), mask })
                }
                Operation::Upload { source, params, dir, mask } => resolve(&params)
                    .map(|conn| OpRequest { kind: OpKind::Copy, sources: vec![Source::Fs(source)],
                        dest: Some(Dest::Remote { conn, dir }), mask }),
            };
            result.map(|request| (request, TransferBehavior { overwrite: entry.overwrite, ..Default::default() }))
                .map_err(|error| match error {
                    PrepareError::Message(error) => PrepareError::Message(format!("Download list, line {} · {error}", entry.index)),
                    challenge => challenge,
                })
        })
        .collect()
}

struct Entry {
    index: usize,
    overwrite: Option<OverwriteMode>,
    operation: Operation,
}

enum Operation {
    Ftp { params: Box<super::ConnParams>, path: String, target: PathBuf },
    Web(super::web_download::Download),
    Delay(u32),
    Local { source: PathBuf, target: PathBuf, moving: bool },
    Upload { source: PathBuf, params: Box<super::ConnParams>, dir: String, mask: String },
}

fn parse_entries(
    text: &str,
    base: &Path,
) -> Result<Vec<Entry>, String> {
    let mut entries = Vec::new();
    let mut overwrite = None;
    let mut headers: Vec<String> = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        let invalid = |message| format!("Download list, line {} · {message}", index + 1);
        let directive = |name: &str| line.get(..name.len()).filter(|prefix| prefix.eq_ignore_ascii_case(name))
            .map(|_| line[name.len()..].trim());
        if let Some(value) = directive("copyflags:") {
            overwrite = Some(value.parse::<u8>().ok().and_then(OverwriteMode::from_command)
                .ok_or_else(|| invalid("Choose an overwrite mode from 0 to 9."))?);
            continue;
        }
        if let Some(value) = directive("header:") {
            if value.is_empty() { headers.clear(); continue; }
            let (name, value) = value.split_once(':').ok_or_else(|| invalid("Enter an HTTP header name and value."))?;
            if !["Referer", "Accept", "Accept-Language", "User-Agent"].iter().any(|allowed| name.eq_ignore_ascii_case(allowed))
                || value.len() > 4096 || value.chars().any(|char| char.is_control())
            {
                return Err(invalid("Supported HTTP headers are Referer, Accept, Accept-Language and User-Agent."));
            }
            headers.retain(|header| !header.split_once(':').is_some_and(|(key, _)| key.eq_ignore_ascii_case(name)));
            headers.push(format!("{name}: {}", value.trim()));
            continue;
        }
        if entries.len() == MAX_ENTRIES {
            return Err(invalid("At most 500 entries may be queued at once."));
        }
        let entry = |operation| Entry { index: index + 1, overwrite, operation };
        if let Some(time) = directive("sleep:") {
            entries.push(entry(Operation::Delay(time.parse::<u32>().map_err(|_| invalid("Enter a delay in milliseconds."))?)));
            continue;
        }
        if let Some(paths) = directive("put:") {
            let (source, target) = paths.split_once("->").ok_or_else(|| invalid("An upload needs a source and an FTP destination."))?;
            let source = output_path(base, source.trim()).map_err(invalid)?;
            let params = ftp_params(target.trim()).map_err(invalid)?;
            let path = super::normalize(&params.remote_dir, "/");
            let (dir, mask) = if params.remote_dir.ends_with('/') || path == "/" {
                (path, "*.*".into())
            } else {
                let (dir, name) = super::split(&path).ok_or_else(|| invalid("Enter the remote file name."))?;
                if !valid_renamed_component(&name) { return Err(invalid("Invalid upload file name.")); }
                (dir, name)
            };
            entries.push(entry(Operation::Upload { source, params: Box::new(params), dir, mask }));
            continue;
        }
        if let Some((paths, moving)) = directive("copy:").map(|paths| (paths, false))
            .or_else(|| directive("move:").map(|paths| (paths, true)))
            .or_else(|| (!line.contains("://") && line.contains("->")).then_some((line, false)))
        {
            let (source, target) = paths.split_once("->").ok_or_else(|| invalid("Enter a source and a destination."))?;
            let source = output_path(base, source.trim()).map_err(invalid)?;
            let target = output_path(base, target.trim()).map_err(invalid)?;
            entries.push(entry(Operation::Local { source, target, moving }));
            continue;
        }
        let (url, target) = line.split_once("->").map_or((line, None), |(url, target)| {
            (url.trim(), Some(target.trim()))
        });
        let target = match target {
            Some(target) => output_path(base, target).map_err(invalid)?,
            None => base.to_owned(),
        };
        if super::web_download::is_web_url(url) {
            let mut download = super::web_download::Download::new(url, target).map_err(invalid)?;
            download.set_headers(&headers);
            entries.push(entry(Operation::Web(download)));
            continue;
        }
        if !url.contains("://") {
            return Err(invalid("Enter an FTP, FTPS, HTTP or HTTPS URL."));
        }
        let params = ftp_params(url).map_err(invalid)?;
        if params.remote_dir.is_empty() || params.remote_dir == "/" {
            return Err(invalid(
                "Enter an FTP or FTPS URL for a file or subdirectory.",
            ));
        }
        let path = super::normalize(&params.remote_dir, "/");
        if path == "/" || path.contains(['\r', '\n', '\0']) {
            return Err(invalid("Invalid remote path."));
        }
        entries.push(entry(Operation::Ftp { params: Box::new(params), path, target }));
    }
    if entries.is_empty() {
        return Err("The download list has no entries.".into());
    }
    Ok(entries)
}

fn ftp_params(url: &str) -> Result<super::ConnParams, &'static str> {
    let params = parse_url(url).map_err(|_| "Invalid FTP or FTPS URL.")?;
    if !params.protocol.is_ftp() { return Err("Enter an FTP or FTPS URL."); }
    if params.password.is_some() { return Err("Remove the password from the URL and connect to the server first."); }
    if params.remote_dir.contains(['\r', '\n', '\0']) { return Err("Invalid remote path."); }
    Ok(params)
}

fn local_destination(target: PathBuf) -> (PathBuf, String) {
    if target.is_dir() {
        (target, "*.*".into())
    } else {
        let name = target.file_name().unwrap_or_default().to_string_lossy().into_owned();
        (target.parent().unwrap_or(Path::new(".")).to_owned(), name)
    }
}

fn same_endpoint(existing: &super::ConnParams, params: &super::ConnParams) -> bool {
    existing.protocol == params.protocol && existing.host.eq_ignore_ascii_case(&params.host)
        && existing.port == params.port && existing.user == params.user
}

fn find_site(params: &super::ConnParams, sites: &[super::sites::Site], defaults: &super::FtpDefaults) -> (super::ConnParams, String, Option<usize>) {
    if let Some((index, site)) = sites.iter().enumerate().find(|(_, site)| same_endpoint(&site.params, params)) {
        (site.resolved(), site.name.clone(), Some(index))
    } else {
        let mut params = params.clone();
        defaults.apply(&mut params);
        let name = params.host.clone();
        (params, name, None)
    }
}

#[cfg(test)]
fn resolve_endpoint(params: &super::ConnParams, connections: &mut Vec<Arc<Connection>>,
    sites: Option<&SiteOptions<'_>>,
) -> Result<Arc<Connection>, String> {
    if let Some(conn) = connections.iter().find(|conn| same_endpoint(&conn.params, params)) { return Ok(conn.clone()); }
    let sites = sites.ok_or("Connect to the server before importing this list.")?;
    let (mut params, name, _) = find_site(params, sites.sites, sites.defaults);
    if params.needs_password() { return Err("Connect first to enter a password or save this site.".into()); }
    params.remote_dir.clear();
    let session = super::connect(&params, &sites.trust).map_err(|error| error.to_string())?;
    let conn = Connection::new(params, name, sites.trust.clone(), session);
    if sites.defaults.hidden { conn.set_ftp_hidden(true); }
    connections.push(conn.clone());
    Ok(conn)
}

#[test]
fn ftp_list_connects_to_anonymous_endpoints_and_reuses_the_session() {
    use super::live_tests::{fixture, servers, trust_in};
    let remote = fixture();
    let temp = tempfile::tempdir().unwrap();
    let port = servers::ftp(remote.path(), None);
    let list = temp.path().join("download-list.txt");
    std::fs::write(&list, format!("ftp://127.0.0.1:{port}/hello.txt\nftp://127.0.0.1:{port}/sub%20dir/inner.txt\n")).unwrap();
    let defaults = super::FtpDefaults::default();
    let requests = prepare(&list, temp.path(), &[], Some(SiteOptions {
        sites: &[], defaults: &defaults, trust: trust_in(temp.path()),
    })).unwrap();
    let [first, second] = requests.as_slice() else { panic!("expected two downloads") };
    let connection = |request: &OpRequest| match &request.sources[0] {
        Source::Remote { conn, .. } => conn.id,
        _ => panic!("expected FTP source"),
    };
    assert_eq!(connection(&first.0), connection(&second.0));
}

fn output_path(base: &Path, target: &str) -> Result<PathBuf, &'static str> {
    let target = target.trim_matches('"');
    if target.is_empty() || target.contains(['\r', '\n', '\0']) {
        return Err("Invalid output path.");
    }
    let target = crate::vfs::resolve_input_path(base, target);
    if !target.file_name().and_then(|name| name.to_str()).is_some_and(valid_renamed_component) {
        return Err("The destination must include a valid file or folder name.");
    }
    Ok(target)
}

pub(crate) fn request(
    conn: Arc<Connection>,
    path: String,
    target: Option<PathBuf>,
) -> Result<OpRequest, String> {
    let info = conn
        .with(|session| session.properties(&path))
        .map_err(|error| format!("{path} · {error}"))?;
    let is_dir = match info.kind {
        Some(RemoteKind::Directory) => true,
        Some(RemoteKind::File) => false,
        _ => return Err(format!("{path} is not a regular file or folder.")),
    };
    let target = target.ok_or("Choose a local destination folder.")?;
    let (parent, mask) = if target.is_dir() {
        (target, "*.*".to_owned())
    } else {
        let name = target
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| valid_renamed_component(name))
            .ok_or("The destination must include a valid file or folder name.")?;
        let dir = target
            .parent()
            .ok_or("The destination has no parent folder.")?;
        (dir.to_owned(), name.to_owned())
    };
    Ok(OpRequest {
        kind: OpKind::Copy,
        sources: vec![Source::Remote {
            conn,
            path,
            is_dir,
            is_link: false,
            size: info.size.unwrap_or_default(),
            modified: info.modified,
        }],
        dest: Some(Dest::Dir(parent)),
        mask,
    })
}

#[test]
fn ftp_control_does_not_accept_credentials_or_multiline_commands() {
    assert!(is_sensitive_control("pass example"));
    assert_eq!(
        simple_control("size file Ⅳ.txt").as_deref(),
        Some("SIZE file Ⅳ.txt")
    );
    assert!(simple_control("STAT\r\nPWD").is_none());
    assert!(simple_control("RETR name").is_none());
    assert!(simple_control("NOOP unexpected").is_none());
}

#[test]
fn ftp_list_resolves_connected_sources_and_downloads_to_the_chosen_path() {
    use super::live_tests::{fixture, servers, trust_in};
    use std::time::{Duration, Instant};
    let remote = fixture();
    let local = tempfile::tempdir().unwrap();
    let port = servers::ftp(remote.path(), None);
    let mut params = super::ConnParams::new(super::Protocol::Ftp, "127.0.0.1");
    params.port = port;
    let trust = trust_in(local.path());
    let session = super::connect(&params, &trust).unwrap();
    let conn = Connection::new(params, "Local FTP".into(), trust, session);
    let (status, reply) = conn
        .with(|session| session.control_reply("/sub dir", "PWD"))
        .unwrap();
    assert_eq!(status, 257);
    assert!(reply.contains("/sub dir"), "{reply}");
    let (status, _) = conn
        .with(|session| session.control_reply("/", "SIZE does-not-exist.txt"))
        .unwrap();
    assert!(status >= 400);

    let list = local.path().join("download-list.txt");
    let prefix = format!("ftp://127.0.0.1:{port}");
    std::fs::write(&list, format!("\u{feff}# Fixture\n{prefix}/sub%20dir/inner.txt -> \"한 폴더\\Ⅳ.txt\"\n{prefix}/hello.txt")).unwrap();
    let requests = prepare_file(&list, local.path(), std::slice::from_ref(&conn)).unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].mask, "Ⅳ.txt");
    for (index, request) in requests.into_iter().enumerate() {
        let job = crate::ops::Job::start(index as u64, request, egui::Context::default(), None);
        let limit = Instant::now() + Duration::from_secs(8);
        loop {
            let progress = job.progress();
            if progress.finished {
                assert!(progress.errors.is_empty(), "{:?}", progress.errors);
                break;
            }
            assert!(Instant::now() < limit, "{progress:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    assert_eq!(
        std::fs::read(local.path().join("한 폴더").join("Ⅳ.txt")).unwrap(),
        b"inner"
    );
    assert_eq!(
        std::fs::read(local.path().join("hello.txt")).unwrap(),
        b"hello world"
    );
    std::fs::write(
        &list,
        format!("{prefix}/hello.txt\nftp://a:secret@127.0.0.1:{port}/hello.txt"),
    )
    .unwrap();
    let error = prepare_file(&list, local.path(), &[conn]).unwrap_err();
    assert!(error.contains("line 2") && !error.contains("secret"));
}
