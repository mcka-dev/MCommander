use super::*;
use crate::panel::QuickMatch;
use std::time::Instant;

fn rows(n: usize) -> Vec<FileEntry> {
    let mut entries = Vec::with_capacity(n + 1);
    entries.push(FileEntry::parent_entry(None, 0));
    for i in 0..n {
        let k = (i * 7919) % n;
        let (prefix, ext) = match k % 10 {
            0 => ("отчет", "log"),
            1..=4 => ("report", "txt"),
            _ => ("sample", "png"),
        };
        entries.push(FileEntry {
            name: format!("{prefix}_{k:06}.{ext}"),
            size: k as u64,
            modified: Some(std::time::UNIX_EPOCH),
            is_dir: false,
            is_parent: false,
            ..FileEntry::parent_entry(None, 0)
        });
    }
    entries
}

fn frame(app: &mut App, ctx: &egui::Context, size: egui::Vec2, events: Vec<egui::Event>) {
    let output = render_frame(
        app,
        ctx,
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            events,
            ..Default::default()
        },
    );
    std::hint::black_box(ctx.tessellate(output.shapes, output.pixels_per_point));
}

fn measure(label: &str, n: usize, mut run: impl FnMut(usize)) {
    let mut times = Vec::with_capacity(n);
    for i in 0..n {
        let start = Instant::now();
        run(i);
        times.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    times.sort_by(f64::total_cmp);
    let percentile = |p: usize| times[(n * p).div_ceil(100) - 1];
    println!(
        "{label:20} n={n:3} median={:.3} p95={:.3} p99={:.3} max={:.3} ms",
        percentile(50),
        percentile(95),
        percentile(99),
        times[n - 1]
    );
}

#[test]
fn large_new_tab_keeps_the_snapshot_when_the_folder_is_no_longer_readable() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
    let tab = app.atab_mut();
    let old_id = tab.id;
    let loc = Location::fs(dir.path().join("unavailable"));
    tab.finish_go(loc.clone(), Ok((rows(4096), None)), None, None)
        .unwrap();
    tab.toggle(1);
    tab.set_search_text("report".into(), QuickMatch::default());
    let visible = tab.entries.len();
    assert!(visible < 4097);
    app.exec(&ctx, Cmd::NewTab);
    assert!(app.dialog.is_none());
    assert_ne!(app.atab().id, old_id);
    assert_eq!(app.atab().loc, loc);
    assert_eq!(app.atab().entries.len(), 4097);
    assert_eq!(app.atab().stats().sel_files, 0);
    let original = &app.panels[app.active.index()].tabs[0];
    assert_eq!(original.id, old_id);
    assert_eq!(original.entries.len(), visible);
    assert_eq!(
        original
            .full_listing()
            .iter()
            .filter(|e| e.selected.get())
            .count(),
        1
    );
}

fn wheel(pos: Pos2, unit: egui::MouseWheelUnit, dy: f32) -> Vec<egui::Event> {
    vec![egui::Event::PointerMoved(pos), egui::Event::MouseWheel {
        unit, delta: vec2(0., dy), phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel, modifiers: egui::Modifiers::NONE,
    }]
}

