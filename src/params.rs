//! Parameter placeholders for buttons and menu commands, as in Total
//! Commander: `%P%N` (file under the cursor with path), `%T` (target
//! directory), `%S` (selected names), `%L` (list file of the selection)...

use std::io::Write;
use std::path::{Path, PathBuf};

pub(crate) const WORKING_DIR: &str = "%{cwd}";
pub(crate) const WSL_WORKING_DIR: &str = "%{wsl-cwd}";

/// What a panel shows, as far as the placeholders need it.
#[derive(Clone, Debug, Default)]
pub struct PanelInfo {
    /// Directory with a trailing backslash.
    pub dir: String,
    /// Name under the cursor; `None` on "..".
    pub cursor: Option<String>,
    /// Selected names, in list order.
    pub selected: Vec<String>,
    pub archive: Option<String>,
}

impl PanelInfo {
    /// The selection, or the entry under the cursor when nothing is selected.
    fn targets(&self, keep_empty: bool) -> Vec<String> {
        if !self.selected.is_empty() || keep_empty {
            self.selected.clone()
        } else {
            self.cursor.iter().cloned().collect()
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Context {
    pub source: PanelInfo,
    pub target: PanelInfo,
    /// The active (source) panel is the left one; `%X` switches to left/right.
    pub source_is_left: bool,
}

#[derive(Debug, Default, PartialEq)]
pub struct Expanded {
    pub args: String,
    /// The parameters started with `?`: let the user edit them first.
    pub ask: bool,
    /// Temporary list file (`%L`, `%F`...), to delete when the program ends.
    pub list_file: Option<PathBuf>,
}

#[derive(Clone, Copy, PartialEq)]
enum ListKind {
    Ansi,
    Oem,
    Utf8,
    Utf16,
}

/// Expands placeholders without a launch directory.
pub(crate) fn expand_with_alias(template: &str, ctx: &Context, alias: Option<&str>) -> Expanded {
    expand_for_launch(template, ctx, alias, None)
}

pub(crate) fn expand_for_launch(template: &str, ctx: &Context, alias: Option<&str>, working_dir: Option<&Path>) -> Expanded {
    let mut t = template.trim_start();
    let ask = t.starts_with('?');
    if ask {
        t = t[1..].trim_start();
    }
    let mut flags = String::new();
    let mut rest = t;
    while let Some((_, placeholder)) = rest.split_once('%') {
        let Some(ch) = placeholder.chars().next() else { break; };
        rest = &placeholder[ch.len_utf8()..];
        if ch == '|' {
            rest = rest.split_once('|').map_or("", |(_, after)| after);
        } else if matches!(ch, 'Q' | 'Y' | 'y' | 'a' | 'Z') {
            flags.push(ch);
        }
    }
    let mut st = State {
        ctx,
        no_quotes: flags.contains('Q'),
        keep_empty: flags.contains('Y'),
        skip_empty_list: flags.contains('y'),
        include_target_list: flags.contains('a'),
        archive_paths: flags.contains('Z'),
        unquote_env: false,
        left_right: false,
        list_file: None,
        alias,
        working_dir,
    };
    let mut out = String::new();
    let mut word = String::new();
    let mut quoted = false;
    for c in t.chars() {
        if c == '"' {
            quoted = !quoted;
        }
        if c.is_whitespace() && !quoted {
            out.push_str(&st.word(&std::mem::take(&mut word)));
            out.push(c);
        } else {
            word.push(c);
        }
    }
    out.push_str(&st.word(&word));
    Expanded { args: out.trim().to_string(), ask, list_file: st.list_file }
}

struct State<'a> {
    ctx: &'a Context,
    no_quotes: bool,
    keep_empty: bool,
    skip_empty_list: bool,
    include_target_list: bool,
    archive_paths: bool,
    unquote_env: bool,
    left_right: bool,
    list_file: Option<PathBuf>,
    alias: Option<&'a str>,
    working_dir: Option<&'a Path>,
}

/// One expanded piece of a word.
enum Piece {
    /// A single value (a path or name): the word gets quotes if it has spaces.
    Single(String),
    /// Several names, already quoted one by one.
    Multi(String),
    Text(String),
}

#[derive(Clone, Copy, Default)]
struct NameAffixes<'a> {
    prefix: &'a str,
    before_extension: &'a str,
    suffix: &'a str,
}

impl State<'_> {
    /// Expands one whitespace-separated word, quoting it when a single
    /// value with spaces went into it (unless it has quotes of its own).
    fn word(&mut self, w: &str) -> String {
        if w.is_empty() {
            return String::new();
        }
        if matches!(w, WORKING_DIR | WSL_WORKING_DIR) {
            let absolute = self.working_dir.filter(|dir| !dir.is_absolute()).and_then(|dir| std::path::absolute(dir).ok());
            let dir = absolute.as_deref().or(self.working_dir);
            return if w == WORKING_DIR {
                dir.map(|path| quote_if_needed(path.to_string_lossy().into_owned())).unwrap_or_default()
            } else {
                crate::win::wsl::directory_args(dir).into_iter()
                    .map(|arg| quote_if_needed(arg.to_string_lossy().into_owned())).collect::<Vec<_>>().join(" ")
            };
        }
        if let Some(inner) = w.strip_prefix('"').and_then(|value| value.strip_suffix('"'))
            && let Some(expanded) = self.quoted_selection(inner)
        {
            return expanded;
        }
        let chars: Vec<char> = w.chars().collect();
        let mut i = 0;
        let mut out = String::new();
        let mut single = false;
        while i < chars.len() {
            if chars[i] != '%' || i + 1 >= chars.len() {
                out.push(chars[i]);
                i += 1;
                continue;
            }
            let (piece, used) = self.placeholder(&chars[i + 1..]);
            match piece {
                Piece::Single(s) => {
                    single = true;
                    out.push_str(&s);
                }
                Piece::Multi(s) | Piece::Text(s) => out.push_str(&s),
            }
            i += 1 + used;
        }
        if single && !self.no_quotes && !w.contains('"') {
            quote_if_needed(out)
        } else {
            out
        }
    }

