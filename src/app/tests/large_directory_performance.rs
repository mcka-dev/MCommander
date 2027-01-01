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
        .send(BgMsg::LocalListed {
            tab_id,
            generation,
            loc,
            focus: None,
            target: ListingTarget::Refresh,
            opts: app.list_opts(),
            entries: listing,
            order,
        })
        .unwrap();
    let started = Instant::now();
    while app.atab().loading.is_some() {
        assert!(started.elapsed() < Duration::from_secs(10));
        app.poll_background(&ctx);
        std::thread::sleep(Duration::from_millis(1));
    }
    let tab = app.atab();
    assert_eq!(tab.cursor_entry().unwrap().name, mark);
    assert!(tab.cursor_entry().unwrap().selected);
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
                .send(BgMsg::LocalListed {
                    tab_id,
                    generation,
                    loc: location.clone(),
                    focus: None,
                    target: ListingTarget::Refresh,
                    opts: app.list_opts(),
                    entries,
                    order: app.atab().sort_order(false),
                })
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
