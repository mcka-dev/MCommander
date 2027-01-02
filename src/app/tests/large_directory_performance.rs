use super::*;
use crate::vfs::{DirectorySort, SortColumn};
use std::time::Duration;

#[test]
fn background_refresh_uses_the_current_secondary_order_and_preserves_state() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ctx) = crate::ui::tests::test_app(dir.path(), ViewMode::Full);
    let loc = app.atab().loc.clone();
    let old_data = rows(100);
    let mark = old_data[4].name.clone();
    let tab = app.atab_mut();
    tab.sort = SortSpec {
        column: SortColumn::Size,
        reverse: false,
    };
    tab.finish_go(loc.clone(), Ok((old_data, None)), Some(&mark), None)
        .unwrap();
    tab.toggle(tab.cursor);
    let (tab_id, generation) = tab.begin_listing(&loc);
    let order = tab.sort_order(false);
    let mut listing = rows(100);
    order.sort(&mut listing);
    tab.secondary = vec![SortSpec {
        column: SortColumn::Ext,
        reverse: true,
    }];
    let mut expected = listing.clone();
    tab.sort_order(false).sort(&mut expected);
    app.bg_tx
        .send(BgMsg::Listed(Listed {
            resolved: None,
            branch: None,
            tab_id,
            generation,
            loc,
            focus: None,
            target: ListingTarget::Refresh,
            opts: app.list_opts(),
            listing: Ok((listing, None)),
            order: Some(order),
        }))
        .unwrap();
    let started = Instant::now();
    while app.atab().loading.is_some() {
        assert!(started.elapsed() < Duration::from_secs(10));
        app.poll_background(&ctx);
        std::thread::sleep(Duration::from_millis(1));
    }
    let tab = app.atab();
    assert_eq!(tab.cursor_entry().unwrap().name, mark);
    assert!(tab.cursor_entry().unwrap().selected.get());
    assert!(
        tab.entries
            .iter()
            .map(|e| &e.name)
            .eq(expected.iter().map(|e| &e.name))
    );
}

#[test]
#[ignore = "creates and removes one million temporary files on the workspace volume"]
fn million_directory_disk_smoke() {
    let dir = tempfile::Builder::new()
        .prefix("million-directory-")
        .tempdir_in("target")
        .unwrap();
    let fixture = dir.path().canonicalize().unwrap();
    let folder = fixture.join("данные");
    std::fs::create_dir(&folder).unwrap();
    let (mut app, ctx) = crate::ui::tests::test_app(&fixture, ViewMode::Full);
    app.cfg.show_file_icons = false;
    let side = app.active;
    for (from, to) in [(0, 500_000), (500_000, 1_000_000)] {
        let started = Instant::now();
        for id in from..to {
            std::fs::File::create_new(folder.join(format!("Отчет_{id:07}.txt"))).unwrap();
        }
        let created = started.elapsed();
        let location = Location::fs(folder.clone());
        let started = Instant::now();
        app.go(side, location.clone(), Some("Отчет_0499999.txt"));
        let call = started.elapsed();
        assert_eq!(app.atab().loading.as_ref(), Some(&location));
        let mut applied = Duration::ZERO;
        while app.atab().loading.is_some() {
            assert!(started.elapsed() < Duration::from_secs(120));
            let tick = Instant::now();
            app.poll_background(&ctx);
            applied = applied.max(tick.elapsed());
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(app.atab().loc, location);
        assert_eq!(app.atab().entries.len(), to + 1);
        assert_eq!(app.atab().cursor_entry().unwrap().name, "Отчет_0499999.txt");
        let ready = started.elapsed();
        let start = Instant::now();
        let mut frame = eframe::Frame::_new_kittest();
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1600., 900.),
                )),
                ..Default::default()
            },
            |ui| eframe::App::ui(&mut app, ui, &mut frame),
        );
        output.textures_delta.clear();
        std::hint::black_box(ctx.tessellate(output.shapes, output.pixels_per_point));
        println!(
            "disk {to}: create={created:?}, return={call:?}, ready={ready:?}, max_poll={applied:?}, first_frame={:?}",
            start.elapsed()
        );
    }
    drop(app);
    dir.close().unwrap();
}

