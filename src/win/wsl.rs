use crate::vfs::{is_wsl_host, unc_parts};
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use windows::Win32::Foundation::MAX_PATH;
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::CREATE_NEW_CONSOLE;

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

fn command(executable: &Path, dir: Option<&Path>) -> Command {
    let mut command = Command::new(executable);
    if let Some(dir) = dir {
        let text = dir.to_string_lossy();
        if let Some((host, share)) = unc_parts(&text)
            && is_wsl_host(host) && !share.is_empty()
        {
            let (distro, path) = share.split_once('\\').unwrap_or((share, ""));
            command.args(["--distribution", distro, "--cd"]).arg(format!("/{}", path.replace('\\', "/")));
        } else {
            // WSL translates Windows paths using the distribution's mount configuration.
            command.arg("--cd").arg(dir);
        }
    } else {
        command.args(["--cd", "~"]);
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;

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
