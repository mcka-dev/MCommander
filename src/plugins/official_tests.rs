//! Native x64 samples prepared by scripts/prepare-tc-plugins.ps1 -Build.
use super::{Kind, Plugin, content, filesystem, lister};
use std::path::Path;

fn sample(name: &str, kind: Kind) -> Plugin {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/tc-plugins")
        .join(name);
    assert!(
        path.is_file(),
        "Run scripts/prepare-tc-plugins.ps1 -Build first"
    );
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
    assert!(view.update(
        parent.0,
        area,
        None,
        &egui::Context::default(),
        doc,
        true,
        false
    ));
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
    let caps =
        unsafe { std::mem::transmute::<_, Caps>(module.symbol(b"GetPackerCaps\0").unwrap()) };
    // DiskDir is an ANSI packer. Check its ABI only, without invoking file operations.
    assert_eq!(unsafe { caps() } & 5, 5);
}
