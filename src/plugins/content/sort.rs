//! Sort a snapshot off the UI thread. Never replace live rows or their selection.
use super::*;
use crate::{app::App, panel::Side, vfs::Location};

pub(crate) struct SortJob {
    pub column: usize,
    pub descending: bool,
    cancel: Arc<AtomicBool>,
    answer: Option<mpsc::Receiver<io::Result<(Vec<usize>, bool)>>>,
}

impl Drop for SortJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl App {
    pub(crate) fn sort_field(&mut self, side: Side, column: usize, r: Reference, direction: i32) {
        let tab = self.tab(side);
        let descending = match direction & 3 {
            1 => Some(false),
            2 => Some(true),
            _ => tab
                .plugin_sort
                .as_ref()
                .filter(|s| s.column == column)
                .map(|s| !s.descending),
        };
        let loc = tab.loc.clone();
        let rows: Vec<_> = tab
            .entries
            .iter()
            .map(|e| {
                (
                    e.name.clone(),
                    loc.child_path(e),
                    e.size,
                    e.modified,
                    e.attrs,
                    e.is_parent,
                    e.is_dir,
                )
            })
            .collect();
        let dirs_by_name = tab.directory_sort == crate::vfs::DirectorySort::Name;
        let plugin = r.resolve(&self.cfg.plugins).cloned();
        let wfx = if let Location::Wfx { module, dir, .. } = &loc {
            self.cfg
                .plugins
                .iter()
                .find(|p| p.enabled && p.path == **module && p.kind == Kind::FileSystem)
                .cloned()
                .map(|p| (p, dir.clone(), self.wfx_context()))
        } else {
            None
        };
        let cancel = Arc::<AtomicBool>::default();
        let (report, answer) = mpsc::channel();
        self.tab_mut(side).plugin_sort = Some(SortJob {
            column,
            descending: descending.unwrap_or(false),
            cancel: cancel.clone(),
            answer: Some(answer),
        });
        let ctx = self.ctx_clone();
        std::thread::spawn(move || {
            let result = (|| -> io::Result<_> {
                let mut values = Vec::with_capacity(rows.len());
                let default = if r.builtin() {
                    for (_, path, _, _, _, parent, _) in &rows {
                        if cancel.load(Ordering::Relaxed) {
                            return Err(io::ErrorKind::Interrupted.into());
                        }
                        values.push(if *parent { None } else {
                            path.as_ref().and_then(|path| {
                                r.builtin_value(path, &path.metadata().ok()?)
                            })
                        });
                    }
                    false
                } else if let Some(plugin) = plugin {
                    let reader = Reader::open(&plugin)?;
                    let default = reader
                        .fields
                        .iter()
                        .any(|f| f.name.eq_ignore_ascii_case(&r.field) && f.descending);
                    for (name, path, size, time, attrs, parent, _) in &rows {
                        if cancel.load(Ordering::Relaxed) {
                            return Err(io::ErrorKind::Interrupted.into());
                        }
                        values.push(if *parent {
                            None
                        } else if let Some(path) = path {
                            reader.get(path, &r, &cancel).ok().flatten()
                        } else {
                            reader.substitute(
                                &Path::new(&loc.display()).join(name),
                                &r,
                                *size,
                                *time,
                                *attrs,
                                false,
                            )?
                        });
                    }
                    default
                } else if let Some((plugin, dir, (runtime, config, prompt))) = wfx {
                    let names: Vec<_> = rows.iter().map(|row| format!("{dir}{}", row.0)).collect();
                    let (default, fields) = runtime.run_cancellable(
                        plugin,
                        config,
                        Some(prompt),
                        Some(cancel.clone()),
                        move |session| {
                            let default = session
                                .info
                                .fields
                                .iter()
                                .any(|f| f.name.eq_ignore_ascii_case(&r.field) && f.descending);
                            let mut fields = Vec::with_capacity(names.len());
                            for path in names {
                                if crate::plugins::filesystem::cancelled() {
                                    return Err(io::ErrorKind::Interrupted.into());
                                }
                                fields.push(if path.ends_with("\\..") {
                                    None
                                } else {
                                    session.field_value(&path, &r, false)
                                });
                            }
                            Ok((default, fields))
                        },
                    )?;
                    values = fields;
                    default
                } else {
                    return Err(io::ErrorKind::Unsupported.into());
                };
                let descending = descending.unwrap_or(default);
                let mut order: Vec<_> = (0..rows.len()).collect();
                order.sort_by(|&a, &b| {
                    let group = |i: usize| (!rows[i].5, !rows[i].6);
                    group(a).cmp(&group(b)).then_with(|| {
                        if dirs_by_name && rows[a].6 {
                            return rows[a].0.cmp(&rows[b].0);
                        }
                        let order = values[a]
                            .partial_cmp(&values[b])
                            .unwrap_or(std::cmp::Ordering::Equal);
                        if descending { order.reverse() } else { order }
                    })
                });
                let mut ranks = vec![0; rows.len()];
                for (rank, index) in order.into_iter().enumerate() {
                    ranks[index] = rank;
                }
                Ok((ranks, descending))
            })();
            let _ = report.send(result);
            ctx.request_repaint();
        });
    }

    pub(crate) fn poll_field_sort(&mut self, side: Side) {
        let tab = self.tab_mut(side);
        let Some(job) = tab.plugin_sort.as_mut() else {
            return;
        };
        let Some(answer) = job.answer.as_ref() else { return };
        let result = match answer.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(_) => Err(io::Error::other("Plugin sort worker stopped.")),
        };
        job.answer = None;
        match result {
            Ok((mut ranks, descending)) if ranks.len() == tab.entries.len() => {
                job.descending = descending;
                let cursor = ranks.get(tab.cursor).copied().unwrap_or(0);
                for i in 0..ranks.len() {
                    while ranks[i] != i {
                        let j = ranks[i];
                        tab.entries.swap(i, j);
                        ranks.swap(i, j);
                    }
                }
                tab.set_cursor(cursor);
            }
            Ok(_) => tab.plugin_sort = None,
            Err(e) => {
                tab.plugin_sort = None;
                self.toast(e.to_string());
            }
        }
    }
}
