use super::*;
use std::fs;
use std::time::Instant;

#[test]
fn panels_choose_marked_files_before_cursor_and_fall_back_to_a_matching_name() {
    use crate::{
        config::ViewMode,
        panel::Tab,
        vfs::{FileEntry, Location},
    };
    let panel = |root: &str, names: &[&str]| {
        let mut tab = Tab::new(Location::Fs(root.into()), Default::default(), ViewMode::Full);
        tab.entries = names
            .iter()
            .map(|name| FileEntry {
                name: name.to_string(),
                is_dir: false,
                is_parent: false,
                ..FileEntry::parent_entry(None, 0)
            })
            .collect();
        tab
    };
    let mut a = panel("a", &["first", "file", "third", "fourth"]);
    let mut b = panel("b", &["cursor", "FILE", "marked", "first"]);
    let paths = |a: &Tab, b: &Tab| panel_files(a, b).unwrap().map(|p| p.to_string_lossy().into_owned());
    assert_eq!(paths(&a, &b), [r"a\first", r"b\first"]);
    a.entries.set_selected(1, true);
    assert_eq!(paths(&a, &b), [r"a\file", r"b\FILE"]);
    b.entries.set_selected(2, true);
    assert_eq!(paths(&a, &b), [r"a\file", r"b\marked"]);
    a.entries.set_selected(2, true);
    a.entries.set_selected(3, true);
    assert_eq!(paths(&a, &b), [r"a\file", r"a\third"]);
}

#[test]
fn ctrl_s_can_cancel_or_save_without_closing_the_comparison() {
    let dir = tempfile::tempdir().unwrap();
    let paths = [dir.path().join("left"), dir.path().join("right")];
    fs::write(&paths[0], "one").unwrap();
    fs::write(&paths[1], "two").unwrap();
    let ctx = Context::default();
    let mut view = CompareView::new(&ctx, paths.clone());
    finish_loading(&ctx, &mut view);
    let frame = |view: &mut CompareView, events| {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1080., 560.))),
            events,
            ..Default::default()
        };
        ctx.run_ui(input, |ui| assert!(!view.show(ui, &Palette::dark(), false))).textures_delta.clear();
    };
    frame(&mut view, vec![]);
    frame(&mut view, vec![]);
    frame(&mut view, press(Key::F6, Modifiers::NONE));
    assert!(matches!(&view.current, Some(Loaded::Standard(comp)) if comp.editing));
    frame(&mut view, press(Key::ArrowRight, Modifiers::ALT));
    for key in [Key::Escape, Key::Enter] {
        assert!(view.dirty(), "unsaved before {key:?}");
        frame(&mut view, press(Key::S, Modifiers::CTRL));
        assert!(view.confirm == Some(Pending::Save), "save confirmation before {key:?}");
        frame(&mut view, vec![]);
        frame(&mut view, press(key, Modifiers::NONE));
        assert!(view.confirm.is_none());
        assert_eq!(view.dirty(), key == Key::Escape);
        assert_eq!(fs::read_to_string(&paths[1]).unwrap(), if key == Key::Escape { "two" } else { "one" });
        frame(&mut view, vec![]);
    }
}

#[test]
#[ignore = "timing probe, run on an idle machine"]
fn compare_frame_cost() {
    fn sample(label: &str, count: usize, mut run: impl FnMut()) {
        run();
        let mut elapsed = Vec::new();
        for _ in 0..count {
            let start = Instant::now();
            run();
            elapsed.push(start.elapsed());
        }
        elapsed.sort();
        println!("{label} n={count} median={:?} max={:?}", elapsed[count / 2], elapsed[count - 1]);
    }
    let ctx = Context::default();
    let mut comp = comparison([&"0123456789abcdef".repeat(65536), &"0123456789ABCDEf".repeat(65536)]);
    comp.binary = true;
    comp.rebuild();
    draw(&ctx, &mut comp, press(Key::F3, Modifiers::NONE), false);
    draw(&ctx, &mut comp, vec![Event::Text("FF".to_string())], false);
    sample("HEX search 2 x 1 MiB", 5, || {
        comp.grid.find.invalidate();
        draw(&ctx, &mut comp, vec![], false);
        assert_eq!(comp.grid.find.count(), 0);
    });
    let text = "0123456789abcdef\n".repeat(5000);
    let mut editor = comparison([&text, &text]);
    editor.editing = true;
    sample("F6 5000 lines steady frame", 25, || {
        draw(&ctx, &mut editor, vec![], false);
    });
}

