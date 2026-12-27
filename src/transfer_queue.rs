use crate::ops::{Dest, OpKind, OpRequest, OverwriteMode, TransferBehavior};
use crate::remote::Cancellation;
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Limits {
    paused: bool,
    kibps: u64,
}

#[derive(Default)]
pub(crate) struct Control {
    limits: Mutex<Limits>,
    changed: Condvar,
}

impl Control {
    pub(crate) fn set(&self, paused: bool, kibps: u64) {
        *self.limits.lock().unwrap() = Limits { paused, kibps };
        self.changed.notify_all();
    }

    pub fn hold(&self, bytes: u64, cancel: &Cancellation) {
        let mut settings = self.limits.lock().unwrap();
        let mut remaining = bytes as f64;
        while !cancel.is_cancelled() {
            if settings.paused {
                settings = self.changed.wait_timeout(settings, Duration::from_millis(100)).unwrap().0;
                continue;
            }
            if remaining <= 0.0 || settings.kibps == 0 { break; }
            let rate = settings.kibps as f64 * 1024.0;
            let delay = Duration::from_secs_f64((remaining / rate).min(0.1));
            let start = Instant::now();
            settings = self.changed.wait_timeout(settings, delay).unwrap().0;
            remaining -= start.elapsed().as_secs_f64() * rate;
        }
    }

    pub fn wake(&self) {
        self.changed.notify_all();
    }
}

#[derive(Default)]
pub(crate) struct Queue {
    tasks: VecDeque<(u64, Request)>,
    overwrite: OverwriteMode,
    pub(crate) last_ticket: u64,
    pub active: Option<u64>,
    pub control: Arc<Control>,
    pub visible: bool,
    paused: bool,
    kibps: u64,
    selected: usize,
}

pub(crate) enum Request {
    File(OpRequest, TransferBehavior),
    Wfx(Box<crate::plugins::filesystem::Transfer>),
}

impl Queue {
    pub(crate) fn enqueue(&mut self, requests: impl IntoIterator<Item = OpRequest>) {
        for request in requests {
            self.enqueue_with_behavior(request, TransferBehavior::default());
        }
    }

    pub(crate) fn enqueue_with_behavior(&mut self, request: OpRequest, behavior: TransferBehavior) {
        self.push(Request::File(request, behavior));
    }

    pub(crate) fn enqueue_wfx(&mut self, transfer: crate::plugins::filesystem::Transfer) {
        self.push(Request::Wfx(Box::new(transfer)));
    }

    fn push(&mut self, request: Request) {
        self.last_ticket += 1;
        self.tasks.push_back((self.last_ticket, request));
    }

    pub(crate) fn tickets_after(&self, marker: u64) -> Vec<u64> {
        self.tasks.iter().map(|(ticket, ..)| *ticket).filter(|&ticket| ticket > marker).collect()
    }

    pub fn next(&mut self) -> Option<(u64, Request)> {
        if self.paused || self.active.is_some() {
            return None;
        }
        let (ticket, mut request) = self.tasks.pop_front()?;
        let overwrite = match &mut request {
            Request::File(request, behavior) => {
                if matches!(request.kind, OpKind::QueueDelay(_)) { behavior.overwrite = Some(OverwriteMode::KeepQueueChoice); }
                &mut behavior.overwrite
            }
            Request::Wfx(transfer) => &mut transfer.options.overwrite,
        };
        if *overwrite == Some(OverwriteMode::KeepQueueChoice) {
            *overwrite = Some(self.overwrite);
        }
        self.selected = self.selected.saturating_sub(1);
        Some((ticket, request))
    }

    pub fn finished(&mut self, job: u64, overwrite: Option<OverwriteMode>) {
        if self.active == Some(job) {
            self.active = None;
            self.overwrite = if self.tasks.is_empty() { OverwriteMode::Ask } else { overwrite.unwrap_or_default() };
        }
    }