fn rows(count: usize) -> Vec<FileEntry> {
    let mut entries = Vec::with_capacity(count + 1);
    entries.push(FileEntry::parent_entry(None, 0));
    for i in 0..count {
        let id = (i * 7919) % count;
        let prefix = [
            "ОТЧЕТ_КОНТРОЛЯ",
            "Отчет_Проверка",
            "ΈΛΕΓΧΟΣ_ΟΣ",
            "İnceleme_ölçüm",
            "measure_e\u{301}chantillon",
        ][id % 5];
        let ext = ["log", "txt", "csv"][id % 3];
        entries.push(FileEntry {
            name: format!("{prefix}_{id:08}_результаты_испытания_東京.{ext}"),
            size: (id % 16) as u64,
            is_parent: false,
            is_dir: false,
            ..FileEntry::parent_entry(None, 0)
        });
    }
    entries
}

fn report(count: usize, label: &str, samples: &mut [Duration]) {
    samples.sort_unstable();
    let at =
        |percent: usize| samples[(samples.len() * percent).div_ceil(100) - 1].as_secs_f64() * 1000.;
    println!(
        "{count} {label}: n={} p50={:.3} p95={:.3} p99={:.3} ms",
        samples.len(),
        at(50),
        at(95),
        at(99)
    );
}

#[test]
#[ignore = "large directory benchmark, run independently"]
fn million_directory_timings() {
    let counts = std::env::var("MCOMMANDER_BENCH_ROWS")
        .ok()
        .map_or_else(|| vec![500_000, 1_000_000], |s| vec![s.parse().unwrap()]);
    for count in counts {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx) = crate::ui::tests::test_app(dir.path(), ViewMode::Full);
        let sort = SortSpec {
            column: SortColumn::Size,
            reverse: false,
        };
        let secondary = [SortSpec {
            column: SortColumn::Ext,
            reverse: true,
        }];
        let mut sorting = Vec::new();
        let mut applying = Vec::new();
        let mut filtering = Vec::new();
        let mut contains = Vec::new();
        let location = app.atab().loc.clone();
        app.atab_mut().sort = sort;
        app.atab_mut().secondary = secondary.to_vec();
        for i in 0..9 {
            let mut entries = rows(count);
            let start = Instant::now();
            vfs::sort_with_secondary(&mut entries, sort, &secondary, DirectorySort::Panel);
            if i != 0 {
                sorting.push(start.elapsed());
            }
            let (tab_id, generation) = app.atab_mut().begin_listing(&location);
            app.bg_tx
                .send(BgMsg::Listed(Listed {
                    resolved: None,
                    branch: None,
                    tab_id,
                    generation,
                    loc: location.clone(),
                    focus: None,
                    target: ListingTarget::Refresh,
                    opts: app.list_opts(),
                    listing: Ok((entries, None)),
                    order: Some(app.atab().sort_order(false)),
                }))
                .unwrap();
            let start = Instant::now();
            app.poll_background(&ctx);
            if i != 0 {
                applying.push(start.elapsed());
            }
            assert_eq!(app.atab().entries.len(), count + 1);
            let tab = app.atab_mut();
            for query in ["отчет_кон", "отчет_п", "έλεγχος_ος", "i\u{307}nceleme"]
            {
                let start = Instant::now();
                tab.set_search_text(query.into(), Default::default());
                assert_eq!(std::hint::black_box(tab.stats()).total_files, count / 5);
                if i != 0 {
                    filtering.push(start.elapsed());
                }
            }
            for (query, expected) in [
                ("*испытания", count),
                ("*олимпиада", 0),
                ("*результаты*東京", count),
            ] {
                let start = Instant::now();
                tab.set_search_text(query.into(), Default::default());
                assert_eq!(std::hint::black_box(tab.stats()).total_files, expected);
                if i != 0 {
                    contains.push(start.elapsed());
                }
            }
            tab.set_search_text(String::new(), Default::default());
        }
        report(count, "sort size/ext/name", &mut sorting);
        report(count, "apply sorted refresh", &mut applying);
        report(count, "unicode prefix", &mut filtering);
        report(count, "unicode contains/wildcard", &mut contains);
    }
}

