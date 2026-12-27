//! SFTP client (russh + russh-sftp). The async libraries run on a shared
//! runtime; every call here blocks the calling worker thread.

use super::trust::{HostKeyCheck, ssh_fingerprint};
use super::{ConnParams, ConnectError, HostKeyInfo, Progress, RemoteEntry, RemoteFs, RemoteKind, RemoteProperties, Trust};
use russh::{ChannelMsg, client};
use russh::keys::{PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh_sftp::client::SftpSession;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::protocol::{FileAttributes, StatusCode};
use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

/// Checks the server's host key against the trust store.
struct Client {
    host: String,
    port: u16,
    trust: Trust,
    rejected: Arc<Mutex<Option<HostKeyInfo>>>,
}

impl client::Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let key = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
            PublicKeyOrCertificate::Certificate(c) => PublicKey::new(c.public_key().clone(), ""),
        };
        let fingerprint = ssh_fingerprint(&key);
        let check = self.trust.store.check_host_key(&self.host, self.port, &key);
        if check == HostKeyCheck::Known || self.trust.accepts(&fingerprint) {
            return Ok(true);
        }
        *self.rejected.lock().unwrap() = Some(HostKeyInfo {
            host: self.host.clone(),
            port: self.port,
            algorithm: key.algorithm().as_str().to_string(),
            fingerprint,
            changed: check == HostKeyCheck::Changed,
            openssh: key.to_openssh().unwrap_or_default(),
        });
        Ok(false)
    }
}

pub struct SftpFs {
    handle: client::Handle<Client>,
    sftp: SftpSession,
    home: String,
}

impl SftpFs {
    pub fn connect(p: &ConnParams, trust: &Trust) -> Result<SftpFs, ConnectError> {
        let addr = super::resolve(&p.host, p.port)?;
        let rejected = Arc::new(Mutex::new(None));
        let handler = Client { host: p.host.clone(), port: p.port, trust: trust.clone(), rejected: rejected.clone() };
        let other = |what: &str, e: &dyn std::fmt::Display| ConnectError::Other(format!("{}:{}: {what}{e}", p.host, p.port));
        super::runtime().block_on(async {
            let config = Arc::new(client::Config {
                keepalive_interval: Some(std::time::Duration::from_secs(30)),
                ..Default::default()
            });
            let stream = tokio::time::timeout(p.timeout(), tokio::net::TcpStream::connect(addr))
                .await
                .map_err(|e| other("", &e))?
                .map_err(|e| other("", &e))?;
            let _ = stream.set_nodelay(true);
            let connected = tokio::time::timeout(p.timeout(), client::connect_stream(config, stream, handler)).await.map_err(|e| other("", &e))?;
            let mut handle = match connected {
                Ok(h) => h,
                Err(e) => {
                    return Err(match rejected.lock().unwrap().take() {
                        Some(info) => ConnectError::HostKey(info),
                        None => other("", &e),
                    });
                }
            };
            let user = if p.user.is_empty() { std::env::var("USERNAME").unwrap_or_else(|_| "root".into()) } else { p.user.clone() };
            if !authenticate(&mut handle, &user, p).await.map_err(|e| other("", &e))? {
                return Err(ConnectError::Auth(format!("{user}@{}: access denied", p.host)));
            }
            let channel = handle.channel_open_session().await.map_err(|e| other("", &e))?;
            channel.request_subsystem(true, "sftp").await.map_err(|e| other("", &e))?;
            let sftp = SftpSession::new(channel.into_stream()).await.map_err(|e| other("SFTP: ", &e))?;
            sftp.set_timeout(p.timeout().as_secs());
            let home = sftp.canonicalize(".").await.unwrap_or_else(|_| "/".into());
            let mut fs = SftpFs { handle, sftp, home: super::normalize(&home, "/") };
            if !p.remote_dir.is_empty() {
                let dir = super::normalize(&p.remote_dir, &fs.home);
                let meta = fs.sftp.metadata(dir.clone()).await.map_err(|e| ConnectError::Other(format!("{dir}: {e}")))?;
                if !meta.is_dir() {
                    return Err(ConnectError::Other(format!("{dir}: not a directory")));
                }
                fs.home = dir;
            }
            Ok(fs)
        })
    }
}