    pub fn draw(app: &mut crate::app::App, ctx: &egui::Context) {
        if !app.transfer_queue.visible {
            return;
        }
        let queue = &mut app.transfer_queue;
        let active = queue.active.and_then(|id| app.jobs.iter().find(|job| job.id == id));
        let active_wfx = queue.active.and_then(|id| app.wfx_jobs.iter().find(|(job, _, _)| *job == id));
        let mut open = true;
        let mut add = None;
        let mut abort = false;
        let mut removed = None;
        egui::Window::new("Background transfer manager").open(&mut open).default_width(510.0).show(ctx, |ui| {
            if let Some(job) = active {
                let progress = job.progress();
                ui.label(format!("{} {}", progress.title, progress.current));
                let fraction = |done: u64, total: u64| if total == 0 { 0.0 } else { (done as f32 / total as f32).min(1.0) };
                ui.add(egui::ProgressBar::new(fraction(progress.cur_done, progress.cur_total)));
                ui.add(egui::ProgressBar::new(fraction(progress.bytes_done, progress.bytes_total)));
            } else if active_wfx.is_some() {
                ui.label("WFX transfer in progress");
            }
            egui::ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                for (i, (_, request)) in queue.tasks.iter().enumerate() {
                    let label = match request {
                        Request::File(request, behavior) if behavior.additional_targets.is_empty() => description(request),
                        Request::File(request, behavior) => format!("Copy {} item(s) to {} selected folders",
                            request.sources.len(), behavior.additional_targets.len() + 1),
                        Request::Wfx(transfer) if !transfer.options.additional_targets.is_empty() =>
                            format!("Copy {} WFX item(s) to {} selected folders", transfer.entries.len(),
                                transfer.options.additional_targets.len() + 1),
                        Request::Wfx(transfer) => format!("{} {} WFX item(s) → {}",
                            if transfer.moving { "Move" } else { "Copy" }, transfer.entries.len(), transfer.target.display()),
                    };
                    if ui.selectable_label(i == queue.selected, label).clicked() {
                        queue.selected = i;
                    }
                }
            });
            ui.horizontal_wrapped(|ui| {
                if ui.button(if queue.paused { "Resume" } else { "Pause" }).clicked() {
                    queue.paused = !queue.paused;
                    queue.control.set(queue.paused, queue.kibps);
                }
                ui.label("Limit (KiB/s)");
                if ui.add(egui::DragValue::new(&mut queue.kibps).range(0..=1_000_000)).changed() {
                    queue.control.set(queue.paused, queue.kibps);
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.menu_button("Add", |ui| {
                    if ui.button("Copy or download…").clicked() { add = Some(crate::commands::Cmd::QueueTransfer { moving: false }); ui.close(); }
                    if ui.button("Move…").clicked() { add = Some(crate::commands::Cmd::QueueTransfer { moving: true }); ui.close(); }
                });
                let selected = queue.selected;
                let exists = selected < queue.tasks.len();
                if ui.add_enabled(exists && selected > 0, egui::Button::new("Up")).clicked() {
                    queue.tasks.swap(selected, selected - 1);
                    queue.selected -= 1;
                }
                if ui.add_enabled(exists && selected + 1 < queue.tasks.len(), egui::Button::new("Down")).clicked() {
                    queue.tasks.swap(selected, selected + 1);
                    queue.selected += 1;
                }
                if ui.add_enabled(exists, egui::Button::new("Remove")).clicked() {
                    removed = queue.tasks.remove(selected).map(|(ticket, ..)| ticket);
                    queue.selected = selected.min(queue.tasks.len().saturating_sub(1));
                }
                abort = ui.add_enabled(active.is_some() || active_wfx.is_some(), egui::Button::new("Cancel active")).clicked();
            });
        });
        queue.visible = open;
        if abort && let Some(job) = active { job.cancel(); }
        if abort && let Some((_, cancel, _)) = active_wfx { cancel.store(true, std::sync::atomic::Ordering::Relaxed); }
        if let Some(ticket) = removed { app.update_button_chain_ticket(ticket, None); }
        if let Some(cmd) = add {
            app.pending.push(cmd);
        }
    }
}