#[test]
#[ignore = "large Brief frame and navigation benchmark"]
fn brief_frame_timings() {
    fn draw(app: &mut App, ctx: &egui::Context) -> Duration {
        let start = Instant::now();
        let mut frame = eframe::Frame::_new_kittest();
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1600., 900.),
                )),
                ..Default::default()
            },
            |ui| eframe::App::ui(app, ui, &mut frame),
        );
        output.textures_delta.clear();
        std::hint::black_box(ctx.tessellate(output.shapes, output.pixels_per_point));
        start.elapsed()
    }
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("small");
    std::fs::create_dir(&dest).unwrap();
    let (mut app, ctx) = crate::ui::tests::test_app(dir.path(), ViewMode::Full);
    app.cfg.refresh.changes = false;
    app.update_watches();
    app.cfg.show_file_icons = false;
    app.cfg.panel_formats.separate_extension = true;
    let side = app.active;
    app.atab_mut().view = ViewMode::Brief;
    draw(&mut app, &ctx);
    for count in [1_000, 100_000, 1_000_000] {
        for _ in 0..3 {
            app.go(side, Location::fs(dir.path()), None);
            let tab = app.atab_mut();
            tab.entries = rows(count).into();
            tab.loaded_at = Instant::now();
            let cold = draw(&mut app, &ctx);
            let hot = draw(&mut app, &ctx);
            assert_eq!(app.atab().entries.len(), count + 1);
            let start = Instant::now();
            app.go(side, Location::fs(&dest), None);
            let leave = start.elapsed();
            assert!(app.atab().loading.is_none());
            assert_eq!(app.atab().entries.len(), 1);
            println!("rows {count} Brief cold={cold:?} next={hot:?} to_empty={leave:?}");
        }
    }
}

fn wait_for_input(app: &mut App, ctx: &egui::Context) -> Duration {
    let start = Instant::now();
    let mut longest = Duration::ZERO;
    while app.atab().sorting() || app.quick.as_ref().is_some_and(|q| q.pending.is_some()) {
        assert!(start.elapsed() < Duration::from_secs(30));
        let tick = Instant::now();
        app.poll_background(ctx);
        longest = longest.max(tick.elapsed());
        std::thread::sleep(Duration::from_millis(1));
    }
    longest
}

#[test]
fn interactive_sort_and_quick_filter_keep_cursor_marks_and_original_storage() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ctx) = crate::ui::tests::test_app(dir.path(), ViewMode::Full);
    let tab = app.atab_mut();
    tab.entries = rows(40_000).into();
    let original = tab.entries.as_ptr();
    tab.set_cursor(701);
    tab.toggle(701);
    let marked = tab.entries[701].name.clone();
    let reader = tab.entries.shared();
    app.exec(&ctx, Cmd::SortBy(SortColumn::Size));
    assert!(app.atab().sorting());
    app.exec(&ctx, Cmd::ReverseSort);
    // Keep a second reader alive after sorting has finished.
    let deadline = Instant::now() + Duration::from_secs(10);
    while Arc::strong_count(&reader) > 2 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    app.poll_background(&ctx);
    assert!(app.atab().sorting());
    assert_eq!(app.atab().entries.as_ptr(), original);
    drop(reader);
    wait_for_input(&mut app, &ctx);
    let tab = app.atab();
    assert!(tab.entries.iter().skip(1).is_sorted_by_key(|e| e.size));
    assert_eq!(tab.cursor_entry().unwrap().name, marked);
    assert!(tab.cursor_entry().unwrap().selected.get());
    let mut sorted: Vec<_> = tab.entries.iter().map(|e| e.name.clone()).collect();
    app.cfg.filter_while_searching = true;
    app.quick_type("от");
    app.quick_type("чет_к");
    app.exec(&ctx, Cmd::SortBy(SortColumn::Name));
    wait_for_input(&mut app, &ctx);
    assert_eq!(app.atab().stats().total_files, 8_000);
    assert_eq!(app.atab().entries.as_ptr(), original);
    app.quick_type("𐐀");
    wait_for_input(&mut app, &ctx);
    assert_eq!(app.quick.as_ref().unwrap().text, "отчет_к");
    app.quick_backspace();
    wait_for_input(&mut app, &ctx);
    assert_eq!(app.atab().stats().total_files, 16_000);
    let before = app.atab().cursor_entry().unwrap().name.clone();
    app.exec(&ctx, Cmd::SortBy(SortColumn::Size));
    wait_for_input(&mut app, &ctx);
    assert_eq!(app.atab().cursor_entry().unwrap().name, before);
    assert_eq!(app.atab().stats().total_files, 16_000);
    app.exec(&ctx, Cmd::SortBy(SortColumn::Name));
    wait_for_input(&mut app, &ctx);
    sorted[1..].sort_by(|a, b| crate::format::natural_cmp(a, b));
    app.quick_edit(QuickEdit::Clear);
    assert!(app.atab().entries.iter().map(|e| &e.name).eq(&sorted));
    assert_eq!(app.atab().entries.as_ptr(), original);
    assert_eq!(app.atab().stats().sel_files, 1);
    app.quick_type("*олимпиада");
    app.quick_edit(QuickEdit::Clear);
    assert!(app.quick.as_ref().unwrap().pending.is_none());
    assert_eq!(app.atab().entries.len(), 40_001);
}

