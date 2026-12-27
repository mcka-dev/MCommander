use base64::Engine;
use std::io;
use std::net::{IpAddr, Ipv4Addr};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Method {
    #[default]
    Direct,
    HttpConnect,
    Socks4,
    Socks5,
}

impl Method {
    pub(crate) const ALL: [Self; 4] = [Self::Direct, Self::HttpConnect, Self::Socks4, Self::Socks5];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Direct => "Direct connection",
            Self::HttpConnect => "HTTP CONNECT",
            Self::Socks4 => "SOCKS4",
            Self::Socks5 => "SOCKS5",
        }
    }

    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Direct => "",
            Self::HttpConnect => "connect",
            Self::Socks4 => "socks4",
            Self::Socks5 => "socks5",
        }
    }

    pub(crate) fn from_code(value: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|method| method.code() == value)
            .unwrap_or_default()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Proxy {
    pub method: Method,
    pub address: String,
    pub user: String,
    pub bypass: String,
}

impl Proxy {
    pub(crate) fn applies_to(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.');
        self.method != Method::Direct
            && !self
                .bypass
                .split([',', ';', ' '])
                .filter(|rule| !rule.is_empty())
                .any(|rule| {
                    let rule = rule.trim_end_matches('.');
                    if let Some(domain) = rule.strip_prefix("*.") {
                        host.get(..host.len().saturating_sub(domain.len()))
                            .is_some_and(|prefix| prefix.ends_with('.'))
                            && host
                                .get(host.len().saturating_sub(domain.len())..)
                                .is_some_and(|suffix| suffix.eq_ignore_ascii_case(domain))
                    } else {
                        host.eq_ignore_ascii_case(rule)
                    }
                })
    }

    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        if self.method == Method::Direct {
            return Ok(());
        }
        let (host, port) = self
            .address
            .rsplit_once(':')
            .ok_or("Enter proxy host:port.")?;
        if host.is_empty()
            || host
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '@' | '/' | '\\'))
            || port.parse::<u16>().ok().filter(|port| *port > 0).is_none()
            || (host.contains(':')
                && host
                    .strip_prefix('[')
                    .and_then(|host| host.strip_suffix(']'))
                    .and_then(|host| host.parse::<std::net::Ipv6Addr>().ok())
                    .is_none())
        {
            return Err("Enter a valid proxy host and port.");
        }
        if self.user.len() > 255
            || self.user.chars().any(char::is_control)
            || (self.method == Method::HttpConnect && self.user.contains(':'))
        {
            return Err("Invalid proxy user name.");
        }
        Ok(())
    }

    pub(crate) fn credential_target(&self) -> String {
        format!(
            "MCommander:FtpProxy:{}/{}/{}",
            self.method.code(),
            self.address,
            self.user
        )
    }

    pub(crate) async fn connect(
        &self,
        host: &str,
        port: u16,
        password: Option<&str>,
    ) -> io::Result<TcpStream> {
        self.validate().map_err(io::Error::other)?;
        if !valid_host(host) || port == 0 {
            return Err(io::Error::other("Invalid FTP host or port."));
        }
        let mut stream = TcpStream::connect(&self.address).await?;
        match self.method {
            Method::HttpConnect => self.http_connect(&mut stream, host, port, password).await?,
            Method::Socks4 => self.socks4(&mut stream, host, port).await?,
            Method::Socks5 => self.socks5(&mut stream, host, port, password).await?,
            Method::Direct => return Err(io::Error::other("Proxy method is disabled.")),
        }
        Ok(stream)
    }

    async fn http_connect(
        &self,
        stream: &mut TcpStream,
        host: &str,
        port: u16,
        password: Option<&str>,
    ) -> io::Result<()> {
        let target = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
        let mut request = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
        if !self.user.is_empty() {
            let token = base64::engine::general_purpose::STANDARD.encode(format!(
                "{}:{}",
                self.user,
                password.unwrap_or_default()
            ));
            request.push_str(&format!("Proxy-Authorization: Basic {token}\r\n"));
        }
        request.push_str("\r\n");
        stream.write_all(request.as_bytes()).await?;
        let mut header = Vec::new();
        while header.len() < 16 * 1024 {
            // Leave any FTP welcome bytes in the socket for the FTP client.
            header.push(stream.read_u8().await?);
            if header.ends_with(b"\r\n\r\n") {
                let mut status = header
                    .split(|b| *b == b'\r')
                    .next()
                    .unwrap_or_default()
                    .split(|b| *b == b' ');
                if matches!(status.next(), Some(b"HTTP/1.0" | b"HTTP/1.1")) {
                    return match status.next() {
                        Some(b"407") => Err(auth_failed()),
                        Some([b'2', a, b]) if a.is_ascii_digit() && b.is_ascii_digit() => Ok(()),
                        _ => Err(rejected()),
                    };
                }
                break;
            }
        }
        Err(io::Error::other("Invalid HTTP proxy response."))
    }

    async fn socks4(&self, stream: &mut TcpStream, host: &str, port: u16) -> io::Result<()> {
        let address: Ipv4Addr = tokio::net::lookup_host((host, port))
            .await?
            .find_map(|address| match address.ip() {
                IpAddr::V4(ip) => Some(ip),
                _ => None,
            })
            .ok_or_else(|| io::Error::other("SOCKS4 requires an IPv4 destination."))?;
        let mut request = vec![4, 1];
        request.extend_from_slice(&port.to_be_bytes());
        request.extend_from_slice(&address.octets());
        request.extend_from_slice(self.user.as_bytes());
        request.push(0);
        stream.write_all(&request).await?;
        let mut reply = [0; 8];
        stream.read_exact(&mut reply).await?;
        if reply[..2] == [0, 90] {
            Ok(())
        } else {
            Err(rejected())
        }
    }

    async fn socks5(
        &self,
        stream: &mut TcpStream,
        host: &str,
        port: u16,
        password: Option<&str>,
    ) -> io::Result<()> {
        let method = if self.user.is_empty() { 0 } else { 2 };
        stream.write_all(&[5, 1, method]).await?;
        let mut selected = [0; 2];
        stream.read_exact(&mut selected).await?;
        if selected != [5, method] {
            return Err(auth_failed());
        }
        if method == 2 {
            let password = password.unwrap_or_default().as_bytes();
            let size = u8::try_from(password.len()).map_err(|_| auth_failed())?;
            if size == 0 {
                return Err(auth_failed());
            }
            let mut auth = vec![1, self.user.len() as u8];
            auth.extend_from_slice(self.user.as_bytes());
            auth.push(size);
            auth.extend_from_slice(password);
            stream.write_all(&auth).await?;
            stream.read_exact(&mut selected).await?;
            if selected != [1, 0] {
                return Err(auth_failed());
            }
        }
        let mut request = vec![5, 1, 0];
        match host.parse::<IpAddr>() {
            Ok(IpAddr::V4(ip)) => {
                request.push(1);
                request.extend_from_slice(&ip.octets());
            }
            Ok(IpAddr::V6(ip)) => {
                request.push(4);
                request.extend_from_slice(&ip.octets());
            }
            Err(_) => {
                let size = u8::try_from(host.len()).map_err(|_| rejected())?;
                request.extend_from_slice(&[3, size]);
                request.extend_from_slice(host.as_bytes());
            }
        }
        request.extend_from_slice(&port.to_be_bytes());
        stream.write_all(&request).await?;
        let mut reply = [0; 4];
        stream.read_exact(&mut reply).await?;
        if reply[..3] != [5, 0, 0] {
            return Err(rejected());
        }
        let address_length = match reply[3] {
            1 => 4,
            3 => usize::from(stream.read_u8().await?),
            4 => 16,
            _ => return Err(rejected()),
        };
        stream
            .read_exact(&mut [0; 257][..address_length + 2])
            .await?;
        Ok(())
    }
}

