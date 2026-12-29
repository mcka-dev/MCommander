//! Plain-text HTML extraction. The viewer never executes markup or loads resources.

pub(super) fn text(mut input: &str) -> String {
    let mut output = String::new();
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
    output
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
    assert_eq!(text(source), "Привет & 🙂\nмир\n  x\n  y\n2 < 3 &unknown;");
}