#[test]
fn selection_during_sort_and_filter_preserves_shared_rows_and_live_totals() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ctx) = crate::ui::tests::test_app(dir.path(), ViewMode::Full);
    app.cfg.filter_while_searching = true;
    let tab = app.atab_mut();
    tab.entries = rows(40_000).into();
    tab.set_cursor(5);
    let reader = tab.entries.shared();
    let original = reader.as_ptr();
    let name = reader[5].name.clone();
    assert_eq!(tab.stats().sel_files, 0);
    app.exec(&ctx, Cmd::SortBy(SortColumn::Size));
    app.exec(&ctx, Cmd::Select);
    assert_eq!(app.atab().entries.as_ptr(), original);
    assert_eq!(app.atab().stats().sel_bytes, reader[5].size);
    assert_eq!(app.atab().targets(), [5]);
    app.quick_type("отчет");
    let tab = app.atab_mut();
    tab.select_range(0, 7, true);
    assert_eq!(tab.stats().sel_files, 7);
    assert_eq!(tab.stats().sel_bytes, reader[1..=7].iter().map(|e| e.size).sum::<u64>());
    tab.invert(true);
    assert_eq!(tab.stats().sel_files, 39_993);
    tab.select_all(false, true);
    assert_eq!(tab.stats().sel_bytes, 0);
    tab.select_mask("*.txt", true, None);
    assert!(tab.stats().sel_files > 0);
    tab.select_all(false, true);
    tab.toggle(5);
    assert_eq!(tab.entries.as_ptr(), original);
    drop(reader);
    wait_for_input(&mut app, &ctx);
    let tab = app.atab();
    assert_eq!(tab.entries.as_ptr(), original);
    assert_eq!(tab.stats().total_files, 16_000);
    assert_eq!(tab.stats().sel_files, 1);
    assert_eq!(tab.entries[tab.targets()[0]].name, name);
    assert!(tab.entries.iter().skip(1).is_sorted_by_key(|e| std::cmp::Reverse(e.size)));
}

#[test]
#[ignore = "million row selection latency, run alone"]
fn shared_selection_timings() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ctx) = crate::ui::tests::test_app(dir.path(), ViewMode::Full);
    for count in [500_000, 1_000_000] {
        let tab = app.atab_mut();
        tab.entries = rows(count).into();
        tab.set_cursor(1);
        assert_eq!(tab.stats().total_files, count);
        // Hold the same snapshot as a slow sort, independently of worker scheduling.
        let reader = tab.entries.shared();
        let start = Instant::now();
        app.exec(&ctx, Cmd::Select);
        let insert = start.elapsed();
        let stats = app.atab().stats();
        let elapsed = start.elapsed();
        assert_eq!(stats.sel_files, 1);
        let same = reader.as_ptr() == app.atab().entries.as_ptr();
        println!("{count} Insert={insert:?} with_footer={elapsed:?} shared={same} row={} B", std::mem::size_of::<FileEntry>());
        std::thread::sleep(Duration::from_millis(80));
        drop(reader);
    }
}

