//! Edits Unix permissions on selected remote files and folders.

use crate::app::App;
use crate::dialogs;
use crate::panel::Side;
use crate::remote::{self, Connection, JobSession};
use crate::theme::Palette;
use egui::{Context, Id, RichText, Ui};
use std::collections::HashMap;
use std::io;
use std::sync::{Arc, mpsc};

const ALL_BITS: u32 = 0o7777;
const GROUPS: [(&str, [(u32, &str); 4]); 3] = [
    ("Owner", [(0o400, "Read"), (0o200, "Write"), (0o100, "Execute"), (0o4000, "Set user ID")]),
    ("Group", [(0o040, "Read"), (0o020, "Write"), (0o010, "Execute"), (0o2000, "Set group ID")]),
    ("Others", [(0o004, "Read"), (0o002, "Write"), (0o001, "Execute"), (0o1000, "Sticky bit")]),
];

struct ModeChange {
    mask: u32,
    mode: u32,
}

impl ModeChange {
    fn apply(&self, current: Option<u32>) -> io::Result<u32> {
        if self.mask == ALL_BITS {
            return Ok(self.mode);
        }
        let current = current.ok_or_else(|| {
            io::Error::new(io::ErrorKind::Unsupported, "Server did not report permissions. Enter a complete octal mode.")
        })?;
        Ok(((current & !self.mask) | self.mode) & ALL_BITS)
    }
}

struct PermissionEdit {
    initial: [Option<bool>; 12],
    flags: [Option<bool>; 12],
    octal: String,
    typed_mode: bool,
}

impl PermissionEdit {
    fn new(modes: &[Option<u32>]) -> Self {
        let flags = std::array::from_fn(|i| {
            let bit = GROUPS[i / 4].1[i % 4].0;
            let value = modes.first().copied().flatten()? & bit != 0;
            modes.iter().all(|mode| mode.is_some_and(|mode| (mode & bit != 0) == value)).then_some(value)
        });
        Self { initial: flags, flags, octal: Self::display_mode(&flags), typed_mode: false }
    }

    fn display_mode(flags: &[Option<bool>; 12]) -> String {
        if flags.iter().any(Option::is_none) {
            return String::new();
        }
        let mode = Self::bits(flags);
        format!("{mode:03o}")
    }

    fn bits(flags: &[Option<bool>; 12]) -> u32 {
        flags.iter().enumerate().fold(0, |mode, (i, flag)| {
            if *flag == Some(true) { mode | GROUPS[i / 4].1[i % 4].0 } else { mode }
        })
    }

    fn parse_mode(text: &str) -> Option<u32> {
        let text = text.trim();
        if !(3..=4).contains(&text.len()) || !text.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
            return None;
        }
        u32::from_str_radix(text, 8).ok()
    }

    fn toggle(&mut self, i: usize) {
        self.flags[i] = match (self.initial[i], self.flags[i]) {
            (None, Some(false)) => None,
            (_, Some(true)) => Some(false),
            _ => Some(true),
        };
        self.typed_mode = false;
        self.octal = Self::display_mode(&self.flags);
    }

    fn change(&self) -> Option<ModeChange> {
        if self.typed_mode {
            return Self::parse_mode(&self.octal).map(|mode| ModeChange { mask: ALL_BITS, mode });
        }
        let mut mask = 0;
        let mut mode = 0;
        for (i, (&initial, &flag)) in self.initial.iter().zip(&self.flags).enumerate() {
            if let Some(value) = flag.filter(|_| flag != initial) {
                let bit = GROUPS[i / 4].1[i % 4].0;
                mask |= bit;
                if value {
                    mode |= bit;
                }
            }
        }
        Some(ModeChange { mask, mode })
    }

    fn fields(&mut self, ui: &mut Ui, first: bool) {
        ui.columns(3, |columns| {
            for (group, (heading, bits)) in GROUPS.iter().enumerate() {
                let ui = &mut columns[group];
                ui.strong(*heading);
                for (offset, (_, label)) in bits.iter().enumerate() {
                    let i = group * 4 + offset;
                    let flag = self.flags[i];
                    let mut checked = flag == Some(true);
                    if ui.add(egui::Checkbox::new(&mut checked, *label).indeterminate(flag.is_none())).changed() {
                        self.toggle(i);
                    }
                }
            }
        });
        ui.add_space(8.0);
        ui.label("Mixed or unknown permissions stay unchanged unless you edit them.");
        let id = Id::unique("remote-permissions-octal");
        ui.horizontal(|ui| {
            ui.label("Octal mode");
            dialogs::focus_select_modal(ui, id, first, 0, self.octal.len());
            if ui.add(crate::text_edit::field(&mut self.octal, 96.0).id(id).hint_text("e.g. 644")).changed() {
                self.typed_mode = true;
                if let Some(mode) = Self::parse_mode(&self.octal) {
                    self.flags = std::array::from_fn(|i| Some(mode & GROUPS[i / 4].1[i % 4].0 != 0));
                }
            }
        });
        if self.change().is_none() {
            ui.colored_label(ui.visuals().error_fg_color, "Enter three or four octal digits (0–7).");
        }
    }
}

#[derive(Default)]
struct Report {
    changed: usize,
    errors: Vec<String>,
}

