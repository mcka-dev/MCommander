use super::*;
use crate::compare_view::{CompareView, Loaded};
use egui::{Context, Event, Key, Modifiers, RawInput};
use std::io::Write;
use std::time::{Duration, Instant};

const GIB: u64 = 1 << 30;
const TIMEOUT: Duration = Duration::from_secs(120);

fn open(ctx: &Context, paths: &[PathBuf; 2]) -> View {
    let start = Instant::now();
    let mut dialog = CompareView::new(ctx, paths.clone());
    let Loaded::Large(view) = dialog.loading.take().unwrap().recv_timeout(TIMEOUT).unwrap().unwrap() else {
        panic!("Expected paged comparison");
    };
    println!("Open first page: {:?}", start.elapsed());
    assert_eq!(view.data.each_ref().map(Vec::len), [(PAGE * WIDTH) as usize; 2]);
    view
}

fn wait(view: &mut View, label: &str, start: Instant) {
    while view.scan.is_some() {
        assert!(start.elapsed() < TIMEOUT, "{label} timed out");
        view.poll();
        if view.scan.is_some() {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    println!("{label}: {:?}", start.elapsed());
}

fn frame(view: &mut View, ctx: &Context, events: Vec<Event>) {
    ctx.run_ui(RawInput { events, ..Default::default() }, |ui| {
        view.draw(ui, &Palette::dark());
    })
    .textures_delta
    .clear();
}

fn check_page_search(view: &mut View, ctx: &Context, row: u64) {
    frame(
        view,
        ctx,
        vec![Event::Key { key: Key::F3, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }],
    );
    let start = Instant::now();
    frame(view, ctx, vec![Event::Text("5A".into())]);
    assert_eq!(view.grid.find.count(), 1);
    println!("HEX page search including UI frame: {:?}", start.elapsed());
    view.set_page(0).unwrap();
    frame(view, ctx, vec![]);
    assert_eq!(view.grid.find.count(), 0);
    view.set_page(row).unwrap();
    frame(view, ctx, vec![]);
    assert_eq!(view.grid.find.count(), 1);
}

fn exercise(size: u64) {
    let dir = tempfile::tempdir_in("target").unwrap();
    let paths = [dir.path().join("Левая сторона.txt"), dir.path().join("Правая сторона.txt")];
    let ctx = Context::default();
    println!("Bytes per file: {size}");
    {
        let block = b"0123456789ABCDE\n".repeat(65536);
        for path in &paths {
            let mut file = File::create(path).unwrap();
            let mut left = size;
            while left > 0 {
                let n = left.min(block.len() as u64);
                file.write_all(&block[..n as usize]).unwrap();
                left -= n;
            }
            file.sync_all().unwrap();
        }
    }
    {
        let mut view = open(&ctx, &paths);
        view.find_first(&ctx);
        std::thread::sleep(Duration::from_millis(5));
        let start = Instant::now();
        let scan = view.scan.take().unwrap();
        scan.cancel.store(true, Ordering::Relaxed);
        assert_eq!(scan.result.recv_timeout(TIMEOUT).unwrap().unwrap_err().kind(), io::ErrorKind::Interrupted);
        println!("Cancel: {:?}", start.elapsed());
        let start = Instant::now();
        view.find_first(&ctx);
        wait(&mut view, "Full equal scan after cancel", start);
        assert!(view.identical && view.selected.is_none(), "{}", view.status);
    }
    let marker = size - 2 * WIDTH;
    {
        let mut file = OpenOptions::new().write(true).open(&paths[1]).unwrap();
        file.seek(SeekFrom::Start(marker)).unwrap();
        file.write_all(b"Z").unwrap();
        file.seek(SeekFrom::End(0)).unwrap();
        file.write_all(b"!").unwrap();
        file.sync_all().unwrap();
    }
    let mut view = open(&ctx, &paths);
    let start = Instant::now();
    view.find_first(&ctx);
    wait(&mut view, "Forward to marker", start);
    assert_eq!(view.selected, Some(marker / WIDTH));
    assert!(!view.identical);
    check_page_search(&mut view, &ctx, marker / WIDTH);
    let mut text = text_comparison(paths.clone(), view.text_index()).unwrap();
    assert!(text.files[1].text.contains('Z'));
    assert!(!text.hunks.is_empty());
    assert!(text.files.iter().all(|d| d.text.len() <= TEXT_WIDTH as usize));
    let start = Instant::now();
    let mut draw = |event| {
        ctx.run_ui(RawInput { events: vec![event], ..Default::default() }, |ui| {
            text.draw(ui, &Palette::dark(), &mut String::new(), true);
        })
        .textures_delta
        .clear();
    };
    draw(Event::Key { key: Key::F3, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
    draw(Event::Text("Z".into()));
    assert_eq!(text.grid.find.count(), 1);
    println!("Text page search including two UI frames: {:?}", start.elapsed());
    for (backwards, row) in [(false, size / WIDTH), (true, marker / WIDTH)] {
        let start = Instant::now();
        view.start(&ctx, backwards);
        wait(&mut view, "Step between marker and tail", start);
        assert_eq!(view.selected, Some(row));
    }
    let start = Instant::now();
    view.start(&ctx, true);
    wait(&mut view, "Reverse to start", start);
    assert_eq!(view.status, "No further difference");
    assert_eq!(view.selected, Some(marker / WIDTH));
}

#[test]
#[ignore = "writes two 1 GiB files and scans both three times"]
fn gigabyte_comparison() {
    exercise(GIB);
}

#[test]
#[ignore = "writes over 8 GiB to verify offsets beyond 32 bits"]
fn gigabyte_comparison_over_4gib() {
    exercise(4 * GIB + TEXT_WIDTH);
}
