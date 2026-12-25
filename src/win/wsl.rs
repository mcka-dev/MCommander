use crate::vfs::{is_wsl_host, unc_parts};
use std::collections::HashMap;
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use windows::Win32::Foundation::MAX_PATH;
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::{CREATE_NEW_CONSOLE, CREATE_NO_WINDOW};

#[derive(Clone, Debug)]
pub enum WslLink {
    Directory(PathBuf),
    File(PathBuf),
    Unavailable,
}

pub enum LinkTransfer {
    Done,
    DestinationExists,
}

// UNC enumeration exposes reparse points, but the WSL share does not serve
// their targets to Win32. Resolve the links in one process inside the distro.
const RESOLVE_LINKS: &str = r#"
PATH=/usr/bin:/bin
for path in ./* ./.[!.]* ./..?*; do
    [ -L "$path" ] || continue
    printf '%s\000' "${path#./}"
    if [ -d "$path" ]; then
        printf 'd'
    elif [ -f "$path" ]; then
        printf 'f'
    else
        printf '?\000'
        continue
    fi
    readlink -fn -- "$path" 2>/dev/null
    printf '\000'
done
"#;

// Operate on the directory entries. The sentinel preserves trailing newlines
// in the raw link value while passing it between the Linux utilities.
const TRANSFER_LINK: &str = r#"
PATH=/usr/bin:/bin
[ -L "$1" ] || exit 42
if [ -z "$2" ]; then
    printf '%s\n' 'Both paths must be in the same WSL distribution to transfer a symbolic link.' >&2
    exit 1
fi
if [ "${1##*/}" = "${2##*/}" ] && [ "${1%/*}/" -ef "${2%/*}/" ]; then
    [ "$3" = move ] && exit 0
    printf '%s\n' 'Cannot copy a symbolic link onto itself.' >&2
    exit 1
fi
entry_exists() {
    [ -e "$1" ] || [ -L "$1" ]
}
entry_id() {
    stat -c '%d:%i' -- "$1" 2>/dev/null
}
if [ "$4" = keep ] && entry_exists "$2"; then
    exit 43
fi
if [ "$3" = copy ]; then
    value=$(readlink -n -- "$1" && printf .) || exit 1
    if [ "$4" = replace ]; then
        exec ln -sfT -- "${value%.}" "$2"
    fi
    exec ln -sT -- "${value%.}" "$2"
fi

# Preserve a native rename when available. Any copy fallback belongs to us.
if [ "$4" = replace ]; then
    mv --no-copy -fT -- "$1" "$2" 2>/dev/null && exit 0
elif mv --no-copy -nT -- "$1" "$2" 2>/dev/null; then
    [ ! -L "$1" ] && exit 0
    exit 43
fi

source_id=$(entry_id "$1") || exit 1
value=$(readlink -n -- "$1" && printf .) || exit 1
stage=$(mktemp -d -- "${2%/*}/.mcommander-link.XXXXXXXXXX") || exit 1
staged="$stage/link"
previous="$stage/previous"
trap '
    rm -f -- "$staged"
    if entry_exists "$previous"; then
        printf "Previous destination entry was preserved at %s.\n" "$previous" >&2
    else
        rmdir -- "$stage"
    fi
' EXIT
ln -sT -- "${value%.}" "$staged" || exit 1
installed_id=$(entry_id "$staged") || exit 1
if [ "$4" = replace ] && entry_exists "$2"; then
    if [ -d "$2" ] && [ ! -L "$2" ]; then
        printf '%s: a directory with this name exists.\n' "$2" >&2
        exit 1
    fi
    mv -T -- "$2" "$previous" || exit 1
fi
# These renames stay on the destination filesystem. Older mv versions can
# return success on a no-clobber skip, so check that the staged link moved.
if ! mv -nT -- "$staged" "$2" || entry_exists "$staged"; then
    if entry_exists "$previous"; then
        mv -nT -- "$previous" "$2"
    elif entry_exists "$2"; then
        exit 43
    fi
    exit 1
fi

if [ "$(entry_id "$1")" != "$source_id" ]; then
    printf '%s: source changed during the move.\n' "$1" >&2
elif unlink -- "$1"; then
    rm -f -- "$previous"
    exit 0
fi
# Roll back only our own link. Another process may have replaced this path.
if [ "$(entry_id "$2")" != "$installed_id" ]; then
    printf '%s: destination changed during rollback.\n' "$2" >&2
elif entry_exists "$previous"; then
    mv -fT -- "$previous" "$2"
else
    unlink -- "$2"
fi
exit 1
"#;

pub fn launcher() -> Option<PathBuf> {
    if super::places::wsl_distributions().is_empty() {
        return None;
    }
    let mut buffer = [0; MAX_PATH as usize + 1];
    let length = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
    if !(1..buffer.len()).contains(&length) {
        return None;
    }
    let executable = PathBuf::from(OsString::from_wide(&buffer[..length])).join("wsl.exe");
    executable.is_file().then_some(executable)
}

pub fn open(dir: Option<&Path>) -> io::Result<()> {
    let executable = launcher().ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, "WSL or a registered Linux distribution is unavailable")
    })?;
    command(&executable, dir).creation_flags(CREATE_NEW_CONSOLE.0).spawn().map(|_| ())
}