#[test]
#[ignore = "million row keyboard latency, run alone"]
fn interactive_panel_timings() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ctx) = crate::ui::tests::test_app(dir.path(), ViewMode::Full);
    app.cfg.refresh.changes = false;
    app.update_watches();
    app.atab_mut().entries = rows(1_000_000).into();
    app.cfg.filter_while_searching = true;
    for query in ["", "отчет_к", "*олимпиада", "*испытания"] {
        let start = Instant::now();
        if query.is_empty() {
            app.exec(&ctx, Cmd::SortBy(SortColumn::Size));
        } else {
            app.quick_type(query);
        }
        let input = start.elapsed();
        let longest = wait_for_input(&mut app, &ctx);
        println!(
            "input {query:?} dispatch={input:?} max_poll={longest:?} total={:?} visible={}",
            start.elapsed(),
            app.atab().entries.len()
        );
        if query == "*олимпиада" {
            assert_eq!(app.atab().search_text, "*ол");
            assert_eq!(app.atab().entries.len(), 200_001);
        }
        if !query.is_empty() {
            app.quick_edit(QuickEdit::Clear);
        }
    }
}

#[test]
fn rejected_paste_matches_typing_and_reuses_the_last_scan() {
    let cancel = AtomicBool::new(false);
    let mut list = rows(1_100);
    let mut add = |name: &str| list.push(FileEntry {
        name: name.into(), is_parent: false, is_dir: false, ..FileEntry::parent_entry(None, 0)
    });
    for name in ["aaab.txt", "İx", "ΟΣ", "ΟΣα", "zzxy", "東京", "e\u{301}"] { add(name); }
    let list = crate::panel::Entries::from(list);
    let mut text = String::new();
    let mut flags = Vec::new();
    validate_quick_input(&list, &mut text, "*олимпиада", QuickMatch::default(), &cancel, Some(&mut flags));
    assert_eq!(text, "*ол");
    assert_eq!(flags.len(), list.len());
    assert_eq!(flags.iter().filter(|&&b| b).count(), 221);
    for beginning in [true, false] {
        for exact_end in [true, false] {
            let m = QuickMatch { beginning, exact_end };
            for input in ["*олимпиадая", "*aa!b", "xxzzqxy", "*\u{307}!x", "İ!x", "ΟΣxα",
                          "*東京!!", "e!\u{301}", "aa!b.tx", "*а!?*т", "𐐀𐐀", "ZZxY", "*σ!?ς", "*ο!ς", "*Ο!Σ", "*ολ!!я"] {
                let mut expected = String::new();
                for c in input.chars() {
                    expected.push(c);
                    let matches = crate::panel::quick_matcher(&expected, m);
                    if !list.iter().any(|e| !e.is_parent && matches(&e.name)) { expected.pop(); }
                }
                text.clear();
                flags.clear();
                validate_quick_input(&list, &mut text, input, m, &cancel, Some(&mut flags));
                assert_eq!(text, expected, "{input} / {m:?}");
                if !flags.is_empty() {
                    let matches = crate::panel::quick_matcher(&text, m);
                    assert!(flags.iter().copied().eq(list.iter().map(|e| e.is_parent || matches(&e.name))));
                }
            }
        }
    }
}

#[test]
fn quick_paste_preserves_pending_input_cursor_marks_and_no_match_policy() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ctx) = crate::ui::tests::test_app(dir.path(), ViewMode::Brief);
    app.atab_mut().entries = rows(40_000).into();
    let original = app.atab().entries.as_ptr();
    app.cmdline = "draft".into();
    let paste = |app: &mut App, text: &str| {
        let input = egui::RawInput { events: vec![Event::Paste(text.into())], ..Default::default() };
        ctx.run_ui(input, |_| app.handle_input(&ctx, &[])).textures_delta.clear();
        wait_for_input(app, &ctx);
        assert_eq!(app.cmdline, "draft");
        assert!(app.pending.is_empty());
        assert_eq!(app.atab().entries.as_ptr(), original);
    };
    app.open_quick(Some(true), None);
    app.quick_type("*о");
    paste(&mut app, "лимпиада\r\nignore");
    assert_eq!(app.atab().search_text, "*ол");
    assert_eq!(app.atab().stats().total_files, 8_000);
    app.atab_mut().toggle(1);
    paste(&mut app, &"я".repeat(4096));
    assert_eq!(app.atab().search_text, "*оля");
    assert_eq!(app.atab().stats().sel_files, 1);
    app.quick_edit(QuickEdit::Clear);
    app.open_quick(Some(false), None);
    paste(&mut app, "*олимпиада");
    assert_eq!(app.quick.as_ref().unwrap().text, "*ол");
    assert_eq!(app.atab().entries.len(), 40_001);
    assert!(app.atab().cursor_entry().unwrap().name.contains("КОНТРОЛЯ"));
    app.cfg.quick_search_allow_no_match = true;
    app.open_quick(Some(true), Some(String::new()));
    paste(&mut app, "*олимпиада");
    assert_eq!(app.atab().search_text, "*олимпиада");
    assert_eq!(app.atab().entries.len(), 1);
    assert!(app.atab().entries[0].is_parent);
}