pub(crate) fn description(request: &OpRequest) -> String {
    if let OpKind::WebDownload(download) = &request.kind {
        return format!("Download → {}", download.target.display());
    }
    if let OpKind::QueueDelay(milliseconds) = request.kind {
        return format!("Wait {milliseconds} ms");
    }
    let moving = matches!(request.kind, OpKind::Move | OpKind::VerifiedTransfer { moving: true } | OpKind::FilteredTransfer { moving: true, .. });
    let target = match &request.dest {
        Some(Dest::Dir(path)) => path.display().to_string(),
        Some(Dest::Archive { archive, inner }) => format!("{}\\{inner}", archive.display()),
        Some(Dest::Remote { conn, dir }) => format!("{}{dir}", conn.url_prefix()),
        None => String::new(),
    };
    format!("{} {} item(s) → {target}", if moving { "Move" } else { "Copy" }, request.sources.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_starts_one_job_at_a_time_and_keeps_captured_targets() {
        let request = |path: &str| OpRequest { kind: OpKind::Copy, sources: vec![], dest: Some(Dest::Dir(path.into())), mask: "*.*".into() };
        let mut queue = Queue::default();
        queue.enqueue([request(r"C:\a"), request(r"D:\b"), request(r"E:\c")]);
        queue.paused = true;
        assert!(queue.next().is_none());
        queue.tasks.swap(0, 1);
        queue.tasks.remove(2);
        queue.paused = false;
        let (ticket, Request::File(next, _)) = queue.next().unwrap() else { panic!("expected file request") };
        assert_eq!(ticket, 2);
        assert_eq!(next.dest, request(r"D:\b").dest);
        queue.active = Some(12);
        assert!(queue.next().is_none());
        queue.finished(13, None);
        assert!(queue.next().is_none());
        queue.finished(12, None);
        let (_, Request::File(next, _)) = queue.next().unwrap() else { panic!("expected file request") };
        assert_eq!(next.dest, request(r"C:\a").dest);
        assert!(queue.next().is_none());
    }

    #[test]
    fn overwrite_mode_zero_keeps_the_queue_choice_and_one_resets_it() {
        let mut queue = Queue::default();
        let request = OpRequest { kind: OpKind::Copy, sources: vec![], dest: None, mask: "*.*".into() };
        for mode in [OverwriteMode::Replace, OverwriteMode::KeepQueueChoice, OverwriteMode::Ask] {
            queue.enqueue_with_behavior(request.clone(), TransferBehavior { overwrite: Some(mode), ..Default::default() });
        }
        let (_, Request::File(_, behavior)) = queue.next().unwrap() else { panic!("expected file request") };
        assert_eq!(behavior.overwrite, Some(OverwriteMode::Replace));
        queue.active = Some(1);
        queue.finished(1, Some(OverwriteMode::Replace));
        let (_, Request::File(_, behavior)) = queue.next().unwrap() else { panic!("expected file request") };
        assert_eq!(behavior.overwrite, Some(OverwriteMode::Replace));
        queue.active = Some(2);
        queue.finished(2, Some(OverwriteMode::Replace));
        let (_, Request::File(_, behavior)) = queue.next().unwrap() else { panic!("expected file request") };
        assert_eq!(behavior.overwrite, Some(OverwriteMode::Ask));
    }

    #[test]
    fn throttle_pauses_a_running_worker_and_cancel_releases_it() {
        let control = Arc::new(Control::default());
        let cancel = Arc::new(Cancellation::default());
        control.set(true, 0);
        let (send, receive) = std::sync::mpsc::channel();
        let worker_control = control.clone();
        let worker_cancel = cancel.clone();
        let worker = std::thread::spawn(move || {
            worker_control.hold(1024, &worker_cancel);
            send.send(()).unwrap();
        });
        assert!(receive.recv_timeout(Duration::from_millis(30)).is_err());
        cancel.cancel();
        control.wake();
        receive.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();

        control.set(false, 20);
        let started = Instant::now();
        control.hold(1024, &Cancellation::default());
        assert!(started.elapsed() >= Duration::from_millis(45));
    }
}