/// Public key (given or default `~/.ssh` keys), then password, then
/// keyboard-interactive with the password as the answer.
async fn authenticate(handle: &mut client::Handle<Client>, user: &str, p: &ConnParams) -> Result<bool, russh::Error> {
    let password = p.password.as_ref().map(|s| s.0.clone());
    let mut keys = Vec::new();
    if let Some(path) = &p.key_file {
        keys.push(path.clone());
    } else if let Some(home) = std::env::var_os("USERPROFILE") {
        let ssh = std::path::PathBuf::from(home).join(".ssh");
        keys.extend(["id_ed25519", "id_ecdsa", "id_rsa"].iter().map(|n| ssh.join(n)).filter(|k| k.is_file()));
    }
    for path in keys {
        // An encrypted key uses the password field as its passphrase.
        let Ok(key) = russh::keys::load_secret_key(&path, password.as_deref()) else { continue };
        let hash = handle.best_supported_rsa_hash().await.ok().flatten().flatten();
        let res = handle.authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash)).await?;
        if res.success() {
            return Ok(true);
        }
    }
    let Some(password) = password else { return Ok(false) };
    if handle.authenticate_password(user, password.clone()).await?.success() {
        return Ok(true);
    }
    use client::KeyboardInteractiveAuthResponse as K;
    let mut resp = handle.authenticate_keyboard_interactive_start(user, None).await?;
    for _ in 0..5 {
        match resp {
            K::Success => return Ok(true),
            K::Failure { .. } => return Ok(false),
            K::InfoRequest { prompts, .. } => {
                let answers = prompts.iter().map(|_| password.clone()).collect();
                resp = handle.authenticate_keyboard_interactive_respond(answers).await?;
            }
        }
    }
    Ok(false)
}

fn io_err(e: SftpError) -> io::Error {
    let kind = match &e {
        SftpError::Status(s) => match s.status_code {
            StatusCode::NoSuchFile => io::ErrorKind::NotFound,
            StatusCode::PermissionDenied => io::ErrorKind::PermissionDenied,
            StatusCode::NoConnection | StatusCode::ConnectionLost => io::ErrorKind::ConnectionAborted,
            _ => io::ErrorKind::Other,
        },
        SftpError::Timeout => io::ErrorKind::TimedOut,
        SftpError::IO(_) | SftpError::UnexpectedBehavior(_) => io::ErrorKind::ConnectionAborted,
        _ => io::ErrorKind::Other,
    };
    let text = match &e {
        SftpError::Status(s) if !s.error_message.is_empty() => s.error_message.clone(),
        _ => e.to_string(),
    };
    io::Error::new(kind, text)
}

fn entry(name: String, attrs: &FileAttributes) -> RemoteEntry {
    RemoteEntry {
        name,
        is_dir: attrs.is_dir(),
        is_link: attrs.is_symlink(),
        size: attrs.size.unwrap_or(0),
        modified: attrs.modified().ok(),
        mode: attrs.permissions.map(|m| m & 0o7777),
    }
}

// GNU stat provides details absent from the SFTP v3 attribute packet. Keep the
// first five lines machine-readable and the rest suitable for display.
fn stat_command(path: &str) -> String {
    let path = path.replace('\'', "'\\''");
    let layout = concat!(
        r"%u\n%U\n%g\n%G\n%W\n",
        r"  File: %N\n  Size: %s    Blocks: %b    I/O Block: %o\n",
        r"Device: %D    Inode: %i    Links: %h\n",
        r"Access: (%a/%A)    Uid: (%u/%U)    Gid: (%g/%G)\n",
        r"Access: %x\nModify: %y\nChange: %z\n Birth: %w\n",
    );
    format!("LC_ALL=C stat --printf='{layout}' -- '{path}'")
}

impl SftpFs {
    async fn ssh_stat(&self, path: &str) -> Option<String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        let mut channel = tokio::time::timeout_at(deadline, self.handle.channel_open_session()).await.ok()?.ok()?;
        let result = tokio::time::timeout_at(deadline, async {
            channel.exec(true, stat_command(path)).await.ok()?;
            let mut output = Vec::new();
            let mut success = false;
            while let Some(message) = channel.wait().await {
                match message {
                    ChannelMsg::Data { data } if output.len() + data.len() <= 32 * 1024 => {
                        output.extend_from_slice(&data);
                    }
                    ChannelMsg::ExitStatus { exit_status: 0 } => success = true,
                    ChannelMsg::Close => break,
                    ChannelMsg::Data { .. } | ChannelMsg::Failure | ChannelMsg::ExitStatus { .. } | ChannelMsg::ExitSignal { .. } => return None,
                    _ => {}
                }
            }
            success.then(|| String::from_utf8_lossy(&output).into_owned())
        }).await.ok().flatten();
        let _ = tokio::time::timeout(Duration::from_millis(100), channel.close()).await;
        result
    }
}

