//! Transfers between local folders and FTP/SFTP servers, between servers,
//! and operations on servers (delete, server-side move).

use super::*;
use crate::remote::{self, Connection, JobSession, RemoteEntry};
use std::collections::HashMap;
use std::io::{self, Read, Seek, Write};

#[derive(Clone, Copy)]
struct Filtered<'a> {
    rules: &'a TransferRules,
    entries: &'a crate::search::EntryFilter,
    directories: &'a crate::mask::TransferDirectories,
}

impl Filtered<'_> {
    fn retain_related(self, items: &mut Vec<Item>) {
        if let Some(selected) = self.directories.related_paths(items.iter().filter(|i| !i.is_dir).map(|i| Path::new(&i.src))) {
            items.retain(|i| i.is_dir || crate::mask::TransferDirectories::selected_path(&selected, Path::new(&i.src)));
        }
    }

    fn selects(self, item: &Item, relative: &str, metadata: Option<&std::fs::Metadata>) -> bool {
        use crate::format::{ATTR_DIRECTORY, ATTR_HIDDEN};
        use std::os::windows::fs::MetadataExt;
        if relative.is_empty() { return false; }
        let (parent, name) = relative.rsplit_once('/').unwrap_or(("", relative));
        if if item.is_dir {
            self.directories.skip_empty || self.directories.excludes(relative) || !self.directories.includes(relative)
        } else {
            !self.directories.includes_file(parent, name)
        } {
            return false;
        }
        let attrs = metadata.map_or(
            u32::from(item.is_dir) * ATTR_DIRECTORY | u32::from(name.starts_with('.')) * ATTR_HIDDEN, MetadataExt::file_attributes);
        self.entries.matches_values(name, item.is_dir, item.size, attrs, item.modified)
    }
}

/// One file or directory of a planned transfer, in depth-first order
/// (a directory comes before its contents).
struct Item {
    /// Source path: remote `/a/b` or a local path.
    src: String,
    /// Target path relative to the destination directory, `/`-separated.
    rel: String,
    is_dir: bool,
    is_link: bool,
    size: u64,
    modified: Option<SystemTime>,
    /// Index of the top-level source this item belongs to.
    top: usize,
}

struct ResumeWriter<'a> {
    overlap: &'a [u8],
    staged: &'a mut std::fs::File,
    remaining: u64,
}

impl Write for ResumeWriter<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let check = self.overlap.len().min(data.len());
        if self.overlap[..check] != data[..check] {
            return Err(io::Error::other("The partial file differs from the server at the resume point."));
        }
        self.overlap = &self.overlap[check..];
        let rest = &data[check..];
        if rest.len() as u64 > self.remaining {
            return Err(io::Error::other("The server returned more data than expected for this resume."));
        }
        self.staged.write_all(rest)?;
        self.remaining -= rest.len() as u64;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> { self.staged.flush() }
}

/// Directories nested deeper than this are not followed (symlink loops).
const MAX_DEPTH: usize = 40;

struct RemoteStage {
    dir: String,
    data: String,
    backup: String,
}

impl RemoteStage {
    fn create(sess: &mut JobSession, parent: &str) -> std::io::Result<Self> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos();
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = remote::join(parent, &format!("mc-transfer-{:x}-{stamp:x}-{id:x}", std::process::id()));
        sess.call_once(|fs| fs.mkdir(&dir))?;
        Ok(Self { data: remote::join(&dir, "incoming"), backup: remote::join(&dir, "original"), dir })
    }

    fn cleanup(&self, sess: &mut JobSession) {
        // Never remove the backup here. A nonempty directory is itself a recovery location.
        let _ = sess.call_once(|fs| fs.remove_file(&self.data));
        let _ = sess.call_once(|fs| fs.remove_dir(&self.dir));
    }
}

