//! Native x64 samples prepared by scripts/prepare-tc-plugins.ps1 -Build.
use super::{Kind, Plugin, content, filesystem, lister};
use std::path::Path;

fn sample(name: &str, kind: Kind) -> Plugin {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/tc-plugins")
        .join(name);
    assert!(path.is_file(), "Run scripts/prepare-tc-plugins.ps1 -Build first");
    let plugin = Plugin::from_path(path, true).unwrap();
    assert_eq!(plugin.kind, kind);
    plugin
}

#[test]
#[ignore = "requires official x64 samples"]
fn wfx_drives_lists_unicode_files_and_provides_a_directory_icon() {
    use crate::vfs::ListOptions;
    use std::sync::Arc;
    let plugin = sample("fsplugin.wfx64", Kind::FileSystem);
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("папка 한글");
    std::fs::create_dir(&folder).unwrap();
    let name = "тест Ⅳ.txt";
    std::fs::write(folder.join(name), b"12345").unwrap();
    let roots = filesystem::network_roots(std::slice::from_ref(&plugin), &Default::default());
    assert_eq!(roots[0].name, "MC Test Drives");
    let runtime = filesystem::Runtime::default();
    let list = |dir: String| {
        crate::panel::read_wfx(
            &runtime,
            plugin.clone(),
            temp.path().join("host.ini"),
            Arc::new(drop),
            dir,
            Arc::default(),
            ListOptions {
                show_hidden: true,
                show_system: true,
                show_parent_in_root: false,
            },
            None,
        )
        .unwrap_or_else(|e| panic!("{}", e.message))
        .0
    };
    let drives = list("\\".into());
    let drive = drives
        .iter()
        .find(|row| row.name == &folder.to_str().unwrap()[..2])
        .unwrap();
    assert!(drive.is_dir && drive.modified.is_none());
    let ctx = egui::Context::default();
    let icon = || runtime.icon(&plugin.path, "\\", drive, &ctx);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while icon().is_none() {
        assert!(std::time::Instant::now() < deadline, "Missing Drives icon");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(icon(), icon());
    let files = list(format!("\\{}\\", folder.display()));
    let file = files.iter().find(|row| row.name == name).unwrap();
    assert!(!file.is_dir && file.size == 5);
    assert!(runtime.connection(&plugin.path, "\\", None).is_none());
}

#[test]
#[ignore = "requires official x64 samples"]
fn wdx_filesys_reads_unicode_name_and_file_size() {
    let plugin = sample("filesys.wdx64", Kind::Content);
    let reader = content::Reader::open(&plugin).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let name = "данные 한글 Ⅳ.txt";
    let path = dir.path().join(name);
    std::fs::write(&path, b"example").unwrap();
    let read = |field: &str| {
        let reference = content::Reference {
            plugin: "filesys".into(),
            field: field.into(),
            unit: None,
        };
        reader
            .get(&path, &reference, &Default::default())
            .unwrap()
            .unwrap()
    };
    assert_eq!(read("name"), content::Value::Text(name.into()));
    assert_eq!(read("size"), content::Value::Number(7));
    let size = content::Reference::parse("[=filesys.size]").unwrap();
    let virtual_path = std::path::Path::new(r"X:\nested.zip\данные.txt");
    let value = reader
        .substitute(virtual_path, &size, 12345, None, 32, true)
        .unwrap();
    if reader
        .fields
        .iter()
        .any(|f| f.name.eq_ignore_ascii_case("size") && f.flags & 14 != 0)
    {
        assert_eq!(value.unwrap().to_string(), "12345");
        assert!(matches!(
            reader
                .substitute(virtual_path, &size, 12345, None, 32, false)
                .unwrap(),
            Some(content::Value::Float(12345.0) | content::Value::Number(12345))
        ));
    }
    let methods = content::Method::choices(&plugin).unwrap();
    let other = dir.path().join("other.txt");
    std::fs::write(&other, b"example").unwrap();
    for method in methods {
        assert_eq!(
            method.compare(&path, &other, &Default::default()).unwrap(),
            Some(true)
        );
    }
}

#[test]
#[ignore = "requires official x64 samples"]
fn wlx_listplug_renders_line_numbers_and_releases_the_window() {
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowTextW, IsWindow};
    use windows::core::PCWSTR;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("пример 한글.cpp");
    let bytes = b"int main() {\r\nreturn 0;\r\n}\r\n";
    std::fs::write(&path, bytes).unwrap();
    let parent = lister::tests::Parent::new();
    let mut view = lister::View::default();
    view.configure(
        &[sample("listplug.wlx64", Kind::Lister)],
        &dir.path().join("host.ini"),
    );
    let area = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640.0, 320.0));
    let doc = lister::Document {
        path: &path,
        bytes,
        size: bytes.len() as u64,
    };
    assert!(view.update(parent.0, area, None, &egui::Context::default(), doc, true, false));
    let host = parent.container();
    let child = unsafe { FindWindowExW(Some(host), None, PCWSTR::null(), PCWSTR::null()) }.unwrap();
    let mut buffer = [0; 256];
    let len = unsafe { GetWindowTextW(child, &mut buffer) };
    let text = String::from_utf16_lossy(&buffer[..len as usize]);
    assert!(
        text.contains("1: int main()") && text.contains("2: return 0;"),
        "{text:?}"
    );
    view.clear();
    assert!(!unsafe { IsWindow(Some(host)).as_bool() });
}