#[test]
fn utf8_signature_does_not_allow_lossy_fallback() {
    let doc = Document::from_bytes("bad".into(), b"\xef\xbb\xbftext\xff".to_vec(), None).unwrap();
    assert!(doc.encoding.is_none());
}

#[test]
fn page_charset_is_stable_even_when_later_bytes_look_like_utf8() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("latin.txt");
    let mut bytes = vec![0xe9; 65536];
    bytes.extend_from_slice(b"\xc3\xa9-");
    fs::write(&path, &bytes).unwrap();
    let mut comp = large::text_comparison([path.clone(), path.clone()], 1).unwrap();
    comp.files[0].text.push('!');
    comp.save_side(0).unwrap();
    bytes.push(b'!');
    assert_eq!(&fs::read(path).unwrap()[65536..], &bytes[65536..]);
}

#[test]
fn utf16_surrogate_pair_split_at_first_boundary_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("unicode.txt");
    let mut text = "a".repeat(32766);
    text.push_str("🙂next");
    let mut bytes = vec![0xff, 0xfe];
    bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
    fs::write(&path, &bytes).unwrap();
    let mut comp = large::text_comparison([path.clone(), path.clone()], 1).unwrap();
    assert_eq!(comp.files[0].text, "next");
    comp.files[0].text.push('!');
    comp.save_side(0).unwrap();
    bytes.extend_from_slice(&[33, 0]);
    assert!(fs::read(path).unwrap() == bytes);
}

#[test]
fn narrow_panes_reveal_the_actual_change_at_both_ends() {
    let ctx = Context::default();
    for binary in [true, false] {
        let pair = if binary {
            ["123456789012345AabcdefghijklmnopX", "123456789012345BabcdefghijklmnopY"]
        } else {
            [
                "a long common prefix followed by an edit A\nsame\nX",
                "a long common prefix followed by an edit B\nsame\nY",
            ]
        };
        let mut comp = comparison(pair);
        comp.binary = binary;
        comp.rebuild();
        let frame = |comp: &mut Comparison| {
            let input =
                RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(580., 530.))), ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                comp.draw(ui, &Palette::dark(), &mut String::new(), false);
            });
            out.textures_delta.clear();
            out
        };
        frame(&mut comp);
        for (step, text, col) in [
            (
                0,
                if binary {
                    "31 32 33 34 35 36 37 38 39 30 31 32 33 34 35 41"
                } else {
                    pair[0].lines().next().unwrap()
                },
                if binary { 45 } else { 40 },
            ),
            (1, if binary { "58" } else { "X" }, 0),
        ] {
            comp.jump(step);
            let out = frame(&mut comp);
            let (bounds, clip) = out
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    Shape::Text(t) if t.galley.text() == text => {
                        let glyphs = &t.galley.rows[0].glyphs;
                        let x = t.pos.x + glyphs[col].pos.x;
                        Some((x..=t.pos.x + t.galley.size().x, s.clip_rect))
                    }
                    _ => None,
                })
                .expect("visible row");
            assert!(*bounds.start() >= clip.left() - 1. && *bounds.end() <= clip.right() + 1., "{bounds:?} {clip:?}");
        }
    }
}

#[test]
fn large_hex_reports_exact_byte_not_line_start() {
    let dir = tempfile::tempdir().unwrap();
    let paths = [dir.path().join("left"), dir.path().join("right")];
    let mut bytes = vec![0; READ_LIMIT as usize + 64];
    fs::write(&paths[0], &bytes).unwrap();
    bytes[0x100d] = 1;
    fs::write(&paths[1], &bytes).unwrap();
    let ctx = Context::default();
    let mut view = CompareView::new(&ctx, paths);
    finish_loading(&ctx, &mut view);
    let start = Instant::now();
    loop {
        let frame = comparison_frame(&ctx, &mut view, vec![]);
        if labels(&frame, "Scanning for the next difference…").count() == 0 {
            assert_eq!(labels(&frame, "Difference at byte offset 0x100D").count(), 1);
            break;
        }
        assert!(start.elapsed().as_secs() < 5);
    }
}
