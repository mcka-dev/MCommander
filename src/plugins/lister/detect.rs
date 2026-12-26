use super::Document;

pub(super) fn matches(expression: &str, doc: &Document<'_>) -> bool {
    let mut parser = Parser {
        input: expression.trim(),
        doc,
    };
    if parser.input.is_empty() {
        return true;
    }
    parser.or(0) == Some(true) && parser.input.is_empty()
}

struct Parser<'a> {
    input: &'a str,
    doc: &'a Document<'a>,
}

impl<'a> Parser<'a> {
    fn take(&mut self, token: &str) -> bool {
        if let Some(tail) = self.input.strip_prefix(token) {
            self.input = tail.trim_start();
            return true;
        }
        false
    }

    fn or(&mut self, depth: u8) -> Option<bool> {
        let mut matched = self.and(depth)?;
        while self.take("|") {
            matched |= self.and(depth)?;
        }
        Some(matched)
    }

    fn and(&mut self, depth: u8) -> Option<bool> {
        let mut matched = self.term(depth)?;
        while self.take("&") {
            matched &= self.term(depth)?;
        }
        Some(matched)
    }

    fn term(&mut self, depth: u8) -> Option<bool> {
        if depth > 64 {
            return None;
        }
        if self.take("(") {
            let result = self.or(depth + 1)?;
            return self.take(")").then_some(result);
        }
        if self.take("!") {
            return self.term(depth + 1).map(|result| !result);
        }
        if self.take("[") {
            let index = usize::try_from(self.number()?).ok()?;
            if !self.take("]") {
                return None;
            }
            let byte = self.doc.bytes.get(index).copied();
            let op = self.operator()?;
            let value = self
                .string()
                .and_then(|value| (value.len() == 1).then(|| value.as_bytes()[0] as u64))
                .or_else(|| self.number())?;
            return Some(byte.is_some_and(|byte| op(u64::from(byte), value)));
        }
        let end = self
            .input
            .bytes()
            .take_while(u8::is_ascii_alphabetic)
            .count();
        let field = &self.input[..end];
        self.input = self.input[end..].trim_start();
        if field.eq_ignore_ascii_case("EXT") {
            let extension = self
                .doc
                .path
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or_default();
            let invert = self.take("!=") || self.take("<>");
            if !invert && !self.take("=") {
                return None;
            }
            return Some(crate::mask::wildcard(self.string()?, extension) != invert);
        }
        if field.eq_ignore_ascii_case("FIND") || field.eq_ignore_ascii_case("FINDI") {
            if !self.take("(") {
                return None;
            }
            let needle = self.string()?.as_bytes();
            if !self.take(")") {
                return None;
            }
            let ignore_case = field.eq_ignore_ascii_case("FINDI");
            let size = self.doc.bytes.len().min(8192);
            return Some(
                needle.is_empty()
                    || self.doc.bytes[..size].windows(needle.len()).any(|part| {
                        if ignore_case {
                            part.eq_ignore_ascii_case(needle)
                        } else {
                            part == needle
                        }
                    }),
            );
        }
        let value = if field.eq_ignore_ascii_case("SIZE") {
            self.doc.size
        } else if field.eq_ignore_ascii_case("FORCE") {
            0
        } else if field.eq_ignore_ascii_case("MULTIMEDIA") {
            1
        } else {
            return None;
        };
        if (field.eq_ignore_ascii_case("MULTIMEDIA") || field.eq_ignore_ascii_case("FORCE"))
            && !self.input.starts_with(['=', '<', '>', '!'])
        {
            return Some(value != 0);
        }
        let op = self.operator()?;
        Some(op(value, self.number()?))
    }

    fn number(&mut self) -> Option<u64> {
        let base = if self.take("0x") || self.take("0X") {
            16
        } else {
            10
        };
        let end = self
            .input
            .bytes()
            .take_while(|byte| {
                if base == 16 {
                    byte.is_ascii_hexdigit()
                } else {
                    byte.is_ascii_digit()
                }
            })
            .count();
        let value = u64::from_str_radix(&self.input[..end], base).ok()?;
        self.input = self.input[end..].trim_start();
        Some(value)
    }

    fn string(&mut self) -> Option<&'a str> {
        let tail = self.input.strip_prefix('"')?;
        let (value, rest) = tail.split_once('"')?;
        self.input = rest.trim_start();
        Some(value)
    }

    fn operator(&mut self) -> Option<fn(u64, u64) -> bool> {
        if self.take("!=") || self.take("<>") {
            Some(|a, b| a != b)
        } else if self.take(">=") {
            Some(|a, b| a >= b)
        } else if self.take("<=") {
            Some(|a, b| a <= b)
        } else if self.take("=") {
            Some(|a, b| a == b)
        } else if self.take(">") {
            Some(|a, b| a > b)
        } else if self.take("<") {
            Some(|a, b| a < b)
        } else {
            None
        }
    }
}

#[test]
fn detect_filters_combine_file_metadata_and_file_signatures() {
    let doc = Document {
        path: std::path::Path::new("example.DLL"),
        size: 1024,
        bytes: b"MZ some HeAdEr",
    };
    assert!(matches("", &doc));
    assert!(matches(
        r#"EXT="DLL" & SIZE>=1024 & ([0]="M" & [1]=90 | FINDI("header"))"#,
        &doc
    ));
    assert!(matches(r#"EXT="EXE" | EXT="DLL" & [0]=0x4d"#, &doc));
    assert!(!matches(r#"EXT="DLL" & [22]=0"#, &doc));
    assert!(!matches(r#"EXT="DLL" & UNKNOWN=1"#, &doc));
    assert!(!matches("FORCE=1", &doc));
    assert!(!matches("FORCE", &doc));
    assert!(matches(r#"force | (ext="DLL" & FIND("MZ"))"#, &doc));
    assert!(!matches(r#"force | (ext="CPP" & FIND("{"))"#, &doc));
}
