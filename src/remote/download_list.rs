use super::{Connection, RemoteKind, parse_url};
use crate::ops::{Dest, OpKind, OpRequest, Source, valid_renamed_component};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const MAX_BYTES: u64 = 1024 * 1024;
const MAX_ENTRIES: usize = 500;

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

pub(crate) fn prepare_file(
    list: &Path,
    base: &Path,
    connections: &[Arc<Connection>],
) -> Result<Vec<OpRequest>, String> {
    let mut bytes = Vec::new();
    std::fs::File::open(list)
        .and_then(|file| file.take(MAX_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|error| format!("{} · {error}", list.display()))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("The download list exceeds 1 MiB.".into());
    }
    let text = crate::ini::decode_tc_text(&bytes, windows::Win32::Globalization::CP_ACP);
    let lines = parse_entries(&text, base, connections)?;
    lines
        .into_iter()
        .map(|entry| match entry {
            Entry::Ftp { index, conn, path, target } => request(conn, path, Some(target))
                .map_err(|error| format!("Download list, line {index} · {error}")),
            Entry::Web(download) => Ok(OpRequest {
                kind: OpKind::WebDownload(download), sources: Vec::new(), dest: None, mask: String::new(),
            }),
        })
        .collect()
}

enum Entry {
    Ftp { index: usize, conn: Arc<Connection>, path: String, target: PathBuf },
    Web(super::web_download::Download),
}

fn parse_entries(
    text: &str,
    base: &Path,
    connections: &[Arc<Connection>],
) -> Result<Vec<Entry>, String> {
    let mut entries = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        let invalid = |message| format!("Download list, line {} · {message}", index + 1);
        if entries.len() == MAX_ENTRIES {
            return Err(invalid("At most 500 entries may be queued at once."));
        }
        let (url, target) = line.split_once("->").map_or((line, None), |(url, target)| {
            (url.trim(), Some(target.trim()))
        });
        let target = match target {
            Some(target) => output_path(base, target).map_err(invalid)?,
            None => base.to_owned(),
        };
        if super::web_download::is_web_url(url) {
            entries.push(Entry::Web(super::web_download::Download::new(url, target).map_err(invalid)?));
            continue;
        }
        if !url.contains("://") {
            return Err(invalid("Enter an FTP, FTPS, HTTP or HTTPS URL."));
        }
        let params = parse_url(url).map_err(|_| invalid("Invalid FTP or FTPS URL."))?;
        if !params.protocol.is_ftp() || params.remote_dir.is_empty() || params.remote_dir == "/" {
            return Err(invalid(
                "Enter an FTP or FTPS URL for a file or subdirectory.",
            ));
        }
        if params.password.is_some() {
            return Err(invalid(
                "Remove the password from the URL and connect to the server first.",
            ));
        }
        let connection = connections
            .iter()
            .find(|conn| {
                conn.params.protocol == params.protocol
                    && conn.params.host.eq_ignore_ascii_case(&params.host)
                    && conn.params.port == params.port
                    && conn.params.user == params.user
            })
            .cloned()
            .ok_or_else(|| invalid("Connect to the server before importing this list."))?;
        let path = super::normalize(&params.remote_dir, "/");
        if path == "/" || path.contains(['\r', '\n', '\0']) {
            return Err(invalid("Invalid remote path."));
        }
        entries.push(Entry::Ftp { index: index + 1, conn: connection, path, target });
    }
    if entries.is_empty() {
        return Err("The download list has no entries.".into());
    }
    Ok(entries)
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
