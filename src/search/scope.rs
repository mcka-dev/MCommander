//! Keep provider paths out of Windows filesystem and Everything queries.
use super::{Location, Query, TextMatcher, run_search};
use crate::{archive, remote};
use std::collections::HashSet;
use std::io::{self, Seek};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub(super) fn run(
    location: &Location, roots: &[PathBuf], query: &Query, cancel: &AtomicBool,
    scanned: &AtomicU64, mut emit: impl FnMut(Vec<PathBuf>),
) -> Result<(), String> {
    match location {
        Location::Fs(_) | Location::WslAlias { .. } | Location::Results { .. } => {
            return run_search(roots, query, cancel, scanned, emit);
        }
        Location::Network(_) | Location::Shell { .. } => return Err("Open a folder before searching.".into()),
        _ => {}
    }
    if query.everything.is_some() {
        return Err("Everything requires a filesystem folder.".into());
    }
    let mut batch = Vec::new();
    let mut search = Search {
        query, cancel, scanned,
        selected: roots.iter().filter_map(|p| p.to_str()).collect(),
        matcher: query.text_matcher()?,
        report: &mut |path| {
            batch.push(path);
            if batch.len() >= 128 {
                emit(std::mem::take(&mut batch));
            }
        },
    };
    let result = match location {
        Location::Remote { conn, path } => remote::JobSession::open(conn).and_then(|mut session| search.server(&mut session, path)),
        Location::Archive { archive, inner } => search.archive(archive, inner),
        _ => unreachable!(),
    };
    if !batch.is_empty() {
        emit(batch);
    }
    result.map_err(|e| format!("{}: {e}", location.display()))
}

struct Search<'a> {
    query: &'a Query,
    cancel: &'a AtomicBool,
    scanned: &'a AtomicU64,
    selected: HashSet<&'a str>,
    matcher: Option<TextMatcher>,
    report: &'a mut dyn FnMut(PathBuf),
}