fn destination(sess: &mut JobSession, parent: &str, name: &str, source: &str) -> std::io::Result<Option<RemoteEntry>> {
    let rows = sess.call(|fs| fs.list(parent))?;
    let mut exact = None;
    let mut case_rename = false;
    let folded = name.to_lowercase();
    for row in rows {
        if row.name == name {
            exact = Some(row);
        } else if row.name.to_lowercase() == folded {
            if remote::join(parent, &row.name) != source {
                return Err(std::io::Error::other(format!("Ambiguous destination name: {name}")));
            }
            case_rename = true;
        }
    }
    if exact.is_none() && !case_rename {
        let target = remote::join(parent, name);
        match sess.call(|fs| fs.properties(&target)) {
            Ok(_) => return Err(std::io::Error::other(format!("Destination exists but was not listed: {target}"))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(exact)
}

/// Do not repeat a rename after a lost reply. Restore the backup only when
/// the destination is known to be vacant, and report any recovery location.
fn publish_remote_with_previous(
    sess: &mut JobSession, stage: &RemoteStage, source: &str, parent: &str, name: &str, approved: Option<&RemoteEntry>, keep_as: Option<&str>,
) -> std::io::Result<Option<String>> {
    let target = remote::join(parent, name);
    let old = destination(sess, parent, name, source)?;
    let unchanged = match (old.as_ref(), approved) {
        (None, _) => true,
        (Some(old), Some(approved)) => !old.is_dir && old.is_link == approved.is_link
            && old.size == approved.size && old.modified == approved.modified,
        _ => false,
    };
    if !unchanged {
        return Err(std::io::Error::other(format!("Destination changed: {target}")));
    }
    if old.is_some() && let Err(error) = sess.call_once(|fs| fs.rename(&target, &stage.backup)) {
        return Err(recover_remote(sess, stage, parent, name, source, error));
    }
    if let Err(error) = sess.call_once(|fs| fs.rename(source, &target)) {
        if old.is_some() {
            return Err(recover_remote(sess, stage, parent, name, source, error));
        }
        return Err(error);
    }
    if old.is_none() { return Ok(None); }
    let cleanup = if let Some(keep_as) = keep_as {
        destination(sess, parent, keep_as, &stage.backup).and_then(|existing| {
            if existing.is_some() {
                return Err(std::io::ErrorKind::AlreadyExists.into());
            }
            sess.call_once(|fs| fs.rename(&stage.backup, &remote::join(parent, keep_as)))
        })
    } else {
        sess.call_once(|fs| fs.remove_file(&stage.backup))
    };
    Ok(cleanup.is_err().then(|| format!("Transfer completed. Check for the previous file at {}", stage.backup)))
}

fn recover_remote(
    sess: &mut JobSession, stage: &RemoteStage, parent: &str, name: &str, source: &str, error: std::io::Error,
) -> std::io::Error {
    let target = remote::join(parent, name);
    let vacant = matches!(destination(sess, parent, name, source), Ok(None));
    let has_backup = sess.call(|fs| fs.list(&stage.dir)).is_ok_and(|rows| rows.iter().any(|entry| entry.name == "original"));
    if vacant && has_backup && sess.call_once(|fs| fs.rename(&stage.backup, &target)).is_ok() {
        return error;
    }
    std::io::Error::other(format!("{error}. Check {source}, {target}, and recovery path {}", stage.backup))
}

/// Makes a server-supplied name safe as a single Windows path component.
fn local_name(name: &str) -> String {
    let mut s: String = name.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect();
    while s.ends_with(['.', ' ']) {
        s.pop();
    }
    if s.is_empty() {
        return "_".into();
    }
    // Device names (CON, NUL, COM1, ...) can't be file names on Windows.
    let stem = s.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit());
    if device { format!("_{s}") } else { s }
}

/// Joins a `/`-separated relative path below `dir`, component by component.
fn local_target(dir: &Path, rel: &str) -> PathBuf {
    rel.split('/').filter(|c| !c.is_empty()).fold(dir.to_path_buf(), |p, c| p.join(local_name(c)))
}

/// A remote source: connection, path, is_dir, is_link, size, modified.
type RemoteSrc<'a> = (&'a Arc<Connection>, &'a str, bool, bool, u64, Option<SystemTime>);

fn remote_sources(sources: &[Source]) -> Vec<RemoteSrc<'_>> {
    sources
        .iter()
        .filter_map(|s| match s {
            Source::Remote { conn, path, is_dir, is_link, size, modified } => Some((conn, path.as_str(), *is_dir, *is_link, *size, *modified)),
            _ => None,
        })
        .collect()
}

impl Worker {
    fn open_session(&self, conn: &Arc<Connection>) -> R<JobSession> {
        self.update(|p| p.current = format!("Connecting to {} ...", conn.url_prefix()));
        JobSession::open(conn).map_err(|e| format!("{}: {e}", conn.url_prefix()))
    }

    fn open_download_session(&self, conn: &Arc<Connection>) -> R<JobSession> {
        self.update(|p| p.current = format!("Connecting to {} ...", conn.url_prefix()));
        JobSession::open_cancellable(conn, self.sh.cancel.clone()).map_err(|e| format!("{}: {e}", conn.url_prefix()))
    }

    fn add_totals(&self, plan: &[Item]) {
        let files = plan.iter().filter(|i| !i.is_dir).count() as u64;
        let bytes = plan.iter().filter(|i| !i.is_dir).map(|i| i.size).sum::<u64>();
        self.update(|p| {
            p.counting = false;
            p.files_total += files;
            p.bytes_total += bytes;
        });
    }

    /// Walks remote sources. With `follow_links`, links to directories are
    /// entered (downloads); without, a link is an item of its own (deletes
    /// must remove the link, never what it points to).
    fn plan_remote(&mut self, sess: &mut JobSession, sources: &[Source], mask: &str, follow_links: bool,
        failed: &mut HashSet<usize>,
    ) -> R<Vec<Item>> {
        let mut plan = Vec::new();
        for (top, (_, path, is_dir, is_link, size, modified)) in remote_sources(sources).into_iter().enumerate() {
            let name = remote::split(path).map(|(_, n)| n).unwrap_or_default();
            let rel = apply_rename_mask(mask, &name);
            if is_link && !follow_links {
                plan.push(Item { src: path.to_string(), rel, is_dir: false, is_link: true, size, modified, top });
                continue;
            }
            let mut stack = vec![(path.to_string(), rel, is_dir, 0usize)];
            let mut first = true;
            while let Some((src, rel, is_dir, depth)) = stack.pop() {
                if self.cancelled() {
                    return Err(CANCELLED.into());
                }
                self.update(|p| p.current = src.clone());
                if !is_dir {
                    if first {
                        plan.push(Item { src, rel, is_dir: false, is_link: false, size, modified, top });
                    }
                    first = false;
                    continue;
                }
                let listed = if depth < MAX_DEPTH { sess.call(|fs| fs.list(&src)) }
                    else { Err(io::Error::other("The remote folder tree is too deep.")) };
                let mut children = match listed {
                    Ok(list) => list,
                    Err(e) => {
                        if self.cancelled() { return Err(CANCELLED.into()); }
                        if self.copy_policy.transfer.skip_unreadable
                            && matches!(e.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound)
                        {
                            self.update(|p| p.transfer_skipped = true);
                        } else {
                            self.error(format!("{src}: {e}"));
                        }
                        failed.insert(top);
                        first = false;
                        continue;
                    }
                };
                if first {
                    plan.push(Item { src: src.clone(), rel: rel.clone(), is_dir: true, is_link: false, size: 0, modified, top });
                }
                first = false;
                children.retain(|e| e.name != "." && e.name != "..");
                children.sort_by(|a, b| b.name.cmp(&a.name));
                for e in children {
                    let child = remote::join(&src, &e.name);
                    let child_rel = format!("{rel}/{}", e.name);
                    if e.is_dir && (!e.is_link || follow_links) {
                        plan.push(Item { src: child.clone(), rel: child_rel.clone(), is_dir: true, is_link: e.is_link, size: 0, modified: e.modified, top });
                        stack.push((child, child_rel, true, depth + 1));
                    } else {
                        plan.push(Item { src: child, rel: child_rel, is_dir: false, is_link: e.is_link, size: e.size, modified: e.modified, top });
                    }
                }
            }
        }
        // The stack walk pushed directories ahead of their contents but in
        // the wrong order between siblings; a stable sort on the path fixes it.
        plan.sort_by(|a, b| (a.top, a.rel.as_str()).cmp(&(b.top, b.rel.as_str())));
        Ok(plan)
    }

    fn plan_local(&mut self, sources: &[PathBuf], mask: &str, exclude_links: bool) -> R<Vec<Item>> {
        let mut plan = Vec::new();
        for (top, src) in sources.iter().enumerate() {
            let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let mut stack = vec![(src.clone(), apply_rename_mask(mask, &name))];
            while let Some((path, rel)) = stack.pop() {
                if self.cancelled() {
                    return Err(CANCELLED.into());
                }
                let metadata = if exclude_links { path.symlink_metadata() } else { path.metadata() };
                let meta = match metadata {
                    Ok(m) => m,
                    Err(e) => {
                        self.error(format!("{}: {e}", path.display()));
                        continue;
                    }
                };
                if exclude_links && crate::safe_output::is_reparse(&meta) { continue; }
                let src_str = path.to_string_lossy().into_owned();
                if meta.is_dir() {
                    plan.push(Item { src: src_str, rel: rel.clone(), is_dir: true, is_link: false, size: 0, modified: meta.modified().ok(), top });
                    let mut children: Vec<_> = std::fs::read_dir(&path).map(|rd| rd.flatten().collect()).unwrap_or_default();
                    children.sort_by_key(|e| std::cmp::Reverse(e.file_name()));
                    for c in children {
                        stack.push((c.path(), format!("{rel}/{}", c.file_name().to_string_lossy())));
                    }
                } else {
                    plan.push(Item { src: src_str, rel, is_dir: false, is_link: false, size: meta.len(), modified: meta.modified().ok(), top });
                }
            }
        }
        plan.sort_by(|a, b| (a.top, a.rel.as_str()).cmp(&(b.top, b.rel.as_str())));
        Ok(plan)
    }

    /// Progress callback for one file starting at `base` bytes.
    fn file_progress(&self, base: u64) -> impl FnMut(u64) -> bool + '_ {
        let mut last = 0u64;
        move |done| {
            self.update(|p| {
                p.cur_done = done;
                p.bytes_done = base + done;
            });
            self.hold_transfer(done.saturating_sub(last));
            last = done;
            !self.cancelled()
        }
    }

    fn start_file(&self, src: &str, target: &str, size: u64) -> u64 {
        let mut base = 0;
        self.update(|p| {
            p.current = src.to_string();
            p.target = target.to_string();
            p.cur_done = 0;
            p.cur_total = size;
            base = p.bytes_done;
        });
        base
    }

    fn finish_file(&self, base: u64, size: u64) {
        self.update(|p| {
            p.files_done += 1;
            p.bytes_done = base + size;
        });
    }

    pub(super) fn run_remote_transfer(&mut self, req: &OpRequest, dest: Dest, is_move: bool, force_binary: bool) -> R<()> {
        if req.sources.iter().any(|s| matches!(s, Source::Archive { .. })) {
            return Err("Copying between archives and servers is not supported; unpack first.".into());
        }
        let local: Vec<PathBuf> = req.sources.iter().filter_map(|s| if let Source::Fs(p) = s { Some(p.clone()) } else { None }).collect();
        let remote_src = remote_sources(&req.sources);
        let use_mode = !force_binary && !self.verify && !matches!(req.kind, OpKind::CopyReplace);
        match dest {
            Dest::Dir(dir) => self.download(&req.sources, &dir, &req.mask, is_move, None, use_mode),
            Dest::Archive { .. } => Err("Files on a server cannot be copied into an archive directly; download them first.".into()),
            Dest::Remote { conn, dir } if remote_src.is_empty() => self.upload(&conn, &local, &dir, &req.mask, is_move, None, use_mode),
            Dest::Remote { conn, dir } => {
                if !local.is_empty() {
                    return Err("Select either local files or files on the server, not both.".into());
                }
                if is_move && remote_src.iter().all(|(c, ..)| c.id == conn.id) {
                    self.move_on_server(&conn, &req.sources, &dir, &req.mask)
                } else {
                    self.server_to_server(&req.sources, &conn, &dir, &req.mask, is_move, None)
                }
            }
        }
    }

    pub(super) fn run_filtered_remote(&mut self, request: &OpRequest, moving: bool, rules: &TransferRules,
        entries: &crate::search::EntryFilter, directories: &crate::mask::TransferDirectories) -> R<()> {
        let filter = Some(Filtered { rules, entries, directories });
        match request.dest.as_ref() {
            Some(Dest::Dir(dir)) if request.sources.iter().all(|source| matches!(source, Source::Remote { .. })) => {
                self.download(&request.sources, dir, &request.mask, moving, filter, !self.verify)
            }
            Some(Dest::Remote { conn, dir }) if request.sources.iter().all(|source| matches!(source, Source::Fs(_))) => {
                let paths: Vec<_> = request.sources.iter().filter_map(|source| match source {
                    Source::Fs(path) => Some(path.clone()), _ => None,
                }).collect();
                self.upload(conn, &paths, dir, &request.mask, moving, filter, !self.verify)
            }
            Some(Dest::Remote { conn, dir }) if request.sources.iter().all(|source| matches!(source, Source::Remote { .. })) => {
                self.server_to_server(&request.sources, conn, dir, &request.mask, moving, filter)
            }
            _ => Err("Select files from a single server or local folder.".into()),
        }
    }

    fn filter_remote_plan(&mut self, sess: &mut JobSession, conn: &Arc<Connection>, plan: Vec<Item>,
        sources: &[Source], dest: &Dest, filter: Filtered<'_>) -> R<Vec<Item>> {
        let mut selected = Vec::new();
        let mut targets = HashSet::new();
        for item in plan {
            if self.cancelled() { return Err(CANCELLED.into()); }
            let Source::Remote { path, conn: source_conn, .. } = &sources[item.top] else { continue };
            if source_conn.id != conn.id { return Err("Select filtered files from a single server.".into()); }
            let root = remote::split(path).map_or_else(|| "/".to_owned(), |(parent, _)| parent);
            let relative = item.src.strip_prefix(&root).unwrap_or(&item.src).trim_start_matches('/');
            let (target, ignored) = match dest {
                Dest::Dir(dir) => {
                    let path = archive::safe_join(dir, &item.rel).ok_or("Unsafe remote file name.")?;
                    (path.to_string_lossy().to_lowercase(), filter.rules.ignored.hides(&path, item.is_dir))
                }
                Dest::Remote { conn: target_conn, dir } => {
                    let path = remote::join(dir, &item.rel);
                    if conn.id == target_conn.id && path == item.src {
                        return Err("Cannot transfer a file onto itself.".into());
                    }
                    let ignored = filter.rules.ignored.hides_remote_below(target_conn, &path, item.is_dir, Some(dir));
                    (path, ignored)
                }
                Dest::Archive { .. } => return Err("Download files before packing.".into()),
            };
            if item.is_link || ignored
                || filter.rules.ignored.hides_remote_below(conn, &item.src, item.is_dir, Some(&root))
                || !filter.selects(&item, relative, None)
            {
                continue;
            }
            if !item.is_dir && filter.entries.reads_contents() {
                let data = sess.call(|fs| {
                    let mut file = tempfile::tempfile()?;
                    fs.download(&item.src, &mut file, &mut |_| !self.cancelled())?;
                    file.rewind()?;
                    Ok(file)
                });
                let mut data = match data {
                    Ok(file) => file,
                    Err(_) if self.cancelled() => return Err(CANCELLED.into()),
                    Err(error) if self.copy_policy.transfer.skip_unreadable && remote::source_cannot_be_opened(&error) => {
                        self.skip_unreadable_source(item.size);
                        continue;
                    }
                    Err(error) => return Err(format!("{}: {error}", item.src)),
                };
                if !filter.entries.matches_reader(&mut data, self.sh.cancel.flag()).map_err(|error| error.to_string())? {
                    continue;
                }
            }
            if !item.is_dir && !targets.insert(target.clone()) {
                return Err(format!("Multiple files would write to {}", target));
            }
            selected.push(item);
        }
        filter.retain_related(&mut selected);
        Ok(selected)
    }

    fn finish_filtered_remote_file(&self, sess: &mut JobSession, item: &Item, sources: &[Source], is_move: bool) {
        if is_move && !self.cancelled() {
            let removed = sess.call_once(|fs| {
                let current = fs.properties(&item.src)?;
                if current.kind != Some(crate::remote::RemoteKind::File) || current.size != Some(item.size)
                    || item.modified.is_some() && current.modified != item.modified
                {
                    return Err(std::io::Error::other("The source changed and was kept."));
                }
                fs.remove_file(&item.src)
            });
            if let Err(error) = removed {
                self.error(format!("{}: {error}", item.src));
                return;
            }
        }
        if matches!(&sources[item.top], Source::Remote { path, .. } if path == &item.src) {
            self.update(|p| p.done_sources.push(sources[item.top].name()));
        }
    }

    // ---- download ------------------------------------------------------------------

    fn download(&mut self, sources: &[Source], dir: &Path, mask: &str, is_move: bool, filtered: Option<Filtered<'_>>, use_mode: bool) -> R<()> {
        let Some((conn, ..)) = remote_sources(sources).first().copied() else { return Ok(()) };
        let conn = conn.clone();
        let mut sess = self.open_download_session(&conn)?;
        let mut failed = HashSet::new();
        let mut plan = self.plan_remote(&mut sess, sources, mask, filtered.is_none(), &mut failed)?;
        if let Some(filter) = filtered {
            plan = self.filter_remote_plan(&mut sess, &conn, plan, sources, &Dest::Dir(dir.to_owned()), filter)?;
        }
        self.add_totals(&plan);
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        for item in &plan {
            if self.cancelled() {
                return Err(CANCELLED.into());
            }
            let target = if filtered.is_some() {
                archive::safe_join(dir, &item.rel).ok_or("Unsafe remote destination.")?
            } else {
                local_target(dir, &item.rel)
            };
            if item.is_dir {
                if let Err(e) = std::fs::create_dir_all(&target) {
                    self.error(format!("{}: {e}", target.display()));
                    failed.insert(item.top);
                }
                continue;
            }
            let ascii = use_mode && conn.ascii_transfer(&item.src);
            if !self.download_file(&mut sess, &conn, item, target, filtered.is_some(), !is_move && !ascii, ascii)? {
                failed.insert(item.top);
            } else if filtered.is_some() {
                self.finish_filtered_remote_file(&mut sess, item, sources, is_move);
            }
        }
        // Directory times last: writing files into them updates them.
        for item in plan.iter().filter(|i| self.copy_policy.preserve_folder_times && i.is_dir && !failed.contains(&i.top)) {
            if let Some(t) = item.modified {
                let path = if filtered.is_some() { archive::safe_join(dir, &item.rel) } else { Some(local_target(dir, &item.rel)) };
                if let Some(path) = path {
                    if let Err(error) = set_dir_mtime(&path, t) {
                        self.error(format!("Could not restore the folder time for {}: {error}", path.display()));
                    }
                }
            }
        }
        if filtered.is_none() {
            self.finish_tops(&mut sess, sources, &failed, is_move);
        }
        Ok(())
    }

    fn download_file(&mut self, sess: &mut JobSession, conn: &Connection, item: &Item, target: PathBuf, check_size: bool,
        can_resume: bool, ascii: bool) -> R<bool> {
        let mut target = target;
        let partial = target.symlink_metadata().ok().filter(|info| {
            can_resume && info.is_file() && !crate::safe_output::is_reparse(info) && info.len() > 0 && info.len() < item.size
        });
        let mut resume = None;
        let resolution = if self.copy_policy.transfer.resume_download {
            let partial = partial.ok_or_else(|| format!("{}: select a smaller, existing partial file for binary resume.", target.display()))?;
            if let Some(rejected) = self.reject_local_replacement(&target, &partial) {
                if rejected == Resolution::Cancel { return Err(CANCELLED.into()); }
                self.skip_file(item.size);
                return Ok(false);
            }
            let stamp = file_stamp(&partial);
            resume = Some(partial);
            Resolution::Write(Some(stamp))
        } else if let Some(partial) = partial.filter(|_| matches!(self.overwrite_mode, OverwriteMode::Ask | OverwriteMode::KeepQueueChoice)) {
            let conflict = Conflict {
                target: target.to_string_lossy().into_owned(), src_size: item.size, src_time: item.modified,
                dst_size: partial.len(), dst_time: partial.modified().ok(), local_files: None,
                allow_append: false, allow_rename_existing: false, allow_resume: true,
            };
            let choice = self.ask_conflict(conflict);
            if matches!(choice, Choice::Write | Choice::Resume)
                && let Some(rejected) = self.reject_local_replacement(&target, &partial)
            {
                if rejected == Resolution::Cancel { return Err(CANCELLED.into()); }
                self.skip_file(item.size);
                return Ok(false);
            }
            match choice {
                Choice::Resume => {
                    let stamp = file_stamp(&partial);
                    resume = Some(partial);
                    Resolution::Write(Some(stamp))
                }
                Choice::Write => Resolution::Write(Some(file_stamp(&partial))),
                Choice::Rename => Resolution::RenameTo(unique_name(&target)),
                Choice::RenameCopied(name) => self.conflict_name(&target, &name).map_or(Resolution::Skip, Resolution::RenameTo),
                Choice::Skip | Choice::Append | Choice::Displace(_) => Resolution::Skip,
                Choice::Cancel => Resolution::Cancel,
            }
        } else {
            self.resolve(&target, item.size, item.modified)
        };
        let publication = match resolution {
            Resolution::Write(expected) => Publication::for_destination(expected),
            Resolution::Skip => {
                self.skip_file(item.size);
                return Ok(false);
            }
            Resolution::RenameTo(p) => { target = p; Publication::New }
            Resolution::Displace(previous) => Publication::KeepPrevious(previous),
            Resolution::Cancel | Resolution::Append => return Err(CANCELLED.into()),
        };
        let parent = target.parent().unwrap_or_else(|| Path::new("."));
        let base = self.start_file(&format!("{}{}", conn.url_prefix(), item.src), &target.to_string_lossy(), item.size);
        let mut progress = self.file_progress(base);
        // Publish only a complete download so cancellation preserves an existing target.
        let result = sess.call(|fs| {
            std::fs::create_dir_all(parent)?;
            let mut file = tempfile::NamedTempFile::new_in(parent)?;
            if let Some(partial) = &resume {
                self.resume_into(fs, item, &target, partial, file.as_file_mut(), &mut progress)?;
            } else if ascii {
                fs.download_ascii(&item.src, file.as_file_mut(), &mut progress)?;
            } else {
                fs.download(&item.src, file.as_file_mut(), &mut progress)?;
            }
            if (resume.is_some() || check_size && !ascii) && file.as_file().metadata()?.len() != item.size {
                return Err(std::io::Error::other("Downloaded data differs from the listed file size."));
            }
            if let Some(t) = item.modified {
                let _ = file.as_file().set_modified(t);
            }
            Ok(file)
        });
        drop(progress);
        let result = result.and_then(|file| {
            self.sh.cancel.check()?;
            if let Some(partial) = &resume
                && !target.symlink_metadata().is_ok_and(|info| file_stamp(&info) == file_stamp(partial))
            {
                return Err(io::Error::other("The partial file changed while the download was running."));
            }
            file.as_file().sync_all()?;
            let (handle, temp) = file.into_parts();
            drop(handle);
            publish_copy(&target, publication, |replace| if replace { std::fs::rename(&temp, &target) }
                else { crate::safe_output::move_new(&temp, &target) })?;
            Ok(())
        });
        match result {
            Ok(()) => {
                self.finish_file(base, item.size);
                Ok(true)
            }
            Err(_) if self.cancelled() => {
                Err(CANCELLED.into())
            }
            Err(error) if self.copy_policy.transfer.skip_unreadable && remote::source_cannot_be_opened(&error) => {
                self.skip_unreadable_source(item.size);
                Ok(false)
            }
            Err(e) => {
                self.error(format!("{}: {e}", item.src));
                self.skip_file(0);
                Ok(false)
            }
        }
    }

    fn resume_into(&self, fs: &mut dyn crate::remote::RemoteFs, item: &Item, partial: &Path,
        expected: &std::fs::Metadata, staged: &mut std::fs::File, progress: &mut dyn FnMut(u64) -> bool) -> io::Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;
        let mut input = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0).open(partial)?;
        if file_stamp(&input.metadata()?) != file_stamp(expected) {
            return Err(io::Error::other("The partial file changed before the download could resume."));
        }
        let before = fs.properties(&item.src)?;
        if before.kind != Some(crate::remote::RemoteKind::File) || before.size != Some(item.size)
            || item.modified.is_some() && item.modified != before.modified
        {
            return Err(io::Error::other("The source changed before the download could resume."));
        }
        let size = expected.len();
        let start = size.saturating_sub(64 * 1024);
        let mut buffer = vec![0; 256 * 1024];
        let mut copied = 0;
        while copied < size {
            self.sh.cancel.check()?;
            let len = (size - copied).min(buffer.len() as u64) as usize;
            input.read_exact(&mut buffer[..len])?;
            staged.write_all(&buffer[..len])?;
            copied += len as u64;
        }
        input.seek(io::SeekFrom::Start(start))?;
        let mut overlap = vec![0; (size - start) as usize];
        input.read_exact(&mut overlap)?;
        let mut checked = ResumeWriter { overlap: &overlap, staged, remaining: item.size - size };
        fs.download_from(&item.src, start, &mut checked, &mut |done| progress(start + done))?;
        if !checked.overlap.is_empty() || checked.remaining != 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "Incomplete resumed download."));
        }
        let after = fs.properties(&item.src)?;
        if (before.kind, before.size, before.modified) != (after.kind, after.size, after.modified) {
            return Err(io::Error::other("The source changed while the download was running."));
        }
        Ok(())
    }

    /// Marks fully transferred top-level sources as done; for moves, deletes
    /// them on the server.
    fn finish_tops(&mut self, sess: &mut JobSession, sources: &[Source], failed: &HashSet<usize>, is_move: bool) {
        for (top, src) in sources.iter().enumerate() {
            if failed.contains(&top) || self.cancelled() {
                continue;
            }
            if is_move && !self.remove_remote_tree(sess, src) {
                continue;
            }
            let name = src.name();
            self.update(|p| p.done_sources.push(name));
        }
    }

    // ---- upload --------------------------------------------------------------------

    /// Entries of a remote directory, listed once per transfer.
    fn listing<'a>(sess: &mut JobSession, cache: &'a mut HashMap<String, HashMap<String, RemoteEntry>>, dir: &str) -> &'a mut HashMap<String, RemoteEntry> {
        cache.entry(dir.to_string()).or_insert_with(|| {
            sess.call(|fs| fs.list(dir)).map(|l| l.into_iter().map(|e| (e.name.clone(), e)).collect()).unwrap_or_default()
        })
    }

    /// Creates `dir` and its missing parents on the server.
    fn ensure_remote_dir(&mut self, sess: &mut JobSession, cache: &mut HashMap<String, HashMap<String, RemoteEntry>>, dir: &str) -> R<()> {
        if dir == "/" || sess.call(|fs| fs.list(dir)).is_ok() {
            return Ok(());
        }
        let mut path = String::new();
        for part in dir.split('/').filter(|p| !p.is_empty()) {
            let parent = if path.is_empty() { "/".to_string() } else { path.clone() };
            path = remote::join(&parent, part);
            if !Self::listing(sess, cache, &parent).contains_key(part) {
                sess.call(|fs| fs.mkdir(&path)).map_err(|e| format!("{path}: {e}"))?;
                cache.insert(path.clone(), HashMap::new());
            }
        }
        Ok(())
    }

    fn upload(&mut self, conn: &Arc<Connection>, sources: &[PathBuf], dir: &str, mask: &str, is_move: bool,
        filtered: Option<Filtered<'_>>, use_mode: bool) -> R<()> {
        let mut plan = self.plan_local(sources, mask, filtered.is_some() || is_move)?;
        let mut manifest = Vec::new();
        if is_move && filtered.is_none() {
            let mut targets = HashSet::new();
            for item in &plan {
                if self.cancelled() { return Err(CANCELLED.into()); }
                if !targets.insert(&item.rel) {
                    return Err(format!("Multiple sources would write to {}", item.rel));
                }
                manifest.push((item.top, MoveSource::capture(Path::new(&item.src))?));
            }
        }
        if let Some(filter) = filtered {
            let content = filter.entries.content_matcher().map_err(|error| error.to_string())?;
            let mut selected = Vec::new();
            let mut targets = HashSet::new();
            for mut item in plan {
                if self.cancelled() { return Err(CANCELLED.into()); }
                let path = Path::new(&item.src);
                let from = filter.rules.relative_to.as_deref().or_else(|| sources[item.top].parent());
                let relative = from.and_then(|base| path.strip_prefix(base).ok()).ok_or("Source is outside the branch directory.")?;
                let metadata = path.symlink_metadata().map_err(|error| error.to_string())?;
                if crate::safe_output::is_reparse(&metadata) || filter.rules.ignored.hides(path, item.is_dir)
                    || !filter.selects(&item, &relative.to_string_lossy().replace('\\', "/"), Some(&metadata))
                {
                    continue;
                }
                if !item.is_dir && filter.entries.reads_contents()
                    && !filter.entries.matches_path_with(path, &metadata, self.sh.cancel.flag(), Some(&content)).map_err(|error| error.to_string())?
                {
                    continue;
                }
                if filter.rules.relative_to.is_some() {
                    item.rel = if path == sources[item.top] {
                        relative.with_file_name(apply_rename_mask(mask, &relative.file_name().unwrap_or_default().to_string_lossy()))
                    } else { relative.to_owned() }.to_string_lossy().replace('\\', "/");
                }
                if filter.rules.ignored.hides_remote(conn, &remote::join(dir, &item.rel), item.is_dir) { continue; }
                if !item.is_dir && !targets.insert(item.rel.to_lowercase()) {
                    return Err(format!("Multiple files would write to {}", item.rel));
                }
                selected.push(item);
            }
            filter.retain_related(&mut selected);
            plan = selected;
        }
        self.add_totals(&plan);
        let mut sess = self.open_session(conn)?;
        let mut cache = HashMap::new();
        if self.copy_policy.transfer.selected_target_folders {
            let rows = sess.call(|fs| fs.list(dir)).map_err(|error| format!("{dir}: {error}"))?;
            cache.insert(dir.to_owned(), rows.into_iter().map(|row| (row.name.clone(), row)).collect());
        } else {
            self.ensure_remote_dir(&mut sess, &mut cache, dir)?;
        }
        let mut failed = HashSet::new();
        for item in &plan {
            if self.cancelled() {
                return Err(CANCELLED.into());
            }
            let target = format!("{}/{}", dir.trim_end_matches('/'), item.rel);
            let (parent, name) = remote::split(&target).unwrap_or(("/".into(), item.rel.clone()));
            if filtered.is_some() {
                self.ensure_remote_dir(&mut sess, &mut cache, &parent)?;
            }
            let existing = Self::listing(&mut sess, &mut cache, &parent).get(&name).cloned();
            if item.is_dir {
                if existing.as_ref().is_some_and(|e| e.is_dir) {
                    continue;
                }
                match sess.call(|fs| fs.mkdir(&target)) {
                    Ok(()) => {
                        let entry = RemoteEntry { name: name.clone(), is_dir: true, is_link: false, size: 0, modified: None, mode: None };
                        Self::listing(&mut sess, &mut cache, &parent).insert(name, entry);
                        cache.insert(target.clone(), HashMap::new());
                    }
                    Err(e) => {
                        self.error(format!("{target}: {e}"));
                        failed.insert(item.top);
                    }
                }
                continue;
            }
            let stamp = if filtered.is_some() && is_move {
                Some(file_stamp(&Path::new(&item.src).symlink_metadata().map_err(|error| error.to_string())?))
            } else {
                None
            };
            let ascii = use_mode && conn.ascii_transfer(&item.rel);
            if !self.upload_file(&mut sess, conn, &mut cache, item, &parent, name, ascii)? {
                failed.insert(item.top);
            } else if filtered.is_some() && !self.cancelled() {
                let path = Path::new(&item.src);
                if let Some(stamp) = stamp {
                    if !path.symlink_metadata().is_ok_and(|meta| meta.is_file() && file_stamp(&meta) == stamp) {
                        self.error(format!("{} changed during the upload and was kept.", item.src));
                        continue;
                    }
                    clear_readonly(path);
                    if let Err(error) = std::fs::remove_file(path) {
                        self.error(format!("{}: {error}", item.src));
                        continue;
                    }
                }
                if path == sources[item.top] {
                    self.update(|p| p.done_sources.push(path.file_name().unwrap_or_default().to_string_lossy().into_owned()));
                }
            }
        }
        drop(sess);
        if filtered.is_some() { return Ok(()); }
        // Never recursively delete a directory that may now contain new files.
        for (top, item) in manifest.iter().rev() {
            if self.cancelled() { return Err(CANCELLED.into()); }
            if !failed.contains(top) && let Err(error) = item.remove_unchanged() {
                self.error(error);
                failed.insert(*top);
            }
        }
        for (top, src) in sources.iter().enumerate() {
            if failed.contains(&top) || self.cancelled() {
                continue;
            }
            if is_move && src.symlink_metadata().is_ok() {
                self.error(format!("{} was not completely moved.", src.display()));
                continue;
            }
            let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            self.update(|p| p.done_sources.push(name));
        }
        Ok(())
    }

    fn resume_upload(&self, sess: &mut JobSession, partial: &RemoteEntry, target: &str,
        file: &mut std::fs::File, base: u64, size: u64) -> io::Result<()> {
        // Compare without staging another full local copy. Always drain the data connection.
        struct Compare<'a> {
            local: &'a mut std::fs::File,
            buffer: Vec<u8>,
            mismatch: bool,
        }
        impl Write for Compare<'_> {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                for part in data.chunks(self.buffer.len()) {
                    let buf = &mut self.buffer[..part.len()];
                    self.local.read_exact(buf)?;
                    self.mismatch |= buf != part;
                }
                Ok(data.len())
            }
            fn flush(&mut self) -> io::Result<()> { Ok(()) }
        }
        let check = |sess: &mut JobSession, file: &mut std::fs::File, expected| -> io::Result<()> {
            file.rewind()?;
            let mut out = Compare { local: file, buffer: vec![0; 128 * 1024], mismatch: false };
            sess.call_once(|fs| fs.download(target, &mut out, &mut |_| !self.cancelled()))?;
            if out.mismatch || out.local.stream_position()? != expected {
                return Err(io::Error::other("The server file differs from the local data at the resume point."));
            }
            Ok(())
        };
        check(sess, file, partial.size)?;
        let (parent, name) = remote::split(target).ok_or_else(|| io::Error::other("Invalid remote path."))?;
        if destination(sess, &parent, &name, "")?.as_ref() != Some(partial) || file.metadata()?.len() != size {
            return Err(io::Error::other("File changed before resume."));
        }
        let mut progress = self.file_progress(base);
        sess.call_once(|fs| fs.append_upload(target, partial.size, file, &mut |sent| progress(partial.size + sent)))
            .and_then(|_| check(sess, file, size))
            .map_err(|e| io::Error::new(e.kind(), format!("The server file may be incomplete. The source was kept. {e}")))
    }

    fn upload_file(
        &mut self,
        sess: &mut JobSession,
        conn: &Connection,
        cache: &mut HashMap<String, HashMap<String, RemoteEntry>>,
        item: &Item,
        parent: &str,
        mut name: String,
        ascii: bool,
    ) -> R<bool> {
        let existing = match destination(sess, parent, &name, "") {
            Ok(entry) => entry,
            Err(error) => {
                self.error(error.to_string());
                self.skip_file(item.size);
                return Ok(false);
            }
        };
        let mut approved = None;
        let mut resume = None;
        let mut keep_as = None;
        if let Some(e) = existing {
            let shown = format!("{}{}", conn.url_prefix(), remote::join(parent, &name));
            if e.is_dir {
                self.error(format!("{shown}: a directory with this name exists"));
                self.skip_file(item.size);
                return Ok(false);
            }
            let can_resume = !ascii && !e.is_link && e.size > 0 && e.size < item.size;
            match self.ask_conflict(Conflict {
                target: shown, src_size: item.size, src_time: item.modified, dst_size: e.size, dst_time: e.modified,
                local_files: None, allow_append: false, allow_rename_existing: !e.is_link, allow_resume: can_resume,
            }) {
                Choice::Resume if can_resume => resume = Some(e),
                Choice::Write => approved = Some(e),
                Choice::Skip => {
                    self.skip_file(item.size);
                    return Ok(false);
                }
                Choice::Rename => {
                    let names = Self::listing(sess, cache, parent);
                    name = unique_remote_name(&name, |n| names.contains_key(n));
                }
                Choice::Displace(None) => {
                    let names = Self::listing(sess, cache, parent);
                    keep_as = Some(unique_remote_name(&name, |candidate| names.keys().any(|name| name.eq_ignore_ascii_case(candidate))));
                    approved = Some(e);
                }
                Choice::Cancel | Choice::RenameCopied(_) | Choice::Displace(Some(_)) | Choice::Append | Choice::Resume => return Err(CANCELLED.into()),
            }
        }
        let target = remote::join(parent, &name);
        let base = self.start_file(&item.src, &format!("{}{target}", conn.url_prefix()), item.size);
        let mut file = match self.source_read(Path::new(&item.src), item.size, std::fs::File::open(&item.src)) {
            Ok(Some(file)) => file,
            Ok(None) => return Ok(false),
            Err(error) if error == CANCELLED => return Err(error),
            Err(error) => {
                self.error(error);
                self.skip_file(item.size);
                return Ok(false);
            }
        };
        let result = (|| -> std::io::Result<Option<String>> {
            if let Some(partial) = resume {
                self.resume_upload(sess, &partial, &target, &mut file, base, item.size)?;
                if let Some(t) = item.modified { let _ = sess.call_once(|fs| fs.set_modified(&target, t)); }
                return Ok(None);
            }
            let stage = RemoteStage::create(sess, parent)?;
            let sent = {
                let mut progress = self.file_progress(base);
                sess.call_once(|fs| {
                    if ascii { fs.upload_ascii(&stage.data, &mut file, &mut progress) }
                    else { fs.upload(&stage.data, &mut file, &mut progress) }
                })
            };
            let result = sent.and_then(|()| {
                if self.cancelled() {
                    return Err(std::io::ErrorKind::Interrupted.into());
                }
                if let Some(t) = item.modified {
                    let _ = sess.call_once(|fs| fs.set_modified(&stage.data, t));
                }
                if self.cancelled() {
                    return Err(std::io::ErrorKind::Interrupted.into());
                }
                publish_remote_with_previous(sess, &stage, &stage.data, parent, &name, approved.as_ref(), keep_as.as_deref())
            });
            stage.cleanup(sess);
            result
        })();
        match result {
            Ok(warning) => {
                let complete = warning.is_none() || keep_as.is_none();
                if let Some(warning) = warning {
                    self.error(warning);
                }
                let entry = RemoteEntry { name: name.clone(), is_dir: false, is_link: false, size: item.size, modified: item.modified, mode: None };
                Self::listing(sess, cache, parent).insert(name, entry);
                self.finish_file(base, item.size);
                Ok(complete)
            }
            Err(e) => {
                cache.remove(parent);
                if self.cancelled() && e.kind() == std::io::ErrorKind::Interrupted {
                    return Err(CANCELLED.into());
                }
                self.error(format!("{target}: {e}"));
                self.skip_file(0);
                Ok(false)
            }
        }
    }

    // ---- server side -----------------------------------------------------------------

    /// Move/rename within one server.
    fn move_on_server(&mut self, conn: &Arc<Connection>, sources: &[Source], dir: &str, mask: &str) -> R<()> {
        let mut sess = self.open_session(conn)?;
        let srcs = remote_sources(sources);
        self.update(|p| {
            p.counting = false;
            p.files_total = srcs.len() as u64;
        });
        let mut cache = HashMap::new();
        for (_, path, is_dir, _, size, modified) in srcs {
            if self.cancelled() {
                return Err(CANCELLED.into());
            }
            let name = remote::split(path).map(|(_, n)| n).unwrap_or_default();
            let new_name = apply_rename_mask(mask, &name);
            let target = remote::join(dir, &new_name);
            if target == path {
                self.update(|p| p.files_done += 1);
                continue;
            }
            self.update(|p| {
                p.current = path.to_string();
                p.target = target.clone();
            });
            let existing = match destination(&mut sess, dir, &new_name, path) {
                Ok(entry) => entry,
                Err(e) => {
                    self.error(format!("{target}: {e}"));
                    continue;
                }
            };
            let mut approved = None;
            let mut new_name = new_name;
            let mut keep_as = None;
            if let Some(e) = existing {
                if e.is_dir || is_dir {
                    self.error(format!("{target}: already exists"));
                    continue;
                }
                match self.ask_conflict(Conflict {
                    target: format!("{}{target}", conn.url_prefix()), src_size: size, src_time: modified,
                    dst_size: e.size, dst_time: e.modified, local_files: None, allow_append: false,
                    allow_rename_existing: !e.is_link, allow_resume: false,
                }) {
                    Choice::Write => approved = Some(e),
                    Choice::Skip => {
                        self.update(|p| p.files_done += 1);
                        continue;
                    }
                    Choice::Rename => {
                        let names = Self::listing(&mut sess, &mut cache, dir);
                        new_name = unique_remote_name(&new_name, |n| names.contains_key(n));
                    }
                    Choice::Displace(None) => {
                        let names = Self::listing(&mut sess, &mut cache, dir);
                        keep_as = Some(unique_remote_name(&new_name, |candidate| names.keys().any(|name| name.eq_ignore_ascii_case(candidate))));
                        approved = Some(e);
                    }
                    Choice::Cancel | Choice::RenameCopied(_) | Choice::Displace(Some(_)) | Choice::Append | Choice::Resume => return Err(CANCELLED.into()),
                }
            }
            if self.cancelled() {
                return Err(CANCELLED.into());
            }
            let result = if let Some(approved) = &approved {
                RemoteStage::create(&mut sess, dir).and_then(|stage| {
                    let result = publish_remote_with_previous(&mut sess, &stage, path, dir, &new_name, Some(approved), keep_as.as_deref());
                    stage.cleanup(&mut sess);
                    result
                })
            } else {
                destination(&mut sess, dir, &new_name, path).and_then(|existing| {
                    if existing.is_some() {
                        return Err(std::io::ErrorKind::AlreadyExists.into());
                    }
                    sess.call_once(|fs| fs.rename(path, &remote::join(dir, &new_name))).map(|()| None)
                })
            };
            cache.remove(dir);
            match result {
                Ok(warning) => {
                    if let Some(warning) = warning {
                        self.error(warning);
                    }
                    self.update(|p| {
                        p.files_done += 1;
                        p.done_sources.push(name);
                    });
                }
                Err(e) => self.error(format!("{path}: {e}")),
            }
        }
        Ok(())
    }

    /// Copy (or move) between servers, or within one server, through a
    /// temporary local file.
    fn server_to_server(&mut self, sources: &[Source], dest: &Arc<Connection>, dir: &str, mask: &str, is_move: bool, filtered: Option<Filtered<'_>>) -> R<()> {
        let Some((src_conn, ..)) = remote_sources(sources).first().copied() else { return Ok(()) };
        let src_conn = src_conn.clone();
        let mut src = self.open_download_session(&src_conn)?;
        if remote_sources(sources).iter().any(|(conn, ..)| conn.id != src_conn.id) {
            return Err("Select files from a single server.".into());
        }
        let mut failed = HashSet::new();
        let mut plan = self.plan_remote(&mut src, sources, mask, filtered.is_none(), &mut failed)?;
        if let Some(filter) = filtered {
            let target = Dest::Remote { conn: dest.clone(), dir: dir.into() };
            plan = self.filter_remote_plan(&mut src, &src_conn, plan, sources, &target, filter)?;
        }
        self.add_totals(&plan);
        if src_conn.params.host.eq_ignore_ascii_case(&dest.params.host)
            && src_conn.params.port == dest.params.port
            && plan.iter().any(|item| item.src.eq_ignore_ascii_case(&remote::join(dir, &item.rel))) {
            return Err("Source and destination are the same server path.".into());
        }
        let mut dst = self.open_session(dest)?;
        let mut cache = HashMap::new();
        if self.copy_policy.transfer.selected_target_folders {
            let rows = dst.call(|fs| fs.list(dir)).map_err(|error| format!("{dir}: {error}"))?;
            cache.insert(dir.to_owned(), rows.into_iter().map(|row| (row.name.clone(), row)).collect());
        } else {
            self.ensure_remote_dir(&mut dst, &mut cache, dir)?;
        }
        let tmp_dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let tmp = tmp_dir.path().join("transfer");
        for item in &plan {
            if self.cancelled() {
                let _ = std::fs::remove_file(&tmp);
                return Err(CANCELLED.into());
            }
            let target = format!("{}/{}", dir.trim_end_matches('/'), item.rel);
            let (parent, name) = remote::split(&target).unwrap_or(("/".into(), item.rel.clone()));
            if filtered.is_some() {
                self.ensure_remote_dir(&mut dst, &mut cache, &parent)?;
            }
            let existing = Self::listing(&mut dst, &mut cache, &parent).get(&name).cloned();
            if item.is_dir {
                if !existing.as_ref().is_some_and(|e| e.is_dir) {
                    if let Err(e) = dst.call(|fs| fs.mkdir(&target)) {
                        self.error(format!("{target}: {e}"));
                        failed.insert(item.top);
                    }
                    cache.insert(target.clone(), HashMap::new());
                }
                continue;
            }
            // Download to the temporary file, then upload it.
            self.start_file(&format!("{}{}", src_conn.url_prefix(), item.src), &tmp.to_string_lossy(), item.size);
            let fetched = src.call(|fs| {
                let mut f = std::fs::File::create(&tmp)?;
                fs.download(&item.src, &mut f, &mut |_| !self.cancelled())?;
                if f.metadata()?.len() != item.size { return Err(io::Error::other("Source size changed during transfer.")); }
                Ok(())
            });
            if let Err(e) = fetched {
                if self.cancelled() {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(CANCELLED.into());
                }
                if self.copy_policy.transfer.skip_unreadable && remote::source_cannot_be_opened(&e) {
                    self.skip_unreadable_source(item.size);
                } else {
                    self.error(format!("{}: {e}", item.src));
                    self.skip_file(item.size);
                }
                failed.insert(item.top);
                continue;
            }
            let staged = Item { src: tmp.to_string_lossy().into_owned(), rel: item.rel.clone(), is_dir: false, is_link: false, size: item.size, modified: item.modified, top: item.top };
            let ok = self.upload_file(&mut dst, dest, &mut cache, &staged, &parent, name, false);
            let _ = std::fs::remove_file(&tmp);
            if !ok? {
                failed.insert(item.top);
            } else if filtered.is_some() {
                self.finish_filtered_remote_file(&mut src, item, sources, is_move);
            }
        }
        drop(dst);
        if filtered.is_none() {
            self.finish_tops(&mut src, sources, &failed, is_move);
        }
        Ok(())
    }

    // ---- delete ------------------------------------------------------------------------

    pub(super) fn delete_remote(&mut self, sources: &[Source]) -> R<()> {
        let Some((conn, ..)) = remote_sources(sources).first().copied() else { return Ok(()) };
        let conn = conn.clone();
        let mut sess = self.open_session(&conn)?;
        let mut failed = HashSet::new();
        let plan = self.plan_remote(&mut sess, sources, "*.*", false, &mut failed)?;
        self.update(|p| {
            p.counting = false;
            p.files_total = plan.len() as u64;
        });
        // Contents before their directories.
        for item in plan.iter().rev() {
            if self.cancelled() {
                return Err(CANCELLED.into());
            }
            if !self.remove_remote_item(&mut sess, item) {
                failed.insert(item.top);
            }
        }
        for (top, src) in sources.iter().enumerate() {
            if !failed.contains(&top) {
                let name = src.name();
                self.update(|p| p.done_sources.push(name));
            }
        }
        Ok(())
    }

    fn remove_remote_item(&mut self, sess: &mut JobSession, item: &Item) -> bool {
        self.update(|p| p.current = item.src.clone());
        let res = if item.is_dir && !item.is_link { sess.call(|fs| fs.remove_dir(&item.src)) } else { sess.call(|fs| fs.remove_file(&item.src)) };
        match res {
            Ok(()) => {
                self.update(|p| p.files_done += 1);
                true
            }
            Err(e) => {
                self.error(format!("{}: {e}", item.src));
                false
            }
        }
    }

    /// Deletes one top-level source on the server (after a move).
    fn remove_remote_tree(&mut self, sess: &mut JobSession, src: &Source) -> bool {
        let mut failed = HashSet::new();
        let Ok(plan) = self.plan_remote(sess, std::slice::from_ref(src), "*.*", false, &mut failed) else { return false };
        if !failed.is_empty() { return false; }
        let mut ok = true;
        for item in plan.iter().rev() {
            let before = self.sh.progress.lock().unwrap().files_done;
            ok &= self.remove_remote_item(sess, item);
            // Deleting is part of the move, not extra files.
            self.update(|p| p.files_done = before);
        }
        ok
    }
}

