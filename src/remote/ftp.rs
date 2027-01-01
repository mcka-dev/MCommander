//! FTP and FTPS client (suppaftp with rustls). Certificates are checked
//! against the Windows root store; a certificate the user accepted before is
//! pinned by its SHA-256 fingerprint.

use super::{Cancellation, CertInfo, ConnParams, ConnectError, FtpListing, Progress, Protocol, RemoteEntry, RemoteFs, RemoteKind, RemoteProperties, Trust};
use super::ftp_listing::{Pattern, time_to_utc};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;
use suppaftp::tokio::{AsyncRustlsConnector, AsyncRustlsFtpStream};
use suppaftp::types::FileType;
use suppaftp::{FtpError, Mode, Status};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

type FtpResult<T> = Result<T, FtpError>;

pub struct FtpFs {
    ftp: Option<AsyncRustlsFtpStream>,
    timeout: std::time::Duration,
    mlsd: bool,
    show_hidden: bool,
    list_utc_offset: i16,
    list_pattern: Option<Pattern>,
    mfmt: bool,
    home: String,
    dos: bool,
    ascii: bool,
    cancel: Option<Arc<Cancellation>>,
}

/// Bounds each wait independently so a large transfer can continue while data is flowing.
async fn ftp_wait<T>(timeout: std::time::Duration, operation: impl Future<Output = FtpResult<T>>) -> FtpResult<T> {
    tokio::time::timeout(timeout, operation).await
        .map_err(|error| FtpError::ConnectionError(error.into()))?
}

async fn cancellable<T>(cancel: Option<&Cancellation>, operation: impl Future<Output = FtpResult<T>>) -> FtpResult<T> {
    if let Some(cancel) = cancel {
        tokio::select! {
            biased;
            _ = cancel.wait() => Err(FtpError::ConnectionError(super::cancellation::interrupted())),
            result = operation => result,
        }
    } else {
        operation.await
    }
}

impl FtpFs {
    pub fn connect(p: &ConnParams, trust: &Trust, cancel: Option<Arc<Cancellation>>) -> Result<FtpFs, ConnectError> {
        let list_pattern = Pattern::compile(&p.ftp_list_pattern).map_err(|error| ConnectError::Other(error.to_string()))?;
        let seen = Arc::new(Mutex::new(None));
        let fail = |e: FtpError| match seen.lock().unwrap().take() {
            Some(cert) => ConnectError::Certificate(cert),
            None => ConnectError::Other(format!("{}:{}: {}", p.host, p.port, describe(&e))),
        };
        let timeout = p.timeout();
        let proxy = p.ftp_proxy.applies_to(&p.host).then_some(&p.ftp_proxy);
        if proxy.is_some() && p.protocol == Protocol::FtpsImplicit {
            return Err(ConnectError::Other("The selected proxy supports FTP and explicit FTPS.".into()));
        }
        let login = async {
            let (mut ftp, ipv6) = if let Some(proxy) = proxy {
                let password = (proxy.method != super::ftp_proxy::Method::Socks4 && !proxy.user.is_empty())
                    .then(|| super::sites::read_credential(&proxy.credential_target()).map(super::Secret)).flatten();
                let stream = ftp_wait(timeout, async {
                    proxy.connect(&p.host, p.port, password.as_ref().map(|secret| secret.0.as_str()))
                        .await.map_err(FtpError::ConnectionError)
                }).await?;
                let ftp = ftp_wait(timeout, AsyncRustlsFtpStream::connect_with_stream(stream)).await?;
                let proxy = proxy.clone();
                let host = p.host.clone();
                let ipv6 = host.parse::<std::net::Ipv6Addr>().is_ok();
                let ftp = ftp.passive_stream_builder(move |address| {
                    let proxy = proxy.clone();
                    let host = host.clone();
                    let password = password.clone();
                    Box::pin(async move {
                        ftp_wait(timeout, async {
                            proxy.connect(&host, address.port(), password.as_ref().map(|secret| secret.0.as_str()))
                                .await.map_err(FtpError::ConnectionError)
                        }).await
                    })
                });
                (ftp, ipv6)
            } else {
                let addrs: Vec<_> = ftp_wait(timeout, async {
                    tokio::net::lookup_host((p.host.as_str(), p.port)).await.map_err(FtpError::ConnectionError)
                }).await?.collect();
                let addr = addrs.iter().find(|addr| addr.is_ipv4()).or(addrs.first()).copied()
                    .ok_or_else(|| FtpError::ConnectionError(io::Error::other("No address found")))?;
                let ftp = if p.protocol == Protocol::FtpsImplicit {
                    ftp_wait(timeout, AsyncRustlsFtpStream::connect_secure_implicit(addr, connector(p, trust, &seen), &p.host)).await?
                } else {
                    ftp_wait(timeout, AsyncRustlsFtpStream::connect(addr)).await?
                };
                (ftp, addr.is_ipv6())
            };
            if p.protocol == Protocol::Ftps {
                ftp = ftp_wait(timeout, ftp.into_secure(connector(p, trust, &seen), &p.host)).await?;
            }
            if p.protocol == Protocol::FtpsImplicit {
                // Some implicit FTPS servers enable data protection automatically.
                ftp_wait(timeout, ftp.custom_command("PBSZ 0", &[Status::CommandOk])).await
                    .map(|_| ()).or_else(ignore_unsupported)?;
                ftp_wait(timeout, ftp.custom_command("PROT P", &[Status::CommandOk])).await
                    .map(|_| ()).or_else(ignore_unsupported)?;
            }
            if proxy.is_some() || p.passive {
                // Connect to the control peer even when PASV advertises a private address.
                ftp.set_mode(if ipv6 { Mode::ExtendedPassive } else { Mode::Passive });
                ftp.set_passive_nat_workaround(true);
            } else {
                ftp = ftp.active_mode(timeout);
            }
            let login = ftp_wait(timeout, ftp.login(p.login_user(), p.login_password())).await;
            Ok((ftp, login))
        };
        let (mut ftp, login) = super::runtime().block_on(cancellable(cancel.as_deref(), login)).map_err(fail)?;
        match login {
            Ok(()) => {}
            Err(FtpError::UnexpectedResponse(r)) => return Err(ConnectError::Auth(reply_text(&r))),
            Err(e) => return Err(fail(e)),
        }
        let init = async {
            ftp_wait(timeout, ftp.transfer_type(FileType::Binary)).await?;
            let feat = ftp_wait(timeout, ftp.feat()).await.or_else(ignore_unsupported)?;
            let has = |k: &str| feat.keys().any(|f| f.eq_ignore_ascii_case(k));
            if has("UTF8") {
                ftp_wait(timeout, ftp.opts("UTF8", Some("ON"))).await.or_else(ignore_unsupported)?;
            }
            let home = ftp_wait(timeout, ftp.pwd()).await.or_else(ignore_unsupported)?;
            let dos = home.contains(':') || home.contains('\\');
            let home = if dos { from_dos(&home) } else { home };
            let mut home = super::normalize(&home, "/");
            if !p.remote_dir.is_empty() {
                let remote_dir = if dos { from_dos(&p.remote_dir) } else { p.remote_dir.clone() };
                let dir = super::normalize(&remote_dir, &home);
                let native = if dos { to_dos(&dir) } else { dir.clone() };
                ftp_wait(timeout, ftp.cwd(&native)).await?;
                home = dir;
            }
            let mlsd = match p.ftp_listing {
                FtpListing::Auto => has("MLSD") || has("MLST"),
                FtpListing::Mlsd => true,
                FtpListing::List => false,
            };
            Ok((home, dos, mlsd, has("MFMT")))
        };
        let (home, dos, mlsd, mfmt) = super::runtime().block_on(cancellable(cancel.as_deref(), init)).map_err(fail)?;
        Ok(FtpFs { ftp: Some(ftp), timeout, mlsd, show_hidden: false, list_utc_offset: p.ftp_list_utc_offset, list_pattern, mfmt, home, dos, ascii: false, cancel })
    }

