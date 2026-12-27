use crate::win::{HttpHandle, wide};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::{
    Win32::Networking::WinHttp::*,
    core::{PCWSTR, w},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Download {
    host: String,
    port: u16,
    secure: bool,
    resource: String,
    headers: Vec<String>,
    pub target: PathBuf,
}

pub(crate) fn is_web_url(url: &str) -> bool {
    url.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http")
    })
}

#[test]
#[ignore = "requires an HTTPS test URL with a certificate trusted by Windows"]
fn downloads_https_using_windows_trust() -> io::Result<()> {
    let url = std::env::var("MCOMMANDER_TEST_HTTPS_URL").map_err(io::Error::other)?;
    let folder = tempfile::tempdir()?;
    let download = Download::new(&url, folder.path().join("download.bin")).map_err(io::Error::other)?;
    assert!(download.secure);
    let mut bytes = Vec::new();
    download.stream(&mut bytes, &AtomicBool::new(false), |_, _| {})?;
    assert!(!bytes.is_empty());
    Ok(())
}

impl Download {
    pub(crate) fn new(url: &str, mut target: PathBuf) -> Result<Self, &'static str> {
        if !is_web_url(url) || url.len() > 8192 || url.chars().any(|c| c.is_control() || c == '\\')
        {
            return Err("Invalid HTTP or HTTPS URL.");
        }
        let url = url.split_once('#').map_or(url, |(url, _)| url);
        let units: Vec<_> = url.encode_utf16().collect();
        let mut parts = URL_COMPONENTS {
            dwStructSize: size_of::<URL_COMPONENTS>() as u32,
            dwHostNameLength: 1,
            dwUserNameLength: 1,
            dwPasswordLength: 1,
            dwUrlPathLength: 1,
            dwExtraInfoLength: 1,
            ..Default::default()
        };
        unsafe { WinHttpCrackUrl(&units, ICU_REJECT_USERPWD.0, &mut parts) }
            .map_err(|_| "Invalid HTTP or HTTPS URL.")?;
        if parts.dwHostNameLength == 0
            || parts.nPort == 0
            || parts.dwUserNameLength != 0
            || parts.dwPasswordLength != 0
        {
            return Err("Enter a host and omit any credentials from the URL.");
        }
        let component = |pointer: windows::core::PWSTR, length: u32| {
            if length == 0 {
                String::new()
            } else {
                String::from_utf16_lossy(unsafe {
                    std::slice::from_raw_parts(pointer.0, length as usize)
                })
            }
        };
        let host = component(parts.lpszHostName, parts.dwHostNameLength);
        let path = component(parts.lpszUrlPath, parts.dwUrlPathLength);
        let secure = url
            .split_once("://")
            .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("https"));
        if target.is_dir() {
            let name = super::percent_decode(path.rsplit('/').next().unwrap_or_default());
            if !crate::ops::valid_renamed_component(&name) {
                return Err("Enter a local file name for this download.");
            }
            target.push(name);
        }
        let mut resource = if path.is_empty() {
            "/".to_owned()
        } else {
            path
        };
        resource.push_str(&component(parts.lpszExtraInfo, parts.dwExtraInfoLength));
        Ok(Self {
            host,
            port: parts.nPort,
            secure,
            resource,
            headers: Vec::new(),
            target,
        })
    }

    pub(crate) fn set_headers(&mut self, headers: &[String]) {
        self.headers = headers.to_vec();
    }

    pub(crate) fn stream(
        &self,
        out: &mut impl Write,
        cancel: &AtomicBool,
        mut progress: impl FnMut(u64, Option<u64>),
    ) -> io::Result<()> {
        check_cancel(cancel)?;
        let session = HttpHandle::new(unsafe {
            WinHttpOpen(
                w!("MCommander"),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        })?;
        unsafe { WinHttpSetTimeouts(session.0, 5_000, 8_000, 8_000, 8_000)? };
        let host = wide(&self.host);
        let connection = HttpHandle::new(unsafe {
            WinHttpConnect(session.0, PCWSTR(host.as_ptr()), self.port, 0)
        })?;
        let resource = wide(&self.resource);
        let request = HttpHandle::new(unsafe {
            WinHttpOpenRequest(
                connection.0,
                w!("GET"),
                PCWSTR(resource.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                if self.secure {
                    WINHTTP_FLAG_SECURE
                } else {
                    WINHTTP_OPEN_REQUEST_FLAGS(0)
                },
            )
        })?;
        let headers = (!self.headers.is_empty()).then(|| wide(&format!("{}\r\n", self.headers.join("\r\n"))));
        let response = unsafe {
            WinHttpSetOption(
                Some(request.0),
                WINHTTP_OPTION_REDIRECT_POLICY,
                Some(&WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP.to_ne_bytes()),
            )?;
            WinHttpSendRequest(request.0, headers.as_deref().map(|value| &value[..value.len() - 1]), None, 0, 0, 0)
                .and_then(|()| WinHttpReceiveResponse(request.0, std::ptr::null_mut()))
        };
        if let Err(failure) = response {
            let code = failure.code().0 as u32;
            let winhttp = code & 0xFFFF;
            if matches!(
                winhttp,
                ERROR_WINHTTP_SECURE_FAILURE
                    | ERROR_WINHTTP_SECURE_INVALID_CA
                    | ERROR_WINHTTP_SECURE_CERT_CN_INVALID
                    | ERROR_WINHTTP_SECURE_CERT_DATE_INVALID
                    | ERROR_WINHTTP_SECURE_CERT_REVOKED
                    | ERROR_WINHTTP_SECURE_CERT_REV_FAILED
                    | ERROR_WINHTTP_SECURE_CERT_WRONG_USAGE
                    | ERROR_WINHTTP_SECURE_INVALID_CERT
            ) {
                return Err(io::Error::other(
                    "Windows could not verify the HTTPS connection.",
                ));
            }
            if code >> 16 == 0x8007 {
                return Err(io::Error::from_raw_os_error(winhttp as i32));
            }
            return Err(failure.into());
        }
        let mut status = 0u32;
        unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some((&mut status as *mut u32).cast()),
                &mut 4,
                &mut 0,
            )?;
        }
        if !matches!(status, 200 | 204) {
            return Err(io::Error::other(format!(
                "The server returned HTTP {status}."
            )));
        }
        let expected = content_length(&request);
        progress(0, expected);
        let mut buffer = vec![0; 64 * 1024];
        let mut written = 0u64;
        loop {
            check_cancel(cancel)?;
            let mut count = 0;
            unsafe {
                WinHttpReadData(
                    request.0,
                    buffer.as_mut_ptr().cast(),
                    buffer.len() as u32,
                    &mut count,
                )?
            };
            if count == 0 {
                break;
            }
            out.write_all(&buffer[..count as usize])?;
            written += u64::from(count);
            progress(u64::from(count), expected);
        }
        check_cancel(cancel)?;
        if expected.is_some_and(|size| size != written) {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "The HTTP response ended before the complete file arrived.",
            ));
        }
        Ok(())
    }
}

