use super::*;
use egui::{Context, Event, FullOutput, PointerButton, Pos2, RawInput, Rect, Shape, vec2};
use egui::{Key, Modifiers};

const EXAMPLE: [&str; 2] = ["1\n3\n4\n5\n6", "2\n4\n6\n8"];

fn press(key: Key, modifiers: Modifiers) -> Vec<Event> {
    vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]
}

#[test]
fn find_both_panes_wraps_reverses_and_respects_filters() {
    let ctx = Context::default();
    let mut comp = comparison(["мир\nмирный", "МИР\nмир"]);
    draw(&ctx, &mut comp, press(Key::F3, Modifiers::NONE), false);
    assert!(comp.grid.find.open);
    draw(&ctx, &mut comp, vec![Event::Text("мир".into())], false);
    assert_eq!(comp.grid.find.count(), 4);
    draw(&ctx, &mut comp, press(Key::F3, Modifiers::NONE), false);
    assert_eq!(comp.grid.find.current, 1);
    draw(&ctx, &mut comp, press(Key::F3, Modifiers::CTRL), false);
    assert_eq!(comp.grid.find.current, 0);
    draw(&ctx, &mut comp, press(Key::F3, Modifiers::NONE), false);
    assert_eq!(comp.grid.find.current, 3);
    click(&ctx, &mut comp, "ab", 0);
    assert_eq!(comp.grid.find.count(), 3);
    click(&ctx, &mut comp, "Aa", 0);
    assert_eq!(comp.grid.find.count(), 2);
    draw(&ctx, &mut comp, press(Key::Escape, Modifiers::NONE), false);
    assert!(!comp.grid.find.open);
    draw(&ctx, &mut comp, press(Key::F3, Modifiers::SHIFT), false);
    assert!(comp.grid.find.open);
    assert_eq!(comp.grid.find.current, 0);
}

#[test]
fn regex_errors_and_hidden_rows_do_not_leave_stale_matches() {
    let ctx = Context::default();
    let mut comp = comparison(EXAMPLE);
    draw(&ctx, &mut comp, press(Key::F, Modifiers::CTRL), false);
    draw(&ctx, &mut comp, vec![Event::Text("[46]".into())], false);
    click(&ctx, &mut comp, ".*", 0);
    assert_eq!(comp.grid.find.count(), 4);
    comp.show_changed = true;
    comp.rebuild();
    draw(&ctx, &mut comp, vec![], false);
    assert_eq!(comp.grid.find.count(), 0);
    draw(&ctx, &mut comp, press(Key::F7, Modifiers::NONE), false);
    let frame = draw(&ctx, &mut comp, vec![Event::Text("[".into())], false);
    assert_eq!(labels(&frame, "Invalid pattern").count(), 1);
    assert_eq!(comp.grid.find.count(), 0);
}

#[test]
fn wheel_on_divider_moves_exactly_one_block_and_panes_scroll_normally() {
    let ctx = Context::default();
    let mut comp = comparison(EXAMPLE);
    let frame = draw(&ctx, &mut comp, vec![], false);
    let divider = labels(&frame, "»").next().unwrap();
    let wheel = |pos, delta| {
        vec![
            Event::PointerMoved(pos),
            Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: vec2(0., delta),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: Modifiers::NONE,
            },
        ]
    };
    draw(&ctx, &mut comp, wheel(divider, -1.), false);
    assert_eq!(comp.current, 1);
    assert_eq!(comp.scroll_to, Some(3));
    for offset in [-200., 200.] {
        draw(&ctx, &mut comp, wheel(divider + vec2(offset, 0.), -1.), false);
        assert_eq!(comp.current, 1);
        assert_eq!(comp.scroll_to, None);
    }
    draw(&ctx, &mut comp, wheel(divider, 1.), false);
    assert_eq!(comp.current, 0);
    draw(&ctx, &mut comp, wheel(divider, 1.), false);
    assert_eq!(comp.current, 0);

    let tail = (0..100).map(|i| format!("row {i}\n")).collect::<String>();
    let mut comp = comparison([&format!("first\n{tail}last"), &format!("other\n{tail}end")]);
    let start = draw(&ctx, &mut comp, vec![], false);
    let first = labels(&start, "row 4").next().unwrap();
    draw(&ctx, &mut comp, wheel(first, -1.), false);
    let moved = draw(&ctx, &mut comp, vec![], false);
    assert!(labels(&moved, "row 4").next().unwrap().y < first.y);
    assert_eq!(comp.current, 0);
    draw(&ctx, &mut comp, wheel(divider, -1.), false);
    let jumped = draw(&ctx, &mut comp, vec![], false);
    assert_eq!(comp.current, 1);
    assert_eq!(labels(&jumped, "last").count(), 1);
}

fn comparison(text: [&str; 2]) -> Comparison {
    let files = std::array::from_fn(|i| {
        Document::from_bytes(format!("{i}.txt").into(), text[i].as_bytes().to_vec(), None).unwrap()
    });
    Comparison::from_files(files, false).unwrap()
}