    /// Server path for an internal `/a/b` path.
    fn native(&self, path: &str) -> String {
        if self.dos { to_dos(path) } else { path.to_string() }
    }

    fn run<T>(&mut self, operation: impl AsyncFnOnce(&mut AsyncRustlsFtpStream) -> FtpResult<T>) -> FtpResult<T> {
        let ftp = self.ftp.as_mut().ok_or_else(|| FtpError::ConnectionError(io::Error::new(
            io::ErrorKind::ConnectionAborted, "FTP session closed",
        )))?;
        let result = super::runtime().block_on(cancellable(self.cancel.as_deref(), operation(ftp)));
        // A cancelled or timed-out command can leave a partial reply on the control connection.
        if matches!(&result, Err(FtpError::ConnectionError(_))) {
            self.ftp = None;
        }
        result
    }

    fn command<T>(&mut self, operation: impl AsyncFnOnce(&mut AsyncRustlsFtpStream) -> FtpResult<T>) -> FtpResult<T> {
        let timeout = self.timeout;
        self.run(async |ftp| ftp_wait(timeout, operation(ftp)).await)
    }

    fn ascii_transfer<T>(&mut self, transfer: impl FnOnce(&mut Self) -> io::Result<T>) -> io::Result<T> {
        self.command(async |ftp| ftp.custom_command("TYPE A", &[Status::CommandOk]).await)
            .map_err(io_err)?;
        self.ascii = true;
        let result = transfer(self);
        self.ascii = false;
        if result.is_err() {
            self.ftp = None;
            return result;
        }
        let reset = self.command(async |ftp| ftp.transfer_type(FileType::Binary).await).map_err(io_err);
        if reset.is_err() {
            self.ftp = None;
        }
        reset.and(result)
    }

