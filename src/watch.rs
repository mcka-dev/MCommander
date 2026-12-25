//! Automatic refresh: watches the directories shown in both panels and
//! reports them as dirty once file system activity has settled.

use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Settings {
    pub changes: bool,
    pub metadata: bool,
    pub foreground_only: bool,
    pub on_activate: bool,
    pub slow_paths: bool,
    pub activation_excluded: String,
    pub watching_excluded: String,
    pub restart_excluded: String,
    pub append_new: bool,
    pub update_footer: bool,
    pub update_header: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            changes: true,
            metadata: true,
            foreground_only: false,
            on_activate: true,
            slow_paths: false,
            activation_excluded: String::new(),
            watching_excluded: String::new(),
            restart_excluded: String::new(),
            append_new: false,
            update_footer: true,
            update_header: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::{EventKind, event::{CreateKind, ModifyKind, RenameMode}};
    use crate::vfs::Location;

    #[test]
    fn p2_refresh_policy_distinguishes_unc_and_changes_to_file_metadata() {
        let settings = Settings { slow_paths: true, watching_excluded: r"d\".into(), ..Settings::default() };
        let share = Location::fs(r"\\server\share\dir");
        assert!(!settings.allows(&share, true, false));
        assert!(settings.allows(&share, true, true));
        assert!(!settings.allows(&Location::fs(r"D:\"), false, false));
        assert!(!Settings::default().allows(&share, true, true));
        assert!(accepts_change(EventKind::Create(CreateKind::File), false));
        assert!(accepts_change(EventKind::Modify(ModifyKind::Name(RenameMode::Both)), false));
        assert!(!accepts_change(EventKind::Modify(ModifyKind::Any), false));
        assert!(accepts_change(EventKind::Modify(ModifyKind::Any), true));
    }

    #[test]
    fn watcher_keeps_changes_for_a_panel_until_it_can_refresh() {
        let directory = PathBuf::from(r"D:\working");
        let watcher = DirWatcher {
            watcher: None,
            watched: [Some(directory.clone()), Some(directory.clone())],
            state: Arc::new(Mutex::new(State {
                dirty: HashSet::from([key(&directory), key(&directory.join("new.txt"))]),
                first: Some(Instant::now() - Duration::from_secs(2)),
                last: Some(Instant::now()),
                metadata: false,
                pending: [false, false],
            })),
        };
        assert_eq!(watcher.poll([false, false]), [false, false]);
        assert_eq!(watcher.poll([true, false]), [true, false]);
        assert_eq!(watcher.poll([true, true]), [false, true]);
        assert_eq!(watcher.poll([true, true]), [false, false]);
    }
}

impl Settings {
    pub(crate) fn apply_watch_flags(&mut self, value: i64) {
        self.changes = value & 1 != 0;
        self.metadata = value & 2 != 0;
        self.append_new = value & 4 != 0;
        self.foreground_only = value & 8 != 0;
        self.update_footer = value & 16 != 0;
        self.update_header = value & 32 != 0;
    }

    pub(crate) fn watch_flags(&self) -> u8 {
        u8::from(self.changes) | (u8::from(self.metadata) << 1) | (u8::from(self.append_new) << 2)
            | (u8::from(self.foreground_only) << 3) | (u8::from(self.update_footer) << 4)
            | (u8::from(self.update_header) << 5)
    }

    pub(crate) fn allows(&self, loc: &crate::vfs::Location, slow: bool, activation: bool) -> bool {
        if slow && !self.slow_paths {
            return false;
        }
        let exclusions = if activation { &self.activation_excluded } else { &self.watching_excluded };
        !excluded(loc, exclusions)
    }

    pub(crate) fn remembers(&self, loc: &crate::vfs::Location) -> bool {
        !excluded(loc, &self.restart_excluded)
    }
}

fn excluded(loc: &crate::vfs::Location, exclusions: &str) -> bool {
    use crate::vfs::Location;
    let namespace = match loc {
        Location::Remote { .. } => Some('/'),
        Location::Shell { .. } | Location::Results { .. } => Some(':'),
        Location::Network(_) => Some('\\'),
        _ if loc.is_windows_network() => Some('\\'),
        _ => loc.drive_letter(),
    };
    namespace.is_some_and(|ch| exclusions.chars().any(|entry| entry.eq_ignore_ascii_case(&ch)))
}

#[derive(Default)]
struct State {
    dirty: HashSet<String>,
    first: Option<Instant>,
    last: Option<Instant>,
    metadata: bool,
    pending: [bool; 2],
}

pub struct DirWatcher {
    watcher: Option<RecommendedWatcher>,
    watched: [Option<PathBuf>; 2],
    state: Arc<Mutex<State>>,
}

fn key(p: &Path) -> String {
    p.to_string_lossy().trim_end_matches('\\').to_lowercase()
}

fn accepts_change(kind: notify::EventKind, metadata: bool) -> bool {
    use notify::{EventKind, event::ModifyKind};
    match kind {
        EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_)) | EventKind::Any => true,
        EventKind::Modify(_) => metadata,
        _ => false,
    }
}

impl DirWatcher {
    pub fn new(ctx: egui::Context) -> DirWatcher {
        let state = Arc::new(Mutex::new(State::default()));
        let st = state.clone();
        let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let Ok(ev) = res else { return };
            let mut s = st.lock().unwrap();
            if !accepts_change(ev.kind, s.metadata) {
                return;
            }
            for p in &ev.paths {
                if let Some(parent) = p.parent() {
                    s.dirty.insert(key(parent));
                }
                // The watched directory itself may be the event path.
                s.dirty.insert(key(p));
            }
            let now = Instant::now();
            s.first.get_or_insert(now);
            s.last = Some(now);
            ctx.request_repaint_after(Duration::from_millis(300));
        })
        .ok();
        DirWatcher { watcher, watched: [None, None], state }
    }

    pub(crate) fn set_metadata(&mut self, enabled: bool) {
        self.state.lock().unwrap().metadata = enabled;
    }

    /// Watches `dir` in `slot` (0 = left, 1 = right); `None` stops watching.
    pub fn watch(&mut self, slot: usize, dir: Option<&Path>) {
        let new = dir.map(Path::to_path_buf);
        if self.watched[slot] == new {
            return;
        }
        let Some(w) = self.watcher.as_mut() else { return };
        if let Some(old) = self.watched[slot].take() {
            if self.watched[1 - slot].as_ref() != Some(&old) {
                let _ = w.unwatch(&old);
            }
        }
        if let Some(d) = &new {
            if self.watched[1 - slot].as_ref() != Some(d) {
                let _ = w.watch(d, RecursiveMode::NonRecursive);
            }
        }
        self.watched[slot] = new;
        self.state.lock().unwrap().pending[slot] = false;
    }

    /// Returns `true` for each slot whose directory changed and has been
    /// quiet for a moment (or busy for over a second).
    pub fn poll(&self, ready: [bool; 2]) -> [bool; 2] {
        let mut s = self.state.lock().unwrap();
        if let (Some(first), Some(last)) = (s.first, s.last)
            && (last.elapsed() >= Duration::from_millis(200) || first.elapsed() >= Duration::from_secs(1))
        {
            let dirty = std::mem::take(&mut s.dirty);
            s.first = None;
            s.last = None;
            for (slot, dir) in self.watched.iter().enumerate() {
                s.pending[slot] |= dir.as_ref().is_some_and(|dir| dirty.contains(&key(dir)));
            }
        }
        std::array::from_fn(|slot| ready[slot] && std::mem::take(&mut s.pending[slot]))
    }
}
