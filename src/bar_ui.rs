//! The button bars on screen: drawing, clicks, files dropped on buttons,
//! running a button, and the "Change button bar" dialog.

use crate::app::{App, PopupItem};
use crate::buttonbar::{Action, BarButton, BarKind, ButtonBar, IconSource, Step};
use crate::commands::Cmd;
use crate::paint_icons::{self, Icon};
use crate::panel::Side;
use crate::vfs::Location;
use egui::{Color32, CursorIcon, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use std::path::{Path, PathBuf};
use std::collections::VecDeque;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use std::time::{Duration, Instant};

/// A program waiting to be started (after "?" parameters were edited).
pub struct PendingRun {
    pub program: String,
    pub args: String,
    pub dir: Option<PathBuf>,
    /// SW_ value.
    pub show: i32,
    pub admin: bool,
    pub list_file: Option<PathBuf>,
    /// Focus the parameters field (first frame of the "?" dialog).
    pub focus: bool,
}

pub(crate) struct CommandChain {
    steps: VecDeque<Step>,
    params: String,
    other_path: String,
    dropped: Vec<PathBuf>,
    alias: Option<String>,
    wait: Option<ChainWait>,
    following: Option<Box<CommandChain>>,
}

pub(crate) struct ConfirmationChain {
    chain: CommandChain,
    side: Side,
    tabs: [(u64, crate::vfs::Location); 2],
}

impl ConfirmationChain {
    pub(crate) fn matches(&self, app: &App) -> bool {
        self.side == app.active && self.tabs == app.chain_tabs()
    }
}

pub(crate) struct ChainWork {
    job: u64,
    ticket: u64,
}

enum ChainWait {
    Timer { until: Instant, side: Side, tab: u64 },
    Listing { side: Side, active: Side, tab: u64, generation: u64 },
    Connection { side: Side },
    Selection { token: Arc<AtomicBool>, side: Side, listings: [(u64, u64, Instant); 2] },
    Jobs { pending: Vec<u64>, tickets: Vec<u64>, side: Side, tabs: [(u64, crate::vfs::Location); 2], failed: bool },
}

impl App {
    pub(crate) fn focus_button_bar(&mut self, ctx: &egui::Context, kind: BarKind) {
        let visible = match kind { BarKind::Main => self.cfg.show_toolbar, BarKind::Vertical => self.cfg.show_middle_bar };
        if !visible { return; }
        self.bar_focus = self.bars[kind.index()].buttons.iter().position(|button| button_state(self, button).1
            && !button.is_separator() && !button.is_break()).map(|index| (kind, index));
        if self.bar_focus.is_some() {
            self.focus = crate::app::MainFocus::Panel;
            ctx.memory_mut(|memory| {
                if let Some(id) = memory.focused() { memory.surrender_focus(id); }
            });
        }
    }

    pub(crate) fn handle_bar_keys(&mut self, ctx: &egui::Context) -> bool {
        let Some((kind, index)) = self.bar_focus else { return false; };
        if !self.main_input_available() || ctx.input(|input| input.pointer.any_pressed()) {
            self.bar_focus = None;
            return false;
        }
        use egui::{Key, Modifiers};
        let key = ctx.input_mut(|input| [
            Key::Escape, Key::Tab, Key::ArrowLeft, Key::ArrowRight, Key::ArrowUp, Key::ArrowDown,
            Key::Home, Key::End, Key::Enter, Key::Space,
        ].into_iter().find(|&key| input.consume_key(Modifiers::NONE, key)));
        let Some(key) = key else { return false; };
        match key {
            Key::Escape | Key::Tab => self.bar_focus = None,
            Key::Enter | Key::Space => {
                if let Some(button) = self.bars[kind.index()].buttons.get(index).filter(|button| button_state(self, button).1) {
                    self.bar_anchor = self.bar_hits.iter().find(|(bar, button, _)| *bar == kind && *button == index)
                        .map(|(_, _, rect)| rect.left_bottom());
                    self.pending.push(Cmd::RunButton { button: Box::new(button.clone()), dropped: Vec::new() });
                }
            }
            _ => {
                let candidates = self.bars[kind.index()].buttons.iter().enumerate()
                    .filter(|(_, button)| !button.is_separator() && !button.is_break() && button_state(self, button).1);
                let next = match key {
                    Key::Home => candidates.map(|(i, _)| i).next(),
                    Key::End => candidates.map(|(i, _)| i).next_back(),
                    Key::ArrowLeft | Key::ArrowUp => candidates.map(|(i, _)| i).rfind(|&i| i < index),
                    _ => candidates.map(|(i, _)| i).find(|&i| i > index),
                };
                if let Some(next) = next { self.bar_focus = Some((kind, next)); }
            }
        }
        true
    }
    /// The file a bar is kept in, next to the settings.
    pub fn bar_file(&self, kind: BarKind) -> PathBuf {
        self.active_bar_files[kind.index()].clone().unwrap_or_else(|| self.default_bar_file(kind))
    }

    fn default_bar_file(&self, kind: BarKind) -> PathBuf {
        self.cfg.file.parent().map(Path::to_path_buf).unwrap_or_default().join(kind.file_name())
    }

    pub(crate) fn open_named_bar(&mut self, name: &str, kind: BarKind, popup: bool) {
        let expanded = crate::vfs::expand_env(name);
        let file = if name == "*" {
            self.default_bar_file(kind)
        } else if expanded.starts_with(".\\") || expanded.starts_with("./") {
            self.atab().loc.host_dir().unwrap_or_default().join(&expanded)
        } else {
            let path = PathBuf::from(&expanded);
            if path.is_absolute() { path } else { self.default_bar_file(kind).with_file_name(path) }
        };
        if popup {
            self.open_sub_bar(&file);
        } else {
            let bar = if name == "*" && !file.exists() { Ok(ButtonBar::default_for(kind)) } else { ButtonBar::load(&file) };
            match bar {
                Ok(bar) => {
                    self.active_bar_files[kind.index()] = (name != "*").then_some(file);
                    self.bars[kind.index()] = bar;
                    self.bar_icons.clear();
                }
                Err(error) => self.error(format!("Could not open {}: {error}", file.display())),
            }
        }
    }

    /// Reads both bars (the built-in ones when there is no file yet).
    pub fn load_bars(&mut self) {
        for kind in [BarKind::Main, BarKind::Vertical] {
            self.bars[kind.index()] = ButtonBar::load(&self.bar_file(kind)).unwrap_or_else(|_| ButtonBar::default_for(kind));
        }
        self.bar_icons.clear();
    }

    pub fn set_bar(&mut self, kind: BarKind, bar: ButtonBar) -> bool {
        let file = self.bar_file(kind);
        if let Err(error) = bar.save(&file) {
            self.error(format!("Could not save {}: {error}", file.display()));
            return false;
        }
        self.bars[kind.index()] = bar;
        self.bar_icons.clear();
        true
    }

    /// Copies Total Commander's button bars; returns which were found.
    pub fn import_tc_bars(&mut self, tc_ini: &Path, ini: &crate::ini::Ini) -> Vec<&'static str> {
        let tc_dir = crate::buttonbar::tc_program_dir(ini).unwrap_or_default();
        let mut done = Vec::new();
        for (kind, file) in [BarKind::Main, BarKind::Vertical].into_iter().zip(crate::buttonbar::tc_bar_files(tc_ini, ini)) {
            let Some(file) = file else { continue };
            if let Ok(mut bar) = ButtonBar::load(&file) {
                bar.resolve_commander_path(&tc_dir);
                let previous = self.active_bar_files[kind.index()].take();
                if self.set_bar(kind, bar) {
                    done.push(kind.title());
                } else {
                    self.active_bar_files[kind.index()] = previous;
                }
            }
        }
        done
    }

    /// Placeholder values (`%P`, `%N`, `%S`...) from the two panels.
    pub fn param_context(&self) -> crate::params::Context {
        let info = |side: Side| {
            let tab = self.tab(side);
            let results = matches!(tab.loc, Location::Results { origin: None, .. });
            let dir = match &tab.loc {
                Location::Fs(p) | Location::FsAlias { target: p, .. } => {
                    let s = p.to_string_lossy().into_owned();
                    if s.ends_with('\\') { s } else { format!("{s}\\") }
                }
                Location::Results { .. } => String::new(),
                other => other.display(),
            };
            let name = |e: &crate::vfs::FileEntry| match (&e.full_path, results) {
                (Some(p), true) => p.to_string_lossy().into_owned(),
                (Some(_), false) if tab.branch => e.name_shown().into(),
                _ => e.name.clone(),
            };
            crate::params::PanelInfo {
                dir,
                cursor: tab.cursor_entry().filter(|e| !e.is_parent).map(name),
                selected: tab.entries.iter().filter(|e| e.selected.get()).map(name).collect(),
                archive: match &tab.loc { Location::Archive { archive, .. } => Some(archive.to_string_lossy().into_owned()), _ => None },
            }
        };
        crate::params::Context { source: info(self.active), target: info(self.active.other()), source_is_left: self.active == Side::Left }
    }

    /// Runs a button: internal commands, a sub-bar menu or a program.
    pub fn run_button(&mut self, ctx: &egui::Context, b: BarButton, dropped: Vec<PathBuf>) {
        self.run_button_with_alias(ctx, b, dropped, None);
    }

    pub(crate) fn run_button_with_alias(&mut self, ctx: &egui::Context, b: BarButton, dropped: Vec<PathBuf>, alias: Option<&str>) {
        self.dispatch_button(ctx, b, dropped, alias, false, None);
    }

    pub(crate) fn run_button_as_admin(&mut self, ctx: &egui::Context, button: BarButton) {
        self.dispatch_button(ctx, button, Vec::new(), None, true, None);
    }

    fn dispatch_button(&mut self, ctx: &egui::Context, b: BarButton, dropped: Vec<PathBuf>, alias: Option<&str>, force_admin: bool, following: Option<Box<CommandChain>>) {
        let action = b.action();
        if force_admin && !matches!(action, Action::Program { .. }) {
            return;
        }
        match action {
            Action::Nothing => {}
            Action::SubBar(path) => self.open_sub_bar(&path),
            Action::Internal(steps) => {
                let unknown: Vec<&str> = steps.iter().filter_map(Step::error_label).collect();
                if !unknown.is_empty() {
                    self.error(format!("{} is not available in MCommander (yet).", unknown.join(", ")));
                    return;
                }
                let has_cd = steps.iter().any(|step| matches!(step, Step::Cd(_)));
                self.advance_button_chain(ctx, CommandChain { steps: steps.into(), params: b.params,
                    other_path: if has_cd { crate::vfs::expand_env(b.path.trim()) } else { String::new() },
                    dropped, alias: alias.map(str::to_owned), wait: None, following });
                return;
            }
            Action::Program { mut program, mut args, admin } => {
                let show = match b.iconic {
                    1 => 7,  // SW_SHOWMINNOACTIVE
                    -1 => 3, // SW_SHOWMAXIMIZED
                    _ => 1,  // SW_SHOWNORMAL
                };
                let start = crate::vfs::expand_env(b.path.trim().trim_matches('"'));
                let dir = if start.is_empty() { self.atab().loc.host_dir() } else { Some(PathBuf::from(start)) };
                // A toolbar can store the entire file name in Command and all arguments in Parameters.
                let command = b.cmd.trim().trim_start_matches('*').trim_start();
                if !args.is_empty() && !command.contains('"') {
                    let name = crate::vfs::expand_env(command);
                    let path = Path::new(&name);
                    let exists = if path.is_absolute() { path.is_file() } else { dir.as_ref().is_some_and(|d| d.join(path).is_file()) };
                    if exists {
                        program = name;
                        args.clear();
                    }
                }
                let (extra, list_file, ask) = if dropped.is_empty() {
                    let context = self.param_context();
                    let e = crate::params::expand_for_launch(&b.params, &context, alias, dir.as_deref());
                    (e.args, e.list_file, e.ask)
                } else {
                    // Dropped files replace the parameters, as in TC.
                    let names: Vec<String> = dropped.iter().map(|p| quote(&p.to_string_lossy())).collect();
                    (names.join(" "), None, false)
                };
                let args = [args.trim(), extra.trim()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" ");
                let run = PendingRun { program, args, dir, show, admin: admin || force_admin, list_file, focus: true };
                if ask {
                    self.dialog = Some(crate::dialogs::Dialog::RunParams(Box::new(run)));
                } else {
                    self.launch(run);
                }
            }
        }
        if let Some(following) = following {
            self.advance_button_chain(ctx, *following);
        }
    }

    fn advance_button_chain(&mut self, ctx: &egui::Context, mut chain: CommandChain) {
        if self.dialog.is_some() {
            if chain.wait.is_some() {
                self.button_chains.push(chain);
            }
            return;
        }
        if let Some(wait) = &chain.wait {
            let pending = match *wait {
                ChainWait::Timer { until, side, tab } => {
                    if self.active != side || self.tab(side).id != tab { return; }
                    ctx.request_repaint_after(until.saturating_duration_since(Instant::now()));
                    Instant::now() < until
                }
                ChainWait::Listing { side, active, tab, generation } => {
                    let current = self.tab(side);
                    if self.active != active || current.id != tab || current.listing_generation != generation || current.error.is_some() {
                        return;
                    }
                    current.loading.is_some()
                }
                ChainWait::Connection { side } => {
                    if self.connecting.is_none() && (self.active != side || self.tab(side).loc.remote().is_none()) { return; }
                    self.connecting.is_some()
                }
                ChainWait::Selection { ref token, side, listings } => {
                    if self.active != side || self.chain_listings() != listings || !Arc::ptr_eq(token, &self.selection_cancel)
                        || token.load(Ordering::Relaxed) || self.selection_result == Some(false)
                    {
                        return;
                    }
                    self.selection_result.is_none()
                }
                ChainWait::Jobs { ref pending, ref tickets, side, ref tabs, failed } => {
                    if failed {
                        self.toast("Command sequence stopped because a file operation did not complete.");
                        return;
                    }
                    if self.active != side || [Side::Left, Side::Right].into_iter().zip(tabs).any(|(side, (id, loc))| {
                        let tab = self.tab(side);
                        tab.id != *id || tab.loading.as_ref().unwrap_or(&tab.loc) != loc
                    }) {
                        return;
                    }
                    !pending.is_empty() || !tickets.is_empty()
                        || [Side::Left, Side::Right].iter().any(|&side| self.tab(side).loading.is_some())
                }
            };
            if pending {
                self.button_chains.push(chain);
                return;
            }
            chain.wait = None;
        }
        while let Some(step) = chain.steps.pop_front() {
            let side = self.active;
            let generation = self.tab(side).listing_generation;
            let tab_id = self.tab(side).id;
            let connecting = self.connecting;
            let work = self.chain_work();
            let selection = Arc::clone(&self.selection_cancel);
            let requires_rename_dialog = matches!(&step, Step::Cmd(Cmd::MultiRenamePreset(_)));
            let requires_job = matches!(&step,
                Step::Cmd(Cmd::FolderOptions { switches, .. }) if switches.go
            ) || matches!(&step, Step::Cmd(Cmd::TransferOptions { switches, .. }) if switches.go);
            match step {
                Step::Wait(ms) if chain.has_continuation() => {
                    let delay = Duration::from_millis(ms);
                    chain.wait = Some(ChainWait::Timer { until: Instant::now() + delay, side, tab: tab_id });
                    ctx.request_repaint_after(delay);
                    self.button_chains.push(chain);
                    return;
                }
                Step::Wait(_) => {}
                Step::Cmd(Cmd::UserCommand { name, params }) => {
                    let params = if params.is_empty() { &chain.params } else { &params };
                    let button = match self.load_user_command(&name, params) {
                        Ok(button) => button,
                        Err(error) => { self.error(error); return; }
                    };
                    let dropped = chain.dropped.clone();
                    let alias = chain.alias.clone();
                    let following = chain.has_continuation().then(|| Box::new(chain));
                    self.dispatch_button(ctx, button, dropped, alias.as_deref(), false, following);
                    return;
                }
                Step::Cmd(Cmd::ZipFromList(spec)) => {
                    let parameters = [spec.trim(), chain.params.trim()].join(" ");
                    let expanded = crate::params::expand_with_alias(&parameters, &self.param_context(), chain.alias.as_deref());
                    self.exec(ctx, Cmd::ZipFromList(expanded.args));
                    if let Some(list) = expanded.list_file {
                        let _ = std::fs::remove_file(list);
                    }
                }
                Step::Cmd(Cmd::SelectBySpec(spec)) => {
                    if !self.select_by_filter(&spec, true, self.cfg.num_plus_selects_dirs) {
                        return;
                    }
                }
                Step::Cmd(Cmd::SelectBySpecOnPanels { spec, flags }) => {
                    if !self.select_on_panels(ctx, &spec, &flags) { return; }
                }
                Step::Cmd(cmd) => self.exec(ctx, cmd),
                Step::Cd(path) => {
                    if !self.goto_typed_path(self.active, &path) { return; }
                }
                Step::Unknown(_) => return,
            }
            if self.dialog.is_some() && !matches!(self.dialog, Some(crate::dialogs::Dialog::WfxBusy(_))) {
                if chain.has_continuation() {
                    let confirmation = ConfirmationChain { chain, side: self.active, tabs: self.chain_tabs() };
                    self.attach_confirmation_chain(confirmation);
                }
                return;
            }
            if requires_rename_dialog { return; }
            if !chain.has_continuation() { continue; }
            let active = self.active;
            let tab = self.tab(active);
            let wait = self.chain_job_wait(work);
            if requires_job && wait.is_none() { return; }
            if wait.is_some() {
                chain.wait = wait;
            } else if !Arc::ptr_eq(&selection, &self.selection_cancel) && self.selection_result.is_none() {
                chain.wait = Some(ChainWait::Selection {
                    token: self.selection_cancel.clone(), side: active, listings: self.chain_listings(),
                });
            } else if self.connecting.is_some() && self.connecting != connecting {
                chain.wait = Some(ChainWait::Connection { side: active });
            } else if tab.loading.is_some() && (tab.id != tab_id || tab.listing_generation != generation) {
                chain.wait = Some(ChainWait::Listing { side: active, active, tab: tab.id, generation: tab.listing_generation });
            }
            if chain.wait.is_some() {
                self.button_chains.push(chain);
                return;
            }
        }
        if !chain.other_path.is_empty() {
            let side = self.active;
            let accepted = self.goto_typed_path(side.other(), &chain.other_path);
            self.active = side;
            if !accepted { return; }
            let other = self.tab(side.other());
            if other.loading.is_some() && chain.following.is_some() {
                chain.other_path.clear();
                chain.wait = Some(ChainWait::Listing {
                    side: side.other(), active: side, tab: other.id, generation: other.listing_generation,
                });
                self.button_chains.push(chain);
                return;
            }
        }
        if let Some(following) = chain.following {
            self.advance_button_chain(ctx, *following);
        }
    }

    pub(crate) fn poll_button_chains(&mut self, ctx: &egui::Context) {
        for chain in std::mem::take(&mut self.button_chains) {
            self.advance_button_chain(ctx, chain);
        }
    }

    pub(crate) fn chain_tabs(&self) -> [(u64, crate::vfs::Location); 2] {
        [Side::Left, Side::Right].map(|side| {
            let tab = self.tab(side);
            (tab.id, tab.loc.clone())
        })
    }

    fn chain_listings(&self) -> [(u64, u64, Instant); 2] {
        [Side::Left, Side::Right].map(|side| {
            let tab = self.tab(side);
            (tab.id, tab.listing_generation, tab.loaded_at)
        })
    }

    pub(crate) fn chain_work(&self) -> ChainWork {
        ChainWork {
            job: self.jobs.last().map_or(0, |job| job.id)
                .max(self.wfx_jobs.iter().map(|(id, _, _)| *id).max().unwrap_or(0)),
            ticket: self.transfer_queue.last_ticket,
        }
    }

    fn chain_job_wait(&self, since: ChainWork) -> Option<ChainWait> {
        let pending: Vec<_> = self.jobs.iter().map(|job| job.id)
            .chain(self.wfx_jobs.iter().map(|(id, _, _)| *id))
            .filter(|&id| id > since.job).collect();
        let tickets = self.transfer_queue.tickets_after(since.ticket);
        if pending.is_empty() && tickets.is_empty() { return None; }
        Some(ChainWait::Jobs { pending, tickets, side: self.active, tabs: self.chain_tabs(), failed: false })
    }

    pub(crate) fn attach_confirmation_chain(&mut self, confirmation: ConfirmationChain) {
        if let Some(dialog) = self.dialog.as_ref()
            && dialog.accepts_command_chain()
        {
            let dialog = Box::new(self.dialog.take().unwrap());
            self.dialog = Some(crate::dialogs::Dialog::ChainStep { dialog, confirmation: Box::new(confirmation) });
        }
    }

    pub(crate) fn finish_chain_confirmation(&mut self, mut confirmation: ConfirmationChain, since: ChainWork, completed: bool) {
        if self.dialog.is_some() && !matches!(self.dialog, Some(crate::dialogs::Dialog::WfxBusy(_))) {
            self.attach_confirmation_chain(confirmation);
        } else if let Some(wait) = self.chain_job_wait(since).or_else(|| completed.then(|| ChainWait::Jobs {
            pending: Vec::new(), tickets: Vec::new(), side: self.active, tabs: self.chain_tabs(), failed: false,
        })) {
            confirmation.chain.wait = Some(wait);
            self.button_chains.push(confirmation.chain);
        }
    }

    pub(crate) fn finish_button_chain_job(&mut self, id: u64, completed: bool) {
        for chain in &mut self.button_chains {
            if let Some(ChainWait::Jobs { pending, failed, .. }) = &mut chain.wait
                && let Some(index) = pending.iter().position(|&job| job == id)
            {
                pending.swap_remove(index);
                *failed |= !completed;
            }
        }
    }

    pub(crate) fn retarget_button_chain_job(&mut self, id: u64, previous: [(u64, crate::vfs::Location); 2]) {
        let next = [Side::Left, Side::Right].map(|side| {
            let tab = self.tab(side);
            (tab.id, tab.loading.as_ref().unwrap_or(&tab.loc).clone())
        });
        for chain in &mut self.button_chains {
            if let Some(ChainWait::Jobs { pending, tabs, .. }) = &mut chain.wait
                && pending.contains(&id) && *tabs == previous
            {
                tabs.clone_from(&next);
            }
        }
    }

    pub(crate) fn update_button_chain_ticket(&mut self, ticket: u64, job: Option<u64>) {
        for chain in &mut self.button_chains {
            if let Some(ChainWait::Jobs { pending, tickets, failed, .. }) = &mut chain.wait
                && let Some(index) = tickets.iter().position(|&id| id == ticket)
            {
                tickets.swap_remove(index);
                if let Some(job) = job { pending.push(job); }
                else { *failed = true; }
            }
        }
    }

    pub fn launch(&mut self, r: PendingRun) {
        let resolved = if r.program.contains(['\\', '/', ':']) {
            let p = PathBuf::from(&r.program);
            match (&r.dir, p.is_relative()) {
                (Some(d), true) if d.join(&p).exists() => d.join(&p),
                _ => p,
            }
        } else {
            crate::win::find_on_path(&r.program, r.dir.as_deref()).unwrap_or_else(|| PathBuf::from(&r.program))
        };
        let prog = resolved.to_string_lossy().into_owned();
        let ext = resolved.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        let result = if (ext == "cmd" || ext == "bat") && !r.admin && crate::win::batch_starts_gui_only(&resolved) {
            // A launcher such as VS Code's code.cmd: no console window.
            crate::win::spawn_hidden("cmd.exe", &format!("/S /C \"\"{prog}\" {}\"", r.args), r.dir.as_deref()).map(|_| None).map_err(|e| e.to_string())
        } else if ext == "exe" && !r.admin && resolved.is_absolute()
            && (prog.starts_with(r"\\?\") || crate::win::is_long_path(&resolved) || r.dir.as_deref().is_some_and(crate::win::is_long_path))
        {
            crate::win::spawn_executable(&resolved, &r.args, r.dir.as_deref(), r.show as u16).map(Some).map_err(|e| e.to_string())
        } else {
            crate::win::shell_execute_ex(self.hwnd, if r.admin { "runas" } else { "open" }, &prog, &r.args, r.dir.as_deref(), r.show)
        };
        match result {
            Ok(process) => match r.list_file {
                Some(f) => crate::win::delete_when_done(process, f),
                None => crate::win::close_process(process),
            },
            Err(e) => {
                if let Some(f) = r.list_file {
                    let _ = std::fs::remove_file(f);
                }
                self.error(format!("Could not run {prog}:\n{e}"));
            }
        }
    }

    /// Shows another bar file as a drop-down menu under the clicked button.
    pub fn open_sub_bar(&mut self, path: &Path) {
        let mut p = path.to_path_buf();
        if p.is_relative() {
            p = self.cfg.file.parent().map(|d| d.join(&p)).filter(|f| f.is_file()).unwrap_or(p);
        }
        let bar = match ButtonBar::load(&p) {
            Ok(b) => b,
            Err(e) => {
                self.error(format!("Could not open the button bar {}:\n{e}", p.display()));
                return;
            }
        };
        let items: Vec<PopupItem> = bar
            .buttons
            .into_iter()
            .filter(|b| !b.is_break())
            .map(|b| {
                if b.is_separator() {
                    PopupItem::separator()
                } else {
                    PopupItem::new(b.label(), "", Cmd::RunButton { button: Box::new(b), dropped: Vec::new() })
                }
            })
            .collect();
        let pos = self.bar_anchor.unwrap_or_else(|| self.list_rects[self.active.index()].left_top());
        self.open_popup_at(items, pos);
    }

    /// The bar button under a screen position.
    pub fn bar_button_at(&self, p: Pos2) -> Option<(BarKind, usize)> {
        self.bar_hits.iter().find(|(_, _, r)| r.contains(p)).map(|(k, i, _)| (*k, *i))
    }

    /// Files dropped on a bar: on a button they are passed to its program;
    /// on an empty spot (or with Shift) they become new buttons. Returns
    /// false when `p` is not on a bar.
    pub fn drop_on_bar(&mut self, ctx: &egui::Context, p: Pos2, files: Vec<PathBuf>, shift: bool) -> bool {
        if files.is_empty() {
            return false;
        }
        if let (Some((kind, i)), false) = (self.bar_button_at(p), shift) {
            let b = self.bars[kind.index()].buttons[i].clone();
            match b.action() {
                Action::Program { .. } => self.run_button(ctx, b, files),
                _ => self.toast("Files can only be dropped on buttons that start a program"),
            }
            return true;
        }
        let Some(kind) = [BarKind::Main, BarKind::Vertical].into_iter().find(|k| self.bar_areas[k.index()].contains(p)) else { return false };
        let at = self.bar_button_at(p).map(|(_, i)| i + 1);
        let mut bar = self.bars[kind.index()].clone();
        let mut pos = at.unwrap_or(bar.buttons.len());
        for f in &files {
            let path = f.to_string_lossy().into_owned();
            let name = f.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let cmd = if path.contains(' ') { format!("\"{path}\"") } else { path.clone() };
            bar.buttons.insert(pos, BarButton { cmd, icon: path, tip: name, ..Default::default() });
            pos += 1;
        }
        if self.set_bar(kind, bar) {
            self.toast(format!("Added {} button(s) to the {}", files.len(), kind.title()));
        }
        true
    }

    pub(crate) fn copy_bar_button(&mut self, kind: BarKind, index: usize, cut: bool, write: impl FnOnce(&str) -> Result<(), String>) {
        let Some(button) = self.bars[kind.index()].buttons.get(index) else { return };
        let Some(text) = button.clipboard_text() else {
            self.error("The button contains fields that cannot be copied as button data.");
            return;
        };
        if let Err(error) = write(&text) {
            self.error(format!("Could not copy the button: {error}"));
            return;
        }
        if cut {
            let mut bar = self.bars[kind.index()].clone();
            bar.buttons.remove(index);
            self.set_bar(kind, bar);
        }
    }

    pub(crate) fn paste_bar_button(&mut self, kind: BarKind, after: Option<usize>, button: BarButton) {
        let mut bar = self.bars[kind.index()].clone();
        if bar.buttons.len() >= crate::buttonbar::MAX_BUTTONS {
            self.error("The button bar is full.");
            return;
        }
        let index = after.filter(|&index| index < bar.buttons.len()).map_or(bar.buttons.len(), |index| index + 1);
        bar.buttons.insert(index, button);
        self.set_bar(kind, bar);
    }

    fn bar_program_dir(&self, button: &BarButton, program: &str) -> Option<String> {
        let start = crate::vfs::expand_env(button.path.trim().trim_matches('"'));
        if !start.is_empty() {
            return Some(start);
        }
        // BAR files also store unquoted executable paths when parameters are separate.
        let command = crate::vfs::expand_env(button.cmd.trim().trim_start_matches('*').trim());
        let candidate = Path::new(&command);
        let program = Path::new(program);
        let executable_extension = |path: &Path| path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| {
            ["exe", "com", "cmd", "bat", "lnk", "msi", "ps1"].iter().any(|known| ext.eq_ignore_ascii_case(known))
        });
        let full_command = !command.contains('"') && !executable_extension(program)
            && (candidate.is_absolute() || program.parent().is_some_and(|dir| !dir.as_os_str().is_empty()))
            && executable_extension(candidate);
        let path = if full_command { candidate } else { program };
        let parent = path.parent().filter(|dir| !dir.as_os_str().is_empty())?;
        if parent.is_absolute() {
            Some(parent.to_string_lossy().into_owned())
        } else {
            self.atab().loc.host_dir().map(|base| base.join(parent).to_string_lossy().into_owned())
        }
    }

    pub(crate) fn bar_menu_items(&self, kind: BarKind, index: Option<usize>, paste: Option<BarButton>) -> Vec<PopupItem> {
        let mut items = Vec::new();
        if let Some((i, button)) = index.and_then(|i| self.bars[kind.index()].buttons.get(i).map(|button| (i, button))) {
            let action = button.action();
            let (_, enabled) = button_state(self, button);
            if enabled && action != Action::Nothing {
                items.push(PopupItem::new(button.label(), "", Cmd::RunButton { button: Box::new(button.clone()), dropped: Vec::new() }));
                if matches!(action, Action::Program { .. }) {
                    items.push(PopupItem::new("As Administrator", "", Cmd::RunButtonAsAdministrator(Box::new(button.clone()))));
                }
                items.push(PopupItem::separator());
            }
            items.push(PopupItem::new("Change...", "", Cmd::EditBarButton(kind, i)));
            items.push(PopupItem::new("Delete", "", Cmd::DeleteBarButton(kind, i)));
            if let Action::Program { program, .. } = &action
                && let Some(path) = self.bar_program_dir(button, program)
            {
                items.push(PopupItem::new(format!("cd {path}"), "", Cmd::GotoPath(path)));
            }
            items.push(PopupItem::separator());
            items.push(PopupItem::new("Cut", "", Cmd::CopyBarButton { kind, index: i, cut: true }));
            items.push(PopupItem::new("Copy", "", Cmd::CopyBarButton { kind, index: i, cut: false }));
        } else if kind == BarKind::Vertical {
            items.extend((20..=80).step_by(10).map(|left| {
                PopupItem::new(format!("{left}/{}", 100 - left), "", Cmd::SetPanelSplit(left))
            }));
        }
        if let Some(button) = paste {
            if index.is_none() && !items.is_empty() {
                items.push(PopupItem::separator());
            }
            items.push(PopupItem::new("Paste", "", Cmd::PasteBarButton { kind, after: index, button: Box::new(button) }));
        }
        if !items.is_empty() {
            items.push(PopupItem::separator());
        }
        let (what, visible) = match kind {
            BarKind::Main => ("button bar", self.cfg.show_toolbar),
            BarKind::Vertical => ("vertical button bar", self.cfg.show_middle_bar),
        };
        let action = if visible { "Hide" } else { "Show" };
        items.push(PopupItem::new(format!("Change {what}..."), "", Cmd::ConfigureBar(kind)));
        items.push(PopupItem::new(format!("{action} {what}"), "", Cmd::ToggleBar(kind)));
        items
    }

    fn bar_menu(&mut self, kind: BarKind, index: Option<usize>, at: Pos2) {
        let paste = crate::win::clipboard_text_up_to(crate::buttonbar::MAX_CLIPBOARD_UNITS)
            .as_deref().and_then(BarButton::from_clipboard_text);
        self.bar_anchor = Some(at);
        self.open_popup_at(self.bar_menu_items(kind, index, paste), at);
    }
}

impl CommandChain {
    fn has_continuation(&self) -> bool {
        !self.steps.is_empty() || !self.other_path.is_empty() || self.following.is_some()
    }
}

pub(crate) fn command_picker(
    ui: &mut Ui, pal: &crate::theme::Palette, salt: &'static str, filter: &mut String, focus: &mut u8, height: f32,
) -> Option<&'static str> {
    let id = ui.make_persistent_id(salt);
    if *focus > 0 && !ui.is_sizing_pass() {
        *focus -= 1;
        ui.memory_mut(|memory| memory.request_focus(id));
    }
    let search = crate::text_edit::field(filter, ui.available_width()).id(id).hint_text("Find by command name or description");
    let response = ui.add(search);
    let mut matches = crate::navigation::matches(ui, salt, filter);
    let first = matches.next();
    let mut picked = if response.lost_focus() && crate::dialogs::default_enter(ui) { first.map(|entry| entry.name) } else { None };
    crate::dialogs::scroll_panel(ui, pal, salt, height, |ui| {
        egui::Grid::new(id.with("commands")).num_columns(2).spacing([16.0, 2.0]).striped(true).show(ui, |ui| {
            for entry in first.into_iter().chain(matches) {
                if ui.selectable_label(false, entry.name).clicked() {
                    picked = Some(entry.name);
                }
                ui.label(RichText::new(entry.help).weak());
                ui.end_row();
            }
        });
    });
    picked
}

