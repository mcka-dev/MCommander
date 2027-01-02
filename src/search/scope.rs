//! Keep provider paths out of Windows filesystem and Everything queries.
use super::{Location, Query, TextMatcher, run_search};
use crate::{archive, remote};
use std::collections::HashSet;
use std::io::{self, Seek};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub(super) fn split_roots(input: &str) -> Vec<&str> {
    let mut quoted = false;
    input.split(|c| {
        if c == '"' { quoted = !quoted; }
        c == ';' && !quoted
    }).map(|value| value.trim().trim_matches('"')).filter(|value| !value.is_empty()).collect()
}

pub(super) fn provider_roots(location: &Location, input: &str) -> Result<Vec<PathBuf>, String> {
    let invalid = |value: &str| format!("Search folder does not belong to the current connection or archive: {value}");
    let mut roots = Vec::new();
    for value in split_roots(input) {
        let root = match location {
            Location::Remote { conn, path } => {
                let prefix = conn.url_prefix();
                let value = if value.contains("://") {
                    value.strip_prefix(&prefix).filter(|tail| tail.starts_with('/') || tail.is_empty()).ok_or_else(|| invalid(value))?
                } else if value.contains([':', '\\']) {
                    return Err(invalid(value));
                } else {
                    value
                };
                remote::normalize(if value.is_empty() { "/" } else { value }, path)
            }
            Location::Wfx { title,dir,.. } => {
                let prefix=format!("\\\\Network\\{title}");
                let tail=if value.starts_with("\\\\"){
                    value.strip_prefix(&prefix).filter(|s|s.starts_with('\\') || s.is_empty()).ok_or_else(||invalid(value))?
                }else{value};
                if tail.contains([':', '\0']) {return Err(invalid(value));}
                let base=dir.replace('\\',"/");
                let path=remote::normalize(&tail.replace('\\',"/"),&base);
                format!("{}\\",path.trim_end_matches('/').replace('/',"\\"))
            }
            Location::Archive { archive, inner } => {
                let path = Path::new(value);
                let name = if path.is_absolute() {
                    path.strip_prefix(archive).map_err(|_| invalid(value))?.to_string_lossy().replace('\\', "/")
                } else if value.contains("://") || value.contains(':') {
                    return Err(invalid(value));
                } else {
                    remote::normalize(&value.replace('\\', "/"), &format!("/{inner}"))
                };
                name.trim_matches('/').to_owned()
            }
            _ => unreachable!(),
        };
        let root = PathBuf::from(root);
        if !roots.contains(&root) { roots.push(root); }
    }
    if roots.is_empty() { return Err("Enter at least one folder to search.".into()); }
    Ok(roots)
}

