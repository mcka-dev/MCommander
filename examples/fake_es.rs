//! A stand-in for Everything's `es.exe`, used by the tests in `src/search.rs`
//! and for trying Find Files by hand on a machine without Everything: copy
//! `target/debug/examples/fake_es.exe` to a folder as `es.exe` and put that
//! folder in PATH.
//!
//! It follows es.exe 1.1.0.38 as read from its source code: an unknown switch
//! gives exit code 6, the output uses the console's code page unless told
//! otherwise, and `-s*` takes the rest of the command line unparsed. It checks
//! how MCommander talks to a process, not what the real es.exe accepts.
//!
//! Instead of searching, it reacts to the search text:
//!
//! | Text | What happens |
//! |---|---|
//! | `unicode` | prints names outside ASCII |
//! | `echo:<text>` | prints the text as it arrived |
//! | `list:<a>;<b>` | prints the given paths |
//! | `exit:<n>` | exits with code n |
//! | `notrunning` | exit code 8, as if Everything were not running |
//! | `alpha-only` | exit code 8 unless `-instance 1.5a` was given |
//! | `partial` | prints one path, then exits with code 7 |
//! | `hang` | prints nothing for a minute |
//! | anything else | prints a few matches built from the text |

use std::io::Write;

unsafe extern "system" {
    fn GetCommandLineW() -> *const u16;
}

fn command_line() -> String {
    // SAFETY: GetCommandLineW returns a NUL-terminated string valid for the
    // life of the process.
    unsafe {
        let start = GetCommandLineW();
        let mut len = 0;
        while *start.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(start, len))
    }
}

/// Cuts one argument off the front. Quotes group but, as in es.exe, a
/// backslash is no escape.
fn next_arg(line: &str) -> Option<(String, &str)> {
    let line = line.trim_start();
    if line.is_empty() {
        return None;
    }
    let mut in_quote = false;
    for (i, c) in line.char_indices() {
        match c {
            '"' => in_quote = !in_quote,
            c if c.is_whitespace() && !in_quote => return Some((line[..i].replace('"', ""), &line[i..])),
            _ => {}
        }
    }
    Some((line.replace('"', ""), ""))
}

fn main() {
    let line = command_line();
    let (_program, mut rest) = next_arg(&line).unwrap();
    let mut utf8 = false;
    let mut instance = None;
    let mut search = String::new();
    while let Some((arg, tail)) = next_arg(rest) {
        rest = tail;
        match arg.as_str() {
            "-txt" | "-no-header" | "-no-double-quote" | "/a-d" => {}
            "-cp" | "-n" | "-path" | "-parent" | "-instance" => {
                let Some((value, tail)) = next_arg(rest) else { std::process::exit(4) };
                rest = tail;
                match arg.as_str() {
                    "-cp" => utf8 = value == "65001",
                    "-instance" => instance = Some(value),
                    _ => {}
                }
            }
            "-s*" => {
                search = rest.trim_start().to_string();
                break;
            }
            other if other.starts_with('-') => std::process::exit(6),
            other => search.push_str(other),
        }
    }

    if search == "notrunning" {
        std::process::exit(8);
    }
    let mut lines: Vec<String> = Vec::new();
    if search == "unicode" {
        lines = ["åäö fil.txt", "Привет.txt", "日本語😀.txt"].iter().map(|n| format!("C:\\fake\\{n}")).collect();
    } else if search == "alpha-only" {
        if instance.as_deref() != Some("1.5a") {
            std::process::exit(8);
        }
        lines.push(r"C:\fake\from 1.5a.txt".to_string());
    } else if search == "show-instance" {
        lines.push(instance.unwrap_or_default());
    } else if search == "hang" {
        std::thread::sleep(std::time::Duration::from_secs(60));
    } else if search.starts_with("echo:") {
        lines.push(search.clone());
    } else if let Some(paths) = search.strip_prefix("list:") {
        lines = paths.split(';').map(String::from).collect();
    } else if search != "partial" && !search.starts_with("exit:") {
        lines = (1..=5).map(|i| format!("C:\\fake\\{search} {i}.txt")).collect();
    } else if search == "partial" {
        lines.push(r"C:\fake\before the failure.txt".to_string());
    }

    let mut out = std::io::stdout().lock();
    for line in lines {
        // Without -cp 65001 anything outside ASCII is damaged, as with a real
        // conversion to an OEM code page.
        let text: String = if utf8 { line } else { line.chars().map(|c| if c.is_ascii() { c } else { '?' }).collect() };
        write!(out, "{text}\r\n").unwrap();
    }
    out.flush().unwrap();

    if search == "partial" {
        std::process::exit(7);
    }
    if let Some(code) = search.strip_prefix("exit:") {
        std::process::exit(code.parse().unwrap_or(1));
    }
}