impl Search<'_> {
    fn accepts(&self, name: &str, dir: bool, size: u64, read_only: bool, modified: Option<std::time::SystemTime>) -> bool {
        self.scanned.fetch_add(1, Ordering::Relaxed);
        (!dir || (self.query.include_dirs && self.matcher.is_none()))
            && self.query.matches_name(name, dir)
            && self.query.limits.matches_values(size, read_only, || modified)
    }

    fn server(&mut self, session: &mut remote::JobSession, root: &str) -> io::Result<()> {
        let q = self.query;
        let mut stack = vec![(root.to_owned(), 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            if self.cancel.load(Ordering::Relaxed) {
                break;
            }
            if depth >= 256 {
                return Err(io::Error::other(format!("{dir}: Directory nesting limit reached")));
            }
            let entries = session.call(|fs| fs.list(&dir)).map_err(|e| io::Error::new(e.kind(), format!("{dir}: {e}")))?;
            for e in entries {
                if self.cancel.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let name = e.name.as_str();
                if e.is_link || matches!(name, "" | "." | "..") || name.contains(['/', '\r', '\n', '\0']) {
                    continue;
                }
                let selected_root = q.selection && depth == 0;
                if selected_root && !self.selected.contains(name) || !selected_root && !q.include_hidden && name.starts_with('.') {
                    continue;
                }
                let relative_depth = depth.saturating_sub(usize::from(q.selection));
                if e.is_dir && (selected_root || q.depth.is_none_or(|n| relative_depth < n)) {
                    stack.push((remote::join(&dir, name), depth + 1));
                }
                if selected_root && e.is_dir || !self.accepts(name, e.is_dir, e.size, e.mode.is_some_and(|m| m & 0o222 == 0), e.modified) {
                    continue;
                }
                let path = remote::join(&dir, name);
                // Only an explicit content search downloads data. A retry gets a fresh file.
                if let Some(matcher) = &self.matcher {
                    let mut file = session.call(|fs| {
                        let mut file = tempfile::tempfile()?;
                        fs.download(&path, &mut file, &mut |_| !self.cancel.load(Ordering::Relaxed))?;
                        file.rewind()?;
                        Ok(file)
                    })?;
                    if matcher.reader_contains(&mut file, self.cancel)? == q.exclude_text {
                        continue;
                    }
                }
                (self.report)(path.into());
            }
        }
        Ok(())
    }

    fn archive(&mut self, path: &Path, inner: &str) -> io::Result<()> {
        let index = archive::ArchiveIndex::open(path)?;
        let prefix = if inner.is_empty() { String::new() } else { format!("{inner}/") };
        let mut dirs = HashSet::new();
        let mut explicit_dirs = HashSet::new();
        if self.query.include_dirs {
            explicit_dirs.extend(index.items.iter().filter(|item| item.is_dir).map(|item| item.path.as_str()));
        }
        let mut wanted = HashSet::new();
        for item in &index.items {
            if self.cancel.load(Ordering::Relaxed) {
                return Ok(());
            }
            let Some(relative) = item.path.strip_prefix(&prefix) else { continue };
            if relative.is_empty() {
                continue;
            }
            let mut base = prefix.len();
            if self.query.selection {
                let (top, sub) = relative.split_once('/').unwrap_or((relative, ""));
                if !self.selected.contains(top) || (sub.is_empty() && item.is_dir) {
                    continue;
                }
                if !sub.is_empty() {
                    base += top.len() + 1;
                }
            }
            // Archives can omit directory entries entirely.
            let mut depth = 0;
            let mut start = base;
            for (offset, _) in item.path[base..].match_indices('/') {
                if self.query.depth.is_some_and(|n| depth > n) { break; }
                let dir = &item.path[..base + offset];
                if self.query.include_dirs && !explicit_dirs.contains(dir) && dirs.insert(dir) && self.accepts(&dir[start..], true, 0, false, None) {
                    (self.report)(dir.into());
                }
                depth += 1;
                start = dir.len() + 1;
            }
            if self.query.depth.is_some_and(|n| depth > n) || (item.is_dir && !dirs.insert(&item.path)) {
                continue;
            }
            if self.accepts(&item.path[start..], item.is_dir, item.size, false, item.modified) {
                if self.matcher.is_some() {
                    wanted.insert(item.path.as_str());
                } else {
                    (self.report)(PathBuf::from(&item.path));
                }
            }
        }
        if let Some(matcher) = &self.matcher && !wanted.is_empty() {
            archive::for_each_entry(&index, &|name| wanted.contains(name), &mut |entry, reader| {
                if matcher.reader_contains(reader, self.cancel)? != self.query.exclude_text {
                    (self.report)(PathBuf::from(&entry.path));
                }
                Ok(true)
            }, self.cancel)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::{ConnParams, Connection, Protocol, Secret, live_tests::{fixture, servers, trust_in}};
    use crate::search::{SearchAction, SearchWindow};
    use crate::theme::Palette;

    fn search(w: &mut SearchWindow) {
        w.launch_search(&egui::Context::default());
        let start = std::time::Instant::now();
        while w.running.is_some() {
            w.poll();
            assert!(start.elapsed().as_secs() < 15, "{}", w.status);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(w.status.starts_with("Done"), "{}", w.status);
    }

    fn window(location: Location) -> SearchWindow {
        let mut w = SearchWindow::new(location, vec!["*.txt".into()], Palette::light());
        w.criteria.include_dirs = false;
        w
    }

    #[test]
    fn archive_search_stays_under_current_prefix_and_honors_selection() {
        let d = fixture();
        let archive = d.path().join("test.zip");
        let add = archive::expand_sources(&[d.path().join("hello.txt"), d.path().join("sub dir")], "nested").unwrap();
        archive::rebuild(&archive, &|_| true, &add, &mut |_, _| true, &AtomicBool::new(false)).unwrap();
        let location = Location::Archive { archive: archive.clone(), inner: "nested/sub dir".into() };
        let mut w = window(Location::fs(d.path()));
        w.criteria.use_everything = true;
        w.results.push(d.path().join("hello.txt"));
        w.set_location(location.clone(), Vec::new());
        assert!(!w.criteria.use_everything && w.results.is_empty());
        assert_eq!(w.start, location.display());
        w.criteria.use_text = true;
        w.criteria.text = "inner".into();
        search(&mut w);
        assert_eq!(w.results, [PathBuf::from("nested/sub dir/inner.txt")]);
        assert!(matches!(w.go_to(0), SearchAction::GoTo(dir, name) if dir == location && name == "inner.txt"));

        let parent = Location::Archive { archive, inner: "nested".into() };
        w.set_location(parent, vec!["sub dir".into()]);
        w.criteria.use_text = false;
        w.criteria.depth = Some(0);
        search(&mut w);
        assert_eq!(w.results, [PathBuf::from("nested/hello.txt")]);
        w.only_selected = true;
        search(&mut w);
        assert_eq!(w.results, [PathBuf::from("nested/sub dir/inner.txt")]);
        w.set_location(Location::fs(d.path()), Vec::new());
        assert!(w.results.is_empty() && !w.virtual_folder());
    }

    #[test]
    fn ftp_ftps_and_sftp_search_stay_on_the_connected_server() {
        let d = fixture();
        let state = tempfile::tempdir().unwrap();
        let tls = servers::self_signed(state.path());
        let sftp = servers::sftp(d.path(), "test", "test");
        for protocol in [Protocol::Ftp, Protocol::Ftps, Protocol::Sftp] {
            let mut trust = trust_in(state.path());
            let mut p = ConnParams::new(protocol, "127.0.0.1");
            if protocol != Protocol::Ftp {
                p.user = "test".into();
                p.password = Some(Secret("test".into()));
            }
            p.port = match protocol {
                Protocol::Ftp => servers::ftp(d.path(), None),
                Protocol::FtpsImplicit => unreachable!("the fixture supports explicit TLS only"),
                Protocol::Ftps => {
                    trust.accepted.push(remote::trust::cert_fingerprint(&tls.der));
                    servers::ftp(d.path(), Some(&tls))
                }
                Protocol::Sftp => {
                    p.key_file = Some("does-not-exist".into());
                    trust.store.save_host_key("127.0.0.1", sftp.port, &sftp.host_key.to_openssh().unwrap()).unwrap();
                    sftp.port
                }
            };
            let fs = remote::connect(&p, &trust).unwrap();
            let conn = Connection::new(p, "search".into(), trust, fs);
            let dir = Location::Remote { conn: conn.clone(), path: "/sub dir".into() };
            let mut w = window(dir.clone());
            assert_eq!(w.start, dir.display());
            search(&mut w);
            assert_eq!(w.results, [PathBuf::from("/sub dir/inner.txt")]);
            assert!(matches!(w.go_to(0), SearchAction::GoTo(loc, name) if loc == dir && name == "inner.txt"));
            w.set_location(Location::Remote { conn, path: "/".into() }, vec!["sub dir".into()]);
            w.only_selected = true;
            w.criteria.depth = Some(0);
            w.criteria.use_text = true;
            w.criteria.text = "inner".into();
            search(&mut w);
            assert_eq!(w.results, [PathBuf::from("/sub dir/inner.txt")]);
        }
    }
}