fn content_length(request: &HttpHandle) -> Option<u64> {
    let mut buffer = [0u16; 24];
    let mut length = size_of_val(&buffer) as u32;
    unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_CONTENT_LENGTH,
            PCWSTR::null(),
            Some(buffer.as_mut_ptr().cast()),
            &mut length,
            &mut 0,
        )
    }
    .ok()?;
    String::from_utf16_lossy(&buffer[..length as usize / 2])
        .trim_end_matches('\0')
        .parse()
        .ok()
}

fn check_cancel(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(io::ErrorKind::Interrupted.into())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::{Decision, Job, OpRequest};
    use std::io::{BufRead, BufReader};
    use std::net::{TcpListener, TcpStream};
    use std::path::Path;
    use std::time::{Duration, Instant};

    fn serve(
        reply: impl FnOnce(TcpStream) + Send + 'static,
    ) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://{}/report%20data.txt?key=fixture#fragment",
            listener.local_addr().unwrap()
        );
        listener.set_nonblocking(true).unwrap();
        let worker = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(8);
            let stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "No HTTP request");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("{error}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(&stream);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            assert_eq!(request, "GET /report%20data.txt?key=fixture HTTP/1.1\r\n");
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).unwrap() == 0 || header == "\r\n" {
                    break;
                }
            }
            reply(stream);
        });
        (url, worker)
    }

    fn import(dir: &Path, url: &str, target: &str) -> OpRequest {
        let list = dir.join("download-list.txt");
        std::fs::write(&list, format!("\u{feff}{url}{target}\n")).unwrap();
        super::super::download_list::prepare_file(&list, dir, &[])
            .unwrap()
            .pop()
            .unwrap()
    }

    fn run(
        req: OpRequest,
        when_reading: impl Fn(&Job, &crate::ops::Progress),
    ) -> crate::ops::Progress {
        let job = Job::start(1, req, egui::Context::default(), None);
        let deadline = Instant::now() + Duration::from_secs(14);
        loop {
            let progress = job.progress();
            if progress.finished {
                return progress;
            }
            if progress.conflict.is_some() {
                job.decide(Decision::Overwrite);
            }
            when_reading(&job, &progress);
            assert!(Instant::now() < deadline, "{progress:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn web_download_list_preserves_decoded_name_and_omits_url_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let (url, server) = serve(|mut stream| {
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
                )
                .unwrap();
        });
        let result = run(import(dir.path(), &url, ""), |_, _| {});
        server.join().unwrap();
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(result.files_done, 1);
        assert_eq!(
            std::fs::read(dir.path().join("report data.txt")).unwrap(),
            b"hello"
        );
        assert!(!result.current.contains("key=fixture"));
        assert!(
            Download::new("https://user:secret@localhost/file", dir.path().to_owned()).is_err()
        );
        assert!(Download::new("https://localhost/a%2Fb", dir.path().to_owned()).is_err());
        assert!(
            Download::new("https://localhost/a", dir.path().to_owned())
                .unwrap()
                .secure
        );
    }

    #[test]
    fn web_download_never_replaces_existing_file_after_truncation_or_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("local copy.txt");
        std::fs::write(&destination, b"preserve").unwrap();
        let (url, server) = serve(|mut stream| {
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 120\r\nConnection: close\r\n\r\nshort",
                )
                .unwrap();
        });
        let result = run(
            import(dir.path(), &url, " -> \"local copy.txt\""),
            |_, _| {},
        );
        server.join().unwrap();
        assert!(!result.errors.is_empty());
        assert_eq!(std::fs::read(&destination).unwrap(), b"preserve");

        let (stop, closed) = std::sync::mpsc::channel();
        let (url, server) = serve(move |mut stream| {
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 262144\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
            stream.write_all(&vec![7; 128 * 1024]).unwrap();
            closed.recv_timeout(Duration::from_secs(8)).unwrap();
        });
        let result = run(
            import(dir.path(), &url, " -> \"local copy.txt\""),
            |job, progress| {
                if progress.cur_done > 0 && !progress.cancelled {
                    job.cancel();
                    let _ = stop.send(());
                }
            },
        );
        server.join().unwrap();
        assert!(result.cancelled);
        assert_eq!(std::fs::read(destination).unwrap(), b"preserve");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn web_download_rejects_an_untrusted_https_certificate() {
        use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};

        let dir = tempfile::tempdir().unwrap();
        let cert = super::super::live_tests::servers::self_signed(dir.path());
        let provider = rustls::crypto::ring::default_provider();
        let config = rustls::ServerConfig::builder_with_provider(std::sync::Arc::new(provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(cert.der)],
                PrivateKeyDer::from_pem_file(cert.key).unwrap(),
            )
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("https://{}/protected.txt", listener.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(8);
            while Instant::now() < deadline {
                match listener.accept() {
                    Ok((socket, _)) => {
                        socket.set_nonblocking(false).unwrap();
                        socket
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .unwrap();
                        let mut stream = rustls::StreamOwned::new(
                            rustls::ServerConnection::new(std::sync::Arc::new(config)).unwrap(),
                            socket,
                        );
                        let error = std::io::Read::read(&mut stream, &mut [0])
                            .expect_err("The client sent HTTP data over an untrusted connection");
                        assert!(
                            stream.conn.protocol_version().is_some(),
                            "The client did not negotiate TLS"
                        );
                        return error;
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    Err(error) => panic!("{error}"),
                }
            }
            panic!("No HTTPS connection");
        });
        let result = run(import(dir.path(), &url, ""), |_, _| {});
        let server_error = worker.join().unwrap();
        assert!(!result.errors.is_empty(), "{result:?}");
        assert!(
            server_error.kind() == io::ErrorKind::UnexpectedEof
                || server_error
                    .get_ref()
                    .and_then(|error| error.downcast_ref::<rustls::Error>())
                    .is_some_and(|error| matches!(
                        error,
                        rustls::Error::AlertReceived(
                            rustls::AlertDescription::UnknownCA
                                | rustls::AlertDescription::CertificateUnknown
                                | rustls::AlertDescription::BadCertificate
                        )
                    )),
            "{server_error:?}"
        );
        assert!(!dir.path().join("protected.txt").exists());
    }
}