fn add_stat_details(props: &mut RemoteProperties, attrs: &FileAttributes, reply: &str) -> Option<()> {
    let mut fields = reply.splitn(6, '\n');
    let uid = fields.next()?;
    let user = fields.next()?;
    let gid = fields.next()?;
    let group = fields.next()?;
    let created = fields.next()?.parse::<u64>().ok().filter(|&t| t > 0);
    let details = fields.next()?.trim_end();
    let matches_id = |id: &str, from_sftp: Option<u32>| {
        id.parse::<u32>().is_ok_and(|id| from_sftp.is_none_or(|expected| id == expected))
    };
    if details.is_empty() || !matches_id(uid, attrs.uid) || !matches_id(gid, attrs.gid) {
        return None;
    }
    let name = |name: &str| !name.is_empty() && name != "UNKNOWN";
    props.owner = super::identity(Some(uid), name(user).then_some(user));
    props.group = super::identity(Some(gid), name(group).then_some(group));
    props.created = created.and_then(|t| SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(t)));
    props.details = Some(("SSH stat output", details.to_owned()));
    Some(())
}

impl RemoteFs for SftpFs {
    fn home(&mut self) -> io::Result<String> {
        Ok(self.home.clone())
    }

    fn list(&mut self, dir: &str) -> io::Result<Vec<RemoteEntry>> {
        let sftp = &self.sftp;
        super::runtime().block_on(async {
            let mut out = Vec::new();
            for e in sftp.read_dir(dir).await.map_err(io_err)? {
                let attrs = e.metadata();
                let mut item = entry(e.file_name(), &attrs);
                if item.is_link {
                    // Show links to directories as directories.
                    if let Ok(target) = sftp.metadata(super::join(dir, &item.name)).await {
                        item.is_dir = target.is_dir();
                        if !item.is_dir {
                            item.size = target.size.unwrap_or(0);
                        }
                    }
                }
                out.push(item);
            }
            Ok(out)
        })
    }

    fn properties(&mut self, path: &str) -> io::Result<RemoteProperties> {
        // LSTAT describes the selected link itself, even when its target is missing.
        let attrs = super::runtime().block_on(self.sftp.symlink_metadata(path)).map_err(io_err)?;
        let kind = match attrs.permissions.unwrap_or_default() & 0o170000 {
            0o100000 => Some(RemoteKind::File),
            0o040000 => Some(RemoteKind::Directory),
            0o120000 => Some(RemoteKind::Symlink),
            0o020000 => Some(RemoteKind::CharacterDevice),
            0o060000 => Some(RemoteKind::BlockDevice),
            0o010000 => Some(RemoteKind::Pipe),
            0o140000 => Some(RemoteKind::Socket),
            _ => None,
        };
        let uid = attrs.uid.map(|id| id.to_string());
        let gid = attrs.gid.map(|id| id.to_string());
        let mut reply = Vec::new();
        if let Some(size) = attrs.size {
            reply.push(format!("size={size}"));
        }
        if let Some(uid) = &uid {
            reply.push(format!("uid={uid}"));
        }
        if let Some(gid) = &gid {
            reply.push(format!("gid={gid}"));
        }
        if let Some(mode) = attrs.permissions {
            reply.push(format!("mode=0{mode:o}"));
        }
        if let Some(atime) = attrs.atime {
            reply.push(format!("atime={atime}"));
        }
        if let Some(mtime) = attrs.mtime {
            reply.push(format!("mtime={mtime}"));
        }
        let mut props = RemoteProperties {
            kind,
            owner: super::identity(uid.as_deref(), attrs.user.as_deref()),
            group: super::identity(gid.as_deref(), attrs.group.as_deref()),
            mode: attrs.permissions.map(|mode| mode & 0o7777),
            size: attrs.size,
            modified: attrs.modified().ok(),
            accessed: attrs.accessed().ok(),
            created: None,
            details: (!reply.is_empty()).then(|| ("SFTP LSTAT attributes", reply.join("\n"))),
        };
        if let Some(reply) = super::runtime().block_on(self.ssh_stat(path)) {
            add_stat_details(&mut props, &attrs, &reply);
        }
        Ok(props)
    }

