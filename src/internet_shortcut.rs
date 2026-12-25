use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct InternetShortcut {
    url: String,
    title: String,
    host: String,
}

impl InternetShortcut {
    pub(crate) fn new(url: &str, title: &str) -> Option<Self> {
        use windows::Win32::Networking::WinHttp::{URL_COMPONENTS, WinHttpCrackUrl};

        let url = url.trim();
        let scheme = url.split_once("://")?.0;
        if !(scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
            || url.len() > 32_768
            || url.contains(|ch: char| ch.is_control() || ch.is_whitespace() || ch == '\\')
        {
            return None;
        }
        let wide = crate::win::wide(url);
        let mut parts = URL_COMPONENTS {
            dwStructSize: size_of::<URL_COMPONENTS>() as u32,
            dwHostNameLength: u32::MAX,
            ..Default::default()
        };
        // With a null buffer, WinHttpCrackUrl returns a slice of the input.
        unsafe {
            WinHttpCrackUrl(&wide[..wide.len() - 1], 0, &mut parts).ok()?;
        }
        if parts.dwHostNameLength == 0 || parts.lpszHostName.is_null() {
            return None;
        }
        let host = unsafe {
            String::from_utf16(std::slice::from_raw_parts(
                parts.lpszHostName.0,
                parts.dwHostNameLength as usize,
            ))
            .ok()?
        };
        Some(Self {
            url: url.to_owned(),
            title: title.trim().to_owned(),
            host,
        })
    }

    pub(crate) fn from_file(text: &str, title: &str) -> Option<Self> {
        let mut inside = false;
        for line in text.lines().map(str::trim) {
            if line.starts_with('[') {
                inside = line.eq_ignore_ascii_case("[InternetShortcut]");
            } else if inside
                && let Some((key, url)) = line.split_once('=')
                && key.trim().eq_ignore_ascii_case("URL")
            {
                return Self::new(url, title);
            }
        }
        None
    }

    pub(crate) fn set_fallback_title(&mut self, title: &str) {
        if self.title.is_empty() {
            self.title = title.to_owned();
        }
    }

    pub(crate) fn save(&self, directory: &Path) -> io::Result<PathBuf> {
        let stem = shortcut_stem(if self.title.is_empty() {
            &self.host
        } else {
            &self.title
        });
        let mut staged = tempfile::Builder::new()
            .prefix(".mcommander-url-")
            .tempfile_in(directory)?;
        let contents = format!("[InternetShortcut]\r\nURL={}\r\n", self.url);
        if contents.is_ascii() {
            staged.write_all(contents.as_bytes())?;
        } else {
            let bytes: Vec<_> = std::iter::once(0xfeff)
                .chain(contents.encode_utf16())
                .flat_map(u16::to_le_bytes)
                .collect();
            staged.write_all(&bytes)?;
        }
        staged.as_file().sync_all()?;
        let staged = staged.into_temp_path();
        for index in 1..=10_000 {
            let name = if index == 1 {
                format!("{stem}.url")
            } else {
                format!("{stem} ({index}).url")
            };
            let target = directory.join(name);
            match crate::safe_output::move_new(&staged, &target) {
                Ok(()) => return Ok(target),
                Err(error)
                    if error.kind() == io::ErrorKind::AlreadyExists
                        || target.symlink_metadata().is_ok() => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "No free Internet shortcut filename",
        ))
    }
}

fn shortcut_stem(title: &str) -> String {
    // Leave room for the extension, a conflict suffix, and surrogate pairs.
    let name: String = title
        .chars()
        .take(105)
        .map(|ch| {
            if ch.is_control() || r#"<>:"/\|?*"#.contains(ch) {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let name = name.trim_matches(|ch: char| ch.is_whitespace() || ch == '.');
    let name = if name
        .get(name.len().saturating_sub(4)..)
        .is_some_and(|ext| ext.eq_ignore_ascii_case(".url"))
    {
        name[..name.len() - 4].trim_end_matches([' ', '.'])
    } else {
        name
    };
    if name.is_empty() {
        return "Internet shortcut".to_owned();
    }
    if crate::vfs::valid_file_name(name) {
        name.to_owned()
    } else {
        format!("_{name}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_shortcut_uses_the_title_and_does_not_replace_a_collision() {
        let directory = tempfile::tempdir().unwrap();
        let url = "https://example.test/한글?x=5#part";
        let shortcut = InternetShortcut::new(url, "한국어 / Ⅳ").unwrap();
        let expected = directory.path().join("한국어 _ Ⅳ.url");
        std::fs::write(&expected, b"keep").unwrap();
        let actual = shortcut.save(directory.path()).unwrap();
        assert_eq!(actual, directory.path().join("한국어 _ Ⅳ (2).url"));
        assert_eq!(std::fs::read(expected).unwrap(), b"keep");
        let bytes = std::fs::read(&actual).unwrap();
        let contents = crate::ini::decode_tc_text(&bytes, windows::Win32::Globalization::CP_ACP);
        assert_eq!(
            InternetShortcut::from_file(&contents, "test").unwrap().url,
            url
        );
        let mut buffer = [0_u16; 512];
        let path = crate::win::wide_path(&actual);
        let read = unsafe {
            windows::Win32::System::WindowsProgramming::GetPrivateProfileStringW(
                windows::core::w!("InternetShortcut"),
                windows::core::w!("URL"),
                windows::core::PCWSTR::null(),
                Some(&mut buffer),
                windows::core::PCWSTR(path.as_ptr()),
            )
        };
        assert_eq!(String::from_utf16(&buffer[..read as usize]).unwrap(), url);
        assert_eq!(directory.path().read_dir().unwrap().count(), 2);
    }

    #[test]
    fn browser_shortcut_accepts_web_addresses_and_ignores_extra_file_settings() {
        for invalid in [
            "javascript:alert(1)",
            "file:///C:/Windows",
            "https://",
            "https:///?test",
            "https://example.test/\nIconFile=bad",
        ] {
            assert!(
                InternetShortcut::new(invalid, "title").is_none(),
                "{invalid}"
            );
        }
        let directory = tempfile::tempdir().unwrap();
        let shortcut = InternetShortcut::from_file(
            "[InternetShortcut]\nURL=https://example.test/\nIconFile=C:\\any.ico",
            "CON.url",
        )
        .unwrap();
        let file = shortcut.save(directory.path()).unwrap();
        assert_eq!(file.file_name().unwrap(), "_CON.url");
        assert_eq!(
            std::fs::read_to_string(file).unwrap(),
            "[InternetShortcut]\r\nURL=https://example.test/\r\n"
        );
    }
}
