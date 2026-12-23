//! Split files into numbered parts and combine numeric or Unix split sequences.

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn check_cancel(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(io::ErrorKind::Interrupted.into())
    } else {
        Ok(())
    }
}

pub(crate) fn part_size(value: &str) -> io::Result<u64> {
    let value = value.trim();
    let digits = value.bytes().take_while(u8::is_ascii_digit).count();
    let number: u64 = value[..digits]
        .parse()
        .map_err(|_| invalid("Enter a positive part size."))?;
    let unit = match value[digits..].trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1024 * 1024,
        "g" | "gb" | "gib" => 1024 * 1024 * 1024,
        _ => return Err(invalid("Use bytes or the units KiB, MiB and GiB.")),
    };
    number
        .checked_mul(unit)
        .filter(|&n| n != 0)
        .ok_or_else(|| invalid("Part size is outside the supported range."))
}

fn copy_bytes(
    input: &mut impl Read,
    output: &mut File,
    limit: u64,
    hash: &mut crc32fast::Hasher,
    buf: &mut [u8],
    cancel: &AtomicBool,
) -> io::Result<u64> {
    let mut remaining = limit;
    while remaining > 0 {
        check_cancel(cancel)?;
        let chunk = remaining.min(buf.len() as u64) as usize;
        let size = input.read(&mut buf[..chunk])?;
        if size == 0 {
            break;
        }
        output.write_all(&buf[..size])?;
        hash.update(&buf[..size]);
        remaining -= size as u64;
    }
    Ok(limit - remaining)
}

pub(crate) fn split(
    source: &Path,
    dest: &Path,
    size: u64,
    cancel: &AtomicBool,
) -> io::Result<usize> {
    let stamp = crate::archive_edit::Stamp::read(source)?;
    let mut input = File::open(source)?;
    let total = input.metadata()?.len();
    if size == 0 || !input.metadata()?.is_file() {
        return Err(invalid("Choose a regular file and a positive size."));
    }
    let count = total.div_ceil(size).max(1);
    if count > 999 {
        return Err(invalid(
            "Choose a larger size. At most 999 parts are supported.",
        ));
    }
    let stem = source
        .file_stem()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("Invalid source name."))?;
    let name = source
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("Invalid source name."))?;
    let files: Vec<_> = (1..=count)
        .map(|i| format!("{stem}.{i:03}"))
        .chain([format!("{stem}.crc")])
        .collect();
    for file in &files {
        if dest.join(file).symlink_metadata().is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
    }
    let stage = tempfile::tempdir_in(dest)?;
    let mut hash = crc32fast::Hasher::new();
    let mut remaining = total;
    let mut buffer = vec![0; 128 * 1024];
    for file in &files[..count as usize] {
        check_cancel(cancel)?;
        let mut output = File::create_new(stage.path().join(file))?;
        let expected = remaining.min(size);
        if copy_bytes(
            &mut input,
            &mut output,
            expected,
            &mut hash,
            &mut buffer,
            cancel,
        )? != expected
        {
            return Err(invalid("The source changed while it was being split."));
        }
        remaining -= expected;
        output.sync_all()?;
    }
    if crate::archive_edit::Stamp::read(source)? != stamp {
        return Err(invalid("The source changed while it was being split."));
    }
    let crc = hash.finalize();
    let manifest = format!("\u{feff}filename={name}\r\nsize={total}\r\ncrc32={crc:08X}\r\n");
    let mut output = File::create_new(stage.path().join(&files[count as usize]))?;
    output.write_all(manifest.as_bytes())?;
    output.sync_all()?;
    drop(output);
    check_cancel(cancel)?;
    // Publish the manifest last. It describes only a fully staged set.
    for (published, file) in files.iter().enumerate() {
        let path = dest.join(file);
        let staged = stage.path().join(file);
        if let Err(error) = crate::safe_output::move_new(&staged, &path) {
            return Err(io::Error::new(
                error.kind(),
                format!(
                    "Cannot publish {}: {error}. {published} part(s) were saved without a manifest.",
                    path.display(),
                ),
            ));
        }
    }
    Ok(count as usize)
}

struct Pattern<'a> {
    prefix: &'a str,
    suffix: &'a str,
    width: usize,
    radix: u64,
    first: u64,
    name: String,
}