fn quote(s: &str) -> String {
    if s.contains(' ') { format!("\"{s}\"") } else { s.to_string() }
}

/// Paints a button's picture.
pub fn paint_button_icon(app: &mut App, painter: &egui::Painter, rect: Rect, b: &BarButton) {
    let source = cached_icon_source(&mut app.bar_icons, b);
    paint_icon_source(&mut app.icons, painter, rect, source, app.pal.text, app.ppp);
}

pub(crate) fn cached_icon_source(cache: &mut std::collections::HashMap<(String, String), IconSource>, button: &BarButton) -> IconSource {
    let key = (button.icon.clone(), button.cmd.clone());
    cache.entry(key).or_insert_with(|| crate::buttonbar::icon_source(button)).clone()
}

pub(crate) fn paint_icon_source(icons: &mut crate::icons::IconCache, painter: &egui::Painter, rect: Rect, source: IconSource, fg: Color32, scale: f32) {
    let px = (rect.width() * scale).round().max(16.0) as u32;
    let tex = match source {
        IconSource::Painted(icon) => {
            paint_icons::paint(painter, rect, icon, fg);
            return;
        }
        IconSource::File(path, index) => icons.for_resource(&path, index, px),
        IconSource::FileType(ext) => icons.for_file_type(&ext, px),
    };
    match tex {
        Some(t) => {
            painter.image(t, rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        None => paint_icons::paint(painter, rect, Icon::Command, fg.gamma_multiply(0.4)),
    }
}

/// Pressed look and whether the button can be used now.
fn button_state(app: &App, b: &BarButton) -> (bool, bool) {
    match b.action() {
        Action::Internal(steps) => match steps.as_slice() {
            [Step::Cmd(c)] => {
                let on = crate::ui::checked(app, c) == Some(true);
                let enabled = match c {
                    Cmd::HistoryBack => app.atab().can_go_back(),
                    Cmd::HistoryForward => app.atab().can_go_forward(),
                    Cmd::FtpDisconnect => app.atab().loc.remote().is_some() || app.wfx_connection().is_some(),
                    _ => true,
                };
                (on, enabled)
            }
            s => (false, !s.iter().any(|s| matches!(s, Step::Unknown(_)))),
        },
        _ => (false, true),
    }
}

/// One button: hover look, click, right-click menu and tooltip.
fn bar_button(app: &mut App, ui: &mut Ui, rect: Rect, kind: BarKind, index: usize) {
    let b = app.bars[kind.index()].buttons[index].clone();
    let id = egui::Id::unique(("bar-button", kind.index(), index));
    let resp = ui.interact(rect, id, Sense::click());
    app.bar_hits.push((kind, index, rect));
    let (on, enabled) = button_state(app, &b);
    let pal = app.pal.clone();
    let dragging_over = app.drag.as_ref().is_some_and(|d| d.active) && ui.rect_contains_pointer(rect);
    let keyboard_focus = app.bar_focus == Some((kind, index));
    if (enabled && (on || resp.hovered())) || dragging_over || keyboard_focus {
        let fill = if on { pal.pressed } else { pal.hover };
        ui.painter().rect(rect, 2.0, fill, Stroke::new(1.0, if dragging_over || keyboard_focus { pal.accent } else { pal.button_border }), StrokeKind::Inside);
    }
    let mut painter = ui.painter().clone();
    if !enabled {
        painter.multiply_opacity(0.35);
    }
    paint_button_icon(app, &painter, button_icon_rect(kind, rect), &b);
    if matches!(b.action(), Action::SubBar(_)) {
        // Small arrow: this button opens a menu.
        let c = rect.right_bottom() + vec2(-5.0, -5.0);
        painter.add(egui::Shape::convex_polygon(vec![c + vec2(-3.0, -2.0), c + vec2(3.0, -2.0), c + vec2(0.0, 1.5)], pal.text, Stroke::NONE));
    }
    let resp = resp.on_hover_ui(|ui| {
        ui.label(b.tooltip_with(|cmd| {
            let key = crate::shortcuts::effective(app, cmd, crate::commands::shortcut_of(cmd).unwrap_or_default());
            crate::buttonbar::describe_key(cmd, &key)
        }));
    });
    if resp.clicked() && enabled {
        app.bar_anchor = Some(rect.left_bottom());
        app.pending.push(Cmd::RunButton { button: Box::new(b), dropped: Vec::new() });
    }
    if resp.secondary_clicked() {
        let at = resp.interact_pointer_pos().unwrap_or(rect.left_bottom());
        app.bar_menu(kind, Some(index), at);
    }
}

fn button_icon_rect(kind: BarKind, button: Rect) -> Rect {
    let preferred: f32 = match kind {
        BarKind::Main => 22.,
        BarKind::Vertical => 18.,
    };
    let size = preferred.min(button.width().min(button.height()) - 4.);
    Rect::from_center_size(button.center(), vec2(size, size))
}

#[cfg(test)]
#[test]
fn toolbar_icon_fits_inside_the_smallest_button() {
    let min = f32::from(*ButtonBar::BUTTON_SIZES.start());
    let button = Rect::from_center_size(pos2(40., 40.), vec2(min, min));
    for kind in [BarKind::Main, BarKind::Vertical] {
        let icon = button_icon_rect(kind, button);
        assert_eq!(icon.center(), button.center());
        assert_eq!(icon, button.shrink(2.));
    }
}

/// The bar under the main menu; rows break at TC's "-2" entries and wrap
/// when the window is narrow.
pub fn draw_main(app: &mut App, ui: &mut Ui) {
    let pal = app.pal.clone();
    let size = app.bars[0].button_size(BarKind::Main);
    let area = ui.max_rect();
    app.bar_areas[BarKind::Main.index()] = area;
    let bg = ui.interact(area, egui::Id::unique("main-bar-bg"), Sense::click());
    if bg.secondary_clicked() {
        let at = bg.interact_pointer_pos().unwrap_or(area.left_bottom());
        app.bar_menu(BarKind::Main, None, at);
    }
    let mut rows: Vec<Vec<usize>> = vec![Vec::new()];
    for (i, b) in app.bars[0].buttons.iter().enumerate() {
        if b.is_break() {
            rows.push(Vec::new());
        } else {
            rows.last_mut().unwrap().push(i);
        }
    }
    ui.spacing_mut().item_spacing = vec2(1.0, 1.0);
    ui.vertical(|ui| {
        for row in rows {
            ui.horizontal_wrapped(|ui| {
                ui.set_min_height(size);
                for i in row {
                    if app.bars[0].buttons[i].is_separator() {
                        let (r, _) = ui.allocate_exact_size(vec2(9.0, size), Sense::hover());
                        ui.painter().vline(r.center().x, r.y_range().shrink(3.0), Stroke::new(1.0, pal.col_sep));
                        continue;
                    }
                    let (r, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
                    bar_button(app, ui, r, BarKind::Main, i);
                }
            });
        }
    });
}

/// The bar between the panels, from `top` down.
pub fn draw_vertical(app: &mut App, ui: &mut Ui, rect: Rect, top: f32) {
    app.bar_areas[BarKind::Vertical.index()] = rect;
    let size = app.bars[1].button_size(BarKind::Vertical);
    let step = size + 4.0;
    let mut y = top;
    for i in 0..app.bars[1].buttons.len() {
        if app.bars[1].buttons[i].is_spacer() {
            y += step;
            continue;
        }
        let r = Rect::from_center_size(pos2(rect.center().x, y + step / 2.0 - 4.0), vec2(size, size));
        if r.bottom() > rect.bottom() {
            break;
        }
        bar_button(app, ui, r, BarKind::Vertical, i);
        y += step;
    }
}

pub fn draw_middle_horizontal(app: &mut App, ui: &mut Ui, rect: Rect) {
    app.bar_areas[BarKind::Vertical.index()] = rect;
    let size = app.bars[1].button_size(BarKind::Vertical);
    let step = size + 4.0;
    for i in 0..app.bars[1].buttons.len() {
        let x = rect.left() + step * (i as f32 + 0.5);
        let button = Rect::from_center_size(pos2(x, rect.center().y), vec2(size, size));
        if button.right() > rect.right() { break; }
        if !app.bars[1].buttons[i].is_spacer() {
            bar_button(app, ui, button, BarKind::Vertical, i);
        }
    }
}

/// Right-click on the panel divider: split presets and vertical bar actions.
pub fn vertical_bar_menu(app: &mut App, at: Pos2) {
    app.bar_menu(BarKind::Vertical, None, at);
}

// ---- "Change button bar" dialog ------------------------------------------------

pub struct BarEditor {
    pub kind: BarKind,
    pub bar: ButtonBar,
    pub sel: Option<usize>,
    /// Filter text of the command list; `None` while the list is closed.
    pub choose: Option<String>,
    /// Frames left to put the keyboard into the command filter (the click
    /// that opened the list takes focus back once).
    focus_choose: u8,
    /// Icon picker for the icon file is open.
    pub pick_icon: bool,
    preview: Vec<PreviewSlot>,
}

// Keep hit testing fixed while icons slide into their preview positions.
struct PreviewSlot {
    rect: Rect,
    destination: usize,
}

impl PreviewSlot {
    fn sliding_rect(&self, ui: &Ui, index: usize, dest: Rect, started: bool) -> Rect {
        let id = ui.scope_id().with(("bar-slide", index));
        if started {
            ui.ctx().animate_value_with_time(id, 0., 0.);
        }
        // A button crossing a row boundary must not sweep across all other icons.
        if dest.top() != self.rect.top() {
            return dest;
        }
        let dx = dest.left() - self.rect.left();
        let offset = ui.ctx().animate_value_with_time(id, dx, ui.style().animation_time.min(0.12));
        self.rect.translate(vec2(offset, 0.))
    }
}

impl BarEditor {
    pub fn new(kind: BarKind, bar: ButtonBar, sel: Option<usize>) -> BarEditor {
        let sel = sel.or((!bar.buttons.is_empty()).then_some(0));
        BarEditor { kind, bar, sel, choose: None, focus_choose: 0, pick_icon: false, preview: Vec::new() }
    }

    fn insertion_slot(&self, from: usize, at: Pos2) -> Option<usize> {
        // In the gap between icons, use the slot on the source side.
        for (i, slot) in self.preview.iter().enumerate() {
            let mut hit = slot.rect.expand2(vec2(0., 1.));
            if i <= from { hit.min.x -= 2.; }
            if i >= from { hit.max.x += 2.; }
            if hit.contains(at) {
                return (!self.bar.buttons[i].is_spacer()).then_some(i);
            }
        }
        let last = self.preview.last()?.rect;
        if at.x > last.right() && at.y >= last.top() {
            return self.bar.buttons.iter().rposition(|b| !b.is_spacer());
        }
        None
    }

    fn insert_icon(&mut self, from: usize, to: usize, commit: bool) {
        let mut gap = from;
        let mut next = from;
        while next != to {
            next = if next < to { next + 1 } else { next - 1 };
            if self.bar.buttons[next].is_spacer() {
                continue;
            }
            if commit {
                self.bar.buttons.swap(gap, next);
            } else {
                self.preview[next].destination = gap;
            }
            gap = next;
        }
        if commit {
            self.sel = Some(to);
            self.pick_icon = false;
        }
    }

    fn swap_buttons(&mut self, from: usize, to: usize) {
        self.bar.buttons.swap(from, to);
        self.sel = Some(to);
    }
}

fn edit_button_size(ui: &mut Ui, ed: &mut BarEditor) {
    let range = ButtonBar::BUTTON_SIZES;
    let step = ButtonBar::BUTTON_SIZE_STEP;
    let default = ed.kind.default_button_size();
    let current = ed.bar.button_size.unwrap_or(default);
    let mut size = current;
    ui.horizontal(|ui| {
        let label = ui.label("Button size").on_hover_text("Clickable area of every button in this bar.");
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.;
            ui.add(egui::DragValue::new(&mut size).range(range.clone()).speed(step).min_size(vec2(56., 24.)))
                .labelled_by(label.id);
            ui.vertical(|ui| {
                let spacing = ui.spacing_mut();
                spacing.item_spacing.y = 0.;
                spacing.interact_size.y = 12.;
                spacing.button_padding.y = 0.;
                for (symbol, hint, next) in [
                    ("▴", "Increase button size", size.saturating_add(step).min(*range.end())),
                    ("▾", "Decrease button size", size.saturating_sub(step).max(*range.start())),
                ] {
                    let arrow = egui::Button::new(RichText::new(symbol).size(10.)).min_size(vec2(24., 12.));
                    if ui.add_enabled(size != next, arrow).on_hover_text(hint).clicked() {
                        size = next;
                    }
                }
            });
        });
        let size = size.clamp(*range.start(), *range.end());
        if size != current {
            ed.bar.button_size = Some(size);
        }
        if ui.add_enabled(ed.bar.button_size.is_some(), egui::Button::new("Default"))
            .on_hover_text(format!("Reset button size to {default}"))
            .clicked()
        {
            ed.bar.button_size = None;
        }
    });
}

struct DraggedBarButton(usize);

fn paint_dragged_icon(app: &mut App, ui: &Ui, ed: &BarEditor, from: usize, at: Pos2) {
    let ctx = ui.ctx();
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("bar-drag-icon")));
    let size = ed.preview[from].rect.size().min(vec2(32., 32.));
    let bounds = ctx.content_rect().shrink(4.);
    let pos = at + vec2(8., -size.y - 4.);
    let rect = Rect::from_min_size(pos.clamp(bounds.min, (bounds.max - size).max(bounds.min)), size);
    painter.rect_filled(rect.translate(vec2(0., 2.)), 4., Color32::from_black_alpha(54));
    painter.rect(rect, 4., app.pal.face, Stroke::new(1., app.pal.border), StrokeKind::Inside);
    paint_button_icon(app, &painter, button_icon_rect(ed.kind, rect), &ed.bar.buttons[from]);
}