#[test]
fn thumbnail_zoom_wheel_preserves_focus_selection_and_grid_anchor() {
    use egui::MouseWheelUnit::{Line, Point};
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ctx) = test_app(dir.path(), ViewMode::Thumbs);
    draw_frame(&mut app, &ctx, vec![]);
    let left = Side::Left.index();
    let pos = app.list_rects[left].center();
    let zoom = |pos, unit, dy| {
        let mut events = wheel(pos, unit, dy);
        let egui::Event::MouseWheel { modifiers, .. } = &mut events[1] else { unreachable!() };
        *modifiers = egui::Modifiers::CTRL | egui::Modifiers::COMMAND;
        events
    };
    // No scrollbar, pointer over the inactive panel, Ctrl released before the frame.
    let initial = app.cursor_rects[left].unwrap().width();
    let frame = draw_frame(&mut app, &ctx, zoom(pos, Line, 1.0));
    assert_eq!(app.active, Side::Right);
    assert_eq!(app.cfg.thumbnails.zoom_percent, 110);
    assert!(app.cursor_rects[left].unwrap().width() > initial);
    assert!(painted_text(&frame, app.list_rects[left]).any(|(t, _)| t.galley.text() == "110%"));
    let right = app.list_rects[Side::Right.index()].center();
    draw_frame(&mut app, &ctx, zoom(right, Line, 1.0));
    assert_eq!(app.cfg.thumbnails.zoom_percent, 110);

    app.active = Side::Left;
    let tab = app.atab_mut();
    tab.entries = rows(4096).into();
    tab.set_cursor(107);
    tab.toggle(107);
    draw_frame(&mut app, &ctx, vec![]);
    let top = app.atab().top;
    let half = -1.5 * file_row_height(&app);
    draw_frame(&mut app, &ctx, zoom(pos, Point, half));
    assert_eq!(app.atab().top, top);
    assert_eq!(app.cfg.thumbnails.zoom_percent, 110);
    draw_frame(&mut app, &ctx, zoom(pos, Point, half));
    assert_eq!(app.cfg.thumbnails.zoom_percent, 100);
    for (delta, expected) in [(3., 130), (20., 200), (1., 200), (-30., 10), (-1., 10), (9., 100)] {
        draw_frame(&mut app, &ctx, zoom(pos, Line, delta));
        let tab = app.atab();
        assert_eq!(app.cfg.thumbnails.zoom_percent, expected);
        assert_eq!(tab.top % tab.grid_cols, 0);
        assert_eq!(tab.cursor, 107);
        assert!(tab.entries[107].selected.get() && app.cursor_rects[left].is_some());
        assert_eq!(ctx.zoom_factor(), 1.);
    }
    let top = app.atab().top;
    draw_frame(&mut app, &ctx, wheel(pos, Line, -1.0));
    assert_eq!(app.atab().top, top + app.atab().grid_cols);
    assert_eq!(app.cfg.thumbnails.zoom_percent, 100);

    app.atab_mut().top = 0;
    for percent in (110..=200).step_by(10) {
        draw_frame(&mut app, &ctx, zoom(pos, Line, 1.));
        assert_eq!(app.cfg.thumbnails.zoom_percent, percent);
        assert_eq!(app.atab().top, 0, "Manual scroll must not jump to the offscreen cursor");
    }
    app.exec(&ctx, Cmd::Options);
    draw_frame(&mut app, &ctx, zoom(pos, Line, -1.));
    assert_eq!(app.cfg.thumbnails.zoom_percent, 200);
}

#[test]
fn thumbnail_zoom_shortcuts_commands_and_saved_dimensions() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
    app.active = Side::Left;
    app.cfg.thumbnails.width = 160;
    app.cfg.thumbnails.height = 84;
    draw_frame(&mut app, &ctx, modified_key(Key::Equals, egui::Modifiers::CTRL));
    assert_eq!(app.cfg.thumbnails.zoom_percent, 100);
    draw_frame(&mut app, &ctx, modified_key(Key::F1, egui::Modifiers::CTRL | egui::Modifiers::SHIFT));
    assert_eq!(app.atab().view, ViewMode::Thumbs);
    for (key, percent) in [(Key::Equals, 110), (Key::Plus, 120), (Key::Minus, 110), (Key::Num0, 100)] {
        draw_frame(&mut app, &ctx, modified_key(key, egui::Modifiers::CTRL));
        assert_eq!(app.cfg.thumbnails.zoom_percent, percent);
    }
    app.run_command_line("cm_ZoomOut 150", false);
    app.save_config();
    let settings = crate::config::Config::load(app.cfg.file.clone()).thumbnails;
    assert_eq!((settings.width, settings.height, settings.zoom_percent), (160, 84, 150));
    let (preview, cell) = thumbnail_layout(&settings, vec2(600., 400.), 22.);
    assert_eq!(preview, vec2(213., 99.));
    assert_eq!(cell, vec2(231., 139.));
    for (cmd, value) in [("cm_ZoomIn", 160), ("2954", 150), ("2953 250", 200), ("cm_ZoomOut 1", 10)] {
        app.run_command_line(cmd, false);
        assert_eq!(app.cfg.thumbnails.zoom_percent, value);
    }
}

#[test]
fn thumbnail_zoom_palette_routes_actions_and_opens_setting_without_changing_it() {
    use crate::dialogs::{Dialog, OptionsPage};
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ctx) = test_app(dir.path(), ViewMode::Thumbs);
    app.active = Side::Left;
    ctx.all_styles_mut(|style| style.animation_time = 0.);
    for (query, expected) in [("увеличить миниатюры", 110), ("уменьшить миниатюры", 100),
        ("сбросить масштаб миниатюр", 100), ("масштаб миниатюр", 140)] {
        if query.contains("масштаб") { app.cfg.thumbnails.zoom_percent = 140; }
        draw_frame(&mut app, &ctx, modified_key(Key::P, egui::Modifiers::CTRL | egui::Modifiers::SHIFT));
        draw_frame(&mut app, &ctx, vec![]);
        draw_frame(&mut app, &ctx, vec![egui::Event::Text(query.into())]);
        draw_frame(&mut app, &ctx, dialog_key(Key::Enter));
        assert_eq!(app.cfg.thumbnails.zoom_percent, expected, "{query}");
    }
    assert!(matches!(&app.dialog, Some(Dialog::Options {
        page: OptionsPage::Thumbnails, config, ..
    }) if config.thumbnails.zoom_percent == 140));
}

