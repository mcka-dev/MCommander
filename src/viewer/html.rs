//! Plain-text HTML extraction. The viewer never executes markup or loads resources.

use std::{ops::Range, path::{Path, PathBuf}};

#[derive(Debug)]
pub(super) struct Link {
    pub range: Range<usize>,
    pub href: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Browser(String),
    Bookmark(String),
    File(PathBuf, Option<String>),
}

pub(super) fn target(path: &Path, href: &str) -> Option<Target> {
    let href = href.trim();
    if href.is_empty() || href.chars().any(char::is_control) { return None; }
    if let Some((scheme, rest)) = href.split_once("://")
        && (scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        && !rest.is_empty() && !rest.starts_with(['/', '\\']) && !href.contains('\\')
    {
        return Some(Target::Browser(href.to_owned()));
    }
    if href.contains(':') || href.starts_with(['/', '\\']) { return None; }
    let (relative, fragment) = href.split_once('#').map_or((href, None), |(path, name)| (path, Some(name)));
    let bookmark = match fragment.filter(|value| !value.is_empty()) {
        Some(fragment) => Some(unescape_url(fragment)?),
        None => None,
    };
    if relative.is_empty() { return bookmark.map(Target::Bookmark); }
    let relative = unescape_url(relative)?;
    if relative.starts_with(['/', '\\']) || relative.contains([':', '?']) || relative.chars().any(char::is_control) {
        return None;
    }
    Some(Target::File(path.parent()?.join(relative), bookmark))
}

fn unescape_url(text: &str) -> Option<String> {
    let mut result = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(value) = bytes.next() {
        if value == b'%' {
            let high = (bytes.next()? as char).to_digit(16)?;
            let low = (bytes.next()? as char).to_digit(16)?;
            result.push((16 * high + low) as u8);
        } else {
            result.push(value);
        }
    }
    String::from_utf8(result).ok()
}

pub(crate) fn split_bookmark(path: &Path) -> Option<(PathBuf, String)> {
    let (name, bookmark) = path.file_name()?.to_str()?.rsplit_once('#')?;
    let ext = Path::new(name).extension()?.to_str()?;
    if bookmark.is_empty() || !["htm", "html", "xhtml"].iter().any(|e| ext.eq_ignore_ascii_case(e)) || path.exists() {
        return None;
    }
    Some((path.with_file_name(name), bookmark.to_owned()))
}

pub(super) fn text(mut input: &str, bookmark: Option<&str>) -> (String, Option<(usize, usize)>, Vec<Link>) {
    let mut output = String::new();
    let mut position = None;
    let mut space = false;
    let mut preformatted = false;
    let mut links = Vec::new();
    let mut anchor: Option<(usize, String)> = None;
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
            if named("a") {
                if let Some((start, href)) = anchor.take() && start < output.len() {
                    links.push(Link { range: start..output.len(), href });
                }
                if !closing && let Some(href) = attribute(tag, "href") {
                    anchor = Some((output.len(), decode_attribute(href)));
                }
            }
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
                && (attribute(tag, "id") == Some(bookmark) || named("a") && attribute(tag, "name") == Some(bookmark))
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
    if let Some((start, href)) = anchor && start < output.len() {
        links.push(Link { range: start..output.len(), href });
    }
    (output, position, links)
}

fn attribute<'a>(tag: &'a str, expected: &str) -> Option<&'a str> {
    let (_, mut attrs) = tag.split_once(|c: char| c.is_ascii_whitespace())?;
    while !attrs.is_empty() {
        attrs = attrs.trim_start();
        if attrs.is_empty() { break; }
        let end = attrs.find(|c: char| c.is_ascii_whitespace() || c == '=').unwrap_or(attrs.len());
        let (key, tail) = attrs.split_at(end);
        let Some(value) = tail.trim_start().strip_prefix('=') else {
            attrs = if end == 0 { &attrs[1..] } else { tail.trim_start() };
            continue;
        };
        let value = value.trim_start();
        let (value, rest) = if let Some(quote) = value.chars().next().filter(|c| matches!(c, '\'' | '"')) {
            value[1..].split_once(quote)?
        } else {
            value.split_at(value.find(|c: char| c.is_ascii_whitespace()).unwrap_or(value.len()))
        };
        if key.eq_ignore_ascii_case(expected) { return Some(value); }
        attrs = rest;
    }
    None
}

fn decode_attribute(mut input: &str) -> String {
    let mut value = String::new();
    while let Some(offset) = input.find('&') {
        value.push_str(&input[..offset]);
        input = &input[offset..];
        if let Some((character, rest)) = entity(input) {
            value.push(character);
            input = rest;
        } else {
            value.push('&');
            input = &input[1..];
        }
    }
    value.push_str(input);
    value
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
    let (rendered, bookmark, _) = text(source, Some("old"));
    assert_eq!((rendered, bookmark), ("Старт\nПривет мир".into(), Some((1, 0))));
    assert_eq!(text(source, Some("next")).1, Some((1, "Привет".len())));
    assert_eq!(text(source, Some("unrelated")).1, None);
    assert_eq!(text(source, Some("Next")).1, None);
}

#[test]
fn html_links_keep_visible_ranges_and_resolve_only_local_paths_and_web_urls() {
    let (rendered, _, links) = text(r#"before <a href="next%20page.html#one">Привет</a><a href='https://example.test/?x=1&amp;y=2'>web</a>"#, None);
    assert_eq!(rendered[links[0].range.clone()].trim(), "Привет");
    let source = Path::new(r"C:\docs\index.html");
    assert_eq!(target(source, &links[0].href), Some(Target::File(source.with_file_name("next page.html"), Some("one".into()))));
    assert_eq!(target(source, &links[1].href), Some(Target::Browser("https://example.test/?x=1&y=2".into())));
    assert_eq!(target(source, "#top"), Some(Target::Bookmark("top".into())));
    for rejected in ["javascript:alert(1)", "file:///C:/Users", "//server/share", "%5c%5cserver%5cshare", "C%3a/file"] {
        assert_eq!(target(source, rejected), None, "{rejected}");
    }
}
