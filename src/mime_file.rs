//! Streaming MIME Base64 file encoding and decoding with optional continuation files.

use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

const DATA_PER_LINE: u64 = 57;
const ENCODED_LINE_LEN: u64 = 78;
const MAX_PARTS: u64 = 999;
const MAX_HEADER: usize = 8192;

fn invalid(text: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text.into())
}

fn check_cancel(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(io::ErrorKind::Interrupted.into())
    } else {
        Ok(())
    }
}

pub(crate) fn lines_per_part(lines: &str, bytes: &str) -> io::Result<Option<u64>> {
    match (lines.trim(), bytes.trim()) {
        ("", "") => Ok(None),
        (value, "") => value
            .parse::<u64>()
            .ok()
            .filter(|&value| value != 0)
            .map(Some)
            .ok_or_else(|| invalid("Enter a positive number of lines per part.")),
        ("", value) => crate::file_parts::part_size(value).and_then(|bytes| {
            if bytes < ENCODED_LINE_LEN {
                return Err(invalid("A part needs at least 78 encoded bytes."));
            }
            Ok(Some(bytes / ENCODED_LINE_LEN))
        }),
        _ => Err(invalid("Specify lines or bytes per part.")),
    }
}

fn encode_name(name: &str) -> String {
    let mut encoded = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_') {
            encoded.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

fn decode_name(value: &str) -> Option<String> {
    let mut iter = value.splitn(3, '\'');
    if !iter.next()?.eq_ignore_ascii_case("UTF-8") {
        return None;
    }
    iter.next()?;
    let mut input = iter.next()?.as_bytes().iter().copied();
    let mut bytes = Vec::new();
    while let Some(byte) = input.next() {
        if byte != b'%' {
            bytes.push(byte);
        } else {
            let high = char::from(input.next()?).to_digit(16)?;
            let low = char::from(input.next()?).to_digit(16)?;
            bytes.push((high * 16 + low) as u8);
        }
    }
    String::from_utf8(bytes).ok()
}

pub(crate) fn encode(
    source: &Path,
    dest: &Path,
    limit: Option<u64>,
    cancel: &AtomicBool,
) -> io::Result<usize> {
    check_cancel(cancel)?;
    let name = source
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("Invalid source name."))?;
    let stem = source
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or_else(|| invalid("Invalid file name."))?;
    let stamp = crate::archive_edit::Stamp::read(source)?;
    let mut source_file = BufReader::new(File::open(source)?);
    let meta = source_file.get_ref().metadata()?;
    if !meta.is_file() {
        return Err(invalid("Choose a regular file."));
    }
    let size = meta.len();
    let lines = size.div_ceil(DATA_PER_LINE);
    let limit = limit.unwrap_or(lines.max(1));
    if limit == 0 {
        return Err(invalid("Invalid part size."));
    }
    let count = lines.div_ceil(limit).max(1);
    if count > MAX_PARTS {
        return Err(invalid(
            "Choose larger parts. At most 999 parts are supported.",
        ));
    }
    let names: Vec<_> = (1..=count)
        .map(|part| {
            if count == 1 {
                format!("{stem}.b64")
            } else {
                format!("{stem}{part:03}.b64")
            }
        })
        .collect();
    for name in &names {
        if dest.join(name).symlink_metadata().is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
    }
    let stage = tempfile::tempdir_in(dest)?;
    let encoded = encode_name(name);
    let plain: String = name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_' | ' ') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let mut remaining = size;
    let mut input = [0u8; DATA_PER_LINE as usize];
    let mut output = [0u8; 76];
    for (index, name) in names.iter().enumerate() {
        check_cancel(cancel)?;
        let mut file = BufWriter::new(File::create_new(stage.path().join(name))?);
        let part = index + 1;
        write!(
            file,
            "MIME-Version: 1.0\r\nContent-Type: application/octet-stream\r\n\
            Content-Disposition: attachment; filename=\"{plain}\";\r\n filename*=UTF-8''{encoded}\r\n\
            Content-Transfer-Encoding: base64\r\nX-MCommander-Size: {size}\r\n\
            X-MCommander-Parts: {count}\r\nX-MCommander-Part: {part}\r\n\r\n"
        )?;
        let count = remaining.div_ceil(DATA_PER_LINE).min(limit);
        for _ in 0..count {
            check_cancel(cancel)?;
            let len = remaining.min(DATA_PER_LINE) as usize;
            source_file.read_exact(&mut input[..len])?;
            let len_encoded = STANDARD
                .encode_slice(&input[..len], &mut output)
                .map_err(io::Error::other)?;
            file.write_all(&output[..len_encoded])?;
            file.write_all(b"\r\n")?;
            remaining -= len as u64;
        }
        file.flush()?;
        file.get_ref().sync_all()?;
    }
    if crate::archive_edit::Stamp::read(source)? != stamp {
        return Err(invalid("The source changed while it was being encoded."));
    }
    check_cancel(cancel)?;
    for (index, name) in names.iter().enumerate().rev() {
        // Publish the first part last. It advertises the complete sequence.
        if let Err(error) = crate::safe_output::move_new(&stage.path().join(name), &dest.join(name))
        {
            return Err(io::Error::new(
                error.kind(),
                format!(
                    "Cannot publish {name}: {error}. {} continuation file(s) have been saved.",
                    names.len() - index - 1
                ),
            ));
        }
    }
    Ok(names.len())
}