fn draw_bar_preview(app: &mut App, ui: &mut Ui, ed: &mut BarEditor) {
    let pal = app.pal.clone();
    let size = ed.bar.button_size(ed.kind);
    let primary = egui::PointerButton::Primary;
    let mut hovered = None;
    let mut started = false;
    ed.preview.clear();
    egui::Frame::new().fill(pal.bar).stroke(Stroke::new(1.0, pal.border)).inner_margin(4.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing = vec2(2.0, 2.0);
        ui.horizontal_wrapped(|ui| {
            for (index, button) in ed.bar.buttons.iter().enumerate() {
                let spacer = button.is_spacer();
                let width = if spacer { 10.0 } else { size };
                let (_, rect) = ui.allocate_space(vec2(width, size));
                ed.preview.push(PreviewSlot { rect, destination: index });
                let sense = if spacer { Sense::click() } else { Sense::click_and_drag() };
                let id = egui::Id::unique(("bar-preview-button", index));
                let response = ui.interact(rect, id, sense);
                if response.drag_started_by(primary) {
                    egui::DragAndDrop::set_payload(ui.ctx(), DraggedBarButton(index));
                    started = true;
                }
                if response.contains_pointer() {
                    hovered = Some(index);
                }
                if response.clicked() {
                    ed.sel = Some(index);
                    ed.pick_icon = false;
                }
            }
        });
        let ctx = ui.ctx();
        let mut source = egui::DragAndDrop::payload::<DraggedBarButton>(ctx)
            .map(|drag| drag.0).filter(|&i| i < ed.bar.buttons.len());
        let mut target = None;
        if let Some(from) = source {
            if let Some(at) = ctx.pointer_hover_pos().filter(|_| ui.rect_contains_pointer(ui.min_rect().expand(4.))) {
                target = ed.insertion_slot(from, at);
            }
            let released = ui.input(|input| input.pointer.button_released(primary));
            if let Some(to) = target {
                ed.insert_icon(from, to, released);
            }
            if released {
                egui::DragAndDrop::clear_payload(ctx);
                source = None;
            }
        }

        let painter = ui.painter();
        if let Some(from) = source {
            let gap = ed.preview[target.unwrap_or(from)].rect;
            painter.rect(gap, 4., pal.cursor_fill, Stroke::new(1., pal.accent), StrokeKind::Inside);
        }
        for (index, (slot, button)) in ed.preview.iter().zip(&ed.bar.buttons).enumerate() {
            if source == Some(index) {
                continue;
            }
            let mut rect = slot.rect;
            if source.is_some() && !button.is_spacer() {
                rect = slot.sliding_rect(ui, index, ed.preview[slot.destination].rect, started);
            } else if source.is_none() && ed.sel == Some(index) {
                painter.rect(rect, 4., pal.cursor_fill, Stroke::new(1., pal.accent), StrokeKind::Inside);
            } else if source.is_none() && hovered == Some(index) {
                painter.rect_filled(rect, 4., pal.hover);
            }
            if button.is_break() {
                painter.text(rect.center(), egui::Align2::CENTER_CENTER, "\u{21B5}", egui::FontId::proportional(11.0), pal.text_dim);
            } else if button.is_separator() {
                painter.vline(rect.center().x, rect.y_range().shrink(4.0), Stroke::new(1.0, pal.col_sep));
            } else {
                paint_button_icon(app, painter, button_icon_rect(ed.kind, rect), button);
            }
        }
        // On Windows both Grab and Grabbing map to the four-way resize cursor.
        if let Some(from) = source {
            ctx.set_cursor_icon(if target.is_some() { CursorIcon::PointingHand } else { CursorIcon::NotAllowed });
            if let Some(at) = ctx.pointer_hover_pos() {
                paint_dragged_icon(app, ui, ed, from, at);
            }
        } else if hovered.is_some() {
            ctx.set_cursor_icon(CursorIcon::PointingHand);
        }
    });
}

