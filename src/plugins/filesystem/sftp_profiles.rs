//! Secure FTP keeps named connections beside the host INI, independently of wcx_ftp.ini.
use crate::config::Config;
use crate::ini::Ini;
use std::fs;
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use windows::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ};

const PROFILE: &str = "sftpplug.ini";

pub(crate) fn import_connections(cfg: &mut Config) -> io::Result<usize> {
    if cfg.sftp_profiles_imported
        || !cfg.plugins.iter().any(|plugin| {
            plugin.enabled
                && plugin.kind == super::Kind::FileSystem
                && plugin.name().eq_ignore_ascii_case("sftpplug")
        })
    {
        return Ok(0);
    }
    let Some(source) = cfg
        .imported_from
        .as_deref()
        .map(Path::new)
        .filter(|p| p.is_absolute())
    else {
        return Ok(0);
    };
    let source = source.with_file_name(PROFILE);
    let target = cfg.file.with_file_name(PROFILE);
    let profile = match Ini::load_tc(&source) {
        Ok(profile) => profile,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let count = merge(&profile, &target)?;
    // A profile removed locally must stay removed until an explicit TC import.
    cfg.sftp_profiles_imported = true;
    Ok(count)
}

fn merge(profile: &Ini, target: &Path) -> io::Result<usize> {
    // Deny concurrent writers while preparing the replacement. Keep every original
    // byte, including local credentials, unknown settings and comments.
    let original = match fs::File::options()
        .read(true)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_DELETE).0)
        .open(target)
    {
        Ok(file) => Some(file),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    if let Some(mut file) = original.as_ref() {
        let meta = target.symlink_metadata()?;
        if !meta.is_file() || meta.permissions().readonly() || crate::safe_output::is_reparse(&meta)
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        file.read_to_end(&mut bytes)?;
    }
    let decode =
        |bytes: &[u8]| crate::ini::decode_tc_text(bytes, windows::Win32::Globalization::CP_ACP);
    let local = Ini::parse(&decode(&bytes));
    let mut names: std::collections::HashSet<_> = local
        .sections
        .iter()
        .map(|s| s.name.to_lowercase())
        .collect();
    let mut additions = Ini::default();
    for section in &profile.sections {
        let name = &section.name;
        if matches!(name.as_str(), "" | "." | "..")
            || name.contains(['[', ']', '\\', '/', '\0', '\r'])
            || section.get("server").is_none_or(str::is_empty)
            || !names.insert(name.to_lowercase())
        {
            continue;
        }
        // Never import a password, private key or command to execute at login.
        let mut connection = crate::ini::Section {
            name: name.clone(),
            entries: Vec::new(),
        };
        for key in [
            "server",
            "user",
            "port",
            "fingerprint",
            "codepage",
            "utf8",
            "unixlinebreaks",
            "proxynr",
            "scpfordata",
            "scponly",
            "compression",
            "keepalive",
        ] {
            if let Some(value) = section.get(key) {
                if value.contains(['\r', '\0']) {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                connection.set(key, value.to_owned());
            }
        }
        additions.sections.push(connection);
    }
    let count = additions.sections.len();
    if count == 0 {
        return Ok(0);
    }
    let text = format!("\r\n{}", additions.to_string().replace('\n', "\r\n"));
    if bytes.is_empty() && !text.is_ascii() {
        bytes.extend_from_slice(&[0xff, 0xfe]);
    }
    let extra = if bytes.starts_with(&[0xff, 0xfe]) {
        if bytes.len() % 2 != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    } else if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        text.into_bytes()
    } else {
        let encoded = crate::params::legacy_encode(&text, false);
        if bytes.starts_with(&[0xfe, 0xff]) || decode(&encoded) != text {
            return Err(io::Error::other(
                "Cannot represent Secure FTP connections in the local profile encoding.",
            ));
        }
        encoded
    };
    let dir = target.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(dir)?;
    let (mut output, temp) = crate::archive::temp_output(dir)?;
    output.write_all(&bytes)?;
    output.write_all(&extra)?;
    output.sync_all()?;
    drop(output);
    if original.is_some() {
        fs::rename(&temp, target)?;
    } else {
        crate::safe_output::move_new(&temp, target)?;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::{Kind, Plugin};

    #[test]
    fn wfx_import_preserves_local_profiles_and_respects_deletion_after_restart() -> io::Result<()> {
        let tc = tempfile::tempdir()?;
        let mc = tempfile::tempdir()?;
        let source = tc.path().join(PROFILE);
        let target = mc.path().join(PROFILE);
        let saved = b"[Server.andrei]\r\nserver=example.invalid\r\nuser=andrei\r\nfingerprint=fixture\r\npassword=secret\r\nsendcommand=unused\r\nprivatekey=unused\r\n[LOCAL]\r\nserver=other.invalid\r\n[Settings]\r\noption=1\r\n";
        fs::write(&source, saved)?;
        let local = b"; keep\r\n[Local]\r\nserver=local.invalid\r\npassword=existing";
        fs::write(&target, local)?;
        let mut cfg = Config {
            file: mc.path().join("mcommander.ini"),
            imported_from: Some(tc.path().join("wincmd.ini").display().to_string()),
            plugins: vec![Plugin {
                path: mc.path().join("SFTPplug.wfx64"),
                kind: Kind::FileSystem,
                enabled: false,
            }],
            ..Default::default()
        };
        assert_eq!(import_connections(&mut cfg)?, 0);
        assert_eq!(fs::read(&target)?, local);
        cfg.plugins[0].enabled = true;
        assert_eq!(import_connections(&mut cfg)?, 1);
        assert_eq!(fs::read(&source)?, saved);
        assert!(fs::read(&target)?.starts_with(local));
        let result = Ini::load_tc(&target)?;
        assert_eq!(result.sections.len(), 2);
        assert_eq!(result.get("Local", "server"), Some("local.invalid"));
        assert_eq!(result.get("Server.andrei", "user"), Some("andrei"));
        assert_eq!(result.get("Server.andrei", "fingerprint"), Some("fixture"));
        for key in ["password", "privatekey", "sendcommand"] {
            assert!(result.get("Server.andrei", key).is_none());
        }
        cfg.save()?;
        fs::write(&target, local)?;
        let mut cfg = Config::load(cfg.file);
        assert_eq!(import_connections(&mut cfg)?, 0);
        assert_eq!(fs::read(&target)?, local);
        cfg.sftp_profiles_imported = false;
        assert_eq!(import_connections(&mut cfg)?, 1);
        assert_eq!(merge(&Ini::load_tc(&source)?, &target)?, 0);
        Ok(())
    }

    #[test]
    fn wfx_import_creates_missing_profile_and_refuses_a_locked_destination() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("new").join(PROFILE);
        let profile = Ini::parse("[Сервер.测试]\nserver=example.invalid");
        assert_eq!(merge(&profile, &file)?, 1);
        assert_eq!(
            Ini::load_tc(&file)?.get("Сервер.测试", "server"),
            Some("example.invalid")
        );
        let before = fs::read(&file)?;
        let writer = fs::File::options().write(true).open(&file)?;
        let extra = Ini::parse("[Extra]\nserver=other.invalid");
        assert!(merge(&extra, &file).is_err());
        drop(writer);
        assert_eq!(fs::read(&file)?, before);
        assert_eq!(merge(&extra, &file)?, 1);
        Ok(())
    }

    #[test]
    fn wfx_import_keeps_unicode_and_fails_without_partial_writes() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join(PROFILE);
        Ini::parse("[局域网]\nserver=local.invalid").save_utf16(&file)?;
        let profile = Ini::parse("[Сервер.测试]\nserver=example.invalid\nuser=Анна");
        assert_eq!(merge(&profile, &file)?, 1);
        let result = Ini::load_tc(&file)?;
        assert_eq!(result.get("局域网", "server"), Some("local.invalid"));
        assert_eq!(result.get("Сервер.测试", "user"), Some("Анна"));
        let before = fs::read(&file)?;
        let bad =
            Ini::parse("[Valid]\nserver=valid.invalid\n[Bad]\nserver=bad.invalid\rpassword=test");
        assert!(merge(&bad, &file).is_err());
        assert_eq!(fs::read(&file)?, before);
        Ok(())
    }
}
