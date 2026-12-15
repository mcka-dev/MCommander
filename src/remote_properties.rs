use crate::dialogs;
use crate::format;
use crate::remote::{self, Connection, RemoteKind, RemoteProperties};
use crate::theme::Palette;
use eframe::egui::{self, Context, Label, RichText, Ui};
use std::io;
use std::sync::{Arc, mpsc};

enum Load {
    Pending(mpsc::Receiver<io::Result<RemoteProperties>>),
    Ready(io::Result<RemoteProperties>),
}

pub struct RemotePropertiesDialog {
    path: String,
    load: Load,
}

impl RemotePropertiesDialog {
    pub fn open(ctx: &Context, conn: Arc<Connection>, path: String) -> Self {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let remote_path = path.clone();
        std::thread::spawn(move || {
            let _ = tx.send(conn.with(|fs| fs.properties(&remote_path)));
            ctx.request_repaint();
        });
        Self { path, load: Load::Pending(rx) }
    }

    pub fn draw(&mut self, ctx: &Context, pal: &Palette) -> bool {
        if let Load::Pending(receiver) = &self.load {
            match receiver.try_recv() {
                Ok(result) => self.load = Load::Ready(result),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.load = Load::Ready(Err(io::Error::other("The request stopped unexpectedly")));
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }

        let width = (ctx.content_rect().width() - 48.0).clamp(160.0, 520.0);
        let (choice, escape) = dialogs::modal(ctx, "remote-properties", "Properties", pal, width, |ui| {
            ui.label(RichText::new("Server path").strong());
            ui.add(Label::new(&self.path).wrap().selectable(true));
            ui.add_space(8.0);
            match &self.load {
                Load::Pending(_) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Reading properties from the server…");
                    });
                }
                Load::Ready(Ok(props)) => show_properties(ui, props),
                Load::Ready(Err(error)) => {
                    ui.colored_label(pal.error, "Could not read properties.");
                    ui.add(Label::new(error.to_string()).wrap().selectable(true));
                }
            }
            dialogs::buttons(ui, &["OK"], Some(0))
        });
        !escape && choice.is_none()
    }
}

fn show_properties(ui: &mut Ui, props: &RemoteProperties) {
    let (kind, symbol) = match props.kind {
        Some(RemoteKind::File) => ("File", '-'),
        Some(RemoteKind::Directory) => ("Folder", 'd'),
        Some(RemoteKind::Symlink) => ("Symbolic link", 'l'),
        Some(RemoteKind::CharacterDevice) => ("Character device", 'c'),
        Some(RemoteKind::BlockDevice) => ("Block device", 'b'),
        Some(RemoteKind::Pipe) => ("Named pipe", 'p'),
        Some(RemoteKind::Socket) => ("Socket", 's'),
        None => ("Not reported", '?'),
    };
    let permissions = props.mode.map(|mode| format!("{mode:04o} / {symbol}{}", remote::mode_string(mode)));
    let size = props.size.map(|bytes| format!("{} bytes", format::thousands(bytes)));
    let modified = props.modified.map(format::datetime_secs);
    let value_width = (ui.available_width() - 140.0).max(64.0);
    egui::Grid::new("remote-property-fields").num_columns(2).max_col_width(value_width).spacing([16.0, 4.0]).show(ui, |ui| {
        property_row(ui, "Type", Some(kind));
        property_row(ui, "Owner", props.owner.as_deref());
        property_row(ui, "Group", props.group.as_deref());
        property_row(ui, "Permissions", permissions.as_deref());
        property_row(ui, "Size", size.as_deref());
        property_row(ui, "Last modified (local)", modified.as_deref());
        if let Some(time) = props.accessed {
            property_row(ui, "Last accessed (local)", Some(&format::datetime_secs(time)));
        }
        if let Some(time) = props.created {
            property_row(ui, "Created (local)", Some(&format::datetime_secs(time)));
        }
    });

    if let Some((heading, details)) = &props.details {
        ui.add_space(8.0);
        ui.separator();
        ui.label(RichText::new(*heading).strong());
        ui.add(Label::new(RichText::new(details).monospace()).wrap().selectable(true));
    }
}

fn property_row(ui: &mut Ui, label: &str, value: Option<&str>) {
    ui.label(label);
    ui.add(Label::new(value.unwrap_or("Not reported")).wrap().selectable(true));
    ui.end_row();
}