/// Draws the dialog; returns false when it is closed.
pub fn draw_editor(app: &mut App, ctx: &egui::Context, ed: &mut BarEditor) -> bool {
    let pal = app.pal.clone();
    let title = format!("Change {}", ed.kind.title());
    let file = app.bar_file(ed.kind);
    let (r, esc) = crate::dialogs::modal(ctx, "dlg-bar", &title, &pal, 700.0, |ui| {
        ui.label(RichText::new(format!("File: {}", file.display())).weak().small());
        ui.add_space(4.0);
        edit_button_size(ui, ed);
        ui.add_space(4.0);
        draw_bar_preview(app, ui, ed);
        // Shift+arrows move the button, unless a text field has the keyboard.
        let dragging = egui::DragAndDrop::has_payload_of_type::<DraggedBarButton>(ui.ctx());
        let (shift_left, shift_right) = if dragging || ui.memory(|m| m.focused().is_some()) {
            (false, false)
        } else {
            ui.input_mut(|i| (i.consume_key(egui::Modifiers::SHIFT, egui::Key::ArrowLeft), i.consume_key(egui::Modifiers::SHIFT, egui::Key::ArrowRight)))
        };
        ui.add_space(4.0);
        let n = ed.bar.buttons.len();
        ui.horizontal(|ui| {
            let after = ed.sel.map_or(n, |s| s + 1);
            if ui.button("Add").clicked() {
                ed.bar.buttons.insert(after, BarButton::command("cm_RereadSource"));
                ed.sel = Some(after);
                ed.choose = Some(String::new());
                ed.focus_choose = 2;
            }
            if ui.button("Add separator").clicked() {
                ed.bar.buttons.insert(after, BarButton::default());
                ed.sel = Some(after);
            }
            if ui.button(if ed.kind == BarKind::Main { "Add line break" } else { "Add gap" }).clicked() {
                ed.bar.buttons.insert(after, BarButton::command("-2"));
                ed.sel = Some(after);
            }
            let has = ed.sel.is_some_and(|s| s < n);
            if ui.add_enabled(has, egui::Button::new("Delete")).clicked() {
                let s = ed.sel.unwrap();
                ed.bar.buttons.remove(s);
                ed.sel = if ed.bar.buttons.is_empty() { None } else { Some(s.min(ed.bar.buttons.len() - 1)) };
            }
            if (ui.add_enabled(ed.sel.is_some_and(|s| s > 0 && s < n), egui::Button::new("\u{25C0} Move")).clicked() || shift_left) && ed.sel.is_some_and(|s| s > 0 && s < n) {
                let s = ed.sel.unwrap();
                ed.swap_buttons(s, s - 1);
            }
            if (ui.add_enabled(ed.sel.is_some_and(|s| s + 1 < n), egui::Button::new("Move \u{25B6}")).clicked() || shift_right) && ed.sel.is_some_and(|s| s + 1 < n) {
                let s = ed.sel.unwrap();
                ed.swap_buttons(s, s + 1);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Reset to default").on_hover_text("MCommander's own bar").clicked() {
                    ed.bar = ButtonBar::default_for(ed.kind);
                    ed.sel = Some(0);
                }
            });
        });
        ui.add_space(6.0);
        match ed.sel.filter(|&s| s < ed.bar.buttons.len()) {
            None => {
                ui.label(RichText::new("The bar is empty. Press Add to create a button.").weak());
            }
            Some(s) if ed.bar.buttons[s].is_spacer() => {
                ui.label(RichText::new("A separator (or line break) has no settings.").weak());
            }
            Some(s) => button_fields(app, ui, ed, s),
        }
        crate::dialogs::buttons(ui, &["OK", "Cancel"], Some(0))
    });
    if (r.is_some() || esc) && egui::DragAndDrop::has_payload_of_type::<DraggedBarButton>(ctx) {
        egui::DragAndDrop::clear_payload(ctx);
    }
    match (r, esc) {
        (Some(0), _) => {
            let (kind, bar) = (ed.kind, ed.bar.clone());
            app.set_bar(kind, bar);
            false
        }
        (Some(_), _) | (_, true) => false,
        _ => true,
    }
}

