//! Search metadata only. A match never executes the query.
use crate::commands::{self, TcCommand};
use std::sync::LazyLock;

pub(crate) struct Entry<T> {
    pub target: T,
    pub title: String,
    title_key: String,
    words: String,
    exact: String,
}

impl<T> Entry<T> {
    pub fn new(target: T, title: String, extra: &str, exact: &str) -> Self {
        let title_key = normalize(&title);
        let words = format!("{title_key} {} {}", normalize(extra), normalize(exact));
        Self {
            target,
            title,
            title_key,
            words,
            exact: exact.to_lowercase(),
        }
    }

    pub fn exact_alias(&mut self, alias: &str) {
        self.exact.push(' ');
        self.exact.push_str(&alias.to_lowercase());
        self.alias(alias);
    }
    pub fn map_target<U>(&self, target: U) -> Entry<U> {
        Entry {
            target,
            title: self.title.clone(),
            title_key: self.title_key.clone(),
            words: self.words.clone(),
            exact: self.exact.clone(),
        }
    }
    pub fn alias(&mut self, alias: &str) {
        self.words.push(' ');
        self.words.push_str(&normalize(alias));
    }

    fn rank(&self, query: &Query, fuzzy: bool) -> Option<u8> {
        if self.exact.split_whitespace().any(|key| key == query.raw) || self.title_key == query.text {
            return Some(0);
        }
        // A nonempty query made up of separators is not a request for every command.
        if !query.raw.is_empty() && query.words.is_empty() {
            return None;
        }
        let mut rank = 1;
        for word in &query.words {
            let value = if self.title_key.starts_with(word) {
                1
            } else if boundary(&self.title_key, word) {
                2
            } else if boundary(&self.words, word) {
                3
            } else if self.words.contains(word) {
                4
            } else if fuzzy && word.chars().count() >= 3 && subsequence(&self.title_key, word) {
                5
            } else {
                return None;
            };
            rank = rank.max(value);
        }
        Some(rank)
    }
}

fn boundary(haystack: &str, needle: &str) -> bool {
    haystack
        .match_indices(needle)
        .any(|(i, _)| i == 0 || haystack.as_bytes()[i - 1] == b' ')
}
fn subsequence(text: &str, needle: &str) -> bool {
    let mut chars = text.chars();
    needle.chars().all(|ch| chars.any(|c| c == ch))
}

fn normalize(input: &str) -> String {
    input
        .chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            '\u{451}' => 'е',
            '_' | '-' | ':' | '›' | '&' | '.' => ' ',
            c => c,
        })
        .collect()
}

fn alternate(input: &str) -> String {
    let en = "qwertyuiop[]asdfghjkl;'zxcvbnm,.";
    let ru = "йцукенгшщзхъфывапролджэячсмитьбю";
    let (a, b) = if input.chars().any(|c| ru.contains(c)) {
        (ru, en)
    } else {
        (en, ru)
    };
    input
        .chars()
        .map(|c| {
            a.chars()
                .zip(b.chars())
                .find_map(|(x, y)| (x == c).then_some(y))
                .unwrap_or(c)
        })
        .collect()
}

struct Query {
    raw: String,
    text: String,
    words: Vec<String>,
}
impl Query {
    fn new(raw: String) -> Self {
        let text = normalize(&raw);
        let words = text.split_whitespace().map(str::to_owned).collect();
        Self { raw, text, words }
    }
}

#[derive(Default, Clone)]
pub(crate) struct Results {
    pub hits: Vec<usize>,
    pub selected: usize,
    pub reveal: bool,
    last: Option<String>,
    scores: Vec<(u8, usize, usize)>,
}
impl Results {
    pub fn update<T>(
        &mut self,
        index: &[Entry<T>],
        input: &str,
        include: impl Fn(&T) -> bool,
        priority: impl Fn(&T) -> usize,
    ) {
        if self.last.as_deref() == Some(input) {
            return;
        }
        self.last = Some(input.to_owned());
        self.selected = 0;
        self.reveal = true;
        self.scores.clear();
        let query = Query::new(input.trim().to_lowercase());
        for (i, e) in index.iter().enumerate() {
            if include(&e.target)
                && let Some(score) = e.rank(&query, false)
            {
                self.scores.push((score, priority(&e.target), i));
            }
        }
        if self.scores.is_empty() && !query.words.is_empty() {
            let alt = Query::new(alternate(&query.raw));
            for (i, e) in index.iter().enumerate() {
                if !include(&e.target) {
                    continue;
                }
                if let Some(score) = e
                    .rank(&alt, false)
                    .filter(|_| !alt.words.is_empty())
                    .or_else(|| e.rank(&query, true))
                {
                    self.scores.push((score, priority(&e.target), i));
                }
            }
        }
        self.scores.sort_unstable();
        self.hits.clear();
        self.hits.extend(self.scores.iter().map(|&(_, _, i)| i));
    }

