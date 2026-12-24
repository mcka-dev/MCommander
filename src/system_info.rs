use std::sync::mpsc::{self, Receiver};
use windows::Win32::{
    Foundation::ERROR_SUCCESS,
    NetworkManagement::{
        IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_ROW2, MIB_IF_TABLE2, MIB_IF_TYPE_LOOPBACK},
        Ndis::IfOperStatusUp,
    },
    System::{
        Registry::HKEY_LOCAL_MACHINE,
        SystemInformation::{
            ComputerNameDnsHostname, GetComputerNameExW, GetNativeSystemInfo,
            GetPhysicallyInstalledSystemMemory, GetTickCount64, GlobalMemoryStatusEx,
            MEMORYSTATUSEX, SYSTEM_INFO,
        },
    },
    UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN},
};
use windows::core::{PWSTR, w};

pub(crate) struct Snapshot {
    hardware: Vec<(&'static str, String)>,
    software: Vec<(&'static str, String)>,
    network: Vec<(String, String)>,
}

pub(crate) struct State {
    page: usize,
    receiver: Receiver<Snapshot>,
    snapshot: Option<Snapshot>,
    stopped: bool,
}

impl State {
    pub fn start(ctx: &egui::Context) -> Self {
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = sender.send(Snapshot::read());
            ctx.request_repaint();
        });
        Self {
            page: 0,
            receiver,
            snapshot: None,
            stopped: false,
        }
    }