#[test]
#[ignore = "requires official x64 samples"]
fn wcx_diskdir_exports_the_packer_interface_and_capabilities() {
    let plugin = sample("diskdir.wcx64", Kind::Packer);
    let module = plugin.load().unwrap();
    type Caps = unsafe extern "system" fn() -> i32;
    let caps = unsafe { std::mem::transmute::<_, Caps>(module.symbol(b"GetPackerCaps\0").unwrap()) };
    // DiskDir is an ANSI packer. Check its ABI only, without invoking file operations.
    assert_eq!(unsafe { caps() } & 5, 5);
}

// Only the isolated SDK audit adds a probe to each fixture export. No changes to the host DLL loader.
const TRACE_DIR: &str = "MCOMMANDER_TC_TEST_CALLS";

pub(super) fn trace_fixture(source: std::path::PathBuf, dir: &Path) -> std::path::PathBuf {
    if std::env::var_os(TRACE_DIR).is_none() {
        return source;
    }
    let code = std::fs::read_to_string(source).unwrap();
    let exports = regex::Regex::new(r#"pub (?:unsafe )?extern "system" fn (\w+)\([^{};]*\{"#).unwrap();
    let traced = exports.replace_all(
        &code,
        r#"$0
        let _ = std::fs::File::create_new(std::path::Path::new(env!("MCOMMANDER_TC_TEST_CALLS")).join("$1"));
"#,
    );
    let path = dir.join("traced.rs");
    std::fs::write(&path, traced.as_bytes()).unwrap();
    path
}

/// Check export names against the installed SDK and actual calls from host scenarios.
#[test]
#[ignore = "requires the extracted official plugin SDKs"]
fn unicode_sdk_host_calls_all_documented_entry_points() {
    use std::{collections::BTreeSet, ffi::CString};
    let dir = tempfile::tempdir().unwrap();
    let dll = super::tests::build_fixture_with(dir.path(), &["--cfg", "extended"]);
    let module = Plugin::new(dll, Kind::FileSystem, true).load().unwrap();
    let calls = dir.path().join("calls");
    std::fs::create_dir(&calls).unwrap();
    let run = std::process::Command::new(std::env::current_exe().unwrap())
        .env(TRACE_DIR, &calls)
        .args([
            "--test-threads=1",
            "--skip",
            "plugins::official_tests",
            "plugins::",
            "wfx_",
            "wdx_",
            "wcx_",
            "wlx_",
        ])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let mut missing = Vec::new();
    let html = regex::Regex::new("<[^>]+>").unwrap();
    let sdk = |topic: &str| {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("docs/totalcmd-plugins")
            .join(topic);
        let bytes = std::fs::read(path).expect("Run scripts/prepare-tc-plugins.ps1 first");
        html.replace_all(&String::from_utf8_lossy(&bytes), "")
            .replace("&nbsp;", " ")
    };
    let prototypes = regex::Regex::new(r"\b((?:Fs|List|Content)[A-Za-z]+)\s*\(").unwrap();
    for (topic, count) in [
        ("listplugin/listplug.h.htm", 11),
        ("fsplugin/fsplugin.h.htm", 31),
        ("contentplugin/contplug.h.htm", 14),
        ("pkplugin/table_of_contents.htm", 17),
    ] {
        let doc = sdk(topic);
        let names: BTreeSet<_> = if topic.starts_with("pkplugin/") {
            // The WCX C header describes records and callbacks only. ReadHeaderExW supersedes ReadHeader.
            let unicode = sdk("pkplugin/unicode_support.htm");
            let body = doc
                .split_once("a) mandatory:")
                .unwrap()
                .1
                .split_once("4.")
                .unwrap()
                .0;
            body.lines()
                .map(str::trim)
                .filter(|s| s.starts_with(|c: char| c.is_ascii_uppercase()) && *s != "ReadHeader")
                .map(|s| {
                    if s == "PkSetCryptCallback"
                        || unicode
                            .lines()
                            .any(|line| line.trim().strip_suffix('W') == Some(s))
                    {
                        format!("{s}W")
                    } else {
                        s.to_owned()
                    }
                })
                .collect()
        } else {
            let entries: BTreeSet<_> = prototypes
                .captures_iter(&doc)
                .map(|cap| cap[1].to_owned())
                .collect();
            entries
                .iter()
                .filter(|s| !entries.contains(&format!("{s}W")))
                .cloned()
                .collect()
        };
        assert_eq!(names.len(), count, "{topic}: {names:?}");
        for name in names {
            let symbol = CString::new(name.as_str()).unwrap();
            let export = module.symbol(symbol.as_bytes_with_nul());
            assert!(export.is_some(), "{topic}: missing {name}");
            if !calls.join(&name).is_file() {
                missing.push(name);
            }
        }
    }
    assert!(
        missing.is_empty(),
        "SDK exports not exercised by host tests: {missing:?}"
    );
}
