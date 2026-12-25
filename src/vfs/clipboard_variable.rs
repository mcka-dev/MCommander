const LIMIT: usize = 8191;

pub(super) fn expand(name: &str, clipboard: &mut Option<Option<(String, bool)>>) -> Option<String> {
    let variable = Variable::parse(name)?;
    let value = clipboard.get_or_insert_with(|| crate::win::clipboard_text_prefix(LIMIT));
    Some(
        value
            .as_ref()
            .map_or_else(String::new, |(text, truncated)| {
                variable.render(text, *truncated)
            }),
    )
}

struct Variable {
    filename: bool,
    skip_empty: bool,
    quote: Option<char>,
    line: Option<usize>,
}

impl Variable {
    fn parse(name: &str) -> Option<Self> {
        let split = |prefix: &str| {
            name.get(..prefix.len())
                .filter(|part| part.eq_ignore_ascii_case(prefix))?;
            name.get(prefix.len()..)
        };
        let (filename, rest) = if let Some(rest) = split("$CLIPBOARD") {
            (false, rest)
        } else {
            (true, split("$CLIPNAME")?)
        };
        let skip_empty = filename && rest.get(..3).is_some_and(|s| s.eq_ignore_ascii_case("_NE"));
        let rest = if skip_empty { &rest[3..] } else { rest };
        let quote = rest
            .chars()
            .next()
            .filter(|ch| filename && matches!(ch, 'Q' | 'q'));
        let rest = if quote.is_some() { &rest[1..] } else { rest };
        let line = if rest.is_empty() {
            None
        } else if rest.bytes().all(|byte| byte.is_ascii_digit()) {
            Some(rest.parse::<usize>().unwrap_or(usize::MAX))
        } else {
            return None;
        };
        if (skip_empty || quote.is_some()) && !line.is_some_and(|line| line > 0) {
            return None;
        }
        Some(Self {
            filename,
            skip_empty,
            quote,
            line,
        })
    }

    fn render(self, text: &str, truncated: bool) -> String {
        let clean = |c: char| c.is_whitespace() || c < ' ';
        let selected = match self.line {
            None => text.to_owned(),
            Some(0) => {
                let text = if truncated {
                    text.rsplit_once(['\r', '\n'])
                        .map_or("", |(prefix, _)| prefix.trim_end_matches(['\r', '\n']))
                } else {
                    text
                };
                text.replace("\r\n", " ").replace(['\r', '\n'], " ")
            }
            Some(line) => {
                let mut lines = text
                    .split_inclusive(['\r', '\n'])
                    .scan(false, |after_cr, part| {
                        let crlf_tail = *after_cr && part == "\n";
                        *after_cr = part.ends_with('\r');
                        Some((!crlf_tail).then(|| part.trim_end_matches(['\r', '\n'])))
                    })
                    .flatten();
                let line = if self.skip_empty {
                    lines
                        .map(|line| line.trim_matches(clean))
                        .filter(|line| !line.is_empty())
                        .nth(line - 1)
                } else {
                    lines.nth(line - 1)
                }
                .unwrap_or_default();
                if self.filename {
                    line.trim_matches(clean).to_owned()
                } else {
                    line.to_owned()
                }
            }
        };
        let selected = if self.filename {
            selected.replace(['*', '?', '|', '<', '>'], "_")
        } else {
            selected
        };
        if !selected.is_empty()
            && (self.quote == Some('q') || self.quote == Some('Q') && selected.contains(' '))
        {
            format!("\"{selected}\"")
        } else {
            selected
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_variables_keep_unicode_and_follow_line_and_quote_rules() {
        let sample = "한Ⅳ \r\n\r\n bad? <name> \rfile";
        let value = |name| Variable::parse(name).unwrap().render(sample, false);
        assert_eq!(value("$CLIPBOARD"), sample);
        assert_eq!(value("$CLIPBOARD0"), "한Ⅳ    bad? <name>  file");
        assert_eq!(value("$clipboard3"), " bad? <name> ");
        assert_eq!(value("$CLIPNAME_NEQ2"), "\"bad_ _name_\"");
        assert_eq!(value("$CLIPNAMEQ4"), "file");
        assert_eq!(value("$CLIPNAMEq4"), "\"file\"");
        assert_eq!(value("$CLIPNAME20"), "");
        assert_eq!(
            Variable::parse("$CLIPBOARD0")
                .unwrap()
                .render("한\r\npartial", true),
            "한"
        );
        assert!(Variable::parse("$CLIPBOARD_FOLDER").is_none());
    }
}