pub(super) fn run(
    location: &Location, roots: &[PathBuf], query: &Query, cancel: &AtomicBool,
    scanned: &AtomicU64, wfx:Option<(&crate::plugins::filesystem::Session,&str,&crate::ignore_list::IgnoreList)>, mut emit: impl FnMut(Vec<PathBuf>),
) -> Result<(), String> {
    match location {
        Location::Fs(_) | Location::FsAlias { .. } | Location::Results { origin: None, .. } => {
            return run_search(roots, query, cancel, scanned, emit);
        }
        Location::Network(_) | Location::Shell { .. } | Location::Results { origin: Some(_), .. } => {
            return Err("Open the source folder before starting a new search.".into());
        }
        _ => {}
    }
    if query.everything.is_some() {
        return Err("Everything requires a filesystem folder.".into());
    }
    let mut batch = Vec::new();
    let mut seen = HashSet::new();
    let mut search = Search {
        query, cancel, scanned,
        selected: roots.iter().filter_map(|p| p.to_str()).collect(),
        matcher: query.text_matcher()?,
        report: &mut |path| {
            if !query.selection && roots.len() > 1 && !seen.insert(path.clone()) { return; }
            batch.push(path);
            if batch.len() >= 128 {
                emit(std::mem::take(&mut batch));
            }
        },
    };
    let result = match location {
        Location::Wfx {dir,..} => (||{
            let (session,name,ignore)=wfx.ok_or(io::ErrorKind::Unsupported)?;
            if query.selection {return search.plugin(session,name,dir,ignore);}
            roots.iter().try_for_each(|root|search.plugin(session,name,&root.to_string_lossy(),ignore))
        })(),
        Location::Remote { conn, path } => remote::JobSession::open(conn).and_then(|mut session| {
            if query.selection || roots.is_empty() { return search.server(&mut session, path); }
            roots.iter().take_while(|_| !cancel.load(Ordering::Relaxed))
                .try_for_each(|root| search.server(&mut session, &root.to_string_lossy()))
        }),
        Location::Archive { archive, inner } => (|| {
            if query.selection || roots.is_empty() { return search.archive(archive, inner); }
            let index = query.packers.open_cancellable(archive, None, cancel)?;
            roots.iter().take_while(|_| !cancel.load(Ordering::Relaxed))
                .try_for_each(|root| search.archive_index(&index, &root.to_string_lossy()))
        })(),
        _ => Err(io::ErrorKind::Unsupported.into()),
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

pub(super) fn archive_members(index: &archive::ArchiveIndex, query: &Query, cancel: &AtomicBool,
    scanned: &AtomicU64, mut report: impl FnMut(PathBuf)) -> io::Result<()> {
    let matcher = query.text_matcher().map_err(io::Error::other)?;
    Search { query, cancel, scanned, selected: HashSet::new(), matcher, report: &mut report }
        .archive_index(index, "")
}

impl Search<'_> {
    fn accepts(&self, name: &str, dir: bool, size: u64, attrs: u32, modified: Option<std::time::SystemTime>) -> bool {
        self.scanned.fetch_add(1, Ordering::Relaxed);
        (!dir || (self.query.include_dirs && self.matcher.is_none()))
            && self.query.matches_name(name, dir)
            && self.query.limits.matches_values(size, attrs, || modified)
    }

    fn plugin(&mut self, session:&crate::plugins::filesystem::Session, plugin:&str, dir:&str, ignore:&crate::ignore_list::IgnoreList)->io::Result<()> {
        let q=self.query;
        let op=if self.matcher.is_some(){14}else{13};
        crate::plugins::filesystem::walk(session,plugin,dir,ignore,op,self.cancel,|e,path,depth|{
            let selected=q.selection && depth==0;
            if selected && !self.selected.contains(e.name.as_str()) || !selected && !q.include_hidden && e.is_hidden() {
                return Ok(false);
            }
            let descend=selected || q.depth.is_none_or(|n|depth.saturating_sub(usize::from(q.selection))<n);
            if selected && e.is_dir || !self.accepts(&e.name,e.is_dir,e.size,e.attrs,e.modified) {
                return Ok(descend);
            }
            if let Some(matcher)=&self.matcher {
                let stage=tempfile::tempdir()?;
                let local=stage.path().join("content");
                session.fetch(path,e,&local)?;
                if matcher.reader_contains(&mut std::fs::File::open(local)?,self.cancel)?==q.exclude_text{return Ok(false);}
            }
            (self.report)(path.into());
            Ok(descend)
        })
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
                use crate::format::{ATTR_DIRECTORY, ATTR_HIDDEN, ATTR_READONLY};
                let attrs = u32::from(e.is_dir) * ATTR_DIRECTORY | u32::from(name.starts_with('.')) * ATTR_HIDDEN
                    | u32::from(e.mode.is_some_and(|m| m & 0o222 == 0)) * ATTR_READONLY;
                if selected_root && e.is_dir || !self.accepts(name, e.is_dir, e.size, attrs, e.modified) {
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
        let index = self.query.packers.open_cancellable(path, None, self.cancel)?;
        self.archive_index(&index, inner)
    }

    fn archive_index(&mut self, index: &archive::ArchiveIndex, inner: &str) -> io::Result<()> {
        if self.matcher.is_some() && !self.query.packers.searchable(&index.path) {
            return Err(io::Error::other("This packer does not support text search."));
        }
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
                if self.query.include_dirs && !explicit_dirs.contains(dir) && dirs.insert(dir)
                    && self.accepts(&dir[start..], true, 0, crate::format::ATTR_DIRECTORY, None) {
                    (self.report)(dir.into());
                }
                depth += 1;
                start = dir.len() + 1;
            }
            if self.query.depth.is_some_and(|n| depth > n) || (item.is_dir && !dirs.insert(&item.path)) {
                continue;
            }
            let attrs = u32::from(item.is_dir) * crate::format::ATTR_DIRECTORY;
            if self.accepts(&item.path[start..], item.is_dir, item.size, attrs, item.modified) {
                if self.matcher.is_some() {
                    wanted.insert(item.path.as_str());
                } else {
                    (self.report)(PathBuf::from(&item.path));
                }
            }
        }
        if let Some(matcher) = &self.matcher && !wanted.is_empty() {
            archive::for_each_entry(index, &|name| wanted.contains(name), &mut |entry, reader| {
                let found = matcher.reader_contains(reader, self.cancel)?;
                if found {
                    // Finish reading a positive match so a late decompression or CRC error is noticed.
                    let mut buffer = [0; 65536];
                    loop {
                        if self.cancel.load(Ordering::Relaxed) {
                            return Err(io::ErrorKind::Interrupted.into());
                        }
                        if reader.read(&mut buffer)? == 0 { break; }
                    }
                }
                if found != self.query.exclude_text {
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
            assert!(start.elapsed().as_secs() < 15, "{}: {}", w.start, w.status);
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
    fn directory_search_groups_members_by_archive_and_reports_damaged_archives() {
        let d = fixture();
        let archive = d.path().join("matches.zip");
        let broken = d.path().join("broken.zip");
        std::fs::write(broken, "bad archive").unwrap();
        let add = archive::expand_sources(&[d.path().join("hello.txt")], "nested").unwrap();
        archive::rebuild(&archive, &|_| true, &add, &mut |_, _| true, &AtomicBool::new(false)).unwrap();
        let mut w = window(Location::fs(d.path()));
        w.criteria.pattern = "hello.txt".into();
        w.criteria.search_archives = true;
        search(&mut w);
        assert!(w.status.contains("1 archive(s) could not be fully searched"));
        let (&row, hit) = w.archive_hits.iter().next().unwrap();
        assert_eq!(hit.archive, archive);
        assert_eq!(hit.member, Path::new("nested/hello.txt"));
        assert!(matches!(w.go_to(row, false), SearchAction::GoTo(Location::Archive { archive: path, inner }, _, false)
            if path == archive && inner == "nested"));
        let mixed = w.result_location();
        assert!(matches!(mixed, Location::Results { origin: None, items, .. } if items.contains(&archive)));
    }

    #[test]
    fn directory_search_finds_and_opens_files_inside_nested_archives() {
        let host = tempfile::tempdir().unwrap();
        let stage = tempfile::tempdir().unwrap();
        let leaf = stage.path().join("документ.txt");
        std::fs::write(&leaf, "Needle with Unicode").unwrap();
        let tar = stage.path().join("inside.tar.gz");
        let cancel = AtomicBool::new(false);
        archive::write_pack(std::fs::File::create(&tar).unwrap(), &tar,
            &[archive::AddItem { source: leaf, name: "docs/документ.txt".into() }], &mut |_, _| true, &cancel).unwrap();
        let outer = host.path().join("outside.zip");
        archive::rebuild(&outer, &|_| true, &[archive::AddItem { source: tar, name: "packed/inside.tar.gz".into() }],
            &mut |_, _| true, &cancel).unwrap();
        let mut w = window(Location::fs(host.path()));
        w.criteria.pattern = "*.txt".into();
        w.criteria.search_archives = true;
        w.criteria.use_text = true;
        w.criteria.text = "Needle".into();
        search(&mut w);
        let hit = w.archive_hits.get(&0).unwrap();
        assert_eq!(hit.archive, outer);
        assert_eq!(hit.containers, ["packed/inside.tar.gz"]);
        assert_eq!(hit.member, Path::new("docs/документ.txt"));
        assert!(hit.read(&cancel).is_ok());
        assert!(matches!(w.view(0), SearchAction::ViewNested(found) if found.display_path() == hit.display_path()));
        let SearchAction::GoToNested(found, true) = w.go_to(0, true) else { panic!("expected direct nested navigation"); };
        let file = found.stage(&cancel).unwrap().unwrap();
        let index = crate::archive::ArchiveIndex::open(file.path()).unwrap();
        assert!(index.children("docs").iter().any(|e| e.name == "документ.txt"));
        assert_eq!(found.member, hit.member);
    }

    #[test]
    fn nested_gzip_search_preserves_the_member_name_and_content() {
        use std::io::Write;
        let host = tempfile::tempdir().unwrap();
        let stage = tempfile::tempdir().unwrap();
        let gzip = stage.path().join("отчет.txt.gz");
        let mut compressed = flate2::write::GzEncoder::new(
            std::fs::File::create(&gzip).unwrap(), flate2::Compression::fast(),
        );
        compressed.write_all(b"nested gzip needle").unwrap();
        compressed.finish().unwrap();
        let outer = host.path().join("outside.zip");
        let cancel = AtomicBool::new(false);
        archive::rebuild(&outer, &|_| true,
            &[archive::AddItem { source: gzip, name: "packed/отчет.txt.gz".into() }],
            &mut |_, _| true, &cancel).unwrap();
        let mut w = window(Location::fs(host.path()));
        w.criteria.pattern = "отчет.txt".into();
        w.criteria.search_archives = true;
        w.criteria.use_text = true;
        w.criteria.text = "gzip needle".into();
        search(&mut w);
        let hit = w.archive_hits.get(&0).unwrap();
        assert_eq!(hit.member, Path::new("отчет.txt"));
        assert_eq!(hit.containers, ["packed/отчет.txt.gz"]);
        assert!(hit.read(&cancel).is_ok());
        let staged = hit.stage(&cancel).unwrap().unwrap();
        assert_eq!(archive::ArchiveIndex::open(staged.path()).unwrap().items[0].path, "отчет.txt");
    }

    #[test]
    fn archive_roots_are_editable_and_reject_mixed_providers() {
        let d = fixture();
        let archive = d.path().join("test.zip");
        let add = archive::expand_sources(&[d.path().join("hello.txt"), d.path().join("sub dir")], "nested").unwrap();
        archive::rebuild(&archive, &|_| true, &add, &mut |_, _| true, &AtomicBool::new(false)).unwrap();
        let location = Location::Archive { archive, inner: "nested".into() };
        let mut w = window(location.clone());
        w.criteria.include_dirs = false;
        w.start = format!("{};\"sub dir\"", location.display());
        search(&mut w);
        w.results.sort();
        assert_eq!(w.results, [PathBuf::from("nested/hello.txt"), PathBuf::from("nested/sub dir/inner.txt")]);
        w.start = format!("{};ftp://somehost/path", location.display());
        w.launch_search(&egui::Context::default());
        assert!(w.running.is_none() && w.status.contains("does not belong"));
        assert_eq!(super::split_roots(r#"C:\a; "C:\a;b""#), [r"C:\a", r"C:\a;b"]);
    }

    #[test]
    fn wfx_search_keeps_the_session_and_plugin_paths_for_selected_content_and_results() {
        use crate::plugins::{Kind,Plugin,tests::build_fixture,filesystem::Runtime};
        use std::sync::Arc;
        let dir=tempfile::tempdir().unwrap();
        let plugin=Plugin::new(build_fixture(dir.path()),Kind::FileSystem,true);
        let location=Location::Wfx{module:Arc::new(plugin.path.clone()),title:"Demo".into(),dir:"\\".into()};
        let mut w=window(location.clone());
        let runtime=Runtime::default();
        let prompt:crate::plugins::filesystem::Prompt=Arc::new(|_|panic!("Unexpected prompt"));
        let ignore=Arc::new(crate::ignore_list::IgnoreList::parse("fixture:secret.txt"));
        w.plugins.push(plugin.clone());
        w.config_file=dir.path().join("mc.ini");
        w.wfx=Some((runtime.clone(),prompt.clone(),ignore.clone()));
        assert!(provider_roots(&location,r"\\Network\Other\").is_err());
        assert!(provider_roots(&location,r"C:\").is_err());
        search(&mut w);
        assert_eq!(w.results.len(),2);
        w.criteria.use_text=true;
        w.criteria.text="fixture".into();
        w.only_selected=true;
        w.selected_paths=vec!["cache".into()];
        search(&mut w);
        assert_eq!(w.results,[PathBuf::from(r"\cache\вложенный.txt")]);
        assert!(matches!(w.go_to(0,true),SearchAction::GoTo(ref loc,ref name,true) if loc==&location.child_dir("cache") && name=="вложенный.txt"));
        let results=w.result_location();
        let (rows,_)=crate::search::read_wfx_results(&w.results,|dir|crate::panel::read_wfx(&runtime,plugin.clone(),w.config_file.clone(),prompt.clone(),dir,ignore.clone(),Default::default(),None)).unwrap();
        assert_eq!(rows.len(),1);
        assert!(results.child_path(&rows[0]).is_none());
        assert_eq!(results.provider_result(rows[0].full_path.as_deref().unwrap()).unwrap().parent().unwrap().0,location.child_dir("cache"));
        w.criteria.text="not found".into();
        search(&mut w);
        assert!(w.results.is_empty());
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
        assert!(matches!(w.go_to(0, true), SearchAction::GoTo(dir, name, true) if dir == location && name == "inner.txt"));
        let results = w.result_location();
        let Location::Results { origin: Some(origin), items, .. } = &results else { panic!("no search origin"); };
        let (rows, index) = crate::search::read_provider_results(origin, items, Default::default(), &Default::default()).unwrap();
        assert!(index.is_some());
        assert_eq!(rows.len(), 1);
        assert!(results.child_path(&rows[0]).is_none());
        assert_eq!(results.provider_result(rows[0].full_path.as_deref().unwrap()), Some(Location::Archive {
            archive: archive.clone(), inner: "nested/sub dir/inner.txt".into(),
        }));
        assert!(matches!(w.view(0), SearchAction::View(origin, path) if origin == location && path == items[0]));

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
            assert!(matches!(w.go_to(0, false), SearchAction::GoTo(loc, name, false) if loc == dir && name == "inner.txt"));
            let results = w.result_location();
            let Location::Results { origin: Some(origin), items, .. } = &results else { panic!("no remote search origin"); };
            let (entries, _) = crate::search::read_provider_results(origin, items, Default::default(), &Default::default()).unwrap();
            assert_eq!(entries.len(), 1);
            assert!(!entries[0].is_dir);
            assert!(results.child_path(&entries[0]).is_none());
            assert_eq!(results.provider_result(entries[0].full_path.as_deref().unwrap()), Some(Location::Remote {
                conn: conn.clone(), path: "/sub dir/inner.txt".into(),
            }));
            let source = crate::ops::Source::Remote {
                conn: conn.clone(), path: "/sub dir/inner.txt".into(), is_dir: false, is_link: false,
                size: entries[0].size, modified: entries[0].modified,
            };
            let bytes = crate::quick_preview::read_sample(&source, 3, &std::sync::Arc::default(), &Default::default()).unwrap();
            assert_eq!(bytes, &std::fs::read(d.path().join("sub dir/inner.txt")).unwrap()[..3]);
            w.set_location(Location::Remote { conn, path: "/".into() }, vec!["sub dir".into()]);
            w.only_selected = true;
            w.criteria.depth = Some(0);
            w.criteria.use_text = true;
            w.criteria.text = "inner".into();
            search(&mut w);
            assert_eq!(w.results, [PathBuf::from("/sub dir/inner.txt")]);
            w.only_selected = false;
            w.criteria.use_text = false;
            w.criteria.include_dirs = false;
            w.criteria.depth = None;
            w.start = format!("{}/;\"/sub dir\"", w.location.remote().unwrap().0.url_prefix());
            search(&mut w);
            w.results.sort();
            assert_eq!(w.results, [PathBuf::from("/hello.txt"), PathBuf::from("/sub dir/inner.txt")]);
        }
    }
}
