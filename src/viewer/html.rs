//! Plain-text HTML extraction. The viewer never executes markup or loads resources.

use std::path::{Path, PathBuf};

pub(crate) fn split_bookmark(path: &Path) -> Option<(PathBuf, String)> {
    let (name, bookmark) = path.file_name()?.to_str()?.rsplit_once('#')?;
    let ext = Path::new(name).extension()?.to_str()?;
    if bookmark.is_empty() || !["htm", "html", "xhtml"].iter().any(|e| ext.eq_ignore_ascii_case(e)) || path.exists() {
        return None;
    }
    Some((path.with_file_name(name), bookmark.to_owned()))
}

pub(super) fn text(mut input: &str, bookmark: Option<&str>) -> (String, Option<(usize, usize)>) {
    let mut output = String::new();
    let mut position = None;
    let mut space = false;
    let mut preformatted = false;
    while !input.is_empty() {
        let boundary = input.find(['<', '&']).unwrap_or(input.len());
        append(&mut output, &input[..boundary], &mut space, preformatted);
        input = &input[boundary..];
        if let Some(after) = input.strip_prefix("<!--") {
            input = after.split_once("-->").map_or("", |(_, tail)| tail);
        } else if let Some((tag, tail)) = tag(input) {
            input = tail;
            let closing = tag.starts_with('/');
            let name = tag.trim_start_matches('/').split([' ', '\t', '\r', '\n', '/']).next().unwrap_or("");
            let named = |expected| name.eq_ignore_ascii_case(expected);
            if !closing && ["script", "style", "head", "template"].into_iter().any(named) {
                input = skip_element(input, name);
                continue;
            } else if named("pre") {
                preformatted = !closing;
                newline(&mut output, &mut space);
            } else if ["br", "p", "div", "li", "tr", "hr", "section", "blockquote", "h1", "h2", "h3", "h4", "h5", "h6"]
                .into_iter().any(named)
            {
                newline(&mut output, &mut space);
            } else if closing && (named("td") || named("th")) {
                space = true;
            }
            if position.is_none() && !closing && let Some(bookmark) = bookmark
                && has_bookmark(tag, named("a"), bookmark)
            {
                let (line, column) = output.rsplit_once('\n').map_or((0, output.len()), |(before, after)|
                    (before.bytes().filter(|&b| b == b'\n').count() + 1, after.len()));
                position = Some((line, column));
            }
        } else if let Some((value, tail)) = entity(input) {
            let mut utf8 = [0; 4];
            append(&mut output, value.encode_utf8(&mut utf8), &mut space, preformatted);
            input = tail;
        } else if let Some(character) = input.chars().next() {
            append(&mut output, &input[..character.len_utf8()], &mut space, preformatted);
            input = &input[character.len_utf8()..];
        }
    }
    output.truncate(output.trim_end().len());
    (output, position)
}

fn has_bookmark(tag: &str, named_anchor: bool, bookmark: &str) -> bool {
    let Some((_, mut attrs)) = tag.split_once(|c: char| c.is_ascii_whitespace()) else { return false; };
    while !attrs.is_empty() {
        attrs = attrs.trim_start();
        let end = attrs.find(|c: char| c.is_ascii_whitespace() || c == '=').unwrap_or(attrs.len());
        let (key, tail) = attrs.split_at(end);
        let Some(value) = tail.trim_start().strip_prefix('=') else {
            attrs = tail.trim_start();
            continue;
        };
        let value = value.trim_start();
        let (value, rest) = if let Some(quote) = value.chars().next().filter(|c| matches!(c, '\'' | '"')) {
            let Some(fields) = value[1..].split_once(quote) else { return false; };
            fields
        } else {
            value.split_at(value.find(|c: char| c.is_ascii_whitespace()).unwrap_or(value.len()))
        };
        if (key.eq_ignore_ascii_case("id") || named_anchor && key.eq_ignore_ascii_case("name")) && value == bookmark {
            return true;
        }
        attrs = rest;
    }
    false
}