fn pattern(first: &str) -> io::Result<Pattern<'_>> {
    let numeric = first
        .split('.')
        .scan(0, |offset, field| {
            let start = *offset;
            *offset += field.len() + 1;
            Some((start, field))
        })
        .filter(|(index, field)| {
            *index > 0 && field.len() >= 3 && field.bytes().all(|b| b.is_ascii_digit())
        })
        .last();
    if let Some((index, digits)) = numeric {
        let suffix = &first[index + digits.len()..];
        if suffix.is_empty() || suffix.ends_with(".part") {
            let first_number = digits
                .parse::<u64>()
                .map_err(|_| invalid("Invalid part number."))?;
            if first_number > 1 {
                return Err(invalid("Select the first numbered part."));
            }
            let prefix = &first[..index];
            let rest = suffix.strip_suffix(".part").unwrap_or(suffix);
            let name = format!("{}{rest}", prefix.trim_end_matches('.'));
            return Ok(Pattern {
                prefix,
                suffix,
                width: digits.len(),
                radix: 10,
                first: first_number,
                name,
            });
        }
    }
    let width = first.bytes().rev().take_while(|&b| b == b'a').count();
    if (2..=6).contains(&width) && width < first.len() {
        let prefix = &first[..first.len() - width];
        return Ok(Pattern {
            prefix,
            suffix: "",
            width,
            radix: 26,
            first: 0,
            name: prefix.into(),
        });
    }
    Err(invalid(
        "Select the first numbered part or the first Unix split part ending in aa.",
    ))
}

fn matching_part(pattern: &Pattern<'_>, name: &str) -> Option<u64> {
    let value = name
        .strip_prefix(pattern.prefix)?
        .strip_suffix(pattern.suffix)?;
    if value.len() != pattern.width {
        return None;
    }
    if pattern.radix == 10 {
        if !value.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        return value.parse().ok();
    }
    value.bytes().try_fold(0u64, |number, digit| {
        digit
            .is_ascii_lowercase()
            .then(|| number * 26 + u64::from(digit - b'a'))
    })
}

#[derive(Debug)]
struct Manifest {
    name: String,
    size: u64,
    crc: u32,
}

fn read_manifest(path: &Path) -> io::Result<Option<Manifest>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(8193).read_to_end(&mut bytes)?;
    if bytes.len() > 8192 {
        return Err(invalid("Invalid split manifest."));
    }
    let text = crate::ini::decode_tc_text(&bytes, windows::Win32::Globalization::CP_ACP);
    let mut fields = text.lines().filter_map(|line| line.split_once('='));
    let name = fields
        .find(|(key, _)| key.eq_ignore_ascii_case("filename"))
        .map(|(_, value)| value.trim_matches('"').to_owned())
        .ok_or_else(|| invalid("The split manifest has no filename."))?;
    let field = |key| {
        text.lines()
            .filter_map(|line| line.split_once('='))
            .find_map(|(name, value)| name.eq_ignore_ascii_case(key).then_some(value.trim()))
    };
    let size = field("size")
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| invalid("Invalid split manifest size."))?;
    let crc = field("crc32")
        .and_then(|value| u32::from_str_radix(value, 16).ok())
        .ok_or_else(|| invalid("Invalid split manifest CRC."))?;
    Ok(Some(Manifest { name, size, crc }))
}