    fn list_lines(&mut self, dir: &str) -> io::Result<Vec<RemoteEntry>> {
        // Changing into the directory first copes with servers that
        // misinterpret paths containing spaces in LIST arguments.
        let dir = self.native(dir);
        self.command(async |ftp| ftp.cwd(&dir).await).map_err(io_err)?;
        // Some servers refuse MLSD with 550, which could also mean the folder is unreadable.
        let mut refused = false;
        if self.mlsd && !self.show_hidden {
            match self.command(async |ftp| ftp.mlsd(None).await) {
                Ok(lines) => return Ok(lines.iter().filter_map(|l| parse_mlsx(l)).collect()),
                Err(FtpError::UnexpectedResponse(r)) if (500..=504).contains(&r.status.code()) => self.mlsd = false,
                Err(FtpError::UnexpectedResponse(r)) if r.status.code() == 550 => refused = true,
                Err(e) => return Err(io_err(e)),
            }
        }
        let argument = self.show_hidden.then_some("-la");
        let lines = match self.command(async |ftp| ftp.list(argument).await) {
            Err(FtpError::UnexpectedResponse(reply)) if argument.is_some() && matches!(reply.status.code(), 500..=504 | 550) =>
                self.command(async |ftp| ftp.list(None).await),
            result => result,
        }.map_err(io_err)?;
        if refused {
            self.mlsd = false;
        }
        if let Some(pattern) = &self.list_pattern {
            let mut entries = Vec::new();
            for (index, line) in lines.iter().enumerate() {
                if let Some(entry) = pattern.parse(line, self.list_utc_offset)
                    .map_err(|error| io::Error::new(error.kind(), format!("FTP LIST line {}: {error}", index + 1)))?
                {
                    entries.push(entry);
                }
            }
            return Ok(entries);
        }
        Ok(lines.iter().filter_map(|line| {
            let mut entry = parse_list_line(line)?;
            entry.modified = time_to_utc(entry.modified, self.list_utc_offset);
            Some(entry)
        }).collect())
    }
}

/// A rejected optional command leaves the control channel ready for another command.
fn ignore_unsupported<T: Default>(error: FtpError) -> FtpResult<T> {
    match error {
        FtpError::UnexpectedResponse(_) | FtpError::BadResponse => Ok(T::default()),
        error => Err(error),
    }
}

/// Internal path for a DOS-style server path: `SD0:\a\b` becomes `/SD0:/a/b`.
/// Paths without a drive keep their form, so relative ones stay relative.
fn from_dos(path: &str) -> String {
    let p = path.replace('\\', "/");
    if p.contains(':') { format!("/{}", p.trim_matches('/')) } else { p }
}

/// DOS-style server path for an internal path: `/SD0:/a/b` becomes `SD0:\a\b`,
/// `/SD0:` the drive's root `SD0:\` and `/a` the server root's `\a`.
fn to_dos(path: &str) -> String {
    let s = path.trim_start_matches('/').replace('/', "\\");
    match s.split('\\').next() {
        Some(drive) if drive.ends_with(':') => {
            if s == drive { format!("{s}\\") } else { s }
        }
        _ => format!("\\{s}"),
    }
}

impl RemoteFs for FtpFs {
    fn control_reply(&mut self, dir: &str, command: &str) -> io::Result<(u32, String)> {
        validate_control_path(dir)?;
        validate_control_path(command)?;
        let native = self.native(dir);
        self.command(async |ftp| ftp.cwd(&native).await).map_err(io_err)?;
        match self.command(async |ftp| ftp.custom_command(command, &[]).await) {
            Ok(response) | Err(FtpError::UnexpectedResponse(response)) => {
                let status = response.status.code() as u32;
                let reply = &response.body[..response.body.len().min(16384)];
                Ok((status, String::from_utf8_lossy(reply).into_owned()))
            }
            Err(error) => Err(io_err(error)),
        }
    }

    fn set_download_cancellation(&mut self, cancel: Option<Arc<Cancellation>>) -> io::Result<()> {
        if let Some(old) = &self.cancel {
            old.check()?;
        }
        if let Some(new) = &cancel {
            new.check()?;
        }
        self.cancel = cancel;
        Ok(())
    }

    fn home(&mut self) -> io::Result<String> {
        Ok(self.home.clone())
    }

    fn list(&mut self, dir: &str) -> io::Result<Vec<RemoteEntry>> {
        self.list_lines(dir)
    }

    fn list_for_sync(&mut self, dir: &str) -> io::Result<(Vec<RemoteEntry>, std::time::Duration)> {
        let entries = self.list_lines(dir)?;
        let seconds = if self.mlsd && !self.show_hidden { 2 } else { 60 };
        Ok((entries, std::time::Duration::from_secs(seconds)))
    }

    fn ftp_show_hidden(&mut self, enabled: bool) {
        self.show_hidden = enabled;
    }