#[test]
fn confirmation_keeps_diff_visible_and_escape_cancels_without_losing_edits() {
    let ctx = Context::default();
    let mut comp = comparison(EXAMPLE);
    comp.copy_hunk(1);
    let mut view = CompareView {
        external: Default::default(),
        paths: ["0.txt".into(), "1.txt".into()],
        current: Some(Loaded::Standard(comp)),
        loading: None,
        status: String::new(),
        confirm: None,
        read_only: false,
        text_page: None,
    };
    let frame = |view: &mut CompareView, events| {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1080., 600.))),
            events,
            ..Default::default()
        };
        let mut closed = false;
        let mut out = ctx.run_ui(input, |_| closed = view.show(&ctx, &Palette::dark()));
        out.textures_delta.clear();
        assert!(!closed);
        out
    };
    frame(&mut view, vec![]);
    frame(&mut view, press(Key::F3, Modifiers::NONE));
    frame(&mut view, press(Key::Escape, Modifiers::NONE));
    assert!(view.confirm.is_none());
    frame(&mut view, press(Key::Escape, Modifiers::NONE));
    assert!(view.confirm == Some(Pending::Close));
    frame(&mut view, vec![]);
    let out = frame(&mut view, press(Key::Z, Modifiers::CTRL));
    assert_eq!(labels(&out, "Save changes?").count(), 1);
    assert_eq!(labels(&out, "* 1.txt").count(), 1);
    assert_eq!(labels(&out, "»").count(), 2);
    assert!(view.dirty());
    frame(&mut view, press(Key::Escape, Modifiers::NONE));
    assert!(view.confirm.is_none());
    assert!(view.dirty());
    assert!(!view.close_requested(true));
    assert!(view.confirm == Some(Pending::Exit));
}

fn draw(ctx: &Context, comp: &mut Comparison, events: Vec<Event>, read_only: bool) -> FullOutput {
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1080., 520.))),
        events,
        ..Default::default()
    };
    let mut output = ctx.run_ui(input, |ui| {
        let pal = if ui.visuals().dark_mode { Palette::dark() } else { Palette::light() };
        comp.draw(ui, &pal, &mut String::new(), read_only);
    });
    output.textures_delta.clear();
    output
}

pub(super) fn labels<'a>(frame: &'a FullOutput, label: &'a str) -> impl Iterator<Item = Pos2> + 'a {
    frame.shapes.iter().filter_map(move |s| match &s.shape {
        Shape::Text(t) if t.galley.text() == label => Some(t.pos + t.galley.size() * 0.5),
        _ => None,
    })
}

fn click(ctx: &Context, comp: &mut Comparison, label: &str, index: usize) -> FullOutput {
    let frame = draw(ctx, comp, vec![], false);
    let pos = labels(&frame, label).nth(index).unwrap_or_else(|| panic!("Missing {label} {index}"));
    pointer(ctx, comp, PointerButton::Primary, pos, pos)
}

fn pointer(ctx: &Context, comp: &mut Comparison, button: PointerButton, start: Pos2, end: Pos2) -> FullOutput {
    let events = |pos, pressed| {
        vec![Event::PointerMoved(pos), Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE }]
    };
    draw(ctx, comp, events(start, true), false);
    draw(ctx, comp, vec![Event::PointerMoved(end)], false);
    draw(ctx, comp, events(end, false), false)
}

#[test]
fn aligned_gaps_stay_out_of_both_editors() {
    let mut comp = comparison(EXAMPLE);
    assert_eq!(comp.hunks.len(), 3);
    assert_eq!(
        comp.rows.iter().map(|r| r.index).collect::<Vec<_>>(),
        [[Some(0), Some(0)], [Some(1), None], [Some(2), Some(1)], [Some(3), None], [Some(4), Some(2)], [None, Some(3)],]
    );
    comp.jump(1);
    assert_eq!(comp.scroll_to, Some(3));
    comp.jump(-1);
    for visuals in [egui::Visuals::dark(), egui::Visuals::light()] {
        let ctx = Context::default();
        ctx.set_visuals(visuals);
        comp.editing = false;
        let frame = draw(&ctx, &mut comp, vec![], false);
        assert_eq!(labels(&frame, "»").count(), 3);
        assert_eq!(labels(&frame, "«").count(), 3);
        assert_eq!(labels(&frame, "−").count(), 2);
        assert_eq!(labels(&frame, "+").count(), 1);
        assert_eq!(labels(&frame, "~").count(), 2);
        comp.editing = true;
        let edit = draw(&ctx, &mut comp, vec![], false);
        let [a, b] = EXAMPLE.map(|text| {
            edit.shapes
                .iter()
                .find_map(|s| match &s.shape {
                    Shape::Text(t) if t.galley.text() == text => Some(&t.galley.rows),
                    _ => None,
                })
                .unwrap()
        });
        assert_eq!((a.len(), b.len()), (5, 4));
        assert_eq!(a[2].pos.y, b[1].pos.y);
        assert_eq!(a[4].pos.y, b[2].pos.y);
        assert!(b[3].pos.y > a[4].pos.y);
        assert!(!comp.files.iter().any(Document::changed));
    }
}

#[test]
fn arrow_click_applies_the_clicked_block_only_until_explicit_save() {
    let dir = tempfile::tempdir().unwrap();
    let paths = [dir.path().join("левая 1.txt"), dir.path().join("правая 2.txt")];
    for (path, text) in paths.iter().zip(EXAMPLE) {
        std::fs::write(path, text).unwrap();
    }
    let mut comp = Comparison::open(paths.clone(), false).unwrap();
    let ctx = Context::default();
    click(&ctx, &mut comp, "«", 1);
    assert_eq!(comp.files[0].text, "1\n3\n4\n6");
    assert_eq!(comp.files[1].text, EXAMPLE[1]);
    click(&ctx, &mut comp, "↶", 0);
    assert_eq!(comp.files[0].text, EXAMPLE[0]);
    assert_eq!(comp.current, 1);
    click(&ctx, &mut comp, "»", 0);
    assert_eq!(comp.files[1].text, "1\n3\n4\n6\n8");
    for (path, text) in paths.iter().zip(EXAMPLE) {
        assert_eq!(std::fs::read_to_string(path).unwrap(), text);
    }
    click(&ctx, &mut comp, "↓Save right", 0);
    assert_eq!(std::fs::read_to_string(&paths[1]).unwrap(), "1\n3\n4\n6\n8");
    assert_eq!(std::fs::read_to_string(&paths[0]).unwrap(), EXAMPLE[0]);
    assert!(!comp.files.iter().any(Document::changed));
}

