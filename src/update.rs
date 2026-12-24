//! Checks the stable release used by the download link in the README.

use std::{
    ffi::c_void,
    io,
    ptr::null_mut,
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};
use windows::{
    Win32::Networking::WinHttp::*,
    core::{PCWSTR, w},
};

const HOST: &str = "https://github.com";
const REPOSITORY: &str = "/Mad-Mange/MCommander";
const PREFIX: &str = "/Mad-Mange/MCommander/releases/tag/";
pub(crate) const RELEASES: &str = "https://github.com/Mad-Mange/MCommander/releases";
pub(crate) const INITIAL_DELAY: Duration = Duration::from_secs(15);
pub(crate) const INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug)]
pub(crate) struct Release {
    pub version: String,
    pub url: String,
    pub newer: bool,
}

pub(crate) struct Check {
    pub receiver: Receiver<Result<Release, String>>,
    pub show_result: bool,
    pub notify: bool,
}

pub(crate) enum Poll {
    Wait,
    Result(Result<Release, String>),
}

pub(crate) fn due(next: Instant, enabled: bool, now: Instant) -> bool {
    enabled && now >= next
}

impl Check {
    pub fn start(ctx: &egui::Context, show_result: bool) -> Self {
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = sender.send(check().map_err(|error| error.to_string()));
            ctx.request_repaint();
        });
        Self {
            receiver,
            show_result,
            notify: !show_result,
        }
    }

    pub fn cancel_notification(&mut self) {
        self.show_result = false;
        self.notify = false;
    }

    pub fn poll(&self) -> Poll {
        match self.receiver.try_recv() {
            Ok(result) => Poll::Result(result),
            Err(mpsc::TryRecvError::Empty) => Poll::Wait,
            Err(mpsc::TryRecvError::Disconnected) => {
                Poll::Result(Err("Update check stopped.".into()))
            }
        }
    }
}

struct Handle(*mut c_void);

impl Handle {
    fn new(raw: *mut c_void) -> io::Result<Self> {
        if raw.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(raw))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

fn version(text: &str) -> Option<[u32; 3]> {
    let mut parts = text.trim_start_matches('v').split('.');
    let mut value = [0; 3];
    for component in &mut value {
        let part = parts.next()?;
        if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        *component = part.parse().ok()?;
    }
    parts.next().is_none().then_some(value)
}

fn parse_location(location: &str, current: &str) -> io::Result<Release> {
    let path = location.strip_prefix(HOST).unwrap_or(location);
    let tag = path
        .strip_prefix(PREFIX)
        .ok_or_else(|| io::Error::other("The update channel did not return a release."))?;
    let latest = version(tag).ok_or_else(|| io::Error::other("The release tag is invalid."))?;
    let current =
        version(current).ok_or_else(|| io::Error::other("The running version is invalid."))?;
    Ok(Release {
        version: tag.trim_start_matches('v').to_owned(),
        url: format!("{HOST}{PREFIX}{tag}"),
        newer: latest > current,
    })
}

pub(crate) fn check() -> io::Result<Release> {
    let path = crate::win::wide(&format!("{REPOSITORY}/releases/latest"));
    let session = Handle::new(unsafe {
        WinHttpOpen(
            w!("MCommander Update Check"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    })?;
    unsafe { WinHttpSetTimeouts(session.0, 3_000, 4_000, 4_000, 6_000)? };
    let connection = Handle::new(unsafe { WinHttpConnect(session.0, w!("github.com"), 443, 0) })?;
    let request = Handle::new(unsafe {
        WinHttpOpenRequest(
            connection.0,
            w!("GET"),
            PCWSTR(path.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    })?;
    unsafe {
        WinHttpSetOption(
            Some(request.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes()),
        )?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0)?;
        WinHttpReceiveResponse(request.0, null_mut())?;
    }

    let mut status = 0u32;
    let mut bytes = size_of::<u32>() as u32;
    let mut index = 0;
    unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status as *mut u32).cast()),
            &mut bytes,
            &mut index,
        )?;
    }
    if !matches!(status, 301 | 302 | 303 | 307 | 308) {
        return Err(io::Error::other(format!("GitHub returned HTTP {status}.")));
    }

    let mut location = [0u16; 512];
    bytes = size_of_val(&location) as u32;
    index = 0;
    unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_LOCATION,
            PCWSTR::null(),
            Some(location.as_mut_ptr().cast()),
            &mut bytes,
            &mut index,
        )?;
    }
    let location =
        String::from_utf16_lossy(location.split(|&unit| unit == 0).next().unwrap_or_default());
    parse_location(&location, env!("CARGO_PKG_VERSION"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p3_update_uses_numeric_stable_versions_from_the_project_repository() {
        let release = parse_location(&format!("{HOST}{PREFIX}v0.10.0"), "0.9.9").unwrap();
        assert_eq!(release.version, "0.10.0");
        assert!(release.newer);
        assert!(
            !parse_location(&format!("{PREFIX}v0.6.2"), "0.6.2")
                .unwrap()
                .newer
        );
        for invalid in [
            "/Mad-Mange/MCommander/releases",
            "/Mad-Mange/MCommander/releases/tag/v2.0.0-beta.1",
            "//different.example/Mad-Mange/MCommander/releases/tag/v1.0.1",
            "https://github.com.example/Mad-Mange/MCommander/releases/tag/v1.0.1",
        ] {
            assert!(parse_location(invalid, "0.6.2").is_err());
        }
    }

    #[test]
    fn p3_update_can_be_cancelled_and_reports_offline_errors() {
        let now = Instant::now();
        assert!(!due(now, false, now));
        assert!(due(now, true, now));
        assert!(!due(now + INTERVAL, true, now + INITIAL_DELAY));
        assert!(due(now + INTERVAL, true, now + INTERVAL));
        let (sender, receiver) = mpsc::channel();
        let mut check = Check {
            receiver,
            show_result: true,
            notify: true,
        };
        assert!(matches!(check.poll(), Poll::Wait));
        sender.send(Err("offline".into())).unwrap();
        check.cancel_notification();
        assert!(!check.show_result && !check.notify);
        assert!(matches!(check.poll(), Poll::Result(Err(text)) if text == "offline"));
    }

    #[test]
    #[ignore = "requires Internet access to the project's GitHub releases"]
    fn p3_live_project_update_channel() {
        assert!(check().unwrap().url.starts_with(&format!("{HOST}{PREFIX}")));
    }
}
