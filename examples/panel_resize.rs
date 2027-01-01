//! Windows smoke benchmark. Pass a Release executable and optionally --directory.
use std::{
    fs,
    process::Command,
    thread::sleep,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, RECT, WPARAM},
    UI::WindowsAndMessaging::*,
};

fn main_window(pid: u32) -> Option<HWND> {
    let mut previous = None;
    unsafe {
        while let Ok(hwnd) = FindWindowExW(None, previous, None, None) {
            let mut owner = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut owner));
            if owner == pid && IsWindowVisible(hwnd).as_bool() && GetWindowTextLengthW(hwnd) > 0 {
                return Some(hwnd);
            }
            previous = Some(hwnd);
        }
    }
    None
}

fn sweep(hwnd: HWND, width: i32, height: i32, left: bool) {
    let mut ms = Vec::with_capacity(120);
    unsafe {
        SendMessageW(hwnd, WM_ENTERSIZEMOVE, None, None);
    }
    for step in 0i32..140 {
        let offset = 4 * (20 - (step % 40 - 20).abs());
        let x = if left { 16 + offset } else { 16 };
        let start = Instant::now();
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                x,
                16,
                width - offset,
                height,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
            .unwrap();
        }
        let elapsed = start.elapsed().as_secs_f64() * 1000.;
        let mut rect = RECT::default();
        unsafe {
            GetWindowRect(hwnd, &mut rect).unwrap();
        }
        assert_eq!(
            (rect.left, rect.right, rect.bottom),
            (x, x + width - offset, 16 + height)
        );
        if step >= 20 {
            ms.push(elapsed);
        }
        sleep(Duration::from_millis(8).saturating_sub(start.elapsed()));
    }
    let end = Instant::now();
    unsafe {
        SendMessageW(hwnd, WM_EXITSIZEMOVE, None, None);
    }
    let settle = end.elapsed().as_secs_f64() * 1000.;
    ms.sort_by(f64::total_cmp);
    println!(
        "{width}x{height} {} n=120 median={:.3} p95={:.3} p99={:.3} max={:.3} end={settle:.3} ms",
        if left { "left" } else { "right" },
        ms[59],
        ms[113],
        ms[118],
        ms[119]
    );
}

fn main() {
    let exe = std::env::args_os().nth(1).expect("path to mcommander.exe");
    let directory = std::env::args_os()
        .nth(2)
        .is_some_and(|s| s == "--directory");
    unsafe {
        let _ = SetProcessDPIAware();
    }
    let root = tempfile::tempdir().unwrap();
    let files = root.path().join("files");
    fs::create_dir(&files).unwrap();
    let data = if directory {
        files.join("large")
    } else {
        files.clone()
    };
    fs::create_dir_all(&data).unwrap();
    let count = if directory { 20_000 } else { 1000 };
    for i in 0..count {
        let k = (i * 7919) % count;
        fs::write(data.join(format!("report_{k:06}.txt")), []).unwrap();
    }
    let ini = root.path().join("test.ini");
    fs::write(&ini, "[left]\nview=brief\n[right]\nview=full\n").unwrap();
    let mut child = Command::new(exe)
        .arg("/N")
        .arg(format!("/I={}", ini.display()))
        .arg(format!("/L={}", files.display()))
        .arg(format!("/R={}", files.display()))
        .arg("--size=800x500")
        .arg(if directory {
            "--keys=Wait:1200,Home,Down,Enter,Wait:1200,Ctrl+R,Wait:1200,Ctrl+S,Text:report_001,Esc,Wait:60000,Exit"
        } else {
            "--keys=Wait:60000,Exit"
        })
        .spawn()
        .unwrap();
    let start = Instant::now();
    let hwnd = loop {
        assert!(start.elapsed().as_secs() < 15 && child.try_wait().unwrap().is_none());
        if let Some(hwnd) = main_window(child.id()) {
            break hwnd;
        }
        sleep(Duration::from_millis(25));
    };
    if directory {
        sleep(Duration::from_millis(600));
        let start = Instant::now();
        let mut ms = Vec::new();
        while start.elapsed() < Duration::from_secs(6) {
            let t = Instant::now();
            unsafe {
                SendMessageW(hwnd, WM_NULL, None, None);
            }
            ms.push(t.elapsed().as_secs_f64() * 1000.);
            sleep(Duration::from_millis(3));
        }
        unsafe {
            PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap();
        }
        assert!(child.wait().unwrap().success());
        assert!(
            fs::read_to_string(ini)
                .unwrap()
                .lines()
                .any(|line| line.starts_with("tab0=") && line.contains(data.to_str().unwrap())),
            "navigation failed"
        );
        ms.sort_by(f64::total_cmp);
        println!(
            "WM_NULL {count} files n={} p99={:.3} max={:.3} ms >16ms={}",
            ms.len(),
            ms[(ms.len() * 99).div_ceil(100) - 1],
            ms.last().unwrap(),
            ms.iter().filter(|&&t| t > 16.).count()
        );
        return;
    }
    sleep(Duration::from_millis(1500));
    let large = unsafe {
        (
            GetSystemMetrics(SM_CXSCREEN) - 48,
            GetSystemMetrics(SM_CYSCREEN) - 120,
        )
    };
    for (w, h) in [(1200, 800), large] {
        for left in [true, false] {
            sweep(hwnd, w, h, left);
        }
    }
    unsafe {
        PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap();
    }
    assert!(child.wait().unwrap().success());
}