#[test]
fn empty_side_and_final_newline_transfer_exactly() {
    for pair in [["", "a\nb\n"], ["\n", ""], ["x\n", "x"], ["a\n\nb", "a\nb"]] {
        for to in [0, 1] {
            let mut comp = comparison(pair);
            comp.copy_hunk(to);
            assert_eq!(comp.files[to].text, pair[1 - to]);
            assert!(comp.hunks.is_empty());
            comp.apply_history(false);
            assert_eq!(comp.files[to].text, pair[to]);
        }
    }
}

#[test]
fn block_undo_keeps_only_replaced_bytes_and_restores_mixed_directions() {
    let pairs = ["верх\n1\n2\nцентр\nконец", "верх\n🙂\nцентр\nновое\nконец\n"];
    let mut comp = comparison(pairs);
    comp.copy_hunk(0);
    assert_eq!(comp.undo.len(), 1);
    comp.copy_hunk(1);
    comp.copy_hunk(0);
    assert_eq!(comp.files[0].text, "верх\n🙂\nцентр\nконец\n");
    assert!(comp.hunks.is_empty());
    for _ in 0..3 {
        comp.apply_history(false);
    }
    assert_eq!(comp.files.each_ref().map(|doc| doc.text.as_str()), pairs);
    assert_eq!(comp.hunks.len(), 3);
}

#[test]
fn edit_shortcuts_apply_and_undo_without_inserting_gap_rows() {
    let mut comp = comparison(EXAMPLE);
    let ctx = Context::default();
    let key = |key, modifiers| vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }];
    draw(&ctx, &mut comp, key(Key::F6, Modifiers::NONE), false);
    assert!(comp.editing);
    draw(&ctx, &mut comp, key(Key::ArrowDown, Modifiers::ALT), false);
    assert_eq!(comp.current, 1);
    draw(&ctx, &mut comp, key(Key::ArrowRight, Modifiers::ALT), false);
    assert_eq!(comp.files[1].text, "2\n4\n5\n6\n8");
    draw(&ctx, &mut comp, key(Key::Z, Modifiers::CTRL), false);
    assert_eq!(comp.files[1].text, EXAMPLE[1]);
    assert_eq!(comp.current, 1);
}

#[test]
fn read_only_and_hex_have_no_transfer_actions() {
    for (mut comp, read_only) in [(comparison(EXAMPLE), true), (comparison(["a\0b", "a\0c"]), false)] {
        let ctx = Context::default();
        let key = Event::Key {
            key: Key::ArrowRight,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::ALT,
        };
        let frame = draw(&ctx, &mut comp, vec![key], read_only);
        assert_eq!(labels(&frame, "»").count(), 0);
        assert_eq!(labels(&frame, "«").count(), 0);
        assert!(comp.undo.is_empty());
        if !read_only {
            assert_eq!(labels(&frame, "61 00 63").count(), 1);
        }
    }
}

#[test]
fn inline_highlights_separate_edits_without_splitting_graphemes() {
    use grid::inline_changes;
    assert_eq!(grid::text_highlights(["  КОД   58 ", "код 59"], false, true), [Hunk { left: 9..10, right: 5..6 }]);
    assert_eq!(
        inline_changes("Код 58 N=2", "Код 59 N=1"),
        [Hunk { left: 5..6, right: 5..6 }, Hunk { left: 9..10, right: 9..10 }]
    );
    assert_eq!(inline_changes("e\u{301}!", "e\u{300}!"), [Hunk { left: 0..2, right: 0..2 }]);
    assert_eq!(inline_changes("а🙂б", "аб"), [Hunk { left: 1..2, right: 1..1 }]);
    assert_eq!(inline_changes("a👩‍💻b", "a👩‍🔬b"), [Hunk { left: 1..4, right: 1..4 }]);
    assert_eq!(inline_changes(&"x".repeat(8192), &"y".repeat(8192)), [Hunk { left: 0..8192, right: 0..8192 }]);
}

#[test]
fn context_copy_uses_one_pane_and_skips_alignment_gaps() {
    let ctx = Context::default();
    let mut comp = comparison(["начало\nпропуск\nконец", "начало\nконец"]);
    let frame = draw(&ctx, &mut comp, vec![], false);
    let a = labels(&frame, "начало").last().unwrap() - vec2(30., 0.);
    let b = labels(&frame, "конец").last().unwrap() + vec2(35., 0.);
    pointer(&ctx, &mut comp, PointerButton::Primary, b, a);
    let copied = |out: FullOutput| {
        assert!(
            out.platform_output
                .commands
                .iter()
                .any(|cmd| { matches!(cmd, egui::OutputCommand::CopyText(s) if s == "начало\nконец") })
        );
    };
    copied(draw(&ctx, &mut comp, vec![Event::Copy], false));
    pointer(&ctx, &mut comp, PointerButton::Secondary, a, a);
    let menu = draw(&ctx, &mut comp, vec![], false);
    assert_eq!(labels(&menu, "Paste here").count(), 0);
    copied(click(&ctx, &mut comp, "Copy selection to clipboard", 0));
    assert!(!comp.files.iter().any(Document::changed));
}