/// `name(1).ext`, `name(2).ext`, ... not taken yet.
fn unique_remote_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (1..).map(|i| format!("{stem}({i}){ext}")).find(|n| !taken(n)).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::live_tests::{fixture, servers, trust_in};
    use crate::remote::{ConnParams, Protocol, Secret};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum FtpStall {
        Greeting,
        PassiveReply,
        TransferReply,
        ActiveDataConnect,
        DirectoryData,
        Data,
        PartialData,
        Completion,
    }

    fn assert_peer_closed(stream: &mut impl std::io::Read) {
        // Windows can reset a connection closed before the client reads the pending reply.
        match stream.read(&mut [0]) {
            Ok(0) => {}
            Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
            result => panic!("Expected the client to close the FTP socket, got {result:?}"),
        }
    }

    fn stalled_ftp(stall: FtpStall) -> (u16, std::sync::mpsc::Receiver<()>, std::thread::JoinHandle<()>) {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        use std::time::Duration;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (ready, reached) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut control, _) = listener.accept().unwrap();
            control.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
            let mut reader = BufReader::new(control.try_clone().unwrap());
            if stall != FtpStall::Greeting {
                control.write_all(b"220 Ready\r\n").unwrap();
                let mut passive = None;
                loop {
                    let mut line = String::new();
                    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    let reply: &[u8] = match line.split_whitespace().next().unwrap() {
                        "USER" => b"230 Logged in\r\n",
                        "TYPE" => b"200 Binary\r\n",
                        "FEAT" => b"500 Command not supported\r\n",
                        "PWD" => b"257 \"/\"\r\n",
                        "CWD" => b"250 Directory changed\r\n",
                        "PORT" | "EPRT" => b"200 Active mode\r\n",
                        "PASV" if stall == FtpStall::PassiveReply => break,
                        "PASV" => {
                            let data = TcpListener::bind("127.0.0.1:0").unwrap();
                            let port = data.local_addr().unwrap().port();
                            write!(control, "227 Entering Passive Mode (127,0,0,1,{},{})\r\n", port / 256, port % 256).unwrap();
                            passive = Some(data);
                            continue;
                        }
                        "RETR" if stall == FtpStall::ActiveDataConnect => {
                            control.write_all(b"150 Opening data connection\r\n").unwrap();
                            break;
                        }
                        "RETR" | "LIST" => {
                            let (mut data, _) = passive.take().unwrap().accept().unwrap();
                            if stall != FtpStall::TransferReply {
                                control.write_all(b"150 Opening data connection\r\n").unwrap();
                            }
                            if stall == FtpStall::Completion {
                                data.write_all(b"hello world").unwrap();
                                drop(data);
                                ready.send(()).unwrap();
                            } else {
                                if stall == FtpStall::PartialData {
                                    data.write_all(b"hello").unwrap();
                                }
                                ready.send(()).unwrap();
                                // Keep the data socket open even if the client closes control first.
                                data.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
                                assert_peer_closed(&mut data);
                            }
                            assert_peer_closed(&mut reader);
                            return;
                        }
                        verb => panic!("unexpected FTP command: {verb}"),
                    };
                    control.write_all(reply).unwrap();
                }
            }
            ready.send(()).unwrap();
            assert_peer_closed(&mut reader);
        });
        (port, reached, server)
    }

    #[test]
    fn cancelling_ftp_download_interrupts_stalled_sockets_and_preserves_existing_file() {
        use std::time::Duration;

        let root = fixture();
        let state = tempfile::tempdir().unwrap();
        let mut params = ConnParams::new(Protocol::Ftp, "127.0.0.1");
        params.port = servers::ftp(root.path(), None);
        let trust = trust_in(state.path());
        for stall in [
            FtpStall::Greeting, FtpStall::PassiveReply, FtpStall::TransferReply,
            FtpStall::ActiveDataConnect, FtpStall::DirectoryData, FtpStall::Data,
            FtpStall::PartialData, FtpStall::Completion,
        ] {
            let panel = remote::connect(&params, &trust).unwrap();
            let (port, reached, server) = stalled_ftp(stall);
            let mut transfer_params = params.clone();
            transfer_params.port = port;
            transfer_params.passive = stall != FtpStall::ActiveDataConnect;
            let conn = Connection::new(transfer_params, "test".into(), trust.clone(), panel);
            let dest = tempfile::tempdir().unwrap();
            let target = dest.path().join("hello.txt");
            let request = OpRequest {
                kind: OpKind::CopyReplace,
                sources: vec![Source::Remote {
                    conn: conn.clone(), path: "/hello.txt".into(), is_dir: stall == FtpStall::DirectoryData, is_link: false,
                    size: 11, modified: None,
                }],
                dest: Some(Dest::Dir(dest.path().into())),
                mask: "*.*".into(),
            };
            if stall != FtpStall::Data {
                std::fs::write(&target, b"existing").unwrap();
            }
            let job = Job::start(1, request, egui::Context::default(), None);
            reached.recv_timeout(Duration::from_secs(5)).unwrap_or_else(|e| {
                let progress = job.progress();
                panic!("{stall:?} was not reached: {e}; {}; {:?}", progress.current, progress.errors);
            });
            if stall == FtpStall::PartialData {
                let deadline = Instant::now() + Duration::from_secs(2);
                while job.progress().cur_done < 5 {
                    assert!(Instant::now() < deadline, "FTP client did not receive the initial bytes");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            job.cancel();
            let result = loop {
                let progress = job.progress();
                if progress.finished {
                    break progress;
                }
                assert!(Instant::now() < deadline, "FTP download stayed open after Cancel at {stall:?}");
                std::thread::sleep(Duration::from_millis(5));
            };
            assert!(result.cancelled && result.errors.is_empty(), "{stall:?}: {:?}", result.errors);
            server.join().unwrap();
            if stall == FtpStall::Data {
                assert_eq!(std::fs::read_dir(dest.path()).unwrap().count(), 0);
            } else {
                assert_eq!(std::fs::read(&target).unwrap(), b"existing", "{stall:?}");
                assert_eq!(std::fs::read_dir(dest.path()).unwrap().count(), 1);
            }
            assert!(conn.with(|fs| fs.list("/")).unwrap().iter().any(|entry| entry.name == "hello.txt"));
        }
    }

    #[test]
    fn filtered_server_move_keeps_unpaired_files() {
        let state = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        let trust = trust_in(state.path());
        let connect = |root: &Path| {
            let mut params = ConnParams::new(Protocol::Ftp, "127.0.0.1");
            params.port = servers::ftp(root, None);
            Connection::new(params.clone(), "filter".into(), trust.clone(), remote::connect(&params, &trust).unwrap())
        };
        let source = connect(src.path());
        let target = connect(dst.path());
        std::fs::create_dir(src.path().join("tree")).unwrap();
        for name in ["photo.jpg", "photo.cr2", "keep.cr2"] {
            std::fs::write(src.path().join("tree").join(name), name).unwrap();
        }
        let result = run(OpRequest {
            kind: OpKind::FilteredTransfer { moving: true, verify: false, rules: Box::new(TransferRules {
                spec: r"*.jpg>*.cr2 | **\".into(), preset: None, plugins: Vec::new(), relative_to: None, ignored: Arc::default(),
            }) },
            sources: vec![remote_src(&source, "/tree", true)],
            dest: Some(Dest::Remote { conn: target, dir: "/".into() }), mask: "*.*".into(),
        });
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        for name in ["photo.jpg", "photo.cr2"] {
            assert_eq!(std::fs::read_to_string(dst.path().join("tree").join(name)).unwrap(), name);
            assert!(!src.path().join("tree").join(name).exists());
        }
        assert!(src.path().join("tree/keep.cr2").exists() && !dst.path().join("tree/keep.cr2").exists());
    }

    #[test]
    fn filtered_ftp_moves_use_exact_files_from_local_and_remote_trees() {
        let server = tempfile::tempdir().unwrap();
        let local = tempfile::tempdir().unwrap();
        let trust = trust_in(local.path());
        let mut params = ConnParams::new(Protocol::Ftp, "127.0.0.1");
        params.port = servers::ftp(server.path(), None);
        let conn = Connection::new(params.clone(), "filter".into(), trust.clone(), remote::connect(&params, &trust).unwrap());
        let source = local.path().join("tree");
        std::fs::create_dir_all(source.join("sub")).unwrap();
        std::fs::write(source.join("sub/file.txt"), b"accepted").unwrap();
        std::fs::write(source.join("sub/excluded.bak"), b"keep local").unwrap();
        let transfer = |spec: &str| OpKind::FilteredTransfer { moving: true, verify: false, rules: Box::new(TransferRules {
            spec: spec.into(), preset: None, plugins: Vec::new(), relative_to: None, ignored: Arc::default(),
        }) };
        let sent = run(OpRequest { kind: transfer(r"sub\**\*.txt | **\"),
            sources: vec![Source::Fs(source.clone())],
            dest: Some(Dest::Remote { conn: conn.clone(), dir: "/".into() }), mask: "*.*".into() });
        assert!(sent.errors.is_empty(), "{:?}", sent.errors);
        assert!(!source.join("sub/file.txt").exists());
        assert!(source.join("sub/excluded.bak").is_file());
        let remote_file = server.path().join("tree/sub/file.txt");
        assert_eq!(std::fs::read(&remote_file).unwrap(), b"accepted");
        std::fs::write(server.path().join("tree/sub/excluded.bak"), b"keep on server").unwrap();
        let down = local.path().join("downloads");
        let received = run(OpRequest { kind: transfer(r"sub\**\*.txt | **\"),
            sources: vec![remote_src(&conn, "/tree", true)],
            dest: Some(Dest::Dir(down.clone())), mask: "*.*".into() });
        assert!(received.errors.is_empty(), "{:?}", received.errors);
        assert_eq!(std::fs::read(down.join("tree/sub/file.txt")).unwrap(), b"accepted");
        assert!(!remote_file.exists());
        assert!(server.path().join("tree/sub/excluded.bak").is_file() && !down.join("tree/sub/excluded.bak").exists());
    }

    #[test]
    fn ftp_move_keeps_files_created_during_upload() {
        let server = tempfile::tempdir().unwrap();
        let local = tempfile::tempdir().unwrap();
        let trust = trust_in(local.path());
        let mut params = ConnParams::new(Protocol::Ftp, "127.0.0.1");
        params.port = servers::ftp(server.path(), None);
        let conn = Connection::new(params.clone(), "move".into(), trust.clone(), remote::connect(&params, &trust).unwrap());
        let source = local.path().join("tree");
        let target = server.path().join("tree");
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(&target).unwrap();
        std::fs::write(source.join("file"), b"new data").unwrap();
        std::fs::write(target.join("file"), b"old").unwrap();
        let job = Job::start(1, OpRequest { kind: OpKind::Move, sources: vec![Source::Fs(source.clone())],
            dest: Some(Dest::Remote { conn, dir: "/".into() }), mask: "*.*".into() }, egui::Context::default(), None);
        let started = Instant::now();
        let mut decided = false;
        loop {
            let progress = job.progress();
            if !decided && progress.conflict.is_some() {
                std::fs::write(source.join("late"), b"keep").unwrap();
                decided = true;
                job.decide(Decision::Overwrite);
            }
            if progress.finished {
                assert!(decided && !progress.errors.is_empty() && progress.done_sources.is_empty());
                break;
            }
            assert!(started.elapsed().as_secs() < 15);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(std::fs::read(target.join("file")).unwrap(), b"new data");
        assert_eq!(std::fs::read(source.join("late")).unwrap(), b"keep");
        assert!(!source.join("file").exists());
    }

    #[test]
    fn ftp_auto_transfers_text_and_binary_in_the_same_job() {
        let server = tempfile::tempdir().unwrap();
        let local = tempfile::tempdir().unwrap();
        let trust = trust_in(local.path());
        let mut params = ConnParams::new(Protocol::Ftp, "127.0.0.1");
        params.port = servers::ftp(server.path(), None);
        params.transfer_mode = remote::TransferMode::Auto;
        let conn = Connection::new(params.clone(), "text and binary".into(), trust.clone(), remote::connect(&params, &trust).unwrap());
        assert!(conn.ascii_transfer("notes.txt"));
        conn.set_transfer_mode(remote::TransferMode::Binary);
        assert!(!conn.ascii_transfer("notes.txt"));
        conn.set_transfer_mode(remote::TransferMode::Ascii);
        assert!(conn.ascii_transfer("payload.bin"));
        conn.set_transfer_mode(remote::TransferMode::Auto);
        std::fs::write(local.path().join("notes.txt"), b"one\ntwo\r\nthree").unwrap();
        std::fs::write(local.path().join("payload.bin"), b"\n\r\0").unwrap();
        let sent = run(OpRequest {
            kind: OpKind::Copy, sources: ["notes.txt", "payload.bin"].map(|name| Source::Fs(local.path().join(name))).to_vec(),
            dest: Some(Dest::Remote { conn: conn.clone(), dir: "/".into() }), mask: "*.*".into(),
        });
        assert!(sent.errors.is_empty(), "{:?}", sent.errors);
        assert_eq!(std::fs::read(server.path().join("notes.txt")).unwrap(), b"one\r\ntwo\r\nthree");
        assert_eq!(std::fs::read(server.path().join("payload.bin")).unwrap(), b"\n\r\0");
        std::fs::write(server.path().join("notes.txt"), b"line 1\nline 2").unwrap();
        let dest = local.path().join("downloads");
        let received = run(OpRequest {
            kind: OpKind::Copy,
            sources: vec![remote_src(&conn, "/notes.txt", false), remote_src(&conn, "/payload.bin", false)],
            dest: Some(Dest::Dir(dest.clone())), mask: "*.*".into(),
        });
        assert!(received.errors.is_empty(), "{:?}", received.errors);
        assert_eq!(std::fs::read(dest.join("notes.txt")).unwrap(), b"line 1\r\nline 2");
        assert_eq!(std::fs::read(dest.join("payload.bin")).unwrap(), b"\n\r\0");
    }

    #[test]
    fn resumed_ftp_ftps_and_sftp_preserve_partial_data_on_mismatch() {
        let server = tempfile::tempdir().unwrap();
        let local = tempfile::tempdir().unwrap();
        let data: Vec<u8> = (0..256 * 1024).map(|offset| ((offset * 31 + offset / 113) % 251) as u8).collect();
        std::fs::write(server.path().join("payload.bin"), &data).unwrap();
        let tls = servers::self_signed(local.path());
        let mut trust = trust_in(local.path());
        trust.accepted.push(remote::trust::cert_fingerprint(&tls.der));
        let ftp = servers::ftp(server.path(), None);
        let ftps = servers::ftp(server.path(), Some(&tls));
        let sftp = servers::sftp(server.path(), "u", "p");
        trust.store.save_host_key("127.0.0.1", sftp.port, &sftp.host_key.to_openssh().unwrap()).unwrap();
        for (protocol, port) in [(Protocol::Ftp, ftp), (Protocol::Ftps, ftps), (Protocol::Sftp, sftp.port)] {
            std::fs::write(server.path().join("payload.bin"), &data).unwrap();
            let mut params = ConnParams::new(protocol, "127.0.0.1");
            params.port = port;
            if protocol == Protocol::Sftp {
                params.user = "u".into();
                params.password = Some(Secret("p".into()));
                params.key_file = Some(local.path().join("no-key"));
            } else if protocol == Protocol::Ftps {
                params.user = "test".into();
                params.password = Some(Secret("test".into()));
            }
            let conn = Connection::new(params.clone(), "resume".into(), trust.clone(), remote::connect(&params, &trust).unwrap());
            let path = local.path().join("payload.bin");
            let start = 128 * 1024;
            for corrupted in [true, false] {
                let mut prefix = data[..start].to_vec();
                if corrupted { prefix[start - 27] ^= 0xFF; }
                std::fs::write(&path, &prefix).unwrap();
                let request = OpRequest { kind: OpKind::Copy, sources: vec![Source::Remote {
                    conn: conn.clone(), path: "/payload.bin".into(), is_dir: false, is_link: false,
                    size: data.len() as u64, modified: None,
                }], dest: Some(Dest::Dir(local.path().into())), mask: "*.*".into() };
                let job = Job::start(1, request, egui::Context::default(), None);
                let start = Instant::now();
                let mut chosen = false;
                let result = loop {
                    let progress = job.progress();
                    if let Some(conflict) = &progress.conflict && !chosen {
                        assert!(conflict.allow_resume);
                        job.decide(Decision::Resume);
                        chosen = true;
                    }
                    if progress.finished { break progress; }
                    assert!(start.elapsed().as_secs() < 15);
                    std::thread::sleep(std::time::Duration::from_millis(5));
                };
                assert!(chosen);
                if corrupted {
                    assert!(result.errors.iter().any(|error| error.contains("resume point")), "{protocol:?} {:?}", result.errors);
                    assert_eq!(std::fs::read(&path).unwrap(), prefix);
                } else {
                    assert!(result.errors.is_empty(), "{protocol:?} {:?}", result.errors);
                    assert_eq!(std::fs::read(&path).unwrap(), data);
                }
            }
            let remote_file = server.path().join("payload.bin");
            for corrupted in [true, false] {
                let mut prefix = data[..start].to_vec();
                if corrupted { prefix[1] ^= 0xff; }
                std::fs::write(&remote_file, &prefix).unwrap();
                let request = OpRequest { kind: OpKind::Copy, sources: vec![Source::Fs(path.clone())],
                    dest: Some(Dest::Remote { conn: conn.clone(), dir: "/".into() }), mask: "*.*".into() };
                let job = Job::start(1, request, egui::Context::default(), None);
                let timer = Instant::now();
                let mut chosen = false;
                let result = loop {
                    let progress = job.progress();
                    if let Some(conflict) = &progress.conflict && !chosen {
                        assert!(conflict.allow_resume);
                        job.decide(Decision::Resume);
                        chosen = true;
                    }
                    if progress.finished { break progress; }
                    assert!(timer.elapsed().as_secs() < 15);
                    std::thread::sleep(std::time::Duration::from_millis(5));
                };
                assert!(chosen);
                assert_eq!(result.errors.is_empty(), !corrupted, "{protocol:?} {:?}", result.errors);
                assert_eq!(std::fs::read(&remote_file).unwrap(), if corrupted { &prefix } else { &data }.as_slice());
                assert_eq!(std::fs::read(&path).unwrap(), data);
            }
        }
    }

    #[test]
    fn server_names_cannot_escape_the_target() {
        let base = Path::new(r"C:\dl");
        assert_eq!(local_target(base, "a/b.txt"), PathBuf::from(r"C:\dl\a\b.txt"));
        assert_eq!(local_target(base, r"..\..\evil.exe"), PathBuf::from(r"C:\dl\.._.._evil.exe"));
        assert_eq!(local_target(base, "x/../y"), PathBuf::from(r"C:\dl\x\_\y"));
        assert_eq!(local_target(base, "c:/Windows"), PathBuf::from(r"C:\dl\c_\Windows"));
        assert_eq!(local_name("con?.txt "), "con_.txt");
        assert_eq!(local_name("nul.txt"), "_nul.txt");
        assert_eq!(local_name("COM1"), "_COM1");
        assert_eq!(local_name("COMPUTER.txt"), "COMPUTER.txt");
        assert_eq!(unique_remote_name("a.txt", |n| n == "a(1).txt"), "a(2).txt");
    }

    fn run(req: OpRequest) -> Progress {
        run_with_behavior(req, TransferBehavior::default())
    }

    fn run_with_behavior(req: OpRequest, transfer: TransferBehavior) -> Progress {
        let job = Job::start_controlled(1, req, egui::Context::default(), None, None,
            CopyPolicy { transfer, ..Default::default() });
        let t0 = Instant::now();
        loop {
            let p = job.progress();
            if p.conflict.is_some() {
                job.decide(Decision::OverwriteAll);
            }
            if p.finished {
                return p;
            }
            assert!(t0.elapsed() < std::time::Duration::from_secs(60), "job timed out");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn parameterized_remote_rename_keeps_both_versions_and_skip_keeps_local_destination() {
        for protocol in [crate::remote::Protocol::Ftp, crate::remote::Protocol::Sftp] {
            let root = fixture();
            let local = tempfile::tempdir().unwrap();
            let config = tempfile::tempdir().unwrap();
            let trust = trust_in(config.path());
            let mut params = ConnParams::new(protocol, "127.0.0.1");
            let server = if protocol == crate::remote::Protocol::Sftp {
                let server = servers::sftp(root.path(), "u", "p");
                trust.store.save_host_key("127.0.0.1", server.port, &server.host_key.to_openssh().unwrap()).unwrap();
                params.port = server.port;
                params.user = "u".into();
                params.password = Some(Secret("p".into()));
                Some(server)
            } else {
                params.port = servers::ftp(root.path(), None);
                None
            };
            let connection = Connection::new(params.clone(), "test".into(), trust.clone(), remote::connect(&params, &trust).unwrap());
            let source = local.path().join("hello.txt");
            std::fs::write(&source, b"new contents").unwrap();
            let result = run_with_behavior(OpRequest {
                kind: OpKind::Copy, sources: vec![Source::Fs(source.clone())],
                dest: Some(Dest::Remote { conn: connection.clone(), dir: "/".into() }), mask: "*.*".into(),
            }, TransferBehavior { overwrite: Some(OverwriteMode::RenameTarget), ..Default::default() });
            assert!(result.errors.is_empty(), "{protocol:?}: {:?}", result.errors);
            assert_eq!(std::fs::read(root.path().join("hello.txt")).unwrap(), b"new contents");
            assert_eq!(std::fs::read(root.path().join("hello(1).txt")).unwrap(), b"hello world");
            assert_eq!(std::fs::read(&source).unwrap(), b"new contents");

            let output = local.path().join("download");
            std::fs::create_dir(&output).unwrap();
            std::fs::write(output.join("missing.txt"), b"keep existing").unwrap();
            let result = run_with_behavior(OpRequest {
                kind: OpKind::Copy,
                sources: vec![remote_src(&connection, "/missing.txt", false), remote_src(&connection, "/hello.txt", false)],
                dest: Some(Dest::Dir(output.clone())), mask: "*.*".into(),
            }, TransferBehavior { overwrite: Some(OverwriteMode::Replace), skip_unreadable: true, ..Default::default() });
            assert!(result.errors.is_empty() && result.transfer_skipped, "{protocol:?}: {:?}", result.errors);
            assert_eq!(std::fs::read(output.join("missing.txt")).unwrap(), b"keep existing");
            assert_eq!(std::fs::read(output.join("hello.txt")).unwrap(), b"new contents");
            drop(server);
        }
    }

    fn remote_src(conn: &Arc<Connection>, path: &str, is_dir: bool) -> Source {
        Source::Remote { conn: conn.clone(), path: path.into(), is_dir, is_link: false, size: 0, modified: None }
    }

    fn fault_server(root: &Path, state: &Path, fault: servers::SftpFault) -> (Arc<Connection>, servers::SftpServer) {
        let server = servers::sftp_with_fault(root, "u", "p", 0, fault);
        let trust = trust_in(state);
        trust.store.save_host_key("127.0.0.1", server.port, &server.host_key.to_openssh().unwrap()).unwrap();
        let mut params = ConnParams::new(Protocol::Sftp, "127.0.0.1");
        params.port = server.port;
        params.user = "u".into();
        params.password = Some(Secret("p".into()));
        let conn = Connection::new(params.clone(), "fault server".into(), trust.clone(), remote::connect(&params, &trust).unwrap());
        (conn, server)
    }

    #[test]
    fn failed_remote_upload_keeps_destination_and_move_source() {
        for fault in [servers::SftpFault::RefuseUpload, servers::SftpFault::PartialUpload] {
            let root = fixture();
            let local = tempfile::tempdir().unwrap();
            let state = tempfile::tempdir().unwrap();
            let (conn, _) = fault_server(root.path(), state.path(), fault);
            let source = local.path().join("hello.txt");
            std::fs::write(&source, b"new contents").unwrap();
            let result = run(OpRequest {
                kind: OpKind::Move,
                sources: vec![Source::Fs(source.clone())],
                dest: Some(Dest::Remote { conn, dir: "/".into() }),
                mask: "*.*".into(),
            });
            assert!(!result.errors.is_empty());
            assert!(result.done_sources.is_empty());
            assert_eq!(std::fs::read(source).unwrap(), b"new contents");
            assert_eq!(std::fs::read(root.path().join("hello.txt")).unwrap(), b"hello world");
            assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 2);
        }
    }

    #[test]
    fn cancelled_remote_upload_keeps_destination_and_cleans_partial_data() {
        use std::time::Duration;
        let root = fixture();
        let local = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let (conn, _) = fault_server(root.path(), state.path(), servers::SftpFault::SlowUpload);
        let source = local.path().join("hello.txt");
        std::fs::write(&source, vec![7; 8 * 1024 * 1024]).unwrap();
        let job = Job::start(1, OpRequest {
            kind: OpKind::Move,
            sources: vec![Source::Fs(source.clone())],
            dest: Some(Dest::Remote { conn, dir: "/".into() }),
            mask: "*.*".into(),
        }, egui::Context::default(), None);
        let start = Instant::now();
        loop {
            let progress = job.progress();
            if progress.conflict.is_some() {
                job.decide(Decision::OverwriteAll);
            }
            if progress.cur_done > 0 && !progress.finished {
                job.cancel();
                break;
            }
            assert!(!progress.finished && start.elapsed() < Duration::from_secs(12), "{:?}", progress.errors);
            std::thread::sleep(Duration::from_millis(5));
        }
        let start = Instant::now();
        loop {
            let progress = job.progress();
            if progress.finished {
                assert!(progress.cancelled && progress.errors.is_empty(), "{:?}", progress.errors);
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(12));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(source.exists());
        assert_eq!(std::fs::read(root.path().join("hello.txt")).unwrap(), b"hello world");
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 2);
    }

    #[test]
    fn remote_move_restores_backup_on_failure_and_preserves_it_after_ambiguous_reply() {
        for fault in [servers::SftpFault::RefuseCommit, servers::SftpFault::CommitWithoutSuccessReply] {
            let root = fixture();
            let state = tempfile::tempdir().unwrap();
            let (conn, server) = fault_server(root.path(), state.path(), fault);
            let source = root.path().join("sub dir").join("hello.txt");
            let target = root.path().join("hello.txt");
            std::fs::write(&source, b"new contents").unwrap();
            let result = run(OpRequest {
                kind: OpKind::Move,
                sources: vec![remote_src(&conn, "/sub dir/hello.txt", false)],
                dest: Some(Dest::Remote { conn: conn.clone(), dir: "/".into() }),
                mask: "*.*".into(),
            });
            assert!(!result.errors.is_empty());
            assert!(result.done_sources.is_empty());
            assert_eq!(server.commit_attempts.load(Ordering::Relaxed), 1);
            if fault == servers::SftpFault::RefuseCommit {
                assert_eq!(std::fs::read(&source).unwrap(), b"new contents");
                assert_eq!(std::fs::read(&target).unwrap(), b"hello world");
                assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 2);
            } else {
                assert!(!source.exists());
                assert_eq!(std::fs::read(&target).unwrap(), b"new contents");
                let recovery = std::fs::read_dir(root.path()).unwrap().map(Result::unwrap)
                    .find(|e| e.file_name().to_string_lossy().starts_with("mc-transfer-")).unwrap();
                assert_eq!(std::fs::read(recovery.path().join("original")).unwrap(), b"hello world");
                assert!(result.errors.iter().any(|e| e.contains(recovery.file_name().to_str().unwrap())));
            }
        }
    }

    #[test]
    fn ftp_and_ftps_publish_replacements_and_remove_staging_files() {
        let local = tempfile::tempdir().unwrap();
        let source = local.path().join("hello.txt");
        std::fs::write(&source, b"new contents").unwrap();
        for protocol in [Protocol::Ftp, Protocol::Ftps] {
            let root = fixture();
            let state = tempfile::tempdir().unwrap();
            let tls = (protocol == Protocol::Ftps).then(|| servers::self_signed(state.path()));
            let mut params = ConnParams::new(protocol, "127.0.0.1");
            params.port = servers::ftp(root.path(), tls.as_ref());
            let mut trust = trust_in(state.path());
            if let Some(tls) = tls {
                trust.accepted.push(remote::trust::cert_fingerprint(&tls.der));
                params.user = "test".into();
                params.password = Some(Secret("test".into()));
            }
            let conn = Connection::new(params.clone(), "ftp".into(), trust.clone(), remote::connect(&params, &trust).unwrap());
            let result = run(OpRequest {
                kind: OpKind::Copy, sources: vec![Source::Fs(source.clone())],
                dest: Some(Dest::Remote { conn, dir: "/".into() }), mask: "*.*".into(),
            });
            assert!(result.errors.is_empty(), "{protocol:?}: {:?}", result.errors);
            assert_eq!(std::fs::read(root.path().join("hello.txt")).unwrap(), b"new contents");
            assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 2);
        }
    }

    /// Upload, download, move on the server, copy between servers and
    /// delete, against an SFTP and an FTP server.
    #[test]
    fn transfers_with_servers() {
        let local = tempfile::tempdir().unwrap();
        let tree = local.path().join("tree");
        std::fs::create_dir_all(tree.join("deep").join("er")).unwrap();
        std::fs::create_dir_all(tree.join("empty")).unwrap();
        std::fs::write(tree.join("a.txt"), b"alpha").unwrap();
        std::fs::write(tree.join("deep").join("er").join("b.bin"), vec![7u8; 100_000]).unwrap();

        let sftp_root = fixture();
        let server = servers::sftp(sftp_root.path(), "u", "p");
        let state = tempfile::tempdir().unwrap();
        let trust = trust_in(state.path());
        trust.store.save_host_key("127.0.0.1", server.port, &server.host_key.to_openssh().unwrap()).unwrap();
        let mut p = ConnParams::new(Protocol::Sftp, "127.0.0.1");
        p.port = server.port;
        p.user = "u".into();
        p.password = Some(Secret("p".into()));
        p.key_file = Some(PathBuf::from("does-not-exist"));
        let sftp = Connection::new(p.clone(), "sftp".into(), trust.clone(), remote::connect(&p, &trust).unwrap());

        // Upload a tree.
        let r = run(OpRequest { kind: OpKind::Copy, sources: vec![Source::Fs(tree.clone())], dest: Some(Dest::Remote { conn: sftp.clone(), dir: "/up".into() }), mask: "*.*".into() });
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!((r.files_total, r.files_done, r.bytes_done), (2, 2, 100_005));
        assert_eq!(std::fs::read(sftp_root.path().join("up").join("tree").join("deep").join("er").join("b.bin")).unwrap().len(), 100_000);
        assert!(sftp_root.path().join("up").join("tree").join("empty").is_dir());

        // Uploading again asks (answered "overwrite all" by the test).
        let r = run(OpRequest { kind: OpKind::Copy, sources: vec![Source::Fs(tree.join("a.txt"))], dest: Some(Dest::Remote { conn: sftp.clone(), dir: "/up/tree".into() }), mask: "*.*".into() });
        assert!(r.errors.is_empty(), "{:?}", r.errors);

        // Download it again.
        let down = local.path().join("down");
        let r = run(OpRequest { kind: OpKind::Copy, sources: vec![remote_src(&sftp, "/up/tree", true)], dest: Some(Dest::Dir(down.clone())), mask: "*.*".into() });
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(std::fs::read(down.join("tree").join("a.txt")).unwrap(), b"alpha");
        assert_eq!(std::fs::read(down.join("tree").join("deep").join("er").join("b.bin")).unwrap(), vec![7u8; 100_000]);
        assert!(down.join("tree").join("empty").is_dir());

        // Rename on the server (move within it, with a mask).
        let r = run(OpRequest { kind: OpKind::Move, sources: vec![remote_src(&sftp, "/hello.txt", false)], dest: Some(Dest::Remote { conn: sftp.clone(), dir: "/up".into() }), mask: "*.md".into() });
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert!(sftp_root.path().join("up").join("hello.md").is_file());
        assert!(!sftp_root.path().join("hello.txt").exists());

        // Copy from the SFTP server to an FTP server.
        let ftp_root = tempfile::tempdir().unwrap();
        let port = servers::ftp(ftp_root.path(), None);
        let mut fp = ConnParams::new(Protocol::Ftp, "127.0.0.1");
        fp.port = port;
        let ftp = Connection::new(fp.clone(), "ftp".into(), trust.clone(), remote::connect(&fp, &trust).unwrap());
        let r = run(OpRequest { kind: OpKind::Copy, sources: vec![remote_src(&sftp, "/up/tree", true)], dest: Some(Dest::Remote { conn: ftp.clone(), dir: "/".into() }), mask: "*.*".into() });
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(std::fs::read(ftp_root.path().join("tree").join("a.txt")).unwrap(), b"alpha");

        // Move from FTP to local: downloaded, then deleted on the server.
        let moved = local.path().join("moved");
        let r = run(OpRequest { kind: OpKind::Move, sources: vec![remote_src(&ftp, "/tree", true)], dest: Some(Dest::Dir(moved.clone())), mask: "*.*".into() });
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert!(moved.join("tree").join("deep").join("er").join("b.bin").is_file());
        assert!(!ftp_root.path().join("tree").exists());
        assert_eq!(r.done_sources, vec!["tree".to_string()]);

        // Delete a tree on the SFTP server.
        let r = run(OpRequest { kind: OpKind::Delete { recycle: false }, sources: vec![remote_src(&sftp, "/up", true)], dest: None, mask: String::new() });
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert!(!sftp_root.path().join("up").exists());
        assert!(sftp_root.path().join("sub dir").exists());
    }
}