pub(crate) fn combine(
    first: &Path,
    dest: &Path,
    cancel: &AtomicBool,
) -> io::Result<(PathBuf, usize, bool)> {
    let name = first
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("Invalid part name."))?;
    let pattern = pattern(name)?;
    let parent = first
        .parent()
        .ok_or_else(|| invalid("The part has no parent directory."))?;
    let mut parts = Vec::new();
    for item in fs::read_dir(parent)? {
        check_cancel(cancel)?;
        let item = item?;
        if let Some(number) = matching_part(&pattern, &item.file_name().to_string_lossy()) {
            if !item.file_type()?.is_file() {
                return Err(invalid("A matching part is not a regular file."));
            }
            parts.push((number, item.path()));
        }
    }
    parts.sort_unstable_by_key(|(number, _)| *number);
    if parts.is_empty()
        || parts
            .iter()
            .enumerate()
            .any(|(i, part)| part.0 != pattern.first + i as u64)
    {
        return Err(invalid("One or more parts are missing or duplicated."));
    }
    let manifest =
        read_manifest(&parent.join(format!("{}.crc", pattern.prefix.trim_end_matches('.'))))?;
    let name = manifest.as_ref().map_or_else(
        || {
            if Path::new(&pattern.name).extension().is_none() {
                format!("{}.out", pattern.name)
            } else {
                pattern.name
            }
        },
        |manifest| manifest.name.clone(),
    );
    if name.contains(['/', '\\', ':']) {
        return Err(invalid("Invalid output name in manifest."));
    }
    let target = crate::archive::safe_join(dest, &name)
        .ok_or_else(|| invalid("Invalid output filename."))?;
    if target.symlink_metadata().is_ok() {
        return Err(io::ErrorKind::AlreadyExists.into());
    }

    let (mut output, staged) = crate::archive::temp_output(dest)?;
    let mut bytes = 0u64;
    let mut hash = crc32fast::Hasher::new();
    let mut buffer = vec![0; 128 * 1024];
    for (_, path) in &parts {
        let stamp = crate::archive_edit::Stamp::read(path)?;
        let mut part = File::open(path)?;
        let size = part.metadata()?.len();
        let copied = copy_bytes(&mut part, &mut output, size, &mut hash, &mut buffer, cancel)?;
        if copied != size || crate::archive_edit::Stamp::read(path)? != stamp {
            return Err(invalid("A part changed during the operation."));
        }
        bytes = bytes
            .checked_add(copied)
            .ok_or_else(|| invalid("Combined file is too large."))?;
    }
    if let Some(manifest) = &manifest
        && (manifest.size != bytes || manifest.crc != hash.finalize())
    {
        return Err(invalid(
            "The combined file does not match the size or CRC in the manifest.",
        ));
    }
    output.sync_all()?;
    drop(output);
    check_cancel(cancel)?;
    crate::safe_output::move_new(&staged, &target)?;
    Ok((target, parts.len(), manifest.is_some()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p2_split_combines_unicode_and_rejects_gaps_corruption_or_existing_outputs() {
        let root = tempfile::tempdir().unwrap();
        let part_dir = root.path().join("parts");
        let out_dir = root.path().join("restore");
        fs::create_dir(&part_dir).unwrap();
        fs::create_dir(&out_dir).unwrap();
        let source = root.path().join("архив данных.dat");
        fs::write(&source, b"000111222").unwrap();
        let cancel = AtomicBool::new(false);
        assert_eq!(split(&source, &part_dir, 3, &cancel).unwrap(), 3);
        assert!(split(&source, &part_dir, 3, &cancel).is_err());
        let first = part_dir.join("архив данных.001");
        let second = part_dir.join("архив данных.002");
        fs::remove_file(&second).unwrap();
        assert!(combine(&first, &out_dir, &cancel).is_err());
        fs::write(&second, b"bad").unwrap();
        assert!(combine(&first, &out_dir, &cancel).is_err());
        assert_eq!(fs::read_dir(&out_dir).unwrap().count(), 0);
        fs::write(&second, b"111").unwrap();
        let (output, count, verified) = combine(&first, &out_dir, &cancel).unwrap();
        assert_eq!(count, 3);
        assert!(verified);
        assert_eq!(fs::read(&output).unwrap(), fs::read(source).unwrap());
        assert!(combine(&first, &out_dir, &cancel).is_err());
    }

    #[test]
    fn p2_combine_detects_unix_sequence_and_numeric_layout() {
        let root = tempfile::tempdir().unwrap();
        let dest = root.path().join("out");
        fs::create_dir(&dest).unwrap();
        let cancel = AtomicBool::new(false);
        for (one, two) in [
            ("packaa", "packab"),
            ("data.00000.zip.part", "data.00001.zip.part"),
        ] {
            fs::write(root.path().join(one), b"one").unwrap();
            fs::write(root.path().join(two), b"two").unwrap();
            let (output, count, verified) =
                combine(&root.path().join(one), &dest, &cancel).unwrap();
            assert_eq!(fs::read(output).unwrap(), b"onetwo");
            assert_eq!(count, 2);
            assert!(!verified);
        }
    }
}