    fn download(&mut self, path: &str, out: &mut dyn Write, progress: Progress) -> io::Result<()> {
        self.download_from(path, 0, out, progress)
    }

    fn download_from(&mut self, path: &str, offset: u64, out: &mut dyn Write, progress: Progress) -> io::Result<()> {
        let sftp = &self.sftp;
        super::runtime().block_on(async {
            let mut f = sftp.open(path).await.map_err(|error| super::source_open_error(io_err(error)))?;
            if offset != 0 { f.seek(io::SeekFrom::Start(offset)).await?; }
            let mut buf = vec![0u8; 256 * 1024];
            let mut done = 0u64;
            loop {
                let n = f.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n])?;
                done += n as u64;
                if !progress(done) {
                    let _ = f.close().await;
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                }
            }
            f.close().await
        })
    }

    fn upload(&mut self, path: &str, input: &mut dyn Read, progress: Progress) -> io::Result<()> {
        self.append_upload(path, 0, input, progress)
    }

    fn append_upload(&mut self, path: &str, offset: u64, input: &mut dyn Read, progress: Progress) -> io::Result<()> {
        let sftp = &self.sftp;
        super::runtime().block_on(async {
            let mut f = if offset == 0 { sftp.create(path).await.map_err(io_err)? } else {
                use russh_sftp::protocol::OpenFlags;
                let mut handle = sftp.open_with_flags(path, OpenFlags::WRITE | OpenFlags::APPEND).await.map_err(io_err)?;
                if handle.metadata().await.map_err(io_err)?.size != Some(offset) {
                    return Err(io::Error::other("The partial file changed before resume."));
                }
                handle.seek(io::SeekFrom::Start(offset)).await?;
                handle
            };
            let mut buf = vec![0u8; 256 * 1024];
            let mut done = 0u64;
            loop {
                let n = input.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                f.write_all(&buf[..n]).await?;
                done += n as u64;
                if !progress(done) {
                    let _ = f.close().await;
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                }
            }
            f.flush().await?;
            f.close().await
        })
    }

    fn mkdir(&mut self, path: &str) -> io::Result<()> {
        super::runtime().block_on(self.sftp.create_dir(path)).map_err(io_err)
    }

    fn set_permissions(&mut self, path: &str, mode: u32) -> io::Result<()> {
        super::runtime().block_on(async {
            let current = self.sftp.symlink_metadata(path).await.map_err(io_err)?;
            if current.is_symlink() {
                return Err(io::Error::new(io::ErrorKind::Unsupported, "Cannot change permissions on a symbolic link"));
            }
            let attrs = FileAttributes { permissions: Some(mode & 0o7777), ..FileAttributes::empty() };
            self.sftp.set_metadata(path, attrs).await.map_err(io_err)
        })
    }

    fn remove_file(&mut self, path: &str) -> io::Result<()> {
        super::runtime().block_on(self.sftp.remove_file(path)).map_err(io_err)
    }

    fn remove_dir(&mut self, path: &str) -> io::Result<()> {
        super::runtime().block_on(self.sftp.remove_dir(path)).map_err(io_err)
    }

    fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
        super::runtime().block_on(self.sftp.rename(from, to)).map_err(io_err)
    }

    fn set_modified(&mut self, path: &str, time: SystemTime) -> io::Result<()> {
        let secs = time.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs() as u32).unwrap_or(0);
        let attrs = FileAttributes { atime: Some(secs), mtime: Some(secs), ..FileAttributes::empty() };
        super::runtime().block_on(self.sftp.set_metadata(path, attrs)).map_err(io_err)
    }
}

impl Drop for SftpFs {
    fn drop(&mut self) {
        let (sftp, handle) = (&self.sftp, &self.handle);
        super::runtime().block_on(async {
            let bye = async {
                let _ = sftp.close().await;
                let _ = handle.disconnect(russh::Disconnect::ByApplication, "", "en").await;
            };
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), bye).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_stat_quotes_the_entire_remote_path() {
        let command = stat_command("/Файлы/a'b $HOME; &.txt");
        assert!(command.ends_with(r" -- '/Файлы/a'\''b $HOME; &.txt'"));
    }
}