    fn quoted_selection(&self, word: &str) -> Option<String> {
        let ctx = self.ctx;
        let (source, target) = if self.left_right && !ctx.source_is_left {
            (&ctx.target, &ctx.source)
        } else {
            (&ctx.source, &ctx.target)
        };
        let mut rest = word;
        while let Some((_, placeholder)) = rest.split_once('%') {
            let maybe = ["P%S", "p%s", "P%s", "p%S", "T%R", "t%r", "T%r", "t%R", "S", "s", "R", "r"]
                .into_iter().find(|code| placeholder.starts_with(code));
            if let Some(code) = maybe {
                let panel = if code.ends_with(['R', 'r']) { target } else { source };
                let chars: Vec<char> = placeholder[code.len()..].chars().collect();
                let (names, used) = self.names(panel, &chars);
                let remainder: String = chars[used..].iter().collect();
                let (before_extension, suffix) = remainder.split_once("%E").unwrap_or(("", &remainder));
                let prefix = &word[..word.len() - placeholder.len() - 1];
                if prefix.contains('%') || before_extension.contains('%') || suffix.contains('%') {
                    return None;
                }
                let short = code.ends_with(['r', 's']);
                let path = (code.len() > 1).then(|| code.starts_with(['p', 't']));
                return Some(self.format_names(panel, names, short, path, NameAffixes { prefix, before_extension, suffix }));
            }
            if placeholder.is_empty() {
                break;
            }
            rest = if let Some(stripped) = placeholder.strip_prefix('%') { stripped }
                else if let Some(env) = placeholder.strip_prefix('|') { env.split_once('|').map_or("", |(_, after)| after) }
                else { placeholder };
        }
        None
    }