    pub fn current(&self) -> Option<usize> {
        self.hits.get(self.selected).copied()
    }

    pub fn navigate(&mut self, ui: &egui::Ui, page: usize) {
        use egui::{Key, Modifiers};
        ui.input_mut(|input| {
            for (key, step) in [
                (Key::ArrowUp, -1),
                (Key::ArrowDown, 1),
                (Key::PageUp, -(page as isize)),
                (Key::PageDown, page as isize),
            ] {
                if input.consume_key(Modifiers::NONE, key) {
                    self.selected = self
                        .selected
                        .saturating_add_signed(step)
                        .min(self.hits.len().saturating_sub(1));
                    self.reveal = true;
                }
            }
        });
    }
}

pub fn command_alias(cmd: &crate::commands::Cmd) -> &'static str {
    use crate::commands::Cmd::*;
    match cmd {
        CompareContent => "сравнить содержимое сравнение файлов binary diff файлы",
        CompareDirs => "сравнить папки каталоги сравнение каталогов",
        ThumbnailZoom { percent: Some(100), .. } => "сбросить масштаб миниатюр 100%",
        ThumbnailZoom { increase: true, .. } => "увеличить миниатюры zoom in",
        ThumbnailZoom { increase: false, .. } => "уменьшить миниатюры zoom out",
        Options => "параметры настройки settings preferences",
        ConfigureShortcuts => "клавиатура клавиши горячие сочетания shortcuts keymap",
        ConfigurePlugins => "плагины wcx wdx wlx wfx plugins",
        ConfigureColumns => "колонки столбцы wdx",
        ConfigureBar(crate::buttonbar::BarKind::Main) => {
            "top toolbar button size reorder drag buttons размер порядок переставить перетащить кнопки кнопок верхней панели"
        }
        ConfigureBar(crate::buttonbar::BarKind::Vertical) => {
            "middle toolbar button size reorder drag buttons размер порядок переставить перетащить кнопки кнопок вертикальной средней панели"
        }
        FtpConnect => "подключение сервер соединение ftp ftps sftp",
        FtpDisconnect => "отключить сервер ftp",
        Copy => "копировать копирование",
        Move => "переместить перемещение переименовать",
        MkDir => "создать папку каталог",
        View => "просмотр lister",
        Edit => "правка редактор",
        CmdCopyTargetPath => "путь противоположной панели",
        CmdCopyPath => "путь текущей панели",
        _ => "",
    }
}

pub fn command_names(c: &TcCommand) -> String {
    if c.id == 0 {
        c.name.into()
    } else {
        format!("{} {}", c.name, c.id)
    }
}

static COMMANDS: LazyLock<Vec<Entry<&'static TcCommand>>> = LazyLock::new(|| {
    commands::tc_commands()
        .iter()
        .map(|c| Entry::new(c, c.help.to_owned(), command_alias(&c.cmd), &command_names(c)))
        .collect()
});

pub fn matches(ui: &egui::Ui, salt: &str, input: &str) -> impl Iterator<Item = &'static TcCommand> + use<> {
    type Cache = (String, std::sync::Arc<Vec<usize>>);
    let id = ui.make_persistent_id(salt);
    let indices = ui.data_mut(|d| {
        let cached = d.get_temp_mut_or_default::<Cache>(id);
        if cached.0 != input || cached.1.is_empty() && input.is_empty() {
            let mut results = Results::default();
            results.update(&COMMANDS, input, |_| true, |_| 0);
            cached.0 = input.to_owned();
            cached.1 = std::sync::Arc::new(results.hits);
        }
        cached.1.clone()
    });
    (0..indices.len()).map(move |i| COMMANDS[indices[i]].target)
}