    fn properties(&mut self, path: &str) -> io::Result<RemoteProperties> {
        validate_control_path(path)?;
        let native = self.native(path);
        match self.command(async |ftp| ftp.mlst(Some(&native)).await) {
            Ok(line) => {
                if let Some(properties) = parse_mlst_properties(&line) {
                    return Ok(properties);
                }
            }
            Err(FtpError::UnexpectedResponse(r)) if matches!(r.status.code(), 500..=504 | 550) => {}
            Err(FtpError::BadResponse) => {}
            Err(error) => return Err(io_err(error)),
        }

        // LIST without arguments also works on servers that split paths at spaces.
        let drive_root = self.dos && native.ends_with(":\\");
        let Some((dir, name)) = super::split(path).filter(|_| !drive_root) else {
            self.command(async |ftp| ftp.cwd(&native).await).map_err(io_err)?;
            return Ok(RemoteProperties { kind: Some(RemoteKind::Directory), ..Default::default() });
        };
        let dir = self.native(&dir);
        self.command(async |ftp| ftp.cwd(&dir).await).map_err(io_err)?;
        let lines = self.command(async |ftp| ftp.list(None).await).map_err(io_err)?;
        if let Some(pattern) = &self.list_pattern {
            for line in lines {
                if let Some(entry) = pattern.parse(&line, self.list_utc_offset)? && entry.name == name {
                    let kind = if entry.is_link { RemoteKind::Symlink } else if entry.is_dir { RemoteKind::Directory } else { RemoteKind::File };
                    return Ok(RemoteProperties {
                        kind: Some(kind), size: (!entry.is_dir).then_some(entry.size), modified: entry.modified,
                        details: Some(("FTP LIST entry", line)), ..RemoteProperties::default()
                    });
                }
            }
            return Err(io::Error::new(io::ErrorKind::NotFound, "The server did not report this item"));
        }
        lines.into_iter().find_map(|line| {
            let mut properties = list_properties(&line, &name)?;
            properties.modified = time_to_utc(properties.modified, self.list_utc_offset);
            Some(properties)
        }).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "The server did not report this item"))
    }

    fn permission_entries(&mut self, dir: &str) -> io::Result<Vec<RemoteEntry>> {
        validate_control_path(dir)?;
        let mut entries = self.list_lines(dir)?;
        // UNIX.mode is optional. LIST can report Unix permissions when MLSD does not.
        if self.mlsd && entries.iter().any(|entry| entry.mode.is_none())
            && let Ok(lines) = self.command(async |ftp| ftp.list(None).await)
        {
            let detailed: std::collections::HashMap<_, _> = lines.iter().filter_map(|line| parse_list_line(line))
                .map(|entry| (entry.name, (entry.mode, entry.is_link))).collect();
            for entry in &mut entries {
                if let Some(&(mode, is_link)) = detailed.get(&entry.name) {
                    entry.mode = entry.mode.or(mode);
                    entry.is_link |= is_link;
                }
            }
        }
        Ok(entries)
    }

    fn set_permissions(&mut self, path: &str, mode: u32) -> io::Result<()> {
        let command = chmod_command(&self.native(path), mode)?;
        match self.command(async |ftp| ftp.custom_command(command, &[Status::CommandOk, Status::RequestedFileActionOk]).await) {
            Ok(_) => Ok(()),
            Err(FtpError::UnexpectedResponse(r)) if matches!(r.status.code(), 500 | 502 | 504) => {
                Err(io::Error::new(io::ErrorKind::Unsupported, format!("Server does not support SITE CHMOD. {}", reply_text(&r))))
            }
            Err(e) => Err(io_err(e)),
        }
    }

    fn download(&mut self, path: &str, out: &mut dyn Write, progress: Progress) -> io::Result<()> {
        self.download_from(path, 0, out, progress)
    }

    fn download_ascii(&mut self, path: &str, out: &mut dyn Write, progress: Progress) -> io::Result<()> {
        self.ascii_transfer(|session| session.download(path, out, progress))
    }

    fn download_from(&mut self, path: &str, offset: u64, out: &mut dyn Write, progress: Progress) -> io::Result<()> {
        let source_rejection_kind = |error: &FtpError| match error {
            FtpError::UnexpectedResponse(reply) => match reply.status.code() {
                450 => Some(io::ErrorKind::PermissionDenied),
                550 => Some(io::ErrorKind::NotFound),
                _ => None,
            },
            _ => None,
        };
        let path = self.native(path);
        let timeout = self.timeout;
        let ascii = self.ascii;
        let mut source_rejection = None;
        let result = self.run(async |ftp| {
            if offset != 0 {
                let offset = usize::try_from(offset).map_err(|error| FtpError::ConnectionError(io::Error::other(error)))?;
                ftp_wait(timeout, ftp.resume_transfer(offset)).await?;
            }
            let mut stream = ftp_wait(timeout, ftp.retr_as_stream(path)).await.inspect_err(|error| {
                source_rejection = source_rejection_kind(error);
            })?;
            let mut buf = vec![0; 256 * 1024];
            let mut done = 0;
            let mut text = AsciiLines::default();
            loop {
                let n = ftp_wait(timeout, async { stream.read(&mut buf).await.map_err(FtpError::ConnectionError) }).await?;
                if n == 0 {
                    break;
                }
                let data = if ascii { text.convert(&buf[..n], false) } else { &buf[..n] };
                out.write_all(data).map_err(FtpError::ConnectionError)?;
                done += n as u64;
                if !progress(done) {
                    return Err(FtpError::ConnectionError(super::cancellation::interrupted()));
                }
            }
            if ascii {
                out.write_all(text.convert(&[], false)).map_err(FtpError::ConnectionError)?;
            }
            let result = ftp_wait(timeout, stream.finish()).await;
            if done == 0 && let Err(error) = &result {
                source_rejection = source_rejection_kind(error);
            }
            result
        });
        result.map_err(|error| match source_rejection {
            Some(kind) => super::source_open_error(io::Error::new(kind, describe(&error))),
            None => io_err(error),
        })
    }

    fn upload(&mut self, path: &str, input: &mut dyn Read, progress: Progress) -> io::Result<()> {
        self.append_upload(path, 0, input, progress)
    }

    fn upload_ascii(&mut self, path: &str, input: &mut dyn Read, progress: Progress) -> io::Result<()> {
        self.ascii_transfer(|session| session.upload(path, input, progress))
    }

    fn append_upload(&mut self, path: &str, offset: u64, input: &mut dyn Read, progress: Progress) -> io::Result<()> {
        let path = self.native(path);
        let timeout = self.timeout;
        let ascii = self.ascii;
        self.run(async |ftp| {
            let mut stream = if offset == 0 { ftp_wait(timeout, ftp.put_with_stream(path)).await? }
                else { ftp_wait(timeout, ftp.append_with_stream(path)).await? };
            let mut buf = vec![0; 256 * 1024];
            let mut done = 0;
            let mut text = AsciiLines::default();
            loop {
                let n = match input.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(FtpError::ConnectionError(error)),
                };
                let data = if ascii { text.convert(&buf[..n], true) } else { &buf[..n] };
                ftp_wait(timeout, async { stream.write_all(data).await.map_err(FtpError::ConnectionError) }).await?;
                done += n as u64;
                if !progress(done) {
                    return Err(FtpError::ConnectionError(super::cancellation::interrupted()));
                }
            }
            if ascii {
                let tail = text.convert(&[], true);
                ftp_wait(timeout, async { stream.write_all(tail).await.map_err(FtpError::ConnectionError) }).await?;
            }
            ftp_wait(timeout, stream.finish()).await
        }).map_err(io_err)
    }

    fn mkdir(&mut self, path: &str) -> io::Result<()> {
        let path = self.native(path);
        self.command(async |ftp| ftp.mkdir(path).await).map_err(io_err)
    }

    fn remove_file(&mut self, path: &str) -> io::Result<()> {
        let path = self.native(path);
        self.command(async |ftp| ftp.rm(path).await).map_err(io_err)
    }

    fn remove_dir(&mut self, path: &str) -> io::Result<()> {
        let path = self.native(path);
        self.command(async |ftp| ftp.rmdir(path).await).map_err(io_err)
    }

    fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
        let (from, to) = (self.native(from), self.native(to));
        self.command(async |ftp| ftp.rename(from, to).await).map_err(io_err)
    }

    fn set_modified(&mut self, path: &str, time: SystemTime) -> io::Result<()> {
        if !self.mfmt {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "server cannot set file times"));
        }
        let t: chrono::DateTime<chrono::Utc> = time.into();
        let command = format!("MFMT {} {}", t.format("%Y%m%d%H%M%S"), self.native(path));
        self.command(async |ftp| ftp.custom_command(command, &[Status::File]).await).map(|_| ()).map_err(io_err)
    }
}