#[test]
fn context_resync_pairs_marked_lines_and_preserves_undo_across_swap() {
    let ctx = Context::default();
    let mut comp = comparison(["alpha\none\npivot\nend", "alpha\npivot\nother\nend"]);
    click(&ctx, &mut comp, "one", 0);
    click(&ctx, &mut comp, "other", 0);
    draw(&ctx, &mut comp, press(Key::F10, Modifiers::SHIFT), false);
    draw(&ctx, &mut comp, vec![], false);
    click(&ctx, &mut comp, "Resync comparison from here", 0);
    assert_eq!(comp.anchor, Some([1, 2]));
    assert!(comp.rows.iter().any(|row| row.index == [Some(1), Some(2)]));
    assert!(!comp.files.iter().any(Document::changed));
    comp.copy_hunk(1);
    assert_eq!(comp.files[1].text, "alpha\npivot\none\nend");
    draw(&ctx, &mut comp, press(Key::U, Modifiers::CTRL), false);
    assert!(comp.files[0].changed());
    assert_eq!(comp.files[0].path, PathBuf::from("1.txt"));
    comp.apply_history(false);
    assert_eq!(comp.anchor, Some([2, 1]));
    assert!(!comp.files.iter().any(Document::changed));
    draw(&ctx, &mut comp, press(Key::Menu, Modifiers::NONE), false);
    draw(&ctx, &mut comp, vec![], false);
    click(&ctx, &mut comp, "Swap panels", 0);
    assert_eq!(comp.anchor, Some([1, 2]));
    assert_eq!(comp.files[0].path, PathBuf::from("0.txt"));
}

#[test]
fn edit_menu_preserves_selection_and_pastes_only_into_the_swapped_document() {
    let ctx = Context::default();
    let mut comp = comparison(["начало\nконец", "другой"]);
    let frame = draw(&ctx, &mut comp, vec![], false);
    let pos = labels(&frame, "другой").next().unwrap();
    draw(&ctx, &mut comp, press(Key::F6, Modifiers::NONE), false);
    draw(&ctx, &mut comp, vec![], false);
    pointer(&ctx, &mut comp, PointerButton::Primary, pos, pos);
    draw(&ctx, &mut comp, press(Key::A, Modifiers::COMMAND), false);
    assert!(comp.grid.menu.cursors[1].is_some_and(|c| !c.is_empty()), "select all");
    pointer(&ctx, &mut comp, PointerButton::Secondary, pos, pos);
    assert!(comp.grid.menu.cursors[1].is_some_and(|c| !c.is_empty()), "open menu");
    let menu = draw(&ctx, &mut comp, vec![], false);
    assert_eq!(labels(&menu, "Paste here").count(), 1);
    let out = click(&ctx, &mut comp, "Copy selection to clipboard", 0);
    assert!(
        out.platform_output
            .commands
            .iter()
            .any(|cmd| { matches!(cmd, egui::OutputCommand::CopyText(s) if s == "другой") })
    );
    draw(&ctx, &mut comp, press(Key::U, Modifiers::CTRL), false);
    assert_eq!(comp.files[0].text, "другой");
    draw(&ctx, &mut comp, vec![], false);
    let left = pos - vec2(570., 0.);
    pointer(&ctx, &mut comp, PointerButton::Primary, left, left);
    draw(&ctx, &mut comp, press(Key::A, Modifiers::COMMAND), false);
    // Queue the same payload as Paste here without replacing the system clipboard.
    comp.grid.menu.paste = Some("новый\nтекст".into());
    draw(&ctx, &mut comp, vec![], false);
    assert_eq!(comp.files[0].text, "новый\nтекст");
    assert!(!comp.files[1].changed());
    draw(&ctx, &mut comp, press(Key::Z, Modifiers::COMMAND), false);
    assert!(!comp.files.iter().any(Document::changed));
}

#[test]
fn gutter_click_copies_a_line_and_popup_escape_keeps_search_open() {
    let ctx = Context::default();
    let mut comp = comparison(["первый\nвторой", "единственный"]);
    draw(&ctx, &mut comp, press(Key::F3, Modifiers::NONE), false);
    click(&ctx, &mut comp, "2", 0);
    let frame = draw(&ctx, &mut comp, vec![Event::Copy], false);
    assert!(
        frame
            .platform_output
            .commands
            .iter()
            .any(|cmd| { matches!(cmd, egui::OutputCommand::CopyText(s) if s == "второй") })
    );
    let gap = labels(&frame, "второй").next().unwrap() + vec2(600., 0.);
    pointer(&ctx, &mut comp, PointerButton::Secondary, gap, gap);
    draw(&ctx, &mut comp, vec![], false);
    assert_eq!(comp.grid.menu.side, 1);
    assert_eq!(comp.grid.menu.lines, [Some(1), None]);
    assert!(egui::Popup::is_any_open(&ctx));
    draw(&ctx, &mut comp, press(Key::Escape, Modifiers::NONE), false);
    assert!(!egui::Popup::is_any_open(&ctx));
    assert!(comp.grid.find.open);
}

#[test]
fn history_shortcuts_and_buttons_walk_edits_on_both_sides_in_order() {
    let ctx = Context::default();
    let mut comp = comparison(["левый", "правый"]);
    let frame = draw(&ctx, &mut comp, vec![], false);
    let left = labels(&frame, "левый").next().unwrap();
    let right = labels(&frame, "правый").next().unwrap();
    draw(&ctx, &mut comp, press(Key::F6, Modifiers::NONE), false);
    draw(&ctx, &mut comp, vec![], false);
    let ctrl = Modifiers::CTRL | Modifiers::COMMAND;
    let edit = |comp: &mut Comparison, pos, event| {
        pointer(&ctx, comp, PointerButton::Primary, pos, pos);
        draw(&ctx, comp, press(Key::A, ctrl), false);
        draw(&ctx, comp, vec![event], false);
    };
    edit(&mut comp, left, Event::Text("лев🙂".into()));
    comp.copy_hunk(1);
    edit(&mut comp, right, Event::Paste("новый\nтекст".into()));
    let pair = |comp: &Comparison| comp.files.each_ref().map(|f| f.text.clone());
    assert_eq!(pair(&comp), ["лев🙂", "новый\nтекст"]);
    assert_eq!(comp.undo.len(), 3);
    draw(&ctx, &mut comp, press(Key::Z, ctrl), false);
    assert_eq!(pair(&comp), ["лев🙂", "лев🙂"]);
    click(&ctx, &mut comp, "↶", 0);
    assert_eq!(pair(&comp), ["лев🙂", "правый"]);
    draw(&ctx, &mut comp, press(Key::Z, ctrl), false);
    assert!(!comp.files.iter().any(Document::changed));
    draw(&ctx, &mut comp, press(Key::Z, ctrl), false);
    assert!(comp.undo.is_empty());
    draw(&ctx, &mut comp, press(Key::Z, ctrl | Modifiers::SHIFT), false);
    assert_eq!(pair(&comp), ["лев🙂", "правый"]);
    click(&ctx, &mut comp, "↷", 0);
    assert_eq!(pair(&comp), ["лев🙂", "лев🙂"]);
    draw(&ctx, &mut comp, press(Key::Z, ctrl | Modifiers::SHIFT), false);
    assert_eq!(pair(&comp), ["лев🙂", "новый\nтекст"]);
    assert!(comp.redo.is_empty());
    draw(&ctx, &mut comp, press(Key::Z, ctrl), false);
    edit(&mut comp, left, Event::Text("замена".into()));
    assert!(comp.redo.is_empty());
    draw(&ctx, &mut comp, press(Key::Z, ctrl | Modifiers::SHIFT), false);
    assert_eq!(pair(&comp), ["замена", "лев🙂"]);
}