    /// Expands the placeholder after a `%`; returns it and the number of
    /// characters it used.
    fn placeholder(&mut self, s: &[char]) -> (Piece, usize) {
        let ctx = self.ctx;
        let (src, trg) = if self.left_right && !ctx.source_is_left {
            (&ctx.target, &ctx.source)
        } else {
            (&ctx.source, &ctx.target)
        };
        let next = s.get(1).copied();
        match s[0] {
            '%' => (Piece::Text("%".into()), 1),
            '|' => match s[1..].iter().position(|&c| c == '|') {
                Some(end) => {
                    let name: String = s[1..1 + end].iter().collect();
                    let value = std::env::var(&name).unwrap_or_default();
                    (Piece::Text(if self.unquote_env { value.replace('"', "") } else { value }), end + 2)
                }
                None => (Piece::Text("%|".into()), 1),
            },
            'X' => {
                self.left_right = true;
                (Piece::Text(String::new()), 1)
            }
            'x' => {
                self.left_right = false;
                (Piece::Text(String::new()), 1)
            }
            'q' => {
                self.unquote_env = !self.unquote_env;
                (Piece::Text(String::new()), 1)
            }
            'Q' | 'Y' | 'y' | 'Z' | 'z' => (Piece::Text(String::new()), 1),
            // %P%S / %T%R: every selected name with its path.
            'P' | 'p' if matches!(next, Some('%')) && matches!(s.get(2), Some('S' | 's')) => {
                let (names, used) = self.names(src, &s[3..]);
                (Piece::Multi(self.format_names(src, names, s[2] == 's', Some(s[0] == 'p'), NameAffixes::default())), 3 + used)
            }
            'T' | 't' if matches!(next, Some('%')) && matches!(s.get(2), Some('R' | 'r')) => {
                let (names, used) = self.names(trg, &s[3..]);
                (Piece::Multi(self.format_names(trg, names, s[2] == 'r', Some(s[0] == 't'), NameAffixes::default())), 3 + used)
            }
            'P' | 'p' => single(self.directory(src, s[0] == 'p'), &s[1..], 1),
            'T' | 't' => single(self.directory(trg, s[0] == 't'), &s[1..], 1),
            'N' | 'v' => field_single(src.cursor.clone().unwrap_or_default(), &s[1..], 1),
            'n' => field_single(self.short_name(src, src.cursor.as_deref().unwrap_or("")), &s[1..], 1),
            'V' => single(format!("{}{}", src.dir, src.cursor.clone().unwrap_or_default()), &s[1..], 1),
            'M' => field_single(trg.cursor.clone().unwrap_or_default(), &s[1..], 1),
            'm' => field_single(self.short_name(trg, trg.cursor.as_deref().unwrap_or("")), &s[1..], 1),
            'O' | 'o' | 'E' | 'e' => {
                let current = src.cursor.as_deref().unwrap_or("");
                let name = if s[0].is_ascii_lowercase() { self.short_name(src, current) } else { current.to_owned() };
                let (stem, extension) = crate::format::split_ext(&name, false);
                single(if matches!(s[0], 'O' | 'o') { stem.into() } else { extension.into() }, &s[1..], 1)
            }
            'S' | 's' => {
                let (names, used) = self.names(src, &s[1..]);
                (Piece::Multi(self.format_names(src, names, s[0] == 's', None, NameAffixes::default())), 1 + used)
            }
            'R' | 'r' => {
                let (names, used) = self.names(trg, &s[1..]);
                (Piece::Multi(self.format_names(trg, names, s[0] == 'r', None, NameAffixes::default())), 1 + used)
            }
            'C' | 'c' if next.is_some_and(|d| d.is_ascii_digit() && d != '0') => {
                let n = next.unwrap().to_digit(10).unwrap() as usize;
                let path = self.compare_file(src, trg, n);
                (Piece::Single(if s[0] == 'c' { short_path(&path) } else { path }), 2)
            }
            'B' | 'b' => {
                let mut used = if matches!(next, Some('T' | '+' | '-')) { 2 } else { 1 };
                let level = s.get(used).and_then(|c| c.to_digit(10)).map(|d| {
                    used += 1;
                    d as usize
                });
                let current = src.cursor.as_ref().map(|name| full_name(&src.dir, name));
                let path = current.as_deref().and_then(|value| Path::new(value).parent()).map(|p| p.to_string_lossy().into_owned());
                let dir = match next { Some('T') => &trg.dir, Some('-') => &src.dir, _ => path.as_ref().unwrap_or(&src.dir) };
                let parts: Vec<&str> = dir.trim_end_matches(['\\', '/']).split(['\\', '/']).filter(|p| !p.is_empty()).collect();
                let part = if next == Some('+') {
                    let part = parts.get(level.unwrap_or(0)).copied().unwrap_or("");
                    if level == Some(0) { part.trim_end_matches(':') } else { part }
                } else {
                    parts.len().checked_sub(1 + level.unwrap_or(0)).and_then(|i| parts.get(i)).copied().unwrap_or("")
                };
                single(part.into(), &s[used..], used)
            }
            'U' | 'W' if matches!(next, Some('L' | 'F')) => {
                let kind = if s[0] == 'U' { ListKind::Utf8 } else { ListKind::Utf16 };
                (self.list(src, trg, next == Some('L'), false, kind), 2)
            }
            ch @ ('L' | 'l' | 'D' | 'F' | 'f' | 'd') => {
                let with_path = matches!(ch, 'L' | 'l' | 'D');
                let short = !matches!(ch, 'L' | 'F');
                let kind = if matches!(ch, 'D' | 'd') { ListKind::Oem } else { ListKind::Ansi };
                (self.list(src, trg, with_path, short, kind), 1)
            }
            'A' => {
                let (value, used) = alias_value(self.alias.unwrap_or_default(), &s[1..]);
                (Piece::Text(if self.unquote_env { value.replace('"', "") } else { value }), 1 + used)
            }
            'a' => (Piece::Text(String::new()), 1),
            other => (Piece::Text(format!("%{other}")), 1),
        }
    }