// FTP ASCII uses CR LF for a newline and CR NUL for a literal carriage return.
#[derive(Default)]
struct AsciiLines {
    pending_cr: bool,
    buffer: Vec<u8>,
}

impl AsciiLines {
    fn convert(&mut self, input: &[u8], sending: bool) -> &[u8] {
        self.buffer.clear();
        for &byte in input {
            if self.pending_cr {
                self.pending_cr = false;
                match byte {
                    b'\n' => {
                        self.buffer.extend_from_slice(b"\r\n");
                        continue;
                    }
                    0 if !sending => {
                        self.buffer.push(b'\r');
                        continue;
                    }
                    _ => self.literal_cr(sending),
                }
            }
            match byte {
                b'\r' => self.pending_cr = true,
                b'\n' => self.buffer.extend_from_slice(b"\r\n"),
                _ => self.buffer.push(byte),
            }
        }
        if input.is_empty() && self.pending_cr {
            self.pending_cr = false;
            self.literal_cr(sending);
        }
        &self.buffer
    }

    fn literal_cr(&mut self, sending: bool) {
        self.buffer.push(b'\r');
        if sending {
            self.buffer.push(0);
        }
    }
}

#[test]
fn ascii_transfer_handles_boundaries_and_literal_carriage_returns() {
    let mut send = AsciiLines::default();
    assert_eq!(send.convert(b"a\nb\r", true), b"a\r\nb");
    assert_eq!(send.convert(b"\nc\rd\r", true), b"\r\nc\r\0d");
    assert_eq!(send.convert(b"", true), b"\r\0");

    let mut receive = AsciiLines::default();
    assert_eq!(receive.convert(b"a\r", false), b"a");
    assert_eq!(receive.convert(b"\nb\r\0c\n", false), b"\r\nb\rc\r\n");
}

impl Drop for FtpFs {
    fn drop(&mut self) {
        if self.ftp.is_some() {
            let _ = self.command(async |ftp| ftp.quit().await);
        }
    }
}

fn reply_text(r: &suppaftp::types::Response) -> String {
    let body = String::from_utf8_lossy(&r.body).trim().to_string();
    if body.is_empty() { format!("{}", r.status.code()) } else { body }
}

fn describe(e: &FtpError) -> String {
    match e {
        FtpError::UnexpectedResponse(r) => reply_text(r),
        FtpError::ConnectionError(io) => io.to_string(),
        other => other.to_string(),
    }
}