fn apply_permissions(conn: &Arc<Connection>, dir: &str, names: &[String], change: &ModeChange) -> io::Result<Report> {
    let mut session = JobSession::open(conn)?;
    let entries: HashMap<_, _> = session.call(|fs| fs.permission_entries(dir))?.into_iter()
        .map(|entry| (entry.name, (entry.mode, entry.is_link))).collect();
    let mut report = Report::default();
    for name in names {
        let target_mode = (|| {
            if name.is_empty() || matches!(name.as_str(), "." | "..") || name.contains('/') {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "Invalid remote name"));
            }
            let &(current, is_link) = entries.get(name).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Item no longer exists"))?;
            if is_link {
                return Err(io::Error::new(io::ErrorKind::Unsupported, "Cannot change permissions on a symbolic link"));
            }
            let mode = change.apply(current)?;
            Ok((current != Some(mode)).then_some(mode))
        })();
        let mode = match target_mode {
            Ok(Some(mode)) => mode,
            Ok(None) => continue,
            Err(error) => {
                report.errors.push(format!("{name}: {error}"));
                continue;
            }
        };
        let path = remote::join(dir, name);
        match session.call(|fs| fs.set_permissions(&path, mode)) {
            Ok(()) => report.changed += 1,
            Err(error) => {
                report.errors.push(format!("{name}: {error}"));
                if conn.params.protocol.is_ftp() && error.kind() == io::ErrorKind::Unsupported {
                    break;
                }
            }
        }
    }
    Ok(report)
}

pub struct RemotePermissions {
    side: Side,
    conn: Arc<Connection>,
    dir: String,
    names: Vec<String>,
    edit: PermissionEdit,
    first: bool,
    worker: Option<mpsc::Receiver<io::Result<Report>>>,
}

impl RemotePermissions {
    pub fn from_panel(app: &App, side: Side) -> Option<Self> {
        let tab = app.tab(side);
        let (conn, dir) = tab.loc.remote()?;
        let (names, modes): (Vec<_>, Vec<_>) = tab.targets().into_iter()
            .map(|i| &tab.entries[i])
            .map(|entry| (entry.name.clone(), entry.mode)).unzip();
        if names.is_empty() {
            return None;
        }
        Some(Self { side, conn: conn.clone(), dir: dir.to_owned(), names, edit: PermissionEdit::new(&modes), first: true, worker: None })
    }

    pub fn draw(&mut self, app: &mut App, ctx: &Context, pal: &Palette) -> bool {
        if let Some(worker) = &self.worker {
            let result = match worker.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Disconnected) => Err(io::Error::other("Permission update stopped unexpectedly")),
                Err(mpsc::TryRecvError::Empty) => {
                    dialogs::modal(ctx, "remote-permissions-progress", "Changing permissions", pal, 330.0, |ui| {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Waiting for the server…");
                        });
                    });
                    return true;
                }
            };
            for side in [self.side, self.side.other()] {
                if app.tab(side).loc.remote().is_some_and(|(conn, dir)| conn == &self.conn && dir == self.dir) {
                    app.refresh(side);
                }
            }
            match result {
                Ok(report) if report.errors.is_empty() => app.toast(format!("Permissions changed on {} item(s)", report.changed)),
                Ok(report) => {
                    let mut text = format!("Permissions changed on {} item(s).", report.changed);
                    for error in report.errors.iter().take(20) {
                        text.push('\n');
                        text.push_str(error);
                    }
                    if report.errors.len() > 20 {
                        text.push_str(&format!("\n… and {} more errors", report.errors.len() - 20));
                    }
                    app.error(text);
                }
                Err(error) => app.error(format!("Could not change permissions.\n{error}")),
            }
            return false;
        }

        let first = std::mem::take(&mut self.first);
        let (choice, esc) = dialogs::modal(ctx, "remote-permissions", "Change permissions", pal, 460.0, |ui| {
            ui.label(RichText::new(format!("{} item(s) on {}", self.names.len(), self.conn.name)).weak());
            ui.add_space(4.0);
            self.edit.fields(ui, first);
            dialogs::buttons(ui, &["OK", "Cancel"], Some(0))
        });
        if esc || choice == Some(1) {
            return false;
        }
        if choice == Some(0) && let Some(change) = self.edit.change() {
            if change.mask == 0 {
                return false;
            }
            let (tx, rx) = mpsc::channel();
            let conn = self.conn.clone();
            let dir = self.dir.clone();
            let names = std::mem::take(&mut self.names);
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(apply_permissions(&conn, &dir, &names, &change));
                ctx.request_repaint();
            });
            self.worker = Some(rx);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_selection_edits_only_explicit_permission_bits() {
        let mut edit = PermissionEdit::new(&[Some(0o4644), Some(0o1755)]);
        assert!(edit.octal.is_empty());
        assert_eq!(edit.change().unwrap().mask, 0);
        edit.toggle(2); // owner execute: mixed -> set
        assert_eq!(edit.change().unwrap().apply(Some(0o4644)).unwrap(), 0o4744);
        assert_eq!(edit.change().unwrap().apply(Some(0o1755)).unwrap(), 0o1755);
        edit.toggle(2); // set -> clear
        assert_eq!(edit.change().unwrap().apply(Some(0o1755)).unwrap(), 0o1655);
        edit.toggle(2); // clear -> unchanged
        assert_eq!(edit.change().unwrap().mask, 0);
    }

    #[test]
    fn complete_octal_mode_can_be_applied_when_the_server_does_not_report_permissions() {
        let mut edit = PermissionEdit::new(&[None]);
        edit.typed_mode = true;
        for invalid in ["", "8", "77777", "+644", "688"] {
            edit.octal = invalid.into();
            assert!(edit.change().is_none());
        }
        edit.octal = "4750".into();
        assert_eq!(edit.change().unwrap().apply(None).unwrap(), 0o4750);
        edit.typed_mode = false;
        edit.toggle(0);
        assert_eq!(edit.change().unwrap().apply(None).unwrap_err().kind(), io::ErrorKind::Unsupported);
    }
}