    fn directory(&self, panel: &PanelInfo, short: bool) -> String {
        match &panel.archive {
            Some(path) if self.archive_paths => path.clone(),
            Some(_) => String::new(),
            None if short && !panel.dir.is_empty() && !panel.dir.contains("://") => {
                let short = short_path(&panel.dir);
                if panel.dir.ends_with('\\') && !short.ends_with('\\') { format!("{short}\\") } else { short }
            }
            None => panel.dir.clone(),
        }
    }

    fn short_name(&self, panel: &PanelInfo, name: &str) -> String {
        if name.is_empty() { return String::new(); }
        let short = short_path(&full_name(&panel.dir, name));
        Path::new(&short).file_name().map_or_else(|| name.into(), |name| name.to_string_lossy().into_owned())
    }

    fn format_names(&self, panel: &PanelInfo, names: Vec<String>, short: bool, path: Option<bool>, affixes: NameAffixes<'_>) -> String {
        let directory = path.map(|short| self.directory(panel, short));
        names.into_iter().map(|name| {
            let value = if directory.is_some() && (Path::new(&name).is_absolute() || name.contains("://")) {
                if short { short_path(&name) } else { name }
            } else {
                let name = if short { self.short_name(panel, &name) } else { name };
                match &directory {
                    Some(dir) => full_name(dir, &name),
                    None => name,
                }
            };
            let NameAffixes { prefix, before_extension, suffix } = affixes;
            if prefix.is_empty() && before_extension.is_empty() && suffix.is_empty() {
                return quote_if_needed(value);
            }
            let (dir, filename) = value.rsplit_once(['\\', '/']).map_or(("", value.as_str()), |(_, name)| {
                (&value[..value.len() - name.len()], name)
            });
            let (stem, extension) = crate::format::split_ext(filename, false);
            let extension = if extension.is_empty() { String::new() } else { format!(".{extension}") };
            quote_if_needed(format!("{dir}{prefix}{stem}{before_extension}{extension}{suffix}"))
        }).collect::<Vec<_>>().join(" ")
    }

    /// Selected names for %S/%R with an optional count suffix:
    /// `%S3` first three, `%S+2` second, `%S+2-4`, `%S-1` last, `%S-3-1`.
    fn names(&self, p: &PanelInfo, rest: &[char]) -> (Vec<String>, usize) {
        let all = p.targets(self.keep_empty);
        let read = |from: usize| -> (Option<usize>, usize) {
            let n = rest[from..].iter().take_while(|c| c.is_ascii_digit()).count();
            (rest[from..from + n].iter().collect::<String>().parse().ok(), from + n)
        };
        match rest.first() {
            Some(c) if c.is_ascii_digit() => {
                let (n, used) = read(0);
                (all.into_iter().take(n.unwrap_or(0)).collect(), used)
            }
            Some(sign @ ('+' | '-')) if rest.get(1).is_some_and(|c| c.is_ascii_digit()) => {
                let (a, mut used) = read(1);
                let a = a.unwrap_or(1).max(1);
                let mut b = Some(a);
                if rest.get(used) == Some(&'-') {
                    let (m, u) = read(used + 1);
                    b = m;
                    used = u;
                }
                let len = all.len();
                // Convert to 0-based indexes from the start.
                let idx = |k: usize| if *sign == '+' { k.checked_sub(1) } else { len.checked_sub(k) };
                let (from, to) = match (idx(a), b.and_then(idx)) {
                    (Some(x), Some(y)) => (x.min(y), x.max(y)),
                    (Some(x), None) => (x, len.saturating_sub(1)),
                    _ => return (Vec::new(), used),
                };
                (all.into_iter().skip(from).take(to.saturating_add(1).saturating_sub(from)).collect(), used)
            }
            _ => (all, 0),
        }
    }