#[test]
#[ignore = "interactive sort publication latency, run alone"]
fn interactive_sort_timings() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ctx) = crate::ui::tests::test_app(dir.path(), ViewMode::Full);
    app.cfg.refresh.changes = false;
    app.update_watches();
    for count in [100_000, 1_000_000] {
        let tab = app.atab_mut();
        tab.entries = rows(count).into();
        tab.sort = SortSpec::default();
        for filter in ["", "отчет"] {
            let tab = app.atab_mut();
            tab.set_search_text(filter.into(), QuickMatch::default());
            tab.set_cursor(tab.entries.len() - 2);
            let name = tab.cursor_entry().unwrap().name.clone();
            let stats = tab.stats();
            let start = Instant::now();
            app.exec(&ctx, Cmd::SortBy(SortColumn::Size));
            let dispatch = start.elapsed();
            let poll = wait_for_input(&mut app, &ctx);
            let total = start.elapsed();
            let start = Instant::now();
            let tab = app.atab();
            assert_eq!(tab.stats().total_files, stats.total_files);
            let footer = start.elapsed();
            assert_eq!(tab.cursor_entry().unwrap().name, name);
            println!("{count} filter={filter:?} dispatch={dispatch:?} max_poll={poll:?} footer={footer:?} total={total:?}");
        }
        app.atab_mut().set_search_text(String::new(), QuickMatch::default());
    }
}

#[test]
fn interactive_sort_changes_only_indices_and_preserves_filtered_targets() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ctx) = crate::ui::tests::test_app(dir.path(), ViewMode::Brief);
    let tab = app.atab_mut();
    tab.entries = rows(40_000).into();
    let base = tab.entries.as_ptr();
    let original = tab.entries[1].name.clone();
    app.exec(&ctx, Cmd::SortBy(SortColumn::Size));
    wait_for_input(&mut app, &ctx);
    let tab = app.atab_mut();
    assert_eq!(tab.entries.as_ptr(), base);
    assert_eq!(tab.entries.all()[1].name, original);
    assert_ne!(tab.entries[1].name, original);
    tab.set_search_text("отчет".into(), QuickMatch::default());
    tab.toggle(9);
    tab.toggle(97);
    let mut marked = [9, 97].map(|i| tab.entries[i].name.clone());
    tab.set_only_selected(true);
    tab.set_cursor(2);
    let focus = tab.cursor_entry().unwrap().name.clone();
    app.exec(&ctx, Cmd::SortBy(SortColumn::Name));
    wait_for_input(&mut app, &ctx);
    let tab = app.atab_mut();
    marked.sort_by(|a, b| crate::format::natural_cmp(a, b));
    assert_eq!(tab.cursor_entry().unwrap().name, focus);
    assert_eq!(tab.targets(), [1, 2]);
    assert!(tab.entries.iter().skip(1).map(|e| &e.name).eq(&marked));
    assert_eq!(tab.stats().sel_files, 2);
    tab.set_only_selected(false);
    tab.set_search_text(String::new(), QuickMatch::default());
    assert_eq!(tab.entries.len(), 40_001);
    assert!(tab.targets().iter().map(|&i| &tab.entries[i].name).eq(&marked));
    assert!(tab.full_listing().iter().map(|e| &e.name).eq(tab.entries.iter().map(|e| &e.name)));
    assert_eq!(tab.entries.all()[1].name, original);
    assert_eq!(tab.entries.as_ptr(), base);
}