/// Maps FTP errors onto I/O errors, keeping the kinds that mean "not found"
/// or "disconnected" recognizable.
fn io_err(e: FtpError) -> io::Error {
    match e {
        FtpError::ConnectionError(io) => io,
        FtpError::UnexpectedResponse(r) => {
            let kind = match r.status.code() {
                421 | 426 => io::ErrorKind::ConnectionAborted,
                550 => io::ErrorKind::NotFound,
                530 => io::ErrorKind::PermissionDenied,
                _ => io::ErrorKind::Other,
            };
            let text = reply_text(&r);
            // 550 is also "permission denied" or "not a directory": keep the text.
            io::Error::new(kind, text)
        }
        other => io::Error::other(other.to_string()),
    }
}

// ---- listings ---------------------------------------------------------------------

/// Parses one MLSD line (RFC 3659): `type=file;size=12;modify=20240102030405; name`.
pub fn parse_mlsx(line: &str) -> Option<RemoteEntry> {
    let (facts, name) = mlsx_parts(line)?;
    let mut e = RemoteEntry { name: name.to_string(), is_dir: false, is_link: false, size: 0, modified: None, mode: None };
    for fact in facts.split(';') {
        let Some((k, v)) = fact.split_once('=') else { continue };
        match k.to_ascii_lowercase().as_str() {
            "type" => {
                let v = v.to_ascii_lowercase();
                match v.as_str() {
                    "cdir" | "pdir" => return None,
                    "dir" => e.is_dir = true,
                    "file" => {}
                    // "OS.unix=slink:/target", "OS.unix=symlink", "link": usually directories.
                    t if t.contains("link") => {
                        e.is_link = true;
                        e.is_dir = true;
                    }
                    _ => {}
                }
            }
            "size" | "sizd" => e.size = v.parse().unwrap_or(0),
            "modify" => e.modified = parse_mdtm(v),
            "unix.mode" => e.mode = parse_mlsx_mode(v),
            _ => {}
        }
    }
    (!e.name.is_empty() && e.name != "." && e.name != "..").then_some(e)
}

fn mlsx_parts(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_end_matches(['\r', '\n']);
    line.split_once("; ").or_else(|| line.strip_prefix(' ').map(|name| ("", name)))
}

fn parse_mlsx_mode(value: &str) -> Option<u32> {
    u32::from_str_radix(value, 8).ok().map(|mode| mode & 0o7777)
}

fn parse_mlst_properties(line: &str) -> Option<RemoteProperties> {
    let (facts, _) = mlsx_parts(line)?;
    if facts.is_empty() {
        return None;
    }
    let mut props = RemoteProperties::default();
    let (mut owner, mut owner_name, mut group, mut group_name) = (None, None, None, None);
    for (key, value) in facts.split(';').filter_map(|fact| fact.split_once('=')).filter(|(_, value)| !value.is_empty()) {
        match key.to_ascii_lowercase().as_str() {
            "type" => props.kind = match value.to_ascii_lowercase().as_str() {
                "file" => Some(RemoteKind::File),
                "dir" | "cdir" | "pdir" => Some(RemoteKind::Directory),
                "link" | "os.unix=symlink" => Some(RemoteKind::Symlink),
                kind if kind.starts_with("os.unix=slink") => Some(RemoteKind::Symlink),
                _ => None,
            },
            "size" | "sizd" => props.size = value.parse().ok(),
            "modify" => props.modified = parse_mdtm(value),
            "create" => props.created = parse_mdtm(value),
            "unix.mode" => props.mode = parse_mlsx_mode(value),
            "unix.owner" | "unix.uid" => owner = Some(value),
            "unix.ownername" | "unix.user" => owner_name = Some(value),
            "unix.group" | "unix.gid" => group = Some(value),
            "unix.groupname" => group_name = Some(value),
            _ => {}
        }
    }
    props.owner = super::identity(owner, owner_name);
    props.group = super::identity(group, group_name);
    props.details = Some(("FTP MLST facts", line.to_owned()));
    Some(props)
}

/// `YYYYMMDDHHMMSS[.sss]` in UTC.
fn parse_mdtm(v: &str) -> Option<SystemTime> {
    let digits = v.split('.').next()?;
    let dt = chrono::NaiveDateTime::parse_from_str(digits, "%Y%m%d%H%M%S").ok()?;
    Some(dt.and_utc().into())
}

/// Parses a LIST line in Unix (`ls -l`) or DOS/IIS format.
pub fn parse_list_line(line: &str) -> Option<RemoteEntry> {
    let line = line.trim_end_matches(['\r', '\n']);
    if line.is_empty() || line.starts_with("total ") {
        return None;
    }
    let (f, mode) = parse_listing(line)?;
    let e = RemoteEntry {
        name: f.name().to_string(),
        is_dir: f.is_directory() || f.is_symlink(),
        is_link: f.is_symlink(),
        size: f.size() as u64,
        modified: Some(f.modified()),
        mode,
    };
    (e.name != "." && e.name != "..").then_some(e)
}

