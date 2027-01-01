use super::*;
use crate::compare_view::{Comparison, READ_LIMIT, grid_tests::labels};
use egui::{Event, FullOutput, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, vec2};
use std::fs;
use std::time::{Duration, Instant};

struct Window {
    ctx: Context,
    view: CompareView,
    paths: [PathBuf; 2],
    _dir: tempfile::TempDir,
}

impl Window {
    fn new(left: &[u8], right: &[u8]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = [dir.path().join("мой файл.txt"), dir.path().join("other.txt")];
        fs::write(&paths[0], left).unwrap();
        fs::write(&paths[1], right).unwrap();
        let ctx = Context::default();
        let view = CompareView::new(&ctx, paths.clone());
        let mut window = Self { ctx, view, paths, _dir: dir };
        window.idle();
        assert!(window.view.status.is_empty());
        window
    }

    fn frame(&mut self, focused: bool, events: Vec<Event>) -> FullOutput {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1080., 660.))),
            focused,
            events,
            ..Default::default()
        };
        let mut frame = self.ctx.run_ui(input, |ui| assert!(!self.view.show(ui, &Palette::dark(), false)));
        frame.textures_delta.clear();
        frame
    }

    fn idle(&mut self) -> FullOutput {
        let start = Instant::now();
        loop {
            self.frame(true, vec![]);
            let watch = &self.view.external;
            if self.view.loading.is_none() && !watch.requested && watch.checking.is_none() && !watch.copying() {
                return self.frame(true, vec![]);
            }
            assert!(start.elapsed().as_secs() < 10);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn return_to_app(&mut self) -> FullOutput {
        self.frame(false, vec![Event::WindowFocused(false)]);
        self.frame(true, vec![Event::WindowFocused(true)]);
        self.idle()
    }

    fn click(&mut self, label: &str) {
        let frame = self.idle();
        let pos = labels(&frame, label).next().unwrap_or_else(|| panic!("Missing {label}"));
        for pressed in [true, false] {
            self.frame(
                true,
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE },
                ],
            );
        }
        self.idle();
    }

    fn comp(&mut self) -> &mut Comparison {
        let Some(Loaded::Standard(view)) = &mut self.view.current else { panic!("Expected standard view") };
        view
    }
}