fn valid_host(host: &str) -> bool {
    host.parse::<IpAddr>().is_ok()
        || (!host.is_empty()
            && host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_')))
}

fn auth_failed() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Proxy authentication failed.",
    )
}

fn rejected() -> io::Error {
    io::Error::other("Proxy refused the connection.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::{ConnParams, ConnectError, Protocol, Secret, connect, live_tests};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    #[test]
    fn proxy_profiles_round_trip_and_bypass_only_matching_hosts() {
        let mut ini = crate::ini::Ini::default();
        ini.set("Site1", "host", "company.test");
        let mut sites = crate::remote::sites::from_ini(&ini);
        assert_eq!(sites[0].params.ftp_proxy, Proxy::default());
        sites[0].params.ftp_proxy = Proxy {
            method: Method::Socks5,
            address: "[::1]:1080".into(),
            user: "proxy-user".into(),
            bypass: "localhost, *.internal.test;server.test".into(),
        };
        let proxy = &sites[0].params.ftp_proxy;
        assert!(proxy.validate().is_ok());
        for host in ["localhost", "nas.INTERNAL.TEST.", "server.test"] {
            assert!(!proxy.applies_to(host), "{host}");
        }
        for host in [
            "internal.test",
            "nas.badinternal.test",
            "server.test.example",
        ] {
            assert!(proxy.applies_to(host), "{host}");
        }
        crate::remote::sites::to_ini(&mut ini, &sites);
        assert_eq!(crate::remote::sites::from_ini(&ini), sites);
    }

    #[test]
    fn ftp_proxy_tunnels_control_and_passive_data() {
        for method in [Method::HttpConnect, Method::Socks4, Method::Socks5] {
            let root = live_tests::fixture();
            let mut params = ConnParams::new(Protocol::Ftp, "127.0.0.1");
            params.port = live_tests::servers::ftp(root.path(), None);
            params.passive = false;
            let (proxy, tunnels, task) = relay(method);
            params.ftp_proxy = proxy;
            let state = tempfile::tempdir().unwrap();
            let mut ftp = connect(&params, &live_tests::trust_in(state.path())).unwrap();
            assert!(
                ftp.list("/")
                    .unwrap()
                    .iter()
                    .any(|entry| entry.name == "hello.txt"),
                "{method:?}"
            );
            let mut bytes = Vec::new();
            ftp.download("/hello.txt", &mut bytes, &mut |_| true)
                .unwrap();
            assert_eq!(bytes, b"hello world", "{method:?}");
            assert_eq!(tunnels.load(Ordering::Relaxed), 3, "{method:?}");
            drop(ftp);
            task.abort();
            params.ftp_proxy.bypass = "127.0.0.1".into();
            let mut ftp = connect(&params, &live_tests::trust_in(state.path())).unwrap();
            assert!(!ftp.list("/").unwrap().is_empty());
        }
    }

    #[test]
    fn ftps_proxy_preserves_certificate_validation_and_protected_data_transfer() {
        let root = live_tests::fixture();
        let certs = tempfile::tempdir().unwrap();
        let tls = live_tests::servers::self_signed(certs.path());
        let state = tempfile::tempdir().unwrap();
        let mut trust = live_tests::trust_in(state.path());
        let (proxy, tunnels, task) = relay(Method::HttpConnect);
        let mut params = ConnParams::new(Protocol::Ftps, "127.0.0.1");
        params.port = live_tests::servers::ftp(root.path(), Some(&tls));
        params.user = "test".into();
        params.password = Some(Secret("test".into()));
        params.ftp_proxy = proxy;
        assert!(matches!(
            connect(&params, &trust),
            Err(ConnectError::Certificate(_))
        ));
        trust
            .accepted
            .push(crate::remote::trust::cert_fingerprint(&tls.der));
        let mut ftp = connect(&params, &trust).unwrap();
        let mut bytes = Vec::new();
        ftp.download("/hello.txt", &mut bytes, &mut |_| true)
            .unwrap();
        assert_eq!(bytes, b"hello world");
        assert_eq!(tunnels.load(Ordering::Relaxed), 3);
        drop(ftp);
        task.abort();
    }

    #[test]
    fn proxy_authentication_failure_never_includes_the_proxy_reply_or_password() {
        crate::remote::runtime().block_on(async {
            for method in [Method::HttpConnect, Method::Socks5] {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let proxy = Proxy {
                    method,
                    address: listener.local_addr().unwrap().to_string(),
                    user: "tester".into(),
                    ..Proxy::default()
                };
                let verify = async {
                    let (mut client, _) = listener.accept().await.unwrap();
                    match method {
                        Method::HttpConnect => {
                            let header = read_header(&mut client).await;
                            assert!(
                                header.contains("Proxy-Authorization: Basic dGVzdGVyOmZpeHR1cmU=")
                            );
                            client
                                .write_all(
                                    b"HTTP/1.1 407 fixture\r\nX-Test: sensitive reply\r\n\r\n",
                                )
                                .await
                                .unwrap();
                        }
                        Method::Socks5 => {
                            let mut greeting = [0; 3];
                            client.read_exact(&mut greeting).await.unwrap();
                            assert_eq!(greeting, [5, 1, 2]);
                            client.write_all(&[5, 2]).await.unwrap();
                            let mut credentials = [0; 16];
                            client.read_exact(&mut credentials).await.unwrap();
                            assert_eq!(&credentials, b"\x01\x06tester\x07fixture");
                            client.write_all(&[1, 1]).await.unwrap();
                        }
                        _ => unreachable!(),
                    }
                };
                let attempt = proxy.connect("127.0.0.1", 21, Some("fixture"));
                let ((), result) = tokio::time::timeout(std::time::Duration::from_secs(3), async {
                    tokio::join!(verify, attempt)
                })
                .await
                .unwrap();
                let error = result.unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
                assert_eq!(error.to_string(), "Proxy authentication failed.");
            }
        });
    }

    fn relay(method: Method) -> (Proxy, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        crate::remote::runtime().block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap().to_string();
            let tunnels = Arc::new(AtomicUsize::new(0));
            let count = tunnels.clone();
            let task = tokio::spawn(async move {
                while let Ok((mut client, _)) = listener.accept().await {
                    let count = count.clone();
                    tokio::spawn(async move {
                        let port = match method {
                            Method::HttpConnect => {
                                let header = read_header(&mut client).await;
                                let target = header.split_whitespace().nth(1).unwrap();
                                target.strip_prefix("127.0.0.1:").unwrap().parse().unwrap()
                            }
                            Method::Socks4 => {
                                let mut command = [0; 9];
                                client.read_exact(&mut command).await.unwrap();
                                assert_eq!(&command[..2], &[4, 1]);
                                assert_eq!(&command[4..], &[127, 0, 0, 1, 0]);
                                u16::from_be_bytes([command[2], command[3]])
                            }
                            Method::Socks5 => {
                                let mut greeting = [0; 3];
                                client.read_exact(&mut greeting).await.unwrap();
                                assert_eq!(greeting, [5, 1, 0]);
                                client.write_all(&[5, 0]).await.unwrap();
                                let mut command = [0; 10];
                                client.read_exact(&mut command).await.unwrap();
                                assert_eq!(&command[..8], &[5, 1, 0, 1, 127, 0, 0, 1]);
                                u16::from_be_bytes([command[8], command[9]])
                            }
                            Method::Direct => unreachable!(),
                        };
                        let mut server = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
                        let reply: &[u8] = match method {
                            Method::HttpConnect => b"HTTP/1.1 200 OK\r\n\r\n",
                            Method::Socks4 => &[0, 90, 0, 0, 0, 0, 0, 0],
                            Method::Socks5 => &[5, 0, 0, 1, 127, 0, 0, 1, 0, 0],
                            Method::Direct => unreachable!(),
                        };
                        count.fetch_add(1, Ordering::Relaxed);
                        client.write_all(reply).await.unwrap();
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
                    });
                }
            });
            (
                Proxy {
                    method,
                    address,
                    ..Proxy::default()
                },
                tunnels,
                task,
            )
        })
    }

    async fn read_header(stream: &mut TcpStream) -> String {
        let mut header = Vec::new();
        while !header.ends_with(b"\r\n\r\n") {
            header.push(stream.read_u8().await.unwrap());
            assert!(header.len() < 2048);
        }
        String::from_utf8(header).unwrap()
    }
}