fn parse_listing(line: &str) -> Option<(suppaftp::list::File, Option<u32>)> {
    use suppaftp::list::ListParser;
    if let Ok(file) = ListParser::parse_posix(line) {
        return Some((file, line.get(1..10).and_then(unix_mode)));
    }
    ListParser::parse_dos(line).ok().map(|file| (file, None))
}

fn list_properties(line: &str, name: &str) -> Option<RemoteProperties> {
    let line = line.trim_end_matches(['\r', '\n']);
    let (file, mode) = parse_listing(line)?;
    if file.name() != name {
        return None;
    }
    let kind = if file.is_symlink() {
        RemoteKind::Symlink
    } else if file.is_directory() {
        RemoteKind::Directory
    } else {
        RemoteKind::File
    };
    let mut owner_group = line.split_ascii_whitespace().skip(2);
    Some(RemoteProperties {
        kind: Some(kind),
        owner: mode.and_then(|_| owner_group.next()).map(str::to_owned),
        group: mode.and_then(|_| owner_group.next()).map(str::to_owned),
        mode,
        size: (mode.is_some() || !file.is_directory()).then_some(file.size() as u64),
        modified: Some(file.modified()),
        details: Some(("FTP LIST entry", line.to_owned())),
        ..Default::default()
    })
}

fn unix_mode(perms: &str) -> Option<u32> {
    let mut mode = 0;
    for (i, byte) in perms.bytes().enumerate() {
        match (i, byte) {
            (_, b'-') => {}
            (0 | 3 | 6, b'r') | (1 | 4 | 7, b'w') | (2 | 5 | 8, b'x') => mode |= 1 << (8 - i),
            (2 | 5, b's' | b'S') | (8, b't' | b'T') => {
                mode |= 0o4000 >> (i / 3);
                if byte.is_ascii_lowercase() {
                    mode |= 1 << (8 - i);
                }
            }
            _ => return None,
        }
    }
    Some(mode)
}

fn validate_control_path(path: &str) -> io::Result<()> {
    if path.contains(['\r', '\n', '\0']) {
        Err(io::Error::new(io::ErrorKind::InvalidInput, "Invalid path for an FTP command"))
    } else {
        Ok(())
    }
}

fn chmod_command(path: &str, mode: u32) -> io::Result<String> {
    validate_control_path(path)?;
    Ok(format!("SITE CHMOD {:03o} {path}", mode & 0o7777))
}

// ---- TLS ----------------------------------------------------------------------------