fn button_fields(app: &mut App, ui: &mut Ui, ed: &mut BarEditor, s: usize) {
    let pal = app.pal.clone();
    let field_w = 470.0;
    egui::Grid::new("bar-fields").num_columns(2).spacing([10.0, 5.0]).show(ui, |ui| {
        let b = &mut ed.bar.buttons[s];
        ui.label("Command:");
        ui.horizontal(|ui| {
            ui.add(crate::text_edit::field(&mut b.cmd, field_w).hint_text("cm_Copy, a program, cd c:\\dir or a .bar file"));
            if ui.button("Choose...").on_hover_text("Internal commands").clicked() {
                ed.choose = if ed.choose.is_some() { None } else { Some(String::new()) };
                ed.focus_choose = 2;
            }
        });
        ui.end_row();
        ui.label("Parameters:");
        ui.add(crate::text_edit::field(&mut b.params, field_w).hint_text("%P%N = file under the cursor, %S = selected files, ? = ask first"));
        ui.end_row();
        ui.label("Start path:");
        ui.add(crate::text_edit::field(&mut b.path, field_w).hint_text("Empty: the current directory"));
        ui.end_row();
        ui.label("Icon file:");
        ui.horizontal(|ui| {
            ui.add(crate::text_edit::field(&mut b.icon, field_w).hint_text("Empty: from the command (an .exe, .dll or .ico, with ,index)"));
            if ui.button("Icons...").clicked() {
                ed.pick_icon = !ed.pick_icon;
            }
        });
        ui.end_row();
        ui.label("Tooltip:");
        ui.add(crate::text_edit::field(&mut b.tip, field_w).hint_text("Empty: describes the command; | starts a new line"));
        ui.end_row();
        ui.label("Run:");
        ui.horizontal(|ui| {
            ui.radio_value(&mut b.iconic, 0, "Normal");
            ui.radio_value(&mut b.iconic, 1, "Minimized");
            ui.radio_value(&mut b.iconic, -1, "Maximized");
        });
        ui.end_row();
    });
    if let Some(filter) = ed.choose.as_mut() {
        ui.add_space(4.0);
        if let Some(name) = command_picker(ui, &pal, "bar-command-picker", filter, &mut ed.focus_choose, 180.0) {
            let b = &mut ed.bar.buttons[s];
            b.cmd = name.to_string();
            // Use MCommander's picture for the new command.
            b.icon.clear();
            ed.choose = None;
        }
    }
    if ed.pick_icon {
        ui.add_space(4.0);
        let spec = ed.bar.buttons[s].icon.trim().to_string();
        let file = spec.rsplit_once(',').filter(|(_, i)| i.trim().parse::<i32>().is_ok()).map_or(spec.as_str(), |(f, _)| f).trim().to_string();
        let is_wcm = Path::new(&file).file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("wcmicons.dll"));
        let mut picked: Option<String> = None;
        crate::dialogs::scroll_panel(ui, &pal, "bar-icons", 150.0, |ui| {
            ui.horizontal_wrapped(|ui| {
                if file.is_empty() || is_wcm {
                    // MCommander's own pictures, stored under TC's icon numbers.
                    for (index, icon) in crate::buttonbar::wcm_icons() {
                        let (r, resp) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::click());
                        if resp.hovered() {
                            ui.painter().rect_filled(r, 2.0, pal.hover);
                        }
                        paint_icons::paint(ui.painter(), r.shrink(4.0), icon, pal.text);
                        if resp.clicked() {
                            picked = Some(format!("wcmicons.dll,{index}"));
                        }
                    }
                } else {
                    let path = PathBuf::from(crate::vfs::expand_env(&file));
                    let count = crate::win::icon_count(&path.to_string_lossy()).min(300);
                    if count == 0 {
                        ui.label(RichText::new("No icons found in this file.").weak());
                    }
                    for index in 0..count as i32 {
                        let (r, resp) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::click());
                        if resp.hovered() {
                            ui.painter().rect_filled(r, 2.0, pal.hover);
                        }
                        let px = (22.0 * app.ppp).round() as u32;
                        if let Some(t) = app.icons.for_resource(&path, index, px) {
                            ui.painter().image(t, r.shrink(4.0), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                        }
                        if resp.clicked() {
                            picked = Some(format!("{file},{index}"));
                        }
                    }
                }
            });
        });
        if let Some(p) = picked {
            ed.bar.buttons[s].icon = p;
            ed.pick_icon = false;
        }
    }
}

/// "?" parameters: edit them before the program starts.
pub fn draw_run_params(app: &mut App, ctx: &egui::Context, run: &mut PendingRun) -> bool {
    let pal = app.pal.clone();
    let (r, esc) = crate::dialogs::modal(ctx, "dlg-run-params", "Parameters", &pal, 520.0, |ui| {
        ui.label(format!("Start {} with:", run.program));
        let id = egui::Id::unique("dlg-run-params-text");
        let len = run.args.chars().count();
        crate::dialogs::focus_select_modal(ui, id, std::mem::take(&mut run.focus), len, len);
        ui.add(crate::text_edit::field(&mut run.args, f32::INFINITY).id(id));
        crate::dialogs::buttons(ui, &["OK", "Cancel"], Some(0))
    });
    match (r, esc) {
        (Some(0), _) => {
            let r = PendingRun { program: run.program.clone(), args: run.args.clone(), dir: run.dir.clone(), show: run.show, admin: run.admin, list_file: run.list_file.take(), focus: false };
            app.launch(r);
            false
        }
        (Some(_), _) | (_, true) => {
            if let Some(f) = run.list_file.take() {
                let _ = std::fs::remove_file(f);
            }
            false
        }
        _ => true,
    }
}