#[derive(Default)]
struct Headers {
    filename: Option<String>,
    size: Option<u64>,
    parts: Option<u64>,
    part: Option<u64>,
}

fn parameter_name(line: &str) -> Option<String> {
    let mut fallback = None;
    for parameter in line.split(';').skip(1) {
        let Some((key, value)) = parameter.trim().split_once('=') else {
            continue;
        };
        let value = value.trim().trim_matches('"');
        if key.trim().eq_ignore_ascii_case("filename*")
            && let Some(name) = decode_name(value)
        {
            return Some(name);
        }
        if matches!(
            key.trim().to_ascii_lowercase().as_str(),
            "filename" | "name"
        ) {
            fallback = Some(value.to_owned());
        }
    }
    fallback
}

fn headers(input: &mut impl BufRead) -> io::Result<Headers> {
    let preview = input.fill_buf()?;
    if !preview
        .split(|&byte| byte == b'\n')
        .next()
        .unwrap_or_default()
        .contains(&b':')
    {
        return Ok(Headers::default());
    }
    let mut values: Vec<(String, String)> = Vec::new();
    let mut buffer = String::new();
    let mut bytes = 0;
    loop {
        buffer.clear();
        let count = input
            .take((MAX_HEADER + 1 - bytes) as u64)
            .read_line(&mut buffer)?;
        bytes += count;
        if count == 0 || bytes > MAX_HEADER {
            return Err(invalid("Invalid or oversized MIME header."));
        }
        let line = buffer.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if line.starts_with([' ', '\t']) {
            let (_, prior) = values
                .last_mut()
                .ok_or_else(|| invalid("Invalid MIME header continuation."))?;
            prior.push(' ');
            prior.push_str(line.trim());
        } else {
            let (key, value) = line
                .split_once(':')
                .ok_or_else(|| invalid("Invalid MIME header."))?;
            values.push((key.to_ascii_lowercase(), value.trim().to_owned()));
        }
    }
    let get = |key| {
        values
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    };
    if !get("content-transfer-encoding").is_some_and(|value| value.eq_ignore_ascii_case("base64")) {
        return Err(invalid("The file is not a MIME Base64 attachment."));
    }
    let number = |name| -> io::Result<Option<u64>> {
        get(name)
            .map(|value| {
                value
                    .parse::<u64>()
                    .map_err(|_| invalid("Invalid MIME size or part count."))
            })
            .transpose()
    };
    Ok(Headers {
        filename: get("content-disposition")
            .and_then(parameter_name)
            .or_else(|| get("content-type").and_then(parameter_name)),
        size: number("x-mcommander-size")?,
        part: number("x-mcommander-part")?,
        parts: number("x-mcommander-parts")?
            .map(|count| {
                if (1..=MAX_PARTS).contains(&count) {
                    Ok(count)
                } else {
                    Err(invalid("Invalid MIME part count."))
                }
            })
            .transpose()?,
    })
}

