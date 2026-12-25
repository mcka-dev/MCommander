//! TRegExpr syntax used by Total Commander and bounded matching for fancy patterns.

pub(crate) fn pattern(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut cursor = 0;
    let mut class = false;
    while cursor < input.len() {
        let rest = &input[cursor..];
        if !class && rest.starts_with("(?#") && let Some(end) = rest.find(')') {
            result.push_str(&rest[..=end]);
            cursor += end + 1;
            continue;
        }
        if !class && let Some((group, consumed)) = subroutine(rest) {
            result.push_str(r"(?:\g<");
            result.push_str(group);
            result.push_str(">)");
            cursor += consumed;
            continue;
        }
        if !class && rest.starts_with("(?-g)") {
            result.push_str("(?U)");
            cursor += 5;
            continue;
        }
        if !class && rest.starts_with("(?g)") {
            result.push_str("(?-U)");
            cursor += 4;
            continue;
        }
        let ch = rest.chars().next().unwrap();
        result.push(ch);
        cursor += ch.len_utf8();
        if ch == '\\' {
            if let Some(next) = input[cursor..].chars().next() {
                result.push(next);
                cursor += next.len_utf8();
            }
        } else if ch == '[' { class = true; }
        else if ch == ']' { class = false; }
    }
    result
}

fn subroutine(input: &str) -> Option<(&str, usize)> {
    let tail = input.strip_prefix("(?")?;
    let (group, _) = tail.split_once(')')?;
    let consumed = group.len() + 3;
    if group == "R" {
        return Some(("0", consumed));
    }
    if group.as_bytes().first().is_some_and(u8::is_ascii_digit) && group.bytes().all(|byte| byte.is_ascii_digit()) {
        return Some((group, consumed));
    }
    let name = group.strip_prefix('&').or_else(|| group.strip_prefix("P>"))?;
    (!name.is_empty() && name.chars().all(|ch| ch.is_alphanumeric() || ch == '_')).then_some((name, consumed))
}

pub(crate) fn build(input: &str, case_sensitive: bool) -> Result<fancy_regex::Regex, String> {
    fancy_regex::RegexBuilder::new(&pattern(input)).case_insensitive(!case_sensitive).backtrack_limit(1_000_000)
        .build().map_err(|error| error.to_string())
}

pub(crate) fn replacement(template: &str, captures: &fancy_regex::Captures<'_, str>) -> String {
    let mut result = String::with_capacity(template.len());
    let mut tokens = template.chars().peekable();
    let mut case = None;
    while let Some(ch) = tokens.next() {
        if ch == '\\' && let Some(control) = tokens.next_if(|next| matches!(next, 'U' | 'L' | 'F')) {
            case = Some(control);
            continue;
        }
        if ch != '$' || tokens.peek().is_none() {
            result.push(ch);
            continue;
        }
        if tokens.next_if_eq(&'$').is_some() {
            result.push('$');
            continue;
        }
        let mut group = String::new();
        if tokens.next_if_eq(&'{').is_some() {
            for value in tokens.by_ref().take_while(|value| *value != '}') { group.push(value); }
        } else if tokens.peek().is_some_and(char::is_ascii_digit) {
            while let Some(value) = tokens.next_if(char::is_ascii_digit) { group.push(value); }
        } else {
            while let Some(value) = tokens.next_if(|value| value.is_alphanumeric() || *value == '_') { group.push(value); }
        }
        if group.is_empty() {
            result.push('$');
            continue;
        }
        let matched = group.parse::<usize>().ok().map_or_else(|| captures.name(&group), |number| captures.get(number));
        let transform = case.take();
        if let Some(matched) = matched {
            let value = matched.as_str();
            match transform {
                Some('U') => result.push_str(&value.to_uppercase()),
                Some('L') => result.push_str(&value.to_lowercase()),
                Some('F') => {
                    let mut first = true;
                    for ch in value.chars() {
                        if first { result.extend(ch.to_uppercase()); } else { result.push(ch); }
                        first = ch.is_whitespace() || matches!(ch, '-' | '_' | '.');
                    }
                }
                _ => result.push_str(value),
            }
        }
    }
    result
}

#[test]
fn compatible_patterns_use_backreferences_assertions_and_replacement_case() {
    let regex = build(r"(?<!x)(\p{L}+)\s+\1(?=\.)", false).unwrap();
    assert!(regex.is_match("écho ÉCHO.").unwrap());
    assert!(!regex.is_match("écho different.").unwrap());
    let captures = build(r"(.+) - (.+)", true).unwrap().captures("МОСКВА - ёлка").unwrap().unwrap();
    assert_eq!(replacement(r"\U$2_\L$1 $$", &captures), "ЁЛКА_москва $");
    assert_eq!(build(r"(?-g)b+", true).unwrap().find("bbbb").unwrap().unwrap().as_str(), "b");
    assert_eq!(pattern(r"\(?g\)[(?g)]"), r"\(?g\)[(?g)]");
}

#[test]
fn recursive_patterns_use_total_commander_syntax_and_match_boundaries() {
    let re = build("a(?R)?z", true).unwrap();
    assert_eq!(re.find("before aaaazzzz after").unwrap().unwrap().as_str(), "aaaazzzz");
    assert_eq!(re.find("aaz").unwrap().unwrap().as_str(), "az");
    assert!(!re.is_match("aaayzzz").unwrap());
    let re = build(r"(?P<group>한|\((?&group)\))", true).unwrap();
    assert_eq!(re.find("((한))").unwrap().unwrap().as_str(), "((한))");
    let re = build(r"(ab)(?1)", true).unwrap();
    assert_eq!(re.find("abab").unwrap().unwrap().as_str(), "abab");
    assert_eq!(pattern(r"\(?R\)[(?R)](?#leave (?R)"), r"\(?R\)[(?R)](?#leave (?R)");
    assert!(build("a(?R)z", true).is_err());
}