#[test]
fn return_detects_both_even_with_same_size_and_timestamp_and_does_not_repeat() {
    let mut w = Window::new(b"abc", b"xyz");
    w.return_to_app();
    assert!(!w.view.external.open);
    w.view.paths[0] = "not yet loaded".into();
    for path in &w.paths {
        let modified = path.metadata().unwrap().modified().unwrap();
        fs::write(path, b"123").unwrap();
        File::options().write(true).open(path).unwrap().set_modified(modified).unwrap();
    }
    let frame = w.return_to_app();
    for label in ["Left · Changed on disk", "Right · Changed on disk", "Reload both"] {
        assert_eq!(labels(&frame, label).count(), 1, "{label}");
    }
    w.frame(
        true,
        vec![Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
    );
    assert!(!w.view.external.open);
    assert_eq!(w.comp().files[0].text, "abc");
    w.return_to_app();
    assert!(!w.view.external.open);
    w.click("Review changes");
    w.click("Reload both");
    assert_eq!(w.comp().files.each_ref().map(|d| d.text.as_str()), ["123", "123"]);
    assert_eq!(w.view.paths[0], w.paths[0].to_string_lossy());
    assert!(w.view.external.changes.iter().all(Option::is_none));
}

#[test]
fn conflicting_edits_require_consent_and_can_be_saved_separately() {
    let mut w = Window::new(b"new\ntext", b"\xef\xbb\xbfold\r\ntext");
    w.comp().copy_hunk(1);
    fs::write(&w.paths[1], "theirs").unwrap();
    let occupied = w.paths[1].with_file_name("other(1).txt");
    fs::write(&occupied, "existing").unwrap();
    let frame = w.return_to_app();
    let consent = labels(&frame, "Discard my edits on the right when reloading").next().unwrap();
    let keep = labels(&frame, "Keep editing").next().unwrap();
    assert!((20.0..80.0).contains(&(keep.y - consent.y)));
    w.click("Reload right");
    assert!(w.view.external.open && w.view.dirty());
    w.click("Keep editing");
    assert!(w.comp().save_side(1).is_err());
    w.comp().apply_history(false);
    assert!(!w.view.dirty());
    w.comp().apply_history(true);
    w.click("Review changes");
    w.click("Save a copy");
    assert_eq!(fs::read(w.paths[1].with_file_name("other(2).txt")).unwrap(), b"\xef\xbb\xbfnew\r\ntext");
    assert_eq!(fs::read(&occupied).unwrap(), b"existing");
    assert_eq!(fs::read(&w.paths[1]).unwrap(), b"theirs");
    w.click("Discard my edits on the right when reloading");
    w.click("Reload right");
    assert!(!w.view.dirty());
    assert_eq!(w.comp().files[1].text, "theirs");
}

#[test]
fn reload_keeps_opposite_edits_and_undo_but_never_loses_them_on_error() {
    let mut w = Window::new(b"a", b"b");
    w.comp().copy_hunk(1);
    fs::remove_file(&w.paths[0]).unwrap();
    let frame = w.return_to_app();
    assert_eq!(labels(&frame, "Left · Missing or moved").count(), 1);
    w.click("Reload left");
    assert!(!w.view.status.is_empty() && w.view.dirty());
    fs::write(&w.paths[0], "external").unwrap();
    w.return_to_app();
    w.click("Reload left");
    assert_eq!(w.comp().files.each_ref().map(|d| d.text.as_str()), ["external", "a"]);
    w.comp().apply_history(false);
    assert_eq!(w.comp().files[1].text, "b");
    w.comp().apply_history(true);
    w.comp().save_side(1).unwrap();
    w.return_to_app();
    assert!(!w.view.external.open);
}

#[test]
fn both_edited_conflicts_have_independent_copies_and_reload_failure_keeps_history() {
    let mut w = Window::new(b"left\ncommon\n1", b"right\ncommon\n2");
    w.comp().copy_hunk(0);
    w.comp().copy_hunk(1);
    for path in &w.paths {
        fs::write(path, "external").unwrap();
    }
    let frame = w.return_to_app();
    assert_eq!(labels(&frame, "Save a copy").count(), 2);
    w.click("Save a copy");
    w.click("Save a copy");
    for path in &w.paths {
        assert_eq!(fs::read(path).unwrap(), b"external");
        let name = format!("{}(1).txt", path.file_stem().unwrap().to_string_lossy());
        assert_eq!(fs::read(path.with_file_name(name)).unwrap(), b"right\ncommon\n1");
    }
    w.click("Discard my edits on both sides when reloading");
    fs::remove_file(&w.paths[1]).unwrap();
    w.click("Reload both");
    assert!(!w.view.status.is_empty());
    assert!(w.comp().files.iter().all(Document::changed));
    w.comp().apply_history(false);
    assert_eq!(w.comp().files[1].text, "right\ncommon\n2");
    assert_eq!(w.comp().files[0].text, "right\ncommon\n1");
}

#[test]
fn replacement_during_reload_never_rebases_unsaved_edits_on_a_new_original() {
    let mut w = Window::new(b"left", b"right");
    w.comp().copy_hunk(1);
    fs::write(&w.paths[0], "external").unwrap();
    w.return_to_app();
    fs::write(&w.paths[1], "later").unwrap();
    w.click("Reload left");
    assert!(w.view.external.open && w.view.dirty());
    assert_eq!(w.comp().files[1].text, "left");
    assert!(w.comp().save_side(1).is_err());
    assert_eq!(fs::read(&w.paths[1]).unwrap(), b"later");
}

#[test]
fn copy_failure_keeps_the_buffer_and_retry_is_safe() {
    let mut w = Window::new(b"left", b"right");
    let dir = w.paths[0].parent().unwrap().join("sub");
    fs::create_dir(&dir).unwrap();
    let source = dir.join("test.txt");
    fs::write(&source, "left").unwrap();
    w.comp().files[0] = Document::open(source.clone()).unwrap();
    w.comp().copy_hunk(0);
    fs::rename(&dir, dir.with_file_name("moved")).unwrap();
    w.return_to_app();
    w.click("Save a copy");
    assert!(matches!(w.view.external.copies[0], Some(Err(_))));
    assert!(w.view.external.open && w.view.dirty());
    fs::create_dir(&dir).unwrap();
    w.click("Save a copy");
    assert_eq!(fs::read(dir.join("test(1).txt")).unwrap(), b"right");
    assert!(!source.exists());
    assert_eq!(fs::read(dir.with_file_name("moved").join("test.txt")).unwrap(), b"left");
}

#[test]
fn swapped_read_only_binary_comparison_tracks_the_displayed_side_and_enter_keeps_it_open() {
    let mut w = Window::new(&[0, 1, 2], &[0, 1, 3]);
    w.view.read_only = true;
    w.comp().swap();
    w.view.paths.swap(0, 1);
    fs::write(&w.paths[0], [0, 1, 4]).unwrap();
    let frame = w.return_to_app();
    assert_eq!(labels(&frame, "Right · Changed on disk").count(), 1);
    assert_eq!(labels(&frame, "Save a copy").count(), 0);
    w.frame(
        true,
        vec![Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
    );
    assert!(!w.view.external.open);
    assert_eq!(w.comp().files[1].original.as_slice(), &[0, 1, 2]);
    w.click("Review changes");
    w.click("Reload right");
    assert_eq!(w.comp().files[1].original.as_slice(), &[0, 1, 4]);
    assert!(w.view.read_only);
}

#[test]
fn large_hex_detects_replacement_and_page_copy_keeps_the_entire_original() {
    let bytes = vec![b'a'; READ_LIMIT as usize + 1];
    let mut w = Window::new(&bytes, b"b");
    assert!(matches!(w.view.current, Some(Loaded::Large(_))));
    fs::rename(&w.paths[1], w.paths[1].with_extension("old")).unwrap();
    fs::write(&w.paths[1], "c").unwrap();
    w.return_to_app();
    w.click("Reload right");
    w.click("Compare text at this offset");
    let doc = &mut w.comp().files[0];
    doc.text.replace_range(..1, "X");
    fs::rename(&w.paths[0], w.paths[0].with_extension("old")).unwrap();
    fs::write(&w.paths[0], "replacement").unwrap();
    w.return_to_app();
    w.click("Save a copy");
    let copy = fs::read(w.paths[0].with_file_name("мой файл(1).txt")).unwrap();
    assert_eq!(copy[0], b'X');
    assert_eq!(copy[1..], bytes[1..]);
    assert_eq!(fs::read(&w.paths[0]).unwrap(), b"replacement");
}