fn connector(p: &ConnParams, trust: &Trust, seen: &Arc<Mutex<Option<CertInfo>>>) -> AsyncRustlsConnector {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = PinningVerifier { host: p.host.clone(), port: p.port, trust: trust.clone(), seen: seen.clone(), provider: provider.clone() };
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("TLS versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    AsyncRustlsConnector::from(suppaftp::tokio_rustls::TlsConnector::from(Arc::new(config)))
}

fn root_store() -> Arc<rustls::RootCertStore> {
    static ROOTS: OnceLock<Arc<rustls::RootCertStore>> = OnceLock::new();
    ROOTS
        .get_or_init(|| {
            let mut store = rustls::RootCertStore::empty();
            let found = rustls_native_certs::load_native_certs();
            let _ = store.add_parsable_certificates(found.certs);
            Arc::new(store)
        })
        .clone()
}

/// Windows' trusted roots first; otherwise a fingerprint the user accepted.
#[derive(Debug)]
struct PinningVerifier {
    host: String,
    port: u16,
    trust: Trust,
    seen: Arc<Mutex<Option<CertInfo>>>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for PinningVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let fp = super::trust::cert_fingerprint(end_entity.as_ref());
        if self.trust.accepts(&fp) || self.trust.store.cert_trusted(&self.host, self.port, &fp) {
            return Ok(ServerCertVerified::assertion());
        }
        let result = rustls::client::WebPkiServerVerifier::builder_with_provider(root_store(), self.provider.clone())
            .build()
            .map_err(|e| rustls::Error::General(e.to_string()))
            .and_then(|v| v.verify_server_cert(end_entity, intermediates, server_name, ocsp, now));
        if let Err(e) = &result {
            *self.seen.lock().unwrap() = Some(CertInfo { host: self.host.clone(), port: self.port, fingerprint: fp, reason: cert_reason(e) });
        }
        result
    }

    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

fn cert_reason(e: &rustls::Error) -> String {
    use rustls::CertificateError as C;
    match e {
        rustls::Error::InvalidCertificate(C::UnknownIssuer) => "it is not issued by a trusted authority (self-signed?)".into(),
        rustls::Error::InvalidCertificate(C::NotValidForName) | rustls::Error::InvalidCertificate(C::NotValidForNameContext { .. }) => {
            "it was issued for a different host name".into()
        }
        rustls::Error::InvalidCertificate(C::Expired) | rustls::Error::InvalidCertificate(C::ExpiredContext { .. }) => "it has expired".into(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mlst_properties_distinguish_ftp_operations_from_posix_permissions() {
        let line = "Type=file;Perm=adfrw;Size=0;Modify=20240102030405; /Файл с пробелами";
        let props = parse_mlst_properties(line).unwrap();
        assert_eq!((props.kind, props.size, props.mode), (Some(RemoteKind::File), Some(0), None));
        assert_eq!(props.details, Some(("FTP MLST facts", line.into())));

        let props = parse_mlst_properties("type=cdir;UNIX.mode=040750;UNIX.owner=1000;UNIX.ownername=anna;UNIX.group=1001; /").unwrap();
        assert_eq!((props.kind, props.size, props.mode), (Some(RemoteKind::Directory), None, Some(0o750)));
        assert_eq!(props.owner.as_deref(), Some("1000 / anna"));
        assert_eq!(props.group.as_deref(), Some("1001"));
    }

    #[test]
    fn list_properties_preserve_unix_owner_names_and_missing_dos_directory_size() {
        let line = "-rwsr-x--- 1 anna staff 123 Nov 5 2024 Файл с пробелами";
        let props = list_properties(line, "Файл с пробелами").unwrap();
        assert_eq!((props.kind, props.size, props.mode), (Some(RemoteKind::File), Some(123), Some(0o4750)));
        assert_eq!(props.owner.as_deref(), Some("anna"));
        assert_eq!(props.group.as_deref(), Some("staff"));
        assert!(list_properties(line, "файл с пробелами").is_none());

        let props = list_properties("10-19-20  03:19PM       <DIR>          sub dir", "sub dir").unwrap();
        assert_eq!((props.kind, props.size, props.owner), (Some(RemoteKind::Directory), None, None));
    }

    #[test]
    fn ftp_permissions_preserve_special_bits_and_validate_command_paths() {
        assert_eq!(parse_mlsx("type=dir;unix.mode=01750; exchange").unwrap().mode, Some(0o1750));
        assert_eq!(parse_mlsx("type=file;unix.mode=invalid; file").unwrap().mode, None);
        assert_eq!(parse_list_line("-rwsr-Sr-t 1 root root 12 Nov 12 2025 file").unwrap().mode, Some(0o7745));
        assert_eq!(super::super::mode_string(0o7745), "rwsr-Sr-t");
        assert_eq!(chmod_command("/dir/Ящик Обмена", 0o1750).unwrap(), "SITE CHMOD 1750 /dir/Ящик Обмена");
        assert_eq!(chmod_command("/file", 0o644).unwrap(), "SITE CHMOD 644 /file");
        assert_eq!(chmod_command("/name\r\nNOOP", 0o644).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn parses_mlsd_lines() {
        let e = parse_mlsx("type=file;size=1234;modify=20240102030405;UNIX.mode=0644; my file.txt").unwrap();
        assert_eq!((e.name.as_str(), e.size, e.is_dir, e.mode), ("my file.txt", 1234, false, Some(0o644)));
        let t: chrono::DateTime<chrono::Utc> = e.modified.unwrap().into();
        assert_eq!(t.format("%Y-%m-%d %H:%M:%S").to_string(), "2024-01-02 03:04:05");
        let d = parse_mlsx("type=dir;modify=20240102030405.123; sub;dir").unwrap();
        assert!(d.is_dir);
        assert_eq!(d.name, "sub;dir");
        assert!(parse_mlsx("type=cdir; .").is_none());
        assert!(parse_mlsx("type=pdir; ..").is_none());
        let l = parse_mlsx("type=OS.unix=slink:/srv/pub;modify=20240102030405; pub").unwrap();
        assert!(l.is_link && l.is_dir);
    }

    #[test]
    fn parses_list_lines() {
        let e = parse_list_line("-rw-r--r--    1 1000     1000         5120 Mar 14  2023 report.pdf").unwrap();
        assert_eq!((e.name.as_str(), e.size, e.is_dir, e.mode), ("report.pdf", 5120, false, Some(0o644)));
        let d = parse_list_line("drwxr-xr-x    2 ftp      ftp          4096 Jan  5 10:42 My Photos").unwrap();
        assert!(d.is_dir);
        assert_eq!(d.name, "My Photos");
        let l = parse_list_line("lrwxrwxrwx    1 0        0              10 Jan  5 10:42 www -> /var/www").unwrap();
        assert_eq!(l.name, "www");
        assert!(l.is_link);
        let w = parse_list_line("10-19-20  03:19PM       <DIR>          pub").unwrap();
        assert!(w.is_dir);
        let f = parse_list_line("04-08-14  03:09PM                  403 readme.txt").unwrap();
        assert_eq!((f.name.as_str(), f.size), ("readme.txt", 403));
        assert!(parse_list_line("total 12").is_none());
    }

    #[test]
    fn converts_dos_paths() {
        assert_eq!(super::super::normalize(&from_dos("SD0:\\"), "/"), "/SD0:");
        assert_eq!(from_dos("C:\\data\\logs"), "/C:/data/logs");
        assert_eq!(from_dos("\\"), "/");
        assert_eq!(from_dos("logs\\2026"), "logs/2026");
        assert_eq!(super::super::normalize(&from_dos("logs\\2026"), "/SD0:"), "/SD0:/logs/2026");
        assert_eq!(to_dos("/SD0:"), "SD0:\\");
        assert_eq!(to_dos("/SD0:/logs/a b.txt"), "SD0:\\logs\\a b.txt");
        assert_eq!(to_dos("/"), "\\");
        assert_eq!(to_dos("/data/x"), "\\data\\x");
    }
}
