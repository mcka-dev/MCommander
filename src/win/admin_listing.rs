//! One UAC approval reads a directory or opens a file for viewing.
//! The helper never loads the UI or user configuration.

use super::{WINDOWS_EPOCH_OFFSET, file_operation, pcwstr, try_shell_execute_ex, wide};
use crate::format::ATTR_DIRECTORY;
use crate::vfs::{self, FileEntry, ListOptions};
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};
use windows::Win32::Foundation::{DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_CANCELLED, ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, HANDLE, HWND, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_TYPE_DISK, FlushFileBuffers, GetFileType, PIPE_ACCESS_DUPLEX, SECURITY_ANONYMOUS};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoCreateGuid, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId, PIPE_NOWAIT, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_WAIT, SetNamedPipeHandleState,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetExitCodeProcess, GetProcessId, OpenProcess, PROCESS_DUP_HANDLE, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{
    FLASHW_TRAY, FLASHWINFO, FlashWindowEx, GetForegroundWindow, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible, SetForegroundWindow,
};

const SWITCH: &str = "--list-local-folder";
const VIEW_SWITCH: &str = "--open-local-file-for-viewing";

pub fn can_retry(path: &Path) -> bool {
    file_operation::running_unelevated() && valid_folder(path)
}

fn valid_folder(path: &Path) -> bool {
    file_operation::local(path) && path.to_str().is_some_and(|s| !s.contains('"') && !s.ends_with(['\\', '/']))
}

fn pipe_name(pid: u32, nonce: u128) -> String {
    format!(r"\\.\pipe\MCommander-list-{pid}-{nonce:032x}")
}

fn server(name: &str) -> io::Result<File> {
    let name = wide(name);
    let handle = unsafe {
        CreateNamedPipeW(pcwstr(&name), PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_REJECT_REMOTE_CLIENTS | PIPE_NOWAIT, 1, 0, 65536, 0, None)
    };
    if handle.is_invalid() {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_handle(handle.0) })
}

/// None means the user cancelled Windows consent.
pub type Result = io::Result<Option<Vec<FileEntry>>>;

pub fn read(owner: Option<isize>, path: &Path, opts: ListOptions) -> Result {
    request(owner, path, SWITCH, |pipe| decode(BufReader::new(pipe), opts))
}

pub fn open_file(owner: Option<isize>, path: &Path) -> io::Result<Option<File>> {
    request(owner, path, VIEW_SWITCH, receive_file)
}