    pub fn draw(&mut self, ctx: &egui::Context, pal: &crate::theme::Palette) -> bool {
        if self.snapshot.is_none() && !self.stopped {
            match self.receiver.try_recv() {
                Ok(snapshot) => self.snapshot = Some(snapshot),
                Err(mpsc::TryRecvError::Disconnected) => self.stopped = true,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let width = (ctx.content_rect().width() - 48.0).clamp(240.0, 550.0);
        let (close, escape) = crate::dialogs::modal(
            ctx,
            "system-information",
            "System Information",
            pal,
            width,
            |ui| {
                if let Some(snapshot) = &self.snapshot {
                    ui.horizontal(|ui| {
                        for (page, label) in
                            ["Hardware", "Windows", "Network"].into_iter().enumerate()
                        {
                            ui.selectable_value(&mut self.page, page, label);
                        }
                    });
                    ui.separator();
                    egui::Grid::new(("system-information-fields", self.page))
                        .num_columns(2)
                        .striped(true)
                        .show(ui, |ui| match self.page {
                            0 | 1 => {
                                let fields = if self.page == 0 {
                                    &snapshot.hardware
                                } else {
                                    &snapshot.software
                                };
                                for (label, value) in fields {
                                    ui.label(*label);
                                    ui.add(egui::Label::new(value).wrap().selectable(true));
                                    ui.end_row();
                                }
                            }
                            _ => {
                                for (label, value) in &snapshot.network {
                                    ui.label(label);
                                    ui.add(egui::Label::new(value).wrap().selectable(true));
                                    ui.end_row();
                                }
                            }
                        });
                } else if self.stopped {
                    ui.label("System information could not be collected.");
                } else {
                    ui.spinner();
                }
                crate::dialogs::buttons(ui, &["Close"], Some(0)).is_some()
            },
        );
        !(close || escape)
    }
}

fn available(value: Option<String>) -> String {
    value
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "Unavailable".into())
}

fn from_wide(value: &[u16]) -> String {
    String::from_utf16_lossy(value.split(|&unit| unit == 0).next().unwrap_or_default())
}

fn computer_name() -> Option<String> {
    let mut name = [0u16; 256];
    let mut count = name.len() as u32;
    unsafe {
        GetComputerNameExW(
            ComputerNameDnsHostname,
            Some(PWSTR(name.as_mut_ptr())),
            &mut count,
        )
        .ok()?
    };
    Some(from_wide(&name))
}

fn adapters() -> Option<Vec<(String, String)>> {
    struct Table(*mut MIB_IF_TABLE2);
    impl Drop for Table {
        fn drop(&mut self) {
            unsafe { FreeMibTable(self.0.cast()) };
        }
    }

    let mut raw = std::ptr::null_mut();
    if unsafe { GetIfTable2(&mut raw) } != ERROR_SUCCESS || raw.is_null() {
        return None;
    }
    let table = Table(raw);
    let count = unsafe { (*table.0).NumEntries };
    let rows = unsafe {
        // Windows allocates NumEntries rows in the trailing array.
        std::slice::from_raw_parts(
            std::ptr::addr_of!((*table.0).Table).cast::<MIB_IF_ROW2>(),
            count as usize,
        )
    };
    Some(
        rows.iter()
            .filter(|row| row.Type != MIB_IF_TYPE_LOOPBACK)
            .map(|row| {
                let alias = from_wide(&row.Alias);
                let description = from_wide(&row.Description);
                let status = if row.OperStatus == IfOperStatusUp {
                    "Up"
                } else {
                    "Down or unavailable"
                };
                let details = if row.OperStatus == IfOperStatusUp
                    && row.ReceiveLinkSpeed > 0
                    && row.ReceiveLinkSpeed != u64::MAX
                {
                    format!(
                        "{description} · {status} · {} Mbit/s receive",
                        row.ReceiveLinkSpeed / 1_000_000
                    )
                } else {
                    format!("{description} · {status}")
                };
                (alias, details)
            })
            .collect(),
    )
}

impl Snapshot {
    fn read() -> Self {
        use crate::win::places::registry_text;
        let windows = |name| {
            registry_text(
                HKEY_LOCAL_MACHINE,
                w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
                name,
            )
        };
        let hardware = |key, name| registry_text(HKEY_LOCAL_MACHINE, key, name);
        let bios = w!(r"HARDWARE\DESCRIPTION\System\BIOS");
        let mut native = SYSTEM_INFO::default();
        let mut memory = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        let mut installed = 0u64;
        unsafe { GetNativeSystemInfo(&mut native) };
        let have_memory = unsafe { GlobalMemoryStatusEx(&mut memory) }.is_ok();
        let installed = unsafe { GetPhysicallyInstalledSystemMemory(&mut installed) }
            .is_ok()
            .then(|| crate::format::human(installed.saturating_mul(1024)));
        let resolution = unsafe {
            (
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        };
        let uptime = unsafe { GetTickCount64() } / 1000;
        let build = windows(w!("CurrentBuildNumber")).and_then(|value| value.parse::<u32>().ok());
        let release = windows(w!("DisplayVersion")).filter(|value| !value.is_empty());
        let product = build.map(|build| match build {
            22_000.. => "Windows 11".to_owned(),
            10_240.. => "Windows 10".to_owned(),
            _ => "Windows".to_owned(),
        });
        let edition = windows(w!("EditionID"));
        let mut network = vec![("Computer name".into(), available(computer_name()))];
        match adapters() {
            Some(adapters) if !adapters.is_empty() => network.extend(adapters),
            Some(_) => network.push(("Network adapters".into(), "No adapters found".into())),
            None => network.push(("Network adapters".into(), "Unavailable".into())),
        }
        Self {
            hardware: vec![
                (
                    "Processor",
                    available(hardware(
                        w!(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0"),
                        w!("ProcessorNameString"),
                    )),
                ),
                (
                    "Logical processors",
                    native.dwNumberOfProcessors.to_string(),
                ),
                (
                    "Manufacturer",
                    available(hardware(bios, w!("SystemManufacturer"))),
                ),
                ("Model", available(hardware(bios, w!("SystemProductName")))),
                ("BIOS version", available(hardware(bios, w!("BIOSVersion")))),
                ("Installed RAM", available(installed)),
                (
                    "Desktop resolution",
                    available(
                        (resolution.0 > 0 && resolution.1 > 0)
                            .then(|| format!("{} × {}", resolution.0, resolution.1)),
                    ),
                ),
                (
                    "Default printer",
                    available(crate::printing::default_printer()),
                ),
            ],
            software: vec![
                ("Windows", available(product)),
                ("Edition", available(edition)),
                ("Version", available(release)),
                ("Build", available(build.map(|value| value.to_string()))),
                (
                    "Available RAM",
                    available(have_memory.then(|| crate::format::human(memory.ullAvailPhys))),
                ),
                (
                    "Memory load",
                    available(have_memory.then(|| format!("{}%", memory.dwMemoryLoad))),
                ),
                (
                    "Commit limit",
                    available(have_memory.then(|| crate::format::human(memory.ullTotalPageFile))),
                ),
                (
                    "Uptime",
                    format!(
                        "{}d {:02}h {:02}m",
                        uptime / 86400,
                        uptime % 86400 / 3600,
                        uptime % 3600 / 60
                    ),
                ),
                (
                    "Temporary folder",
                    std::env::temp_dir().display().to_string(),
                ),
            ],
            network,
        }
    }
}

#[test]
fn p3_system_information_reads_windows_with_explicit_unavailable_values() {
    let snapshot = Snapshot::read();
    assert!(
        snapshot
            .hardware
            .iter()
            .any(|(label, value)| *label == "Logical processors"
                && value.parse::<u32>().unwrap() > 0)
    );
    assert!(
        snapshot
            .software
            .iter()
            .any(|(label, value)| *label == "Build" && value.parse::<u32>().unwrap() >= 10_240)
    );
    assert!(
        snapshot
            .network
            .iter()
            .any(|(label, value)| label == "Computer name" && !value.is_empty())
    );
    assert_eq!(available(None), "Unavailable");
    assert_eq!(available(Some(" ".into())), "Unavailable");
}