fn newline(output: &mut String, space: &mut bool) {
    if !output.is_empty() && !output.ends_with('\n') {
        output.push('\n');
    }
    *space = false;
}

fn append(output: &mut String, value: &str, space: &mut bool, preformatted: bool) {
    if preformatted {
        output.push_str(value);
        return;
    }
    for character in value.chars() {
        if character.is_ascii_whitespace() {
            *space = !output.is_empty() && !output.ends_with('\n');
        } else {
            if std::mem::take(space) {
                output.push(' ');
            }
            output.push(character);
        }
    }
}

fn tag(input: &str) -> Option<(&str, &str)> {
    let body = input.strip_prefix('<')?;
    let start = body.strip_prefix('/').unwrap_or(body).as_bytes().first()?;
    if !start.is_ascii_alphabetic() && !matches!(start, b'!' | b'?') {
        return None;
    }
    let mut quote = None;
    // A malformed tag must not rescan the document at every '<'.
    for (index, byte) in body.bytes().take(64 * 1024).enumerate() {
        if let Some(delimiter) = quote {
            if byte == delimiter {
                quote = None;
            } else if byte == b'<' {
                return None;
            }
        } else {
            match byte {
                b'\'' | b'"' => quote = Some(byte),
                b'>' => return Some((&body[..index], &body[index + 1..])),
                b'<' => return None,
                _ => {}
            }
        }
    }
    None
}

fn skip_element<'a>(input: &'a str, name: &str) -> &'a str {
    for (index, _) in input.match_indices("</") {
        let tail = &input[index + 2..];
        if tail.get(..name.len()).is_some_and(|part| part.eq_ignore_ascii_case(name))
            && tail.as_bytes().get(name.len()).is_some_and(|byte| matches!(byte, b'>' | b' ' | b'\t' | b'\n' | b'\r'))
            && let Some((_, rest)) = tag(&input[index..])
        {
            return rest;
        }
    }
    ""
}

fn entity(input: &str) -> Option<(char, &str)> {
    let input = input.strip_prefix('&')?;
    let end = input.bytes().take(16).position(|byte| byte == b';')?;
    let name = &input[..end];
    let value = match name {
        "amp" => '&', "lt" => '<', "gt" => '>', "quot" => '"', "apos" => '\'',
        "nbsp" => '\u{a0}', "copy" => '©', "reg" => '®', "ndash" => '–', "mdash" => '—', "hellip" => '…',
        _ => {
            let number = name.strip_prefix('#')?;
            let code = match number.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => number.parse().ok()?,
            };
            char::from_u32(code).filter(|character| !character.is_control()).unwrap_or('\u{fffd}')
        }
    };
    Some((value, &input[end + 1..]))
}

#[test]
fn html_text_hides_markup_and_raw_elements_and_keeps_unicode() {
    let source = r#"<!doctype html><head><title>hidden</title></head><style>.x {}</style>
        <p title=">">Привет &amp; &#x1F642;<br>мир</p><!-- comment -->
        <script>if (x < 3) alert("hidden");</ScRiPt><pre>  x
  y</pre><p>2 < 3 &unknown;</p>"#;
    assert_eq!(text(source, None).0, "Привет & 🙂\nмир\n  x\n  y\n2 < 3 &unknown;");
}

#[test]
fn html_bookmark_matches_id_and_named_anchors_in_visible_text() {
    let source = r#"<h1>Старт</h1><p title="id='unrelated'"><a name='old'>Привет</a> <span id=next>мир</span></p>"#;
    assert_eq!(text(source, Some("old")), ("Старт\nПривет мир".into(), Some((1, 0))));
    assert_eq!(text(source, Some("next")).1, Some((1, "Привет".len())));
    assert_eq!(text(source, Some("unrelated")).1, None);
    assert_eq!(text(source, Some("Next")).1, None);
}