fn request<T>(owner: Option<isize>, path: &Path, operation: &str, receive: impl FnOnce(File) -> io::Result<T>) -> io::Result<Option<T>> {
    if !can_retry(path) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let exe = std::env::current_exe()?;
    let pid = std::process::id();
    let nonce = unsafe { CoCreateGuid()? }.to_u128();
    let pipe = server(&pipe_name(pid, nonce))?;
    let params = format!(r#"{operation} {pid} {nonce} "{}""#, path.display());
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
    let owner = owner.map(|h| HWND(h as _));
    let launch = with_foreground_owner(
        owner,
        || unsafe { GetForegroundWindow() },
        || try_shell_execute_ex(owner, "runas", &exe.to_string_lossy(), &params, exe.parent(), 0),
        restore_foreground,
    );
    unsafe { CoUninitialize() };
    let process = match launch {
        Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => return Ok(None),
        Err(e) => return Err(e.into()),
        Ok(None) => return Err(io::Error::other("Windows did not start the reader.")),
        Ok(Some(raw)) => unsafe { OwnedHandle::from_raw_handle(raw as _) },
    };
    receive(connect(pipe, HANDLE(process.as_raw_handle()))?).map(Some)
}

fn with_foreground_owner<T>(
    owner: Option<HWND>,
    foreground: impl Fn() -> HWND,
    launch: impl FnOnce() -> T,
    restore: impl FnOnce(HWND),
) -> T {
    let active_owner = owner.filter(|hwnd| !hwnd.is_invalid() && *hwnd == foreground());
    let result = launch();
    // Restore after the consent prompt, before waiting for the helper's data.
    if let Some(hwnd) = active_owner && foreground() != hwnd {
        restore(hwnd);
    }
    result
}

fn restore_foreground(hwnd: HWND) {
    unsafe {
        let mut pid = 0;
        if GetWindowThreadProcessId(hwnd, Some(&mut pid)) == 0 || pid != std::process::id()
            || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool()
        {
            return;
        }
        if !SetForegroundWindow(hwnd).as_bool() {
            let _ = FlashWindowEx(&FLASHWINFO {
                cbSize: size_of::<FLASHWINFO>() as u32,
                hwnd,
                dwFlags: FLASHW_TRAY,
                uCount: 2,
                dwTimeout: 0,
            });
        }
    }
}

fn connect(pipe: File, process: HANDLE) -> io::Result<File> {
    let handle = HANDLE(pipe.as_raw_handle());
    // Do not block on ConnectNamedPipe if the helper failed during startup.
    let started = std::time::Instant::now();
    loop {
        match unsafe { ConnectNamedPipe(handle, None) } {
            Ok(()) => break,
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => break,
            Err(e) if e.code() == ERROR_PIPE_LISTENING.to_hresult() => {}
            Err(e) => return Err(e.into()),
        }
        if unsafe { WaitForSingleObject(process, 20) } != WAIT_TIMEOUT {
            let mut code = 0;
            unsafe { GetExitCodeProcess(process, &mut code)? };
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        if started.elapsed() > Duration::from_secs(30) {
            return Err(io::ErrorKind::TimedOut.into());
        }
    }
    let mut client = 0;
    unsafe {
        GetNamedPipeClientProcessId(handle, &mut client)?;
        if client == 0 || client != GetProcessId(process) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        SetNamedPipeHandleState(handle, Some(&PIPE_WAIT), None, None)?;
    }
    Ok(pipe)
}

pub fn helper(mut args: impl Iterator<Item = OsString>) -> Option<io::Result<()>> {
    let operation = args.next()?;
    let operation = operation.to_str()?;
    if !matches!(operation, SWITCH | VIEW_SWITCH) {
        return None;
    }
    Some((|| {
        let invalid = || io::Error::from(io::ErrorKind::InvalidInput);
        let pid = args.next().and_then(|v| v.to_str()?.parse().ok()).ok_or_else(invalid)?;
        let nonce = args.next().and_then(|v| v.to_str()?.parse().ok()).ok_or_else(invalid)?;
        let path = args.next().ok_or_else(invalid)?;
        let path = Path::new(&path);
        if args.next().is_some() || !valid_folder(path) {
            return Err(invalid());
        }
        // Never allow the pipe server to impersonate the elevated reader.
        let pipe = OpenOptions::new().write(true).security_qos_flags(SECURITY_ANONYMOUS.0).open(pipe_name(pid, nonce))?;
        let handle = HANDLE(pipe.as_raw_handle());
        let mut server_pid = 0;
        unsafe { GetNamedPipeServerProcessId(handle, &mut server_pid)? };
        if server_pid != pid {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if operation == VIEW_SWITCH {
            send_file(pipe, pid, path)?;
        } else {
            let mut writer = BufWriter::new(pipe);
            let result = vfs::list_fs(path, ListOptions { show_hidden: true, show_system: true, show_parent_in_root: true });
            encode(&mut writer, result)?;
            writer.flush()?;
            // Keep the client connected until the parent has verified its PID and read the data.
            unsafe { FlushFileBuffers(handle)? };
        }
        Ok(())
    })())
}

fn send_file(mut pipe: File, pid: u32, path: &Path) -> io::Result<()> {
    let mut reply = [0; 12];
    match duplicate_read_handle(pid, path) {
        Ok((process, file)) => {
            reply[4..].copy_from_slice(&(file.0 as u64).to_le_bytes());
            if let Err(e) = pipe.write_all(&reply) {
                unsafe {
                    let _ = DuplicateHandle(
                        HANDLE(process.as_raw_handle()), file, HANDLE::default(), std::ptr::null_mut(),
                        0, false, DUPLICATE_CLOSE_SOURCE,
                    );
                }
                return Err(e);
            }
        }
        Err(e) => {
            reply[..4].copy_from_slice(&e.raw_os_error().unwrap_or(1).to_le_bytes());
            pipe.write_all(&reply)?;
        }
    }
    unsafe { FlushFileBuffers(HANDLE(pipe.as_raw_handle()))? };
    Ok(())
}

fn duplicate_read_handle(pid: u32, path: &Path) -> io::Result<(OwnedHandle, HANDLE)> {
    let file = File::open(path)?;
    let raw = HANDLE(file.as_raw_handle());
    if unsafe { GetFileType(raw) } != FILE_TYPE_DISK || !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    unsafe {
        let process = OpenProcess(PROCESS_DUP_HANDLE, false, pid)?;
        let owner = OwnedHandle::from_raw_handle(process.0);
        let mut duplicate = HANDLE::default();
        DuplicateHandle(GetCurrentProcess(), raw, process, &mut duplicate, 0, false, DUPLICATE_SAME_ACCESS)?;
        Ok((owner, duplicate))
    }
}

fn receive_file(mut pipe: File) -> io::Result<File> {
    let mut reply = [0; 12];
    pipe.read_exact(&mut reply)?;
    let status = i32::from_le_bytes(reply[..4].try_into().unwrap());
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status));
    }
    let raw = HANDLE(u64::from_le_bytes(reply[4..].try_into().unwrap()) as _);
    if raw.is_invalid() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // The verified helper created this non-inheritable handle in this process.
    Ok(unsafe { File::from_raw_handle(raw.0) })
}