    /// %C1/%C2 like "Compare by content": the first and second file.
    fn compare_file(&self, src: &PanelInfo, trg: &PanelInfo, n: usize) -> String {
        let sel = src.targets(false);
        let path = full_name;
        if !self.ctx.source_is_left && sel.len() < 2 && n <= 2 {
            let pair = if n == 1 { (trg, trg.selected.first().or(trg.cursor.as_ref())) }
                else { (src, sel.first()) };
            return pair.1.map(|name| path(&pair.0.dir, name)).unwrap_or_default();
        }
        match n {
            1 => sel.first().map(|f| path(&src.dir, f)).unwrap_or_default(),
            2 => match sel.get(1) {
                Some(f) => path(&src.dir, f),
                None => trg.selected.first().or(trg.cursor.as_ref()).map(|f| path(&trg.dir, f)).unwrap_or_default(),
            },
            k => sel.get(k - 1).map(|f| path(&src.dir, f)).unwrap_or_default(),
        }
    }

    /// Writes the list file for %L/%F (one per command) and returns its name.
    fn list(&mut self, p: &PanelInfo, target: &PanelInfo, with_path: bool, short: bool, kind: ListKind) -> Piece {
        let keep_empty = self.keep_empty && !self.skip_empty_list;
        let names = p.targets(keep_empty);
        let target_names = if self.include_target_list { target.selected.clone() } else { Vec::new() };
        if names.is_empty() && target_names.is_empty() && self.skip_empty_list {
            return Piece::Text(String::new());
        }
        if let Some(f) = &self.list_file {
            return Piece::Single(f.to_string_lossy().into_owned());
        }
        let text: String = names.iter().map(|name| (p, name)).chain(target_names.iter().map(|name| (target, name)))
            .map(|(panel, name)| {
                let value = if with_path {
                    let path = full_name(&panel.dir, name);
                    if short { short_path(&path) } else { path }
                } else if short { self.short_name(panel, name) } else { name.clone() };
                format!("{value}\r\n")
            }).collect();
        let bytes = match kind {
            ListKind::Ansi | ListKind::Oem => legacy_encode(&text, kind == ListKind::Oem),
            ListKind::Utf8 => [&[0xEF, 0xBB, 0xBF][..], text.as_bytes()].concat(),
            ListKind::Utf16 => [0xFF, 0xFE].into_iter().chain(text.encode_utf16().flat_map(u16::to_le_bytes)).collect(),
        };
        let Ok(path) = (|| -> std::io::Result<PathBuf> {
            let (mut output, temp) = crate::archive::temp_output(&std::env::temp_dir())?;
            output.write_all(&bytes)?;
            drop(output);
            temp.keep().map_err(|e| e.error)
        })() else { return Piece::Text(String::new()); };
        self.list_file = Some(path.clone());
        Piece::Single(path.to_string_lossy().into_owned())
    }
}

