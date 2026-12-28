use crate::mask::MaskSet;
use std::path::Path;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct IgnoreList {
    names: Vec<MaskSet>,
    paths: Vec<(String, bool)>,
    remote: Vec<RemoteRule>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Endpoint {
    Any,
    Host(String),
    Connection(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RemoteRule {
    protocol: String,
    endpoint: Endpoint,
    pattern: String,
    directories: bool,
}

impl IgnoreList {
    pub fn parse(lines: &str) -> Self {
        let mut list = Self::default();
        for line in lines.lines().map(str::trim).filter(|line| !line.is_empty()) {
            if let Some((protocol, tail)) = line.split_once(':')
                && (protocol == "*" || protocol.len() > 1 && !protocol.contains(['/', '\\', '*', '?'])) {
                let (endpoint, pattern) = tail.split_once(':').map_or((Endpoint::Any, tail), |(where_, pattern)| {
                    if let Some(name) = where_.strip_prefix('>') {
                        (Endpoint::Connection(name.to_owned()), pattern)
                    } else {
                        (Endpoint::Host(where_.trim_start_matches(['\\', '/']).to_owned()), pattern)
                    }
                });
                let pattern = pattern.trim().replace('"', "").replace('\\', "/");
                let value = pattern.trim_end_matches('/');
                if !value.is_empty() {
                    list.remote.push(RemoteRule { protocol: protocol.to_owned(), endpoint, pattern: value.to_owned(),
                        directories: pattern.len() != value.len() });
                }
                continue;
            }
            let stripped = line.trim_end_matches(['\\', '/']);
            if stripped.contains(['\\', '/']) || line.as_bytes().get(1) == Some(&b':') {
                let path = stripped.replace('/', "\\").replace('"', "");
                list.paths.push((path, stripped.len() != line.len()));
            } else {
                list.names.push(MaskSet::parse(line));
            }
        }
        list
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty() && self.paths.is_empty() && self.remote.is_empty()
    }

    pub(crate) fn hides_plugin(&self, plugin: &str, path: &str, is_dir: bool) -> bool {
        self.hides_endpoint(plugin, "", plugin, &path.replace('\\', "/"), is_dir, None)
    }

    pub(crate) fn hides_remote(&self, conn: &crate::remote::Connection, path: &str, is_dir: bool) -> bool {
        self.hides_remote_below(conn, path, is_dir, None)
    }

    pub(crate) fn hides_remote_below(&self, conn: &crate::remote::Connection, path: &str, is_dir: bool, base: Option<&str>) -> bool {
        let protocol = match conn.params.protocol {
            crate::remote::Protocol::Ftp => "FTP",
            crate::remote::Protocol::Ftps | crate::remote::Protocol::FtpsImplicit => "FTPS",
            crate::remote::Protocol::Sftp => "SFTP",
        };
        self.hides_endpoint(protocol, &conn.params.host, &conn.name, path, is_dir, base)
    }

    fn hides_endpoint(&self, protocol: &str, host: &str, connection: &str, path: &str, is_dir: bool, base: Option<&str>) -> bool {
        if self.names.is_empty() && self.remote.is_empty() { return false; }
        let mut path = path.trim_end_matches('/');
        let mut directory = is_dir;
        while let Some((parent, name)) = path.rsplit_once('/') {
            if base == Some(path) { break; }
            if self.names.iter().any(|mask| mask.matches(name, directory)) {
                return true;
            }
            if self.remote.iter().any(|rule| {
                (rule.protocol == "*" || rule.protocol.eq_ignore_ascii_case(protocol)
                    || rule.protocol.eq_ignore_ascii_case("FTP") && protocol == "FTPS")
                    && (!rule.directories || directory)
                    && match &rule.endpoint {
                        Endpoint::Any => true,
                        Endpoint::Host(value) => value.eq_ignore_ascii_case(host),
                        Endpoint::Connection(value) => value.eq_ignore_ascii_case(connection),
                    }
                    && match rule.pattern.contains('/') {
                        true => crate::mask::wildcard(rule.pattern.trim_start_matches('/'), path.trim_start_matches('/')),
                        false => crate::mask::wildcard(&rule.pattern, name),
                    }
            }) {
                return true;
            }
            path = parent;
            directory = true;
        }
        false
    }

    pub fn hides(&self, path: &Path, is_dir: bool) -> bool {
        self.hides_below(path, is_dir, None)
    }

    pub fn hides_below(&self, path: &Path, is_dir: bool, base: Option<&Path>) -> bool {
        if self.is_empty() { return false; }
        for (index, current) in path.ancestors().enumerate() {
            if base == Some(current) { break; }
            let dir = index != 0 || is_dir;
            if let Some(name) = current.file_name() {
                let name = name.to_string_lossy();
                if self.names.iter().any(|mask| mask.matches(&name, dir)) { return true; }
            }
            if !self.paths.is_empty() {
                let full = crate::vfs::display_path(current);
                let relative = if full.as_bytes().get(1) == Some(&b':') { &full[2..] } else { &full };
                if self.paths.iter().any(|(rule, dirs)| {
                    if *dirs && !dir { return false; }
                    let value = if rule.starts_with('\\') && !rule.starts_with("\\\\") { relative } else { &full };
                    crate::mask::wildcard(rule, value)
                }) { return true; }
            }
        }
        false
    }

    pub(crate) fn contains_for_delete(&self, sources: &[crate::ops::Source], cancel: &std::sync::Arc<crate::remote::Cancellation>) -> std::io::Result<bool> {
        use crate::ops::Source;
        for source in sources {
            cancel.check()?;
            match source {
                Source::Fs(root) if root.is_dir() => {
                    if crate::safe_output::is_reparse(&root.symlink_metadata()?) { continue; }
                    let mut pending = vec![root.clone()];
                    while let Some(path) = pending.pop() {
                        for item in std::fs::read_dir(&path)? {
                            cancel.check()?;
                            let item = item?;
                            let path = crate::vfs::exact_path(item.path());
                            let meta = path.symlink_metadata()?;
                            if self.hides_below(&path, meta.is_dir(), Some(root)) { return Ok(true); }
                            if meta.is_dir() && !crate::safe_output::is_reparse(&meta) { pending.push(path); }
                        }
                    }
                }
                Source::Remote { conn, path, is_dir: true, is_link: false, .. } => {
                    let mut session = crate::remote::JobSession::open_cancellable(conn, cancel.clone())?;
                    let mut pending = vec![(path.clone(), 0)];
                    while let Some((parent, depth)) = pending.pop() {
                        if depth >= 256 { return Err(std::io::Error::other("Directory nesting limit reached.")); }
                        for entry in session.call(|provider| provider.list(&parent))? {
                            cancel.check()?;
                            if matches!(entry.name.as_str(), "" | "." | "..") || entry.name.contains(['/', '\0']) { continue; }
                            let child = crate::remote::join(&parent, &entry.name);
                            if self.hides_remote_below(conn, &child, entry.is_dir, Some(path)) { return Ok(true); }
                            if entry.is_dir && !entry.is_link { pending.push((child, depth + 1)); }
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignore_patterns_apply_to_names_full_paths_and_hidden_ancestors() {
        let rules = IgnoreList::parse("*.bak *.old\nC:\\work\\private.txt\n\\scratch\\\ncache\\");
        for (path, dir, expected) in [
            (r"D:\deep\notebook.old", false, true), (r"c:\WORK\private.txt", false, true),
            (r"D:\work\private.txt", false, false), (r"F:\scratch\child.txt", false, true),
            (r"C:\code\cache\build", false, true), (r"C:\code\cache", false, false),
            (r"C:\code\cache", true, true),
        ] {
            assert_eq!(rules.hides(Path::new(path), dir), expected, "{path}");
        }
    }

    #[test]
    fn remote_ignore_rules_distinguish_hosts_connections_and_protocols() {
        let rules = IgnoreList::parse("FTP:*.tmp\nFTP:Server:secret/\nFTP:>Work archive:notes.txt\nSFTP:/work/*/ignore.txt\n*:private.dat");
        assert!(rules.hides_endpoint("FTPS", "server", "new", "/x/a.tmp", false, None));
        assert!(!rules.hides_endpoint("SFTP", "server", "new", "/x/a.tmp", false, None));
        assert!(rules.hides_endpoint("FTP", "server", "new", "/path/secret/child", false, None));
        assert!(!rules.hides_endpoint("FTP", "other", "new", "/path/secret/child", false, None));
        assert!(rules.hides_endpoint("FTP", "other", "Work archive", "/x/notes.txt", false, None));
        assert!(!rules.hides_endpoint("FTP", "other", "other", "/x/notes.txt", false, None));
        assert!(rules.hides_endpoint("SFTP", "other", "other", "/work/sub/deep/ignore.txt", false, None));
        assert!(rules.hides_endpoint("SFTP", "other", "other", "/x/private.dat", false, None));
        assert!(!rules.hides_endpoint("FTP", "server", "new", "/path/secret/child", false, Some("/path/secret")));
    }
}