#[test]
fn history_tracks_saved_baseline_and_follows_the_document_through_swap_and_resync() {
    let temp = tempfile::tempdir().unwrap();
    let paths = ["исходный", "второй"].map(|s| temp.path().join(s));
    for (path, text) in paths.iter().zip(EXAMPLE) {
        std::fs::write(path, text).unwrap();
    }
    let mut comp = Comparison::open(paths.clone(), false).unwrap();
    comp.copy_hunk(1);
    comp.files[1].save().unwrap();
    let saved = std::fs::read(&paths[1]).unwrap();
    comp.resync([1, 1]);
    comp.apply_history(false);
    assert_eq!(comp.files[1].text, EXAMPLE[1]);
    assert!(comp.files[1].changed());
    comp.swap();
    comp.apply_history(true);
    assert!(!comp.files.iter().any(Document::changed));
    assert_eq!(comp.files[0].path, paths[1]);
    assert_eq!(comp.anchor, Some([1, 1]));
    comp.apply_history(false);
    assert_eq!(std::fs::read(&paths[1]).unwrap(), saved);
    assert_eq!(std::fs::read_to_string(&paths[0]).unwrap(), EXAMPLE[0]);
}

#[test]
fn history_shortcuts_leave_path_and_find_fields_their_own_undo() {
    let ctx = Context::default();
    let mut comp = comparison(EXAMPLE);
    comp.copy_hunk(1);
    let mut view = CompareView {
        external: Default::default(),
        paths: ["0.txt".into(), "1.txt".into()],
        current: Some(Loaded::Standard(comp)),
        loading: None,
        status: String::new(),
        confirm: None,
        read_only: false,
        text_page: None,
    };
    let frame = |view: &mut CompareView, events| {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1080., 600.))),
            events,
            ..Default::default()
        };
        ctx.run_ui(input, |_| assert!(!view.show(&ctx, &Palette::dark()))).textures_delta.clear();
    };
    frame(&mut view, vec![]);
    frame(&mut view, vec![]);
    for side in 0..2 {
        ctx.memory_mut(|m| m.request_focus(egui::Id::unique(("compare-path", side))));
        frame(&mut view, press(Key::Z, Modifiers::CTRL | Modifiers::COMMAND));
        assert!(view.dirty());
    }
    frame(&mut view, press(Key::F3, Modifiers::NONE));
    frame(&mut view, vec![Event::Text("abc".into())]);
    frame(&mut view, press(Key::Z, Modifiers::CTRL | Modifiers::COMMAND));
    assert!(view.dirty());
}

#[test]
fn history_remains_available_if_a_save_crosses_the_editor_opening_limit() {
    let temp = tempfile::tempdir().unwrap();
    let target = temp.path().join("grow.txt");
    let mut comp = comparison(["before", "right"]);
    std::fs::write(&target, "before").unwrap();
    comp.files[0].path = target.clone();
    let patch = history::Patch::replace(&mut comp.files[0].text, 0..6, &"a".repeat(EDIT_LIMIT + 1));
    comp.record(0, vec![patch]);
    comp.rebuild();
    comp.files[0].save().unwrap();
    assert!(comp.editable);
    draw(&Context::default(), &mut comp, press(Key::Z, Modifiers::CTRL), false);
    assert_eq!(comp.files[0].text, "before");
    assert!(comp.files[0].changed());
    assert_eq!(target.metadata().unwrap().len(), EDIT_LIMIT as u64 + 1);
}

#[test]
fn comparison_footer_centers_legend_and_keeps_summary_and_close_visible() {
    for (width, files, summary) in [
        (1080., EXAMPLE, "3 differences"),
        (1080., ["same"; 2], "Files are identical"),
        (360., ["same"; 2], "Files are identical"),
        (640., ["x\0", "y\0"], "1 difference"),
    ] {
        let ctx = Context::default();
        let mut view = CompareView {
            external: Default::default(),
            paths: ["0.txt".into(), "1.txt".into()],
            current: Some(Loaded::Standard(comparison(files))),
            loading: None,
            status: String::new(),
            confirm: None,
            read_only: false,
            text_page: None,
        };
        let size = vec2(width, 520.);
        let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)), ..Default::default() };
        let mut frame = ctx.run_ui(input, |ui| {
            view.draw(ui, &Palette::dark());
        });
        frame.textures_delta.clear();
        let bounds = |name| {
            frame
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    Shape::Text(t) if t.galley.text() == name => Some(Rect::from_min_size(t.pos, t.galley.size())),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing {name}"))
        };
        let status = bounds(summary);
        let legend = bounds("− Removed").union(bounds("~ Changed"));
        let close = bounds("Close");
        assert!(status.left() < 12. && status.top() > 425.);
        assert!((legend.center().x - width / 2.).abs() < 2.);
        assert!(close.right() > width - 84. && close.bottom() <= size.y);
        assert!(!legend.intersects(status) && !legend.intersects(close));
        assert_eq!(labels(&frame, summary).count(), 1);
    }
}