#[test]
fn panel_wheel_moves_one_brief_column_or_thumbnail_row_even_over_the_track() {
    use egui::MouseWheelUnit::{Line, Page};
    let dir = tempfile::tempdir().unwrap();
    for view in [ViewMode::Brief, ViewMode::Thumbs, ViewMode::Full] {
        let (mut app, ctx) = test_app(dir.path(), view);
        app.cfg.show_file_icons = false;
        app.tab_mut(Side::Left).entries = rows(4096).into();
        draw_frame(&mut app, &ctx, vec![]);
        let rect = app.list_rects[Side::Left.index()];
        let tab = app.tab(Side::Left);
        let (step, page, track) = match view {
            ViewMode::Brief => (tab.page_rows, tab.grid_cols, rect.center_bottom() - vec2(0., 2.)),
            ViewMode::Thumbs => (tab.grid_cols, tab.page_rows, rect.right_center() - vec2(2., 0.)),
            _ => (1, tab.page_rows, rect.right_center() - vec2(2., 0.)),
        };
        let notch = if view == ViewMode::Full { 3 } else { step };
        for (pos, unit, dy, top) in [
            (rect.center(), Line, -1., notch),
            (track, Line, -1., notch * 2),
            (rect.center(), Line, 2., 0),
            (rect.center(), Page, -1., page * step),
            (rect.center(), Page, 1., 0),
        ] {
            draw_frame(&mut app, &ctx, wheel(pos, unit, dy));
            let left = app.tab(Side::Left);
            assert_eq!(left.top, top, "{view:?} {unit:?} {dy} at {pos:?}");
            assert_eq!(left.cursor, 0);
            assert_eq!(app.active, Side::Right);
            assert_eq!(app.atab().top, 0);
        }
    }
}

#[test]
fn panel_wheel_accumulates_small_motions_across_frames_without_jumps() {
    use egui::MouseWheelUnit::{Line, Point};
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ctx) = test_app(dir.path(), ViewMode::Full);
    app.cfg.show_file_icons = false;
    app.tab_mut(Side::Left).entries = rows(4096).into();
    draw_frame(&mut app, &ctx, vec![]);
    let pos = app.list_rects[Side::Left.index()].center();
    let rh = file_row_height(&app);
    for i in 1..=8 {
        draw_frame(&mut app, &ctx, wheel(pos, Line, -0.125));
        assert_eq!(app.tab(Side::Left).top, i * 3 / 8);
    }
    for i in 1..=4 {
        draw_frame(&mut app, &ctx, wheel(pos, Point, rh / 4.));
        assert_eq!(app.tab(Side::Left).top, 3 - i / 4);
    }
    // A partial movement cannot swallow a full notch in the opposite direction.
    draw_frame(&mut app, &ctx, wheel(pos, Line, 0.25));
    let mut burst = wheel(pos, Line, -1.);
    burst.extend(wheel(pos, Line, -1.));
    draw_frame(&mut app, &ctx, burst);
    assert_eq!(app.tab(Side::Left).top, 8);
    draw_frame(&mut app, &ctx, vec![]);
    assert_eq!(app.tab(Side::Left).top, 8);
    draw_frame(&mut app, &ctx, wheel(pos, Line, -5000.));
    let tab = app.tab(Side::Left);
    assert_eq!(tab.top, tab.entries.len() - tab.page_rows);
    draw_frame(&mut app, &ctx, wheel(pos, Line, 5000.));
    assert_eq!(app.tab(Side::Left).top, 0);
}

#[test]
fn brief_width_does_not_shape_the_whole_directory_during_resize() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
    app.cfg.show_file_icons = false;
    app.cfg.panel_formats.separate_extension = true;
    let tab = app.tab_mut(Side::Left);
    tab.finish_go(tab.loc.clone(), Ok((rows(4096), None)), None, None)
        .unwrap();
    for width in [800., 1600., 1000.] {
        frame(&mut app, &ctx, vec2(width, 600.), vec![]);
        assert!(ctx.fonts_mut(|fonts| fonts.num_galleys_in_cache()) < 1000);
    }
}