fn alias_value(line: &str, selector: &[char]) -> (String, usize) {
    let number = |start: usize| {
        let digits = selector[start..].iter().take_while(|ch| ch.is_ascii_digit()).count();
        let n = selector[start..start + digits].iter().collect::<String>().parse::<usize>().ok();
        (n, start + digits)
    };
    let negative = selector.first() == Some(&'-') && selector.get(1).is_some_and(|c| c.is_ascii_digit());
    let (first, mut used) = number(usize::from(negative));
    let Some(first) = first else { return (line.to_owned(), 0) };
    let last = match selector.get(used) {
        Some('-') => {
            let (last, end) = number(used + 1);
            used = end;
            last
        }
        Some('+') => { used += 1; None }
        _ => Some(first),
    };
    let mut ranges = Vec::new();
    let mut quoted = false;
    let mut escapes = 0usize;
    let mut start = None;
    for (offset, ch) in line.char_indices() {
        if ch.is_ascii_whitespace() && !quoted {
            if let Some(from) = start.take() { ranges.push(from..offset); }
        } else {
            start.get_or_insert(offset);
        }
        if ch == '"' && escapes.is_multiple_of(2) { quoted = !quoted; }
        escapes = if ch == '\\' { escapes + 1 } else { 0 };
    }
    if let Some(start) = start { ranges.push(start..line.len()); }
    let index = |n: usize| if n == 0 { None } else if negative { ranges.len().checked_sub(n) } else { n.checked_sub(1) };
    let from = index(first).and_then(|i| ranges.get(i));
    let to = last.map_or_else(|| ranges.last(), |n| index(n).and_then(|i| ranges.get(i)));
    let value = from.zip(to).map_or("", |(a, b)| &line[a.start.min(b.start)..a.end.max(b.end)]);
    (value.to_owned(), used)
}

fn full_name(dir: &str, name: &str) -> String {
    if Path::new(name).is_absolute() || name.contains("://") { name.into() } else { format!("{dir}{name}") }
}

pub(crate) fn short_path(path: &str) -> String {
    use windows::Win32::Storage::FileSystem::GetShortPathNameW;
    let wide = crate::win::wide(path);
    let ptr = windows_core::PCWSTR(wide.as_ptr());
    let size = unsafe { GetShortPathNameW(ptr, None) };
    if size == 0 { return path.to_owned(); }
    let mut buffer = vec![0; size as usize];
    let n = unsafe { GetShortPathNameW(ptr, Some(&mut buffer)) };
    if n == 0 || n >= size { path.into() } else { String::from_utf16_lossy(&buffer[..n as usize]) }
}

pub(crate) fn legacy_encode(text: &str, oem: bool) -> Vec<u8> {
    use windows::Win32::Globalization::{CP_ACP, CP_OEMCP, WideCharToMultiByte};
    let input: Vec<_> = text.encode_utf16().collect();
    let cp = if oem { CP_OEMCP } else { CP_ACP };
    let size = unsafe { WideCharToMultiByte(cp, 0, &input, None, windows_core::PCSTR::null(), None) };
    let mut bytes = vec![0; size.max(0) as usize];
    if size > 0 {
        let n = unsafe { WideCharToMultiByte(cp, 0, &input, Some(&mut bytes), windows_core::PCSTR::null(), None) };
        bytes.truncate(n.max(0) as usize);
    }
    bytes
}

fn field_single(value: String, rest: &[char], len: usize) -> (Piece, usize) {
    if rest.starts_with(&[':', '~', '-', '0', ',']) {
        let split = crate::format::split_ext(&value, false);
        if rest.get(5) == Some(&'-') {
            let field: Vec<char> = [':', '~', '0', ','].into_iter().chain(rest[6..].iter().copied()).collect();
            return single(split.1.into(), &field, len + 2);
        }
        return single(split.0.into(), rest, len);
    }
    single(value, rest, len)
}
/// A single value (`len` placeholder characters long), with an optional
/// `:~start,length` substring after it in `rest`.
fn single(value: String, rest: &[char], len: usize) -> (Piece, usize) {
    if rest.first() != Some(&':') || rest.get(1) != Some(&'~') {
        return (Piece::Single(value), len);
    }
    let num = |from: usize| -> (Option<i64>, usize) {
        let mut end = from;
        if rest.get(end) == Some(&'-') {
            end += 1;
        }
        while rest.get(end).is_some_and(|c| c.is_ascii_digit()) {
            end += 1;
        }
        let text: String = rest[from..end].iter().collect();
        (text.parse().ok(), end)
    };
    let (start, mut end) = num(2);
    let Some(start) = start else { return (Piece::Single(value), len) };
    let mut field_len = None;
    if rest.get(end) == Some(&',') {
        let (l, e) = num(end + 1);
        field_len = l;
        end = e;
    }
    if rest.get(end) == Some(&'~') {
        // "%N:~2,5~2": a ~ ends the field so digits can follow.
        end += 1;
    }
    (Piece::Single(substring(&value, start, field_len)), len + end)
}