#[test]
fn history_starts_the_toolbar_and_navigation_stays_right_of_editing() {
    let ctx = Context::default();
    let mut comp = comparison(EXAMPLE);
    let frame = draw(&ctx, &mut comp, vec![], false);
    let pos = |text| labels(&frame, text).next().unwrap_or_else(|| panic!("missing {text}"));
    let order = ["↶", "↷", "Edit", "≡", "Options", "Find", "↑", "↓", "1 / 3"].map(pos);
    assert!(order.windows(2).all(|p| p[0].x < p[1].x));
    assert!(order[0].x < 36. && order[5].x > 840. && order[8].x > 1000.);
    assert!(pos("↓Save left").x < 540. && pos("↓Save right").x > 540.);
    assert!(pos("↓Save left").y > order[0].y);
    click(&ctx, &mut comp, "↓", 0);
    assert_eq!(comp.current, 1);
    click(&ctx, &mut comp, "↑", 0);
    assert_eq!(comp.current, 0);
    click(&ctx, &mut comp, "Find", 0);
    assert!(comp.grid.find.open);
}

#[test]
fn toolbar_chevrons_copy_the_active_block_toward_the_marked_edge() {
    let ctx = Context::default();
    let mut comp = comparison(EXAMPLE);
    for side in 0..2 {
        let frame = draw(&ctx, &mut comp, vec![], false);
        let y = labels(&frame, "Edit").next().unwrap().y;
        let tips = frame
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                Shape::Path(p)
                    if p.points.len() == 3
                        && (p.points[1].y - y).abs() < 2.
                        && (p.points[1].x - p.points[0].x).abs() == 5. =>
                {
                    Some(p.points[1])
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(tips.len(), 4);
        let pos = tips[side * 2];
        pointer(&ctx, &mut comp, PointerButton::Primary, pos, pos);
        assert!(comp.files[side].changed());
        assert!(!comp.files[1 - side].changed());
        assert_eq!(comp.hunks.len(), 2);
        click(&ctx, &mut comp, "↶", 0);
        assert_eq!(comp.files.each_ref().map(|doc| doc.text.as_str()), EXAMPLE);
    }
}

#[test]
fn search_bar_tracks_the_right_edge_and_keeps_the_input_first() {
    let ctx = Context::default();
    let mut comp = comparison(EXAMPLE);
    for width in [1600., 360., 1080.] {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 520.))),
            events: press(Key::F, Modifiers::CTRL),
            ..Default::default()
        };
        let mut frame = ctx.run_ui(input, |ui| {
            comp.draw(ui, &Palette::dark(), &mut String::new(), false);
        });
        frame.textures_delta.clear();
        let pos = |text| labels(&frame, text).last().unwrap_or_else(|| panic!("missing {text}"));
        let hint = if width < 420. { "Find" } else { "Find in both panes" };
        let group = [hint, "Aa", "ab", ".*", "‹", "›", "0 / 0", "⇄", "×"].map(pos);
        assert!(group.windows(2).all(|p| p[0].x < p[1].x), "{width}: {group:?}");
        assert!(group[0].x >= width - 784. && group[0].x > 0.);
        assert!((width - group[8].x - 20.).abs() < 2., "{width}: {group:?}");
        assert!((group[0].y - group[8].y).abs() < 4., "{width}: {group:?}");
    }
}

#[test]
fn binary_toggle_exposes_bom_and_line_endings_and_reindexes_search() {
    for (texts, bytes) in
        [(["\u{feff}A", "A"], "EF BB BF 41"), (["\u{feff}", ""], "EF BB BF"), (["a\r\nb", "a\nb"], "61 0D 0A 62")]
    {
        let ctx = Context::default();
        let mut comp = comparison(texts);
        assert!(!comp.binary && comp.hunks.is_empty() && !comp.same_bytes);
        draw(&ctx, &mut comp, press(Key::F3, Modifiers::NONE), false);
        draw(&ctx, &mut comp, vec![Event::Text(bytes[..2].into())], false);
        assert_eq!(comp.grid.find.count(), 0);
        click(&ctx, &mut comp, "Binary", 0);
        let frame = draw(&ctx, &mut comp, press(Key::F6, Modifiers::NONE), false);
        assert!(comp.binary && !comp.editing);
        assert_eq!(comp.hunks.len(), 1);
        assert_eq!(labels(&frame, bytes).count(), 1);
        assert_eq!(labels(&frame, "»").count(), 0);
        assert_eq!(labels(&frame, "↓Save left").count(), 0);
        assert_eq!(comp.grid.find.count(), if bytes.starts_with("61") { 2 } else { 1 });
        draw(&ctx, &mut comp, press(Key::B, Modifiers::CTRL), false);
        assert!(!comp.binary && comp.hunks.is_empty());
        assert_eq!(comp.grid.find.count(), 0);
        assert!(!comp.files.iter().any(Document::changed));
    }
}

#[test]
fn binary_mode_ignores_text_filters_and_respects_read_only_and_non_text_files() {
    let ctx = Context::default();
    let mut comp = comparison(["A  B", "a b"]);
    comp.case_sensitive = false;
    comp.ignore_spaces = true;
    comp.rebuild();
    assert!(comp.hunks.is_empty());
    let toggle = || press(Key::B, Modifiers::CTRL);
    draw(&ctx, &mut comp, toggle(), true);
    assert!(comp.binary && !comp.hunks.is_empty());
    draw(&ctx, &mut comp, toggle(), true);
    assert!(!comp.binary && !comp.case_sensitive && comp.ignore_spaces && comp.hunks.is_empty());
    let mut raw = comparison(["x\0", "x"]);
    click(&ctx, &mut raw, "Binary", 0);
    draw(&ctx, &mut raw, toggle(), false);
    assert!(raw.binary && !raw.editable);
}