#[test]
fn brief_width_includes_long_names_after_the_first_batch() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
    app.cfg.panel_formats.separate_extension = true;
    let measure = |app: &App| {
        let mut size = (0., 0.);
        let mut output = ctx.run_ui(Default::default(), |ui| {
            size = brief_column_width(app, ui, Side::Left, &FontId::proportional(14.), 1600.);
        });
        output.textures_delta.clear();
        size
    };
    let wide = format!("{}.{}", "W".repeat(48), "M".repeat(15));
    let mut list = rows(20_000);
    list.last_mut().unwrap().name.clone_from(&wide);
    app.tab_mut(Side::Left).entries = list.into();
    let expected = measure(&app);
    assert!(expected.0 > 350. && expected.1 > 100.);
    let mut list = rows(crate::vfs::LARGE_LIST);
    list.last_mut().unwrap().name = wide;
    let tab = app.tab_mut(Side::Left);
    tab.entries = list.into();
    tab.loaded_at = Instant::now();
    // At least 128 names are measured per frame, even on a slow debug build.
    for _ in 0..=crate::vfs::LARGE_LIST / 128 {
        if measure(&app) == expected {
            return;
        }
    }
    panic!("last entry was never measured");
}

#[test]
fn dragging_divider_updates_both_panels_in_the_pointer_frame() {
    let dir = tempfile::tempdir().unwrap();
    for stacked in [false, true] {
        let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
        app.cfg.stacked_panels = stacked;
        app.cfg.show_middle_bar = false;
        let size = vec2(1600., 900.);
        frame(&mut app, &ctx, size, vec![]);
        let center = |[a, b]: [Rect; 2]| a.max.lerp(b.min, 0.5);
        let start = center(app.panel_rects);
        frame(
            &mut app,
            &ctx,
            size,
            pointer_button(start, true, egui::Modifiers::NONE),
        );
        let point = start
            - if stacked {
                vec2(0., 135.)
            } else {
                vec2(215., 0.)
            };
        frame(&mut app, &ctx, size, vec![egui::Event::PointerMoved(point)]);
        assert!(center(app.panel_rects).distance(point) <= 1.);
        frame(
            &mut app,
            &ctx,
            size,
            pointer_button(point, false, egui::Modifiers::NONE),
        );
    }
}

#[test]
#[ignore = "panel CPU and memory benchmark, run alone with --nocapture"]
fn large_panel_timings() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ctx) = test_app(dir.path(), ViewMode::Brief);
    app.active = Side::Left;
    app.cfg.show_file_icons = false;
    app.cfg.panel_formats.separate_extension = true;
    let small = vec2(900., 500.);
    let large = vec2(2200., 1300.);
    frame(&mut app, &ctx, small, vec![]);
    for (side, count) in [(Side::Right, 1000), (Side::Left, 100_000)] {
        let tab = app.tab_mut(side);
        let mut list = Some(rows(count));
        measure(&format!("sort {count}"), 1, |_| {
            tab.finish_go(
                tab.loc.clone(),
                Ok((list.take().unwrap(), None)),
                None,
                None,
            )
            .unwrap()
        });
    }
    measure("first brief", 1, |_| frame(&mut app, &ctx, small, vec![]));
    for (label, size) in [("small", small), ("large", large)] {
        for _ in 0..5 {
            frame(&mut app, &ctx, size, vec![]);
        }
        measure(label, 120, |i| {
            frame(
                &mut app,
                &ctx,
                size - vec2((i % 40) as f32 * 2., 0.),
                vec![],
            )
        });
    }
    frame(&mut app, &ctx, large, vec![]);
    let start = pos2(large.x / 2., large.y / 2.);
    frame(
        &mut app,
        &ctx,
        large,
        pointer_button(start, true, egui::Modifiers::NONE),
    );
    measure("divider", 120, |i| {
        let point = start - vec2(i as f32 * 4., 0.);
        frame(
            &mut app,
            &ctx,
            large,
            vec![egui::Event::PointerMoved(point)],
        );
    });
    assert!(app.cfg.divider < 0.35);
    frame(
        &mut app,
        &ctx,
        large,
        pointer_button(start, false, egui::Modifiers::NONE),
    );
    let tab = app.atab_mut();
    measure("footer x10", 100, |_| {
        for _ in 0..10 {
            std::hint::black_box(tab.stats());
        }
    });
    let mask = crate::mask::MaskSet::parse("*.txt *.log | *1.txt");
    measure("mask", 30, |_| {
        assert_eq!(
            tab.entries
                .iter()
                .filter(|e| mask.matches(&e.name, e.is_dir))
                .count(),
            40_000
        );
    });
    let sequence = [
        "r",
        "re",
        "rep",
        "report_00",
        "re",
        "",
        "*.log",
        "отч",
        "*07",
        "",
    ];
    measure("filter", 100, |i| {
        tab.set_search_text(
            sequence[i % sequence.len()].to_owned(),
            QuickMatch::default(),
        );
        std::hint::black_box(tab.stats());
    });
    assert_eq!(tab.entries.len(), 100_001);
    measure("widen brief", 12, |i| {
        app.cfg.divider = 0.1 + (i as f32) * 0.005;
        frame(&mut app, &ctx, small, vec![]);
    });
}