pub fn resolve_links(dir: &Path) -> HashMap<String, WslLink> {
    let text = dir.to_string_lossy();
    let Some((host, distro, _)) = unc_location(&text) else { return HashMap::new() };
    let Some(executable) = launcher() else { return HashMap::new() };
    let Ok(output) = command(&executable, Some(dir))
        .args(["--exec", "/bin/sh", "-c", RESOLVE_LINKS])
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
    else { return HashMap::new() };
    if !output.status.success() {
        return HashMap::new();
    }
    let root = format!(r"\\{host}\{distro}");
    parse_links(&root, &output.stdout)
}

/// Unlinks a WSL symbolic link when Windows cannot address the reparse point.
/// Other reparse point types continue through the Windows deletion path.
pub fn unlink_symlink(path: &Path) -> Option<io::Result<()>> {
    let parent = path.parent()?;
    unc_location(parent.to_str()?)?;
    let executable = launcher()?;
    let mut name = OsString::from("./");
    name.push(path.file_name()?);
    let output = command(&executable, Some(parent))
        .args(["--exec", "/bin/sh", "-c", r#"
PATH=/usr/bin:/bin
[ -L "$1" ] || exit 42
exec unlink -- "$1"
"#, "mcommander"])
        .arg(name)
        .creation_flags(CREATE_NO_WINDOW.0)
        .output();
    let output = match output {
        Ok(output) => output,
        Err(error) => return Some(Err(error)),
    };
    match output.status.code() {
        Some(0) => Some(Ok(())),
        Some(42) => None,
        _ => {
            let detail = String::from_utf8_lossy(&output.stderr);
            let message = if detail.trim().is_empty() { format!("WSL unlink failed ({})", output.status) } else { detail.trim().to_owned() };
            Some(Err(io::Error::other(message)))
        }
    }
}

/// Transfers the raw directory entry, including dangling links. A recognized
/// WSL link must never fall back to Windows' regular-file copy path.
pub fn transfer_symlink(source: &Path, target: &Path, moving: bool, replace: bool) -> Option<io::Result<LinkTransfer>> {
    let (_, distro, source_path) = unc_location(source.to_str()?)?;
    let executable = match launcher() {
        Some(executable) => executable,
        None => return Some(Err(io::Error::other("WSL is unavailable"))),
    };
    let source = linux_path(source_path);
    let target = target.to_str().and_then(unc_location)
        .filter(|(_, other, _)| distro.eq_ignore_ascii_case(other))
        .map_or_else(String::new, |(_, _, path)| linux_path(path));
    let result = Command::new(executable)
        .args(["--distribution", distro, "--cd", "/", "--exec", "/bin/sh", "-c", TRANSFER_LINK, "mcommander"])
        .args([&source, &target])
        .arg(if moving { "move" } else { "copy" })
        .arg(if replace { "replace" } else { "keep" })
        .creation_flags(CREATE_NO_WINDOW.0)
        .output();
    let output = match result {
        Ok(output) => output,
        Err(error) => return Some(Err(error)),
    };
    match output.status.code() {
        Some(0) => Some(Ok(LinkTransfer::Done)),
        Some(42) => None,
        Some(43) => Some(Ok(LinkTransfer::DestinationExists)),
        _ => {
            let detail = String::from_utf8_lossy(&output.stderr);
            let message = if detail.trim().is_empty() { format!("WSL link transfer failed ({})", output.status) } else { detail.trim().to_owned() };
            Some(Err(io::Error::other(message)))
        }
    }
}

/// Confirms a cross-device rename by comparing the Linux parent directories
/// inside one distro. The Windows UNC share covers multiple Linux mounts.
pub fn different_devices(source: &Path, target: &Path) -> bool {
    let Some((_, distro, source_parent)) = source.parent().and_then(Path::to_str).and_then(unc_location) else { return false };
    let Some((_, other, target_parent)) = target.parent().and_then(Path::to_str).and_then(unc_location) else { return false };
    if !distro.eq_ignore_ascii_case(other) {
        return false;
    }
    let Some(executable) = launcher() else { return false };
    let Ok(output) = Command::new(executable)
        .args(["--distribution", distro, "--cd", "/", "--exec", "/usr/bin/stat", "-Lc", "%d", "--"])
        .args([linux_path(source_parent), linux_path(target_parent)])
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
    else { return false };
    if !output.status.success() {
        return false;
    }
    let Ok(output) = std::str::from_utf8(&output.stdout) else { return false };
    let mut devices = output.split_ascii_whitespace().map(str::parse::<u64>);
    matches!((devices.next(), devices.next(), devices.next()), (Some(Ok(a)), Some(Ok(b)), None) if a != b)
}

fn parse_links(root: &str, output: &[u8]) -> HashMap<String, WslLink> {
    let Some(output) = output.strip_suffix(b"\0") else { return HashMap::new() };
    let mut fields = output.split(|b| *b == 0);
    let mut links = HashMap::new();
    while let (Some(name), Some(record)) = (fields.next(), fields.next()) {
        let Ok(name) = std::str::from_utf8(name) else { continue };
        let Some((&kind, path)) = record.split_first() else { continue };
        let path = std::str::from_utf8(path).ok()
            .and_then(|path| path.strip_prefix('/'))
            .filter(|path| !path.contains(['\\', ':']) && !path.split('/').any(|p| matches!(p, "." | "..")))
            .map(|path| PathBuf::from(format!("{root}\\{}", path.replace('/', "\\"))));
        let link = match (kind, path) {
            (b'd', Some(path)) => WslLink::Directory(path),
            (b'f', Some(path)) => WslLink::File(path),
            _ => WslLink::Unavailable,
        };
        links.insert(name.to_owned(), link);
    }
    links
}

fn unc_location(path: &str) -> Option<(&str, &str, &str)> {
    let (host, share) = unc_parts(path)?;
    if !is_wsl_host(host) || share.is_empty() {
        return None;
    }
    let (distro, path) = share.split_once('\\').unwrap_or((share, ""));
    Some((host, distro, path))
}

fn linux_path(path: &str) -> String {
    format!("/{}", path.replace('\\', "/"))
}

pub(crate) fn directory_args(dir: Option<&Path>) -> Vec<OsString> {
    if let Some(dir) = dir {
        let text = dir.to_string_lossy();
        if let Some((_, distro, path)) = unc_location(&text) {
            vec!["--distribution".into(), distro.into(), "--cd".into(), linux_path(path).into()]
        } else {
            // WSL translates Windows paths using the distribution's mount configuration.
            vec!["--cd".into(), dir.as_os_str().to_owned()]
        }
    } else {
        vec!["--cd".into(), "~".into()]
    }
}

fn command(executable: &Path, dir: Option<&Path>) -> Command {
    let mut command = Command::new(executable);
    command.args(directory_args(dir));
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_records_keep_type_and_unicode_target_inside_the_distro() {
        let links = parse_links(r"\\wsl.localhost\Ubuntu Test", concat!(
            "bin\0d/usr/bin\0",
            "ссылка\0f/home/test/Имя с пробелами.txt\0",
            "broken\0?\0",
            "unsafe\0f/../other-distro/file\0",
        ).as_bytes());

        assert!(matches!(&links["bin"], WslLink::Directory(path) if path == Path::new(r"\\wsl.localhost\Ubuntu Test\usr\bin")));
        assert!(matches!(&links["ссылка"], WslLink::File(path) if path == Path::new(r"\\wsl.localhost\Ubuntu Test\home\test\Имя с пробелами.txt")));
        assert!(matches!(&links["broken"], WslLink::Unavailable));
        assert!(matches!(&links["unsafe"], WslLink::Unavailable));
    }

    #[test]
    fn wsl_keeps_windows_paths_as_single_arguments_and_uses_home_for_virtual_locations() {
        let executable = Path::new("wsl.exe");
        let windows_dir = r"D:\Данные и проекты";
        assert!(command(executable, Some(Path::new(windows_dir))).get_args().eq(["--cd", windows_dir]));
        assert!(command(executable, Some(Path::new(r"D:\"))).get_args().eq(["--cd", r"D:\"]));
        assert!(command(executable, None).get_args().eq(["--cd", "~"]));
    }

    #[test]
    fn wsl_uses_the_distro_and_linux_directory_from_both_unc_aliases() {
        let executable = Path::new("wsl.exe");
        let modern = Path::new(r"\\wsl.localhost\Ubuntu Test\home\Проект");
        assert!(command(executable, Some(modern)).get_args().eq(["--distribution", "Ubuntu Test", "--cd", "/home/Проект"]));
        let legacy = Path::new(r"\\WSL$\Debian\");
        assert!(command(executable, Some(legacy)).get_args().eq(["--distribution", "Debian", "--cd", "/"]));
    }
}