#[test]
fn binary_switch_keeps_edits_safe_and_compares_saved_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let paths = [dir.path().join("a.txt"), dir.path().join("b.txt")];
    std::fs::write(&paths[0], "one").unwrap();
    std::fs::write(&paths[1], "two").unwrap();
    let mut comp = Comparison::open(paths.clone(), false).unwrap();
    let ctx = Context::default();
    comp.copy_hunk(1);
    click(&ctx, &mut comp, "Binary", 0);
    draw(&ctx, &mut comp, press(Key::B, Modifiers::CTRL), false);
    assert!(!comp.binary && comp.files[1].changed());
    assert_eq!(std::fs::read(&paths[1]).unwrap(), b"two");
    click(&ctx, &mut comp, "↓Save right", 0);
    click(&ctx, &mut comp, "Binary", 0);
    assert!(comp.binary && comp.same_bytes && comp.hunks.is_empty());
    draw(&ctx, &mut comp, press(Key::Z, Modifiers::CTRL), false);
    assert!(!comp.files[1].changed());
    click(&ctx, &mut comp, "Binary", 0);
    draw(&ctx, &mut comp, press(Key::Z, Modifiers::CTRL), false);
    assert_eq!(comp.files[1].text, "two");
    assert_eq!(std::fs::read(&paths[1]).unwrap(), b"one");
}

fn comparison_frame(ctx: &Context, view: &mut CompareView, events: Vec<Event>) -> FullOutput {
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1080., 520.))),
        events,
        ..Default::default()
    };
    let mut frame = ctx.run_ui(input, |ui| {
        view.draw(ui, &Palette::dark());
    });
    frame.textures_delta.clear();
    frame
}