fn sequence(first: &Path, expected: Option<u64>, cancel: &AtomicBool) -> io::Result<Vec<PathBuf>> {
    let stem = first
        .file_stem()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("Invalid input name."))?;
    let suffix = first
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default();
    if expected == Some(1) {
        return Ok(vec![first.to_owned()]);
    }
    let digits = stem
        .as_bytes()
        .iter()
        .rev()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    // Our named parts use three digits; external numbered names may use more.
    let width = if expected.is_some() && stem.ends_with("001") {
        3
    } else {
        digits
    };
    let (prefix, tail) = stem.split_at(stem.len() - width);
    if width < 3 || tail.parse::<u64>().ok() != Some(1) {
        if expected.is_some_and(|count| count > 1) {
            return Err(invalid("Select the first numbered part."));
        }
        return Ok(vec![first.to_owned()]);
    }
    let parent = first
        .parent()
        .ok_or_else(|| invalid("The file has no parent directory."))?;
    let mut found = Vec::new();
    for item in fs::read_dir(parent)? {
        check_cancel(cancel)?;
        let item = item?;
        let path = item.path();
        if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_none_or(|ext| !ext.eq_ignore_ascii_case(suffix))
        {
            continue;
        }
        let name = path
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let Some(number) = name
            .strip_prefix(prefix)
            .filter(|tail| tail.len() == width)
            .filter(|tail| tail.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|tail| tail.parse::<u64>().ok())
        else {
            continue;
        };
        if !item.file_type()?.is_file() {
            return Err(invalid("A matching part is not a regular file."));
        }
        found.push((number, path));
    }
    found.sort_unstable_by_key(|(index, _)| *index);
    if found.is_empty()
        || found.len() > MAX_PARTS as usize
        || found
            .iter()
            .enumerate()
            .any(|(i, part)| part.0 != i as u64 + 1)
        || expected.is_some_and(|count| count != found.len() as u64)
    {
        return Err(invalid(
            "One or more Base64 parts are missing or duplicated.",
        ));
    }
    Ok(found.into_iter().map(|(_, path)| path).collect())
}

