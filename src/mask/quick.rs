use std::cell::RefCell;
use std::ops::Range;

enum Pattern {
    Prefix,
    Contains(Vec<Range<usize>>),
    Glob,
}

fn classify(pattern: &str) -> Pattern {
    let Some(stem) = pattern.strip_suffix('*') else {
        return Pattern::Glob;
    };
    // Keep the DOS extension rule in the general matcher.
    if stem.ends_with('.') {
        return Pattern::Glob;
    }
    if let Some(body) = stem.strip_prefix('*')
        && !body.contains('?')
    {
        let mut start = 1;
        Pattern::Contains(
            body.split('*')
                .filter_map(|literal| {
                    let range = start..start + literal.len();
                    start = range.end + 1;
                    (!range.is_empty()).then_some(range)
                })
                .collect(),
        )
    } else if !stem.contains(['*', '?']) {
        Pattern::Prefix
    } else {
        Pattern::Glob
    }
}

pub(super) fn matcher(pattern: String) -> impl Fn(&str) -> bool {
    let scratch = RefCell::new(String::new());
    let kind = classify(&pattern);
    let needs_final_sigma = pattern.contains(['σ', 'ς']);
    move |name| match &kind {
        Pattern::Prefix => starts_with_folded(name, &pattern[..pattern.len() - 1]),
        Pattern::Contains(parts) if !name.contains('*') => {
            if contains_parts(name, &pattern, parts) {
                return true;
            }
            if let [range] = parts.as_slice()
                && !name.is_ascii()
            {
                return contains_folded(name, &pattern[range.clone()], needs_final_sigma);
            }
            let mut folded = scratch.borrow_mut();
            lowercase_into(name, &mut folded, needs_final_sigma);
            contains_parts(&folded, &pattern, parts)
        }
        _ if name.is_ascii() => super::wildcard_folded(&pattern, name),
        _ => {
            let mut folded = scratch.borrow_mut();
            lowercase_into(name, &mut folded, needs_final_sigma);
            super::wildcard_folded(&pattern, &folded)
        }
    }
}

fn contains_parts(mut name: &str, pattern: &str, parts: &[Range<usize>]) -> bool {
    parts.iter().all(|range| {
        let part = &pattern[range.clone()];
        let Some(start) = name.find(part) else {
            return false;
        };
        name = &name[start + part.len()..];
        true
    })
}

fn contains_folded(name: &str, needle: &str, needs_final_sigma: bool) -> bool {
    if needs_final_sigma && name.contains('Σ') {
        return name.to_lowercase().contains(needle);
    }
    scan_folded(name, needle, |_| true)
}

fn scan_folded(name: &str, needle: &str, mut accept: impl FnMut(Option<char>) -> bool) -> bool {
    let mut wanted = needle.chars();
    let first = wanted.next().expect("search literal is nonempty");
    for (index, ch) in name.char_indices() {
        if ch != first && (ch.is_lowercase() || ch.is_ascii() && !first.is_ascii()) {
            continue;
        }
        let mut folded = ch.to_lowercase();
        while let Some(lower) = folded.next() {
            if lower != first {
                continue;
            }
            // A match can begin inside a lowercase expansion, such as İ → i + dot.
            let tail = &name[index + ch.len_utf8()..];
            let mut candidates = folded
                .clone()
                .chain(tail.chars().flat_map(char::to_lowercase));
            if wanted
                .clone()
                .all(|expected| candidates.next() == Some(expected)) && accept(candidates.next())
            {
                return true;
            }
        }
    }
    false
}

fn starts_with_folded(name: &str, prefix: &str) -> bool {
    if prefix.is_empty() {
        return true;
    }
    if prefix.is_ascii()
        && let Some(head) = name.as_bytes().get(..prefix.len())
        && head.is_ascii()
    {
        return head.eq_ignore_ascii_case(prefix.as_bytes());
    }
    let mut wanted = prefix.chars();
    for ch in name.chars() {
        let Some(expected) = wanted.next() else { return true };
        if ch == expected { continue; }
        if ch == 'Σ' {
            // Lowercase sigma depends on the surrounding characters.
            return name.to_lowercase().starts_with(prefix);
        }
        let mut folded = ch.to_lowercase();
        if folded.next() != Some(expected) { return false; }
        for lower in folded {
            let Some(expected) = wanted.next() else { return true };
            if lower != expected { return false; }
        }
    }
    wanted.as_str().is_empty()
}

/// Collect the continuation at every occurrence, including overlapping ones.
/// The caller handles patterns involving contextual sigma with the full matcher.
pub(crate) fn literal_followers(
    name: &str,
    prefix: &str,
    anywhere: bool,
    next: &mut std::collections::HashSet<char>,
) -> bool {
    if !anywhere {
        if !starts_with_folded(name, prefix) { return false; }
        next.extend(name.chars().flat_map(char::to_lowercase).nth(prefix.chars().count()));
        return true;
    }
    if prefix.is_empty() {
        next.extend(name.chars().flat_map(char::to_lowercase));
        return true;
    }
    let mut matched = false;
    scan_folded(name, prefix, |after| {
        matched = true;
        next.extend(after);
        false
    });
    matched
}

fn lowercase_into(name: &str, out: &mut String, needs_final_sigma: bool) {
    out.clear();
    if name.is_ascii() {
        out.push_str(name);
        out.make_ascii_lowercase();
    } else if needs_final_sigma && name.contains('Σ') {
        out.push_str(&name.to_lowercase());
    } else {
        out.extend(name.chars().flat_map(char::to_lowercase));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn lowercase_characters_skipped_during_search_are_already_folded() {
        for ch in char::MIN..=char::MAX {
            if ch.is_lowercase() {
                assert!(ch.to_lowercase().eq(std::iter::once(ch)), "{ch}");
            }
        }
    }

    #[test]
    fn prepared_matcher_matches_the_existing_wildcard_rules() {
        let names = [
            "",
            "a",
            "a.txt",
            "a.*.txt",
            "AAA",
            "ABABAB",
            "aβ𐐀",
            "Отчет_КОНТРОЛЯ",
            "ОТЧ",
            "ΟΣ",
            "ΟΣa",
            "σaς",
            "Ёж",
            "e\u{301}",
            "É",
            "İx",
            "Йx",
            "𐐀foo",
            "*abc",
            "ab*ccc",
            "xßx",
            "𐐀β*x",
            "東京Отчет.txt",
        ];
        let patterns = [
            "*",
            "**",
            "A*",
            "ab*",
            "a.*",
            "*a.*",
            "a?*",
            "a?x*",
            "*A*A*",
            "*a*b*",
            "*?A*",
            "отч*",
            "*ОТЧЕТ*",
            "*ё*",
            "*İ*",
            "*\u{307}*",
            "i*",
            "i\u{307}*",
            "*Σ*",
            "ΟΣ*",
            "ΟΣ",
            "*ΣΑ*",
            "𐐨*",
            "𐐀β**",
            "?*",
            "??x",
            "*É*",
            "*e\u{301}*",
            "*東京*txt*",
        ];
        for pattern in patterns {
            let prepared = crate::mask::quick_pattern(pattern.to_owned());
            for name in names {
                assert_eq!(
                    prepared(name),
                    crate::mask::wildcard(pattern, name),
                    "{pattern:?} / {name:?}"
                );
            }
        }
    }
}