fn finish_loading(ctx: &Context, view: &mut CompareView) -> FullOutput {
    let start = std::time::Instant::now();
    loop {
        let frame = comparison_frame(ctx, view, vec![]);
        if view.loading.is_none() {
            assert!(view.status.is_empty(), "{}", view.status);
            return frame;
        }
        assert!(start.elapsed().as_secs() < 10);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[test]
fn matching_text_reports_different_bytes_and_recompare_keeps_binary_mode() {
    let dir = tempfile::tempdir().unwrap();
    let paths = [dir.path().join("UTF-8.txt"), dir.path().join("UTF-16.txt")];
    std::fs::write(&paths[0], "\u{feff}A").unwrap();
    std::fs::write(&paths[1], [0xff, 0xfe, 0x41, 0]).unwrap();
    let ctx = Context::default();
    let mut view = CompareView::new(&ctx, paths.clone());
    let frame = finish_loading(&ctx, &mut view);
    for label in ["UTF-8 BOM", "UTF-16 LE BOM", "Text matches · Bytes differ"] {
        assert_eq!(labels(&frame, label).count(), 1, "{label}");
    }
    assert_eq!(labels(&frame, "Files are identical").count(), 0);
    let frame = comparison_frame(&ctx, &mut view, press(Key::B, Modifiers::CTRL));
    assert_eq!(labels(&frame, "1 difference").count(), 1);
    assert_eq!(labels(&frame, "FF FE 41 00").count(), 1);
    std::fs::write(&paths[1], [0xfe, 0xff, 0, 0x41]).unwrap();
    view.compare(&ctx);
    let frame = finish_loading(&ctx, &mut view);
    assert_eq!(labels(&frame, "FE FF 00 41").count(), 1);
    assert_eq!(labels(&frame, "UTF-16 BE BOM").count(), 1);
    let frame = comparison_frame(&ctx, &mut view, press(Key::B, Modifiers::CTRL));
    assert_eq!(labels(&frame, "Text matches · Bytes differ").count(), 1);
}

#[test]
fn paged_binary_toggle_returns_to_full_files() {
    let dir = tempfile::tempdir().unwrap();
    let paths = [dir.path().join("left"), dir.path().join("right")];
    let mut data = b"one\n".repeat(READ_LIMIT as usize / 4 + 1);
    std::fs::write(&paths[0], &data).unwrap();
    data[0] = b'O';
    std::fs::write(&paths[1], &data).unwrap();
    let ctx = Context::default();
    let mut view = CompareView::new(&ctx, paths);
    finish_loading(&ctx, &mut view);
    assert!(matches!(view.current, Some(Loaded::Large(_))));
    comparison_frame(&ctx, &mut view, press(Key::B, Modifiers::CTRL));
    let frame = finish_loading(&ctx, &mut view);
    assert_eq!(labels(&frame, "Text page 1").count(), 1);
    assert_eq!(labels(&frame, "Binary").count(), 1);
    comparison_frame(&ctx, &mut view, press(Key::B, Modifiers::CTRL));
    finish_loading(&ctx, &mut view);
    assert!(matches!(view.current, Some(Loaded::Large(_))));
}

#[test]
fn compare_button_keeps_the_dialog_and_previous_hex_rows_visible_until_completion() {
    let dir = tempfile::tempdir().unwrap();
    let paths = [dir.path().join("a.bin"), dir.path().join("b.bin")];
    for (path, byte) in paths.iter().zip([10, 11]) {
        let mut data = vec![0; READ_LIMIT as usize + 1];
        data[1] = byte;
        std::fs::write(path, data).unwrap();
    }

    let ctx = Context::default();
    let mut view = CompareView::new(&ctx, paths);
    finish_loading(&ctx, &mut view);
    let frame = |view: &mut CompareView, events| {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1080., 520.))),
            events,
            ..Default::default()
        };
        let mut frame = ctx.run_ui(input, |_| assert!(!view.show(&ctx, &Palette::dark())));
        frame.textures_delta.clear();
        frame
    };
    frame(&mut view, vec![]);
    let before = frame(&mut view, vec![]);
    let offset = |output: &FullOutput, label| labels(output, label).next().expect(label);
    let button = offset(&before, "Compare");
    let row = offset(&before, "00 0A 00 00 00 00 00 00 00 00 00 00 00 00 00 00");
    let title = offset(&before, "Compare by content");
    let close = offset(&before, "Close");
    frame(
        &mut view,
        vec![
            Event::PointerMoved(button),
            Event::PointerButton {
                pos: button,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    let clicked = frame(
        &mut view,
        vec![Event::PointerButton {
            pos: button,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        }],
    );
    assert_eq!(offset(&clicked, "Compare by content"), title);
    assert_eq!(offset(&clicked, "Close"), close);
    assert_eq!(offset(&clicked, "00 0A 00 00 00 00 00 00 00 00 00 00 00 00 00 00"), row);
    assert_eq!(labels(&clicked, "Comparing files…").count(), 1);

    let worker = view.loading.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    view.loading = Some(receiver);
    let pending = frame(&mut view, vec![]);
    assert_eq!(offset(&pending, "Compare by content"), title);
    assert_eq!(offset(&pending, "Close"), close);
    assert_eq!(offset(&pending, "00 0A 00 00 00 00 00 00 00 00 00 00 00 00 00 00"), row);
    sender.send(worker.recv_timeout(std::time::Duration::from_secs(10)).unwrap()).unwrap();
    finish_loading(&ctx, &mut view);
    assert!(matches!(view.current, Some(Loaded::Large(_))));
}

#[test]
fn recompare_error_keeps_the_last_result_and_allows_retry() {
    let ctx = Context::default();
    let dir = tempfile::tempdir().unwrap();
    let paths = [dir.path().join("left"), dir.path().join("right")];
    std::fs::write(&paths[0], "left").unwrap();
    std::fs::write(&paths[1], "right").unwrap();
    let mut view = CompareView::new(&ctx, paths.clone());
    finish_loading(&ctx, &mut view);
    let (sender, receiver) = mpsc::channel();
    view.loading = Some(receiver);
    sender.send(Err("Unable to read the file.".into())).unwrap();
    let frame = comparison_frame(&ctx, &mut view, vec![]);
    assert!(view.loading.is_none());
    assert_eq!(labels(&frame, "Unable to read the file.").count(), 1);
    assert_eq!(labels(&frame, "right").count(), 2);
    std::fs::write(&paths[1], "updated").unwrap();
    view.compare(&ctx);
    let frame = finish_loading(&ctx, &mut view);
    assert_eq!(labels(&frame, "updated").count(), 1);
}

#[path = "review_tests.rs"]
mod review_tests;

#[test]
fn comparison_tools_highlight_available_buttons_and_keep_their_tooltips() {
    for palette in [Palette::light(), Palette::dark()] {
        let ctx = Context::default();
        ctx.set_visuals(palette.visuals());
        let mut comp = comparison(EXAMPLE);
        comp.grid.find.open = true;
        let initial = draw(&ctx, &mut comp, vec![], false);
        for (label, tooltip, enabled) in [
            ("↑", "Previous difference  (Alt+Up)", false),
            ("↓", "Next difference  (Alt+Down)", true),
            ("Options", "Comparison options", true),
            ("⇄", "Reverse search direction  (Ctrl+F3)", true),
        ] {
            let pos = labels(&initial, label).next().unwrap();
            let highlighted = |frame: &FullOutput| {
                frame.shapes.iter().any(|shape| {
                    matches!(&shape.shape, Shape::Rect(rect) if rect.fill == palette.hover && rect.rect.contains(pos))
                })
            };
            assert!(!highlighted(&initial), "{label} at rest");
            let hover = draw(&ctx, &mut comp, vec![Event::PointerMoved(pos)], false);
            assert_eq!(highlighted(&hover), enabled, "{label} on hover");
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1080., 520.))),
                time: Some(ctx.input(|i| i.time) + 1.0),
                ..Default::default()
            };
            let mut first_tooltip_frame = ctx.run_ui(input, |ui| {
                comp.draw(ui, &palette, &mut String::new(), false);
            });
            first_tooltip_frame.textures_delta.clear();
            // egui measures the tooltip before painting it.
            let visible = draw(&ctx, &mut comp, vec![], false);
            assert_eq!(labels(&visible, tooltip).count(), usize::from(enabled), "{label} tooltip");
        }
    }
}

#[test]
fn clicking_reverse_search_moves_to_a_match_and_reverses_f3() {
    for (binary, query) in [(false, "Q"), (true, "51")] {
        let ctx = Context::default();
        let mut comp = comparison(["Q\nQ", "Q"]);
        comp.binary = binary;
        comp.rebuild();
        let next = || press(Key::F3, Modifiers::NONE);
        draw(&ctx, &mut comp, next(), false);
        draw(&ctx, &mut comp, vec![Event::Text(query.into())], false);
        assert_eq!(comp.grid.find.count(), 3);
        for _ in 0..2 {
            draw(&ctx, &mut comp, next(), false);
        }
        assert_eq!(comp.grid.find.current, 2);

        let reversed = click(&ctx, &mut comp, "⇄", 0);
        assert_eq!(comp.grid.find.current, 1);
        assert_eq!(labels(&reversed, "2 / 3").count(), 1);
        draw(&ctx, &mut comp, next(), false);
        assert_eq!(comp.grid.find.current, 0);
        draw(&ctx, &mut comp, next(), false);
        assert_eq!(comp.grid.find.current, 2);

        click(&ctx, &mut comp, "⇄", 0);
        assert_eq!(comp.grid.find.current, 0);
        draw(&ctx, &mut comp, next(), false);
        assert_eq!(comp.grid.find.current, 1);
    }
}