pub(crate) fn decode(first: &Path, dest: &Path, cancel: &AtomicBool) -> io::Result<PathBuf> {
    check_cancel(cancel)?;
    let initial_stamp = crate::archive_edit::Stamp::read(first)?;
    let mut input = BufReader::new(File::open(first)?);
    let first_header = headers(&mut input)?;
    if first_header.part.is_some_and(|part| part != 1) {
        return Err(invalid("Select the first numbered part."));
    }
    let parts = sequence(first, first_header.parts, cancel)?;
    let name = first_header.filename.unwrap_or_else(|| {
        format!(
            "{}.decoded",
            first.file_stem().unwrap_or_default().to_string_lossy()
        )
    });
    if name.contains(['\\', '/', ':']) {
        return Err(invalid("The attachment name contains a path."));
    }
    let target = crate::archive::safe_join(dest, &name)
        .ok_or_else(|| invalid("Invalid attachment name."))?;
    if target.symlink_metadata().is_ok() {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    let (file, staged) = crate::archive::temp_output(dest)?;
    let mut file = BufWriter::new(file);
    let mut encoded = [0u8; 8192];
    let mut decoded = [0u8; 6144];
    let mut length = 0;
    let mut total = 0u64;
    let mut padded = false;
    for (index, part) in parts.iter().enumerate() {
        let stamp = if index == 0 {
            initial_stamp
        } else {
            crate::archive_edit::Stamp::read(part)?
        };
        if index != 0 {
            input = BufReader::new(File::open(part)?);
            let extra = headers(&mut input)?;
            if extra.filename.is_some_and(|part_name| part_name != name) {
                return Err(invalid("The Base64 parts have different attachment names."));
            }
            if extra.part.is_some_and(|part| part != index as u64 + 1)
                || extra
                    .parts
                    .is_some_and(|parts| Some(parts) != first_header.parts)
                || extra
                    .size
                    .is_some_and(|size| Some(size) != first_header.size)
            {
                return Err(invalid(
                    "The Base64 part headers disagree about the sequence.",
                ));
            }
        }
        loop {
            check_cancel(cancel)?;
            let data = input.fill_buf()?;
            if data.is_empty() {
                break;
            }
            for &byte in data {
                if byte.is_ascii_whitespace() {
                    continue;
                }
                if padded {
                    return Err(invalid(
                        "Unexpected data after the end of the Base64 payload.",
                    ));
                }
                encoded[length] = byte;
                length += 1;
                if length == encoded.len()
                    || (length % 4 == 0 && encoded[length - 2..length].contains(&b'='))
                {
                    padded = encoded[length - 2..length].contains(&b'=');
                    let size = decode_block(&encoded[..length], &mut decoded, &mut file)?;
                    total += size as u64;
                    length = 0;
                }
            }
            let consumed = data.len();
            input.consume(consumed);
        }
        if crate::archive_edit::Stamp::read(part)? != stamp {
            return Err(invalid(
                "A Base64 input part changed while it was being decoded.",
            ));
        }
    }
    total += decode_block(&encoded[..length], &mut decoded, &mut file)? as u64;
    if first_header.size.is_some_and(|size| size != total) {
        return Err(invalid("The decoded size does not match the MIME header."));
    }
    file.flush()?;
    file.get_ref().sync_all()?;
    drop(file);
    check_cancel(cancel)?;
    crate::safe_output::move_new(&staged, &target)?;
    Ok(target)
}

fn decode_block(data: &[u8], output: &mut [u8], file: &mut impl Write) -> io::Result<usize> {
    let size = STANDARD
        .decode_slice(data, output)
        .map_err(|error| invalid(format!("Invalid Base64 data: {error}")))?;
    file.write_all(&output[..size])?;
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p3_mime_streams_multipart_unicode_and_rejects_missing_parts_and_conflicts() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("encoded");
        let out = temp.path().join("decoded");
        fs::create_dir(&dest).unwrap();
        fs::create_dir(&out).unwrap();
        let source = temp.path().join("Проверка 2.bin");
        let bytes: Vec<_> = (0..35_111).map(|n| (n % 251) as u8).collect();
        fs::write(&source, &bytes).unwrap();
        let cancel = AtomicBool::new(false);
        assert!(encode(&source, &dest, Some(40), &cancel).unwrap() > 2);
        let first = dest.join("Проверка 2001.b64");
        let second = dest.join("Проверка 2002.b64");
        assert!(decode(&second, &out, &cancel).is_err());
        let saved = decode(&first, &out, &cancel).unwrap();
        assert_eq!(saved.file_name(), source.file_name());
        assert_eq!(fs::read(&saved).unwrap(), bytes);
        assert_eq!(
            decode(&first, &out, &cancel).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        fs::remove_file(saved).unwrap();
        fs::remove_file(second).unwrap();
        assert!(decode(&first, &out, &cancel).is_err());
        assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
    }

    #[test]
    fn p3_mime_decodes_raw_and_rejects_unsafe_names_corruption_and_cancel() {
        let temp = tempfile::tempdir().unwrap();
        let part = temp.path().join("raw.b64");
        fs::write(&part, b"SGVs\r\nbG8=\r\n").unwrap();
        let out = decode(&part, temp.path(), &AtomicBool::new(false)).unwrap();
        assert_eq!(fs::read(out).unwrap(), b"Hello");
        for bad in [
            "Content-Disposition: attachment; filename*=UTF-8''..%2Fout\r\nContent-Transfer-Encoding: base64\r\n\r\nYQ==",
            "Content-Transfer-Encoding: base64\r\n\r\nYQ==YWJj",
            "not a valid payload!!",
        ] {
            fs::write(&part, bad).unwrap();
            assert!(decode(&part, temp.path(), &AtomicBool::new(false)).is_err());
        }
        assert_eq!(
            decode(&part, temp.path(), &AtomicBool::new(true))
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
    }
}