fn quote_if_needed(value: String) -> String {
    if !value.contains([' ', '\t', '"']) {
        return value;
    }
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    let mut backslashes = 0;
    for ch in value.chars() {
        if ch == '\\' {
            backslashes += 1;
            continue;
        }
        let copies = if ch == '"' { 2 * backslashes + 1 } else { backslashes };
        quoted.extend(std::iter::repeat_n('\\', copies));
        quoted.push(ch);
        backslashes = 0;
    }
    quoted.extend(std::iter::repeat_n('\\', 2 * backslashes));
    quoted.push('"');
    quoted
}

/// TC's `:~start,length`: negative numbers count from the end.
fn substring(s: &str, start: i64, len: Option<i64>) -> String {
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len() as i64;
    let from = if start < 0 { (n + start).max(0) } else { start.min(n) };
    let to = match len {
        None => n,
        Some(l) if l < 0 => (n + l).max(from),
        Some(l) => from.saturating_add(l).min(n),
    };
    chars[from as usize..to as usize].iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expand(template: &str, context: &Context) -> Expanded {
        expand_with_alias(template, context, None)
    }

    fn ctx() -> Context {
        Context {
            source: PanelInfo {
                dir: r"C:\My Files\".into(),
                cursor: Some("read me.txt".into()),
                selected: vec!["a.txt".into(), "b c.txt".into(), "d.txt".into()],
                archive: None,
            },
            target: PanelInfo { dir: r"D:\Backup\".into(), cursor: Some("old.txt".into()), selected: vec![], archive: None },
            source_is_left: false,
        }
    }

    fn x(t: &str) -> String {
        expand(t, &ctx()).args
    }

    #[test]
    fn single_values_and_quoting() {
        assert_eq!(x("%P%N"), r#""C:\My Files\read me.txt""#);
        assert_eq!(x("%Q%P%N"), r"C:\My Files\read me.txt");
        assert_eq!(x(r#""%P%N""#), r#""C:\My Files\read me.txt""#);
        assert_eq!(x("%T%M"), r"D:\Backup\old.txt");
        assert_eq!(x("/L=%P /R=%T"), r#""/L=C:\My Files\\" /R=D:\Backup\"#);
        assert_eq!(x("%O.%E 100%%"), r#""read me.txt" 100%"#);
        assert_eq!(x("%N:~0,4 %N:~-3"), "read txt");
        assert_eq!(x("%P:~0,-1"), r#""C:\My Files""#);
        assert_eq!(x("%B %BT %B1"), r#""My Files" Backup C:"#);
    }

    #[test]
    fn selections() {
        assert_eq!(x("%S"), r#"a.txt "b c.txt" d.txt"#);
        assert_eq!(x("%P%S"), r#""C:\My Files\a.txt" "C:\My Files\b c.txt" "C:\My Files\d.txt""#);
        assert_eq!(x("%S2"), r#"a.txt "b c.txt""#);
        assert_eq!(x("%S+3"), "d.txt");
        assert_eq!(x("%S-1"), "d.txt");
        assert_eq!(x("%S+2-3"), r#""b c.txt" d.txt"#);
        assert_eq!(x("%S+100- %S-100-"), "");
        // Nothing selected in the target: the file under its cursor.
        assert_eq!(x("%R"), "old.txt");
        assert_eq!(x("%Y%R"), "");
        assert_eq!(x("%C1 %C2"), r#""C:\My Files\a.txt" "C:\My Files\b c.txt""#);
    }

    #[test]
    fn quoted_selection_applies_affixes_to_each_name_and_preserves_its_directory() {
        assert_eq!(x(r#""pre-%S2-old%E.done""#), r#"pre-a-old.txt.done "pre-b c-old.txt.done""#);
        assert_eq!(x(r#""pre-%P%S+2_old%E.done""#), r#""C:\My Files\pre-b c_old.txt.done""#);
        assert_eq!(x(r#""pre-%T%R%E.done""#), r"D:\Backup\pre-old.txt.done");
        assert_eq!(x(r#""%Y%R""#), "\"\"");
    }

    #[test]
    fn windows_arguments_preserve_unicode_spaces_and_trailing_directory_separators() {
        use windows::Win32::Foundation::{HLOCAL, LocalFree};
        use windows::Win32::UI::Shell::CommandLineToArgvW;
        use windows_core::PCWSTR;

        let mut context = ctx();
        context.source.dir = r"C:\Каталог с пробелами\".into();
        let expanded = expand("%%Q /L=%P /R=%T %P%S", &context);
        let wide = crate::win::wide(&format!("program.exe {}", expanded.args));
        let mut count = 0;
        let arguments = unsafe { CommandLineToArgvW(PCWSTR(wide.as_ptr()), &mut count) };
        assert!(!arguments.is_null());
        let parsed = unsafe { std::slice::from_raw_parts(arguments, count as usize) }.iter()
            .map(|&item| unsafe { item.to_string().unwrap() }).collect::<Vec<_>>();
        unsafe { LocalFree(Some(HLOCAL(arguments.cast()))) };
        assert_eq!(&parsed[1..], [
            "%Q", r"/L=C:\Каталог с пробелами\", r"/R=D:\Backup\",
            r"C:\Каталог с пробелами\a.txt", r"C:\Каталог с пробелами\b c.txt", r"C:\Каталог с пробелами\d.txt",
        ]);
    }

    #[test]
    fn left_right_and_prompt() {
        // The right panel is the source here; %X makes %P the left one.
        assert_eq!(x("%X%P %T %x%P"), r#"D:\Backup\ "C:\My Files\\" "C:\My Files\\""#);
        let e = expand("? -v %N", &ctx());
        assert!(e.ask);
        assert_eq!(e.args, r#"-v "read me.txt""#);
        assert_eq!(x("%|OS|"), std::env::var("OS").unwrap_or_default());
    }

    #[test]
    fn launch_directory_placeholders_keep_windows_and_wsl_paths_as_single_arguments() {
        let context = ctx();
        let windows = Path::new(r"D:\Проекты с пробелами\");
        let explorer = expand_for_launch("? %{cwd}", &context, None, Some(windows));
        assert!(explorer.ask);
        assert_eq!(explorer.args, r#""D:\Проекты с пробелами\\""#);
        let wsl = expand_for_launch("%{wsl-cwd} --exec pwd", &context, None, Some(windows));
        assert_eq!(wsl.args, r#"--cd "D:\Проекты с пробелами\\" --exec pwd"#);

        for dir in [r"\\wsl.localhost\Ubuntu Test\home\Проект 1", r"\\wsl$\Ubuntu Test\home\Проект 1"] {
            let wsl = expand_for_launch(WSL_WORKING_DIR, &context, None, Some(Path::new(dir)));
            assert_eq!(wsl.args, r#"--distribution "Ubuntu Test" --cd "/home/Проект 1""#);
        }
        assert_eq!(expand_for_launch(WSL_WORKING_DIR, &context, None, None).args, "--cd ~");
        assert!(expand_for_launch(WORKING_DIR, &context, None, None).args.is_empty());
        assert_eq!(expand_for_launch("%%{cwd} %1", &context, None, Some(windows)).args, "%{cwd} %1");
    }

    #[test]
    fn list_files() {
        let e = expand("-@%L", &ctx());
        let list = e.list_file.clone().expect("list file");
        assert_eq!(e.args.replace('"', ""), format!("-@{}", list.display()));
        let text = std::fs::read_to_string(&list).unwrap();
        assert_eq!(text, "C:\\My Files\\a.txt\r\nC:\\My Files\\b c.txt\r\nC:\\My Files\\d.txt\r\n");
        std::fs::remove_file(&list).unwrap();
        let e = expand("%WF", &ctx());
        let bytes = std::fs::read(e.list_file.as_ref().unwrap()).unwrap();
        assert_eq!(&bytes[..4], &[0xFF, 0xFE, b'a', 0]);
        std::fs::remove_file(e.list_file.unwrap()).unwrap();
        let mut none = ctx();
        none.source.selected.clear();
        none.source.cursor = None;
        assert_eq!(expand("x %y%L", &none), Expanded { args: "x".into(), ask: false, list_file: None });
    }
}