// Only names and directory metadata cross the pipe. A zero length terminates a complete listing.
fn encode(mut out: impl Write, result: io::Result<Vec<FileEntry>>) -> io::Result<()> {
    let entries = match result {
        Ok(entries) => entries,
        Err(e) => return out.write_all(&e.raw_os_error().unwrap_or(1).to_le_bytes()),
    };
    out.write_all(&0i32.to_le_bytes())?;
    for entry in entries {
        let len = u16::try_from(entry.name.len()).map_err(|_| io::ErrorKind::InvalidData)?;
        let ticks = entry.modified.and_then(|t| t.duration_since(UNIX_EPOCH - WINDOWS_EPOCH_OFFSET).ok())
            .map_or(u64::MAX, |d| (d.as_nanos() / 100) as u64);
        out.write_all(&len.to_le_bytes())?;
        out.write_all(entry.name.as_bytes())?;
        out.write_all(&entry.attrs.to_le_bytes())?;
        out.write_all(&entry.size.to_le_bytes())?;
        out.write_all(&ticks.to_le_bytes())?;
    }
    out.write_all(&0u16.to_le_bytes())
}

fn decode(mut input: impl Read, opts: ListOptions) -> io::Result<Vec<FileEntry>> {
    fn bytes<const N: usize>(input: &mut impl Read) -> io::Result<[u8; N]> {
        let mut buf = [0; N];
        input.read_exact(&mut buf)?;
        Ok(buf)
    }
    let status = i32::from_le_bytes(bytes(&mut input)?);
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status));
    }
    let mut entries = Vec::new();
    loop {
        let len = u16::from_le_bytes(bytes(&mut input)?) as usize;
        if len == 0 {
            return Ok(entries);
        }
        let mut name = vec![0; len];
        input.read_exact(&mut name)?;
        let name = String::from_utf8(name).map_err(|_| io::ErrorKind::InvalidData)?;
        if name.contains(['\\', '/', ':', '\0']) || name == "." || (name == ".." && !entries.is_empty()) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let attrs = u32::from_le_bytes(bytes(&mut input)?);
        let size = u64::from_le_bytes(bytes(&mut input)?);
        let ticks = u64::from_le_bytes(bytes(&mut input)?);
        let is_parent = name == "..";
        if !is_parent && !opts.shows(attrs) {
            continue;
        }
        let modified = (ticks != u64::MAX).then(|| super::time_from_ticks(ticks)).flatten();
        entries.push(FileEntry {
            name, attrs, size, modified, created: None, is_parent, is_dir: attrs & ATTR_DIRECTORY != 0,
            selected: Default::default(), dir_size: None, shell: None, wsl_link: None, full_path: None, display: None, mode: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::ATTR_HIDDEN;

    #[test]
    fn uac_restores_only_the_previously_active_owner_when_the_launch_returns() {
        use std::cell::Cell;

        let main = HWND(1usize as _);
        let other = HWND(2usize as _);
        for (owner, before, after, should_restore) in [
            (Some(main), main, other, true),
            (Some(main), main, HWND::default(), true),
            (Some(main), main, main, false),
            (Some(main), other, other, false),
            (None, main, other, false),
            (Some(HWND::default()), HWND::default(), other, false),
        ] {
            for result in [Ok(()), Err(ERROR_CANCELLED.to_hresult())] {
                let active = Cell::new(before);
                let restored = Cell::new(None);
                let actual = with_foreground_owner(owner, || active.get(), || {
                    active.set(after);
                    result
                }, |hwnd| {
                    assert_eq!(active.get(), after);
                    restored.set(Some(hwnd));
                });
                assert_eq!(actual, result);
                assert_eq!(restored.get(), should_restore.then_some(main));
            }
        }
    }

    #[test]
    fn folder_reader_transfers_metadata_over_a_local_pipe_without_elevation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Папка с пробелами");
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("один файл.txt"), b"test").unwrap();
        let pid = std::process::id();
        let nonce = unsafe { CoCreateGuid().unwrap() }.to_u128();
        let pipe = server(&pipe_name(pid, nonce)).unwrap();
        let args = [SWITCH.into(), pid.to_string().into(), nonce.to_string().into(), path.clone().into_os_string()];
        let worker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(40));
            helper(args.into_iter()).unwrap()
        });
        let entries = connect(pipe, unsafe { GetCurrentProcess() })
            .and_then(|pipe| decode(BufReader::new(pipe), ListOptions::default()));
        let worker_result = worker.join().unwrap();
        assert!(entries.is_ok(), "{entries:?}, writer: {worker_result:?}");
        worker_result.unwrap();
        let entries = entries.unwrap();
        let expected = vfs::list_fs(&path, ListOptions::default()).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries[0].is_parent);
        assert_eq!(entries[1].name, "один файл.txt");
        assert_eq!(entries[1].size, 4);
        assert_eq!(entries[1].modified, expected[1].modified);
        assert_eq!(entries[1].attrs, expected[1].attrs);
    }

    #[test]
    fn viewer_receives_a_seekable_read_only_handle() {
        use std::io::{Seek, SeekFrom};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Файл с пробелами.log");
        std::fs::write(&path, b"example").unwrap();
        let pid = std::process::id();
        let nonce = unsafe { CoCreateGuid().unwrap() }.to_u128();
        let pipe = server(&pipe_name(pid, nonce)).unwrap();
        let args = [VIEW_SWITCH.into(), pid.to_string().into(), nonce.to_string().into(), path.into_os_string()];
        let worker = std::thread::spawn(move || helper(args.into_iter()).unwrap());
        let result = connect(pipe, unsafe { GetCurrentProcess() }).and_then(receive_file);
        let worker_result = worker.join().unwrap();
        assert!(result.is_ok(), "{result:?}, helper: {worker_result:?}");
        let mut file = result.unwrap();
        file.seek(SeekFrom::Start(2)).unwrap();
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"ample");
        assert!(file.write_all(b"write denied").is_err());
    }

    #[test]
    fn reader_rejects_non_local_or_ambiguous_requests() {
        for path in [r"\\server\share\dir", r"C:\folder\..\Windows", r"relative", r"C:\", r#"C:\a"b"#, r"C:\foo:bar"] {
            assert!(!valid_folder(Path::new(path)), "{path}");
        }
        assert!(helper(["/L=C:\\".into()].into_iter()).is_none());
        assert!(helper([SWITCH.into()].into_iter()).unwrap().is_err());
    }

    #[test]
    fn listing_requires_a_complete_reply_and_preserves_a_second_access_denial() {
        let mut reply = Vec::new();
        encode(&mut reply, Err(io::Error::from_raw_os_error(5))).unwrap();
        assert_eq!(decode(&reply[..], ListOptions::default()).unwrap_err().raw_os_error(), Some(5));
        reply.clear();
        let mut hidden = FileEntry::parent_entry(None, ATTR_HIDDEN);
        hidden.name = "hidden".into();
        hidden.is_parent = false;
        encode(&mut reply, Ok(vec![FileEntry::parent_entry(None, ATTR_DIRECTORY), hidden])).unwrap();
        assert_eq!(decode(&reply[..], ListOptions::default()).unwrap().len(), 1);
        assert_eq!(decode(&reply[..], ListOptions { show_hidden: true, ..Default::default() }).unwrap().len(), 2);
        reply.pop();
        assert!(decode(&reply[..], ListOptions::default()).is_err());
    }
}
