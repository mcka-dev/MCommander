//! Display formatting that mirrors Total Commander's file list conventions.

use std::time::SystemTime;

pub const ATTR_READONLY: u32 = 0x1;
pub const ATTR_HIDDEN: u32 = 0x2;
pub const ATTR_SYSTEM: u32 = 0x4;
pub const ATTR_DIRECTORY: u32 = 0x10;
pub const ATTR_ARCHIVE: u32 = 0x20;
pub const ATTR_REPARSE: u32 = 0x400;

/// `136999212` -> `"136 999 212"`.
pub fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// Size in kilobytes as used in the status and free-space lines: `"133 788 k"`.
pub fn kilo(n: u64) -> String {
    format!("{} k", thousands(n / 1024))
}

/// Compact human size for dialogs: `"1.5 MB"`.
pub fn human(n: u64) -> String {
    const UNITS: [&str; 6] = ["bytes", "KB", "MB", "GB", "TB", "PB"];
    if n < 1024 {
        return format!("{n} bytes");
    }
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    format!("{v:.1} {}", UNITS[u])
}

pub fn datetime(t: SystemTime) -> String {
    let dt: chrono::DateTime<chrono::Local> = t.into();
    dt.format("%Y-%m-%d %H:%M").to_string()
}

pub fn datetime_secs(t: SystemTime) -> String {
    let dt: chrono::DateTime<chrono::Local> = t.into();
    dt.format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Attribute column text in TC order: read-only, archive, hidden, system.
pub fn attr_string(attrs: u32) -> String {
    attr_chars(attrs).iter().collect()
}

pub(crate) fn attr_chars(attrs: u32) -> [char; 4] {
    let flag = |bit: u32, c: char| if attrs & bit != 0 { c } else { '-' };
    [
        flag(ATTR_READONLY, 'r'),
        flag(ATTR_ARCHIVE, 'a'),
        flag(ATTR_HIDDEN, 'h'),
        flag(ATTR_SYSTEM, 's'),
    ]
}

/// Splits `name.ext` at the last dot. Names starting with a dot and
/// directories have no extension.
pub fn split_ext(name: &str, is_dir: bool) -> (&str, &str) {
    if is_dir {
        return (name, "");
    }
    match name.rfind('.') {
        Some(0) | None => (name, ""),
        Some(i) => (&name[..i], &name[i + 1..]),
    }
}

/// Natural, case-insensitive comparison (digit runs compare numerically),
/// close to Explorer's `StrCmpLogicalW` ordering.
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    fn digits<'a>(s: &mut &'a str) -> &'a str {
        let len = s.as_bytes().iter().take_while(|c| c.is_ascii_digit()).count();
        let (run, rest) = s.split_at(len);
        *s = rest;
        run.trim_start_matches('0')
    }

    let start = common_name_prefix(a, b);
    let (mut left, mut right) = (&a[start..], &b[start..]);
    while let (Some(x), Some(y)) = (left.chars().next(), right.chars().next()) {
        let ord = if x.is_ascii_digit() && y.is_ascii_digit() {
            let x = digits(&mut left);
            let y = digits(&mut right);
            x.len().cmp(&y.len()).then_with(|| x.cmp(y))
        } else {
            left = &left[x.len_utf8()..];
            right = &right[y.len_utf8()..];
            if x == y { continue; }
            if x.is_ascii() && y.is_ascii() {
                x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase())
            } else {
                x.to_lowercase().next().cmp(&y.to_lowercase().next())
            }
        };
        if ord != Ordering::Equal { return ord; }
    }
    left.len().cmp(&right.len()).then_with(|| a.cmp(b))
}

fn common_name_prefix(a: &str, b: &str) -> usize {
    let left = a.as_bytes();
    let right = b.as_bytes();
    // Skip equal blocks in long filenames and leave short extensions alone.
    let mut end = 0;
    for (x, y) in left.chunks_exact(8).zip(right.chunks_exact(8)) {
        if x != y {
            break;
        }
        end += 8;
    }
    if end == 0 {
        return 0;
    }
    while !a.is_char_boundary(end) || left[end - 1].is_ascii_digit() {
        end -= 1;
        if end == 0 {
            break;
        }
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering;

    #[test]
    fn thousands_groups_like_tc() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1000), "1 000");
        assert_eq!(thousands(136_999_212), "136 999 212");
        assert_eq!(kilo(136_999_212), "133 788 k");
        assert_eq!(kilo(1_953_513_468 * 1024), "1 953 513 468 k");
    }

    #[test]
    fn attributes_in_tc_order() {
        assert_eq!(attr_string(0), "----");
        assert_eq!(attr_string(ATTR_HIDDEN), "--h-");
        assert_eq!(attr_string(ATTR_READONLY | ATTR_ARCHIVE), "ra--");
        assert_eq!(attr_string(ATTR_ARCHIVE | ATTR_SYSTEM), "-a-s");
    }

    #[test]
    fn extension_split() {
        assert_eq!(split_ext("Atlas.zip", false), ("Atlas", "zip"));
        assert_eq!(split_ext("a.tar.gz", false), ("a.tar", "gz"));
        assert_eq!(split_ext(".gitignore", false), (".gitignore", ""));
        assert_eq!(split_ext("Makefile", false), ("Makefile", ""));
        assert_eq!(split_ext("dir.v2", true), ("dir.v2", ""));
    }

    #[test]
    fn natural_order() {
        assert_eq!(natural_cmp("file2", "file10"), Ordering::Less);
        assert_eq!(natural_cmp("Maple", "maps_app"), Ordering::Less);
        assert_eq!(natural_cmp("maps_app", "MCommander"), Ordering::Less);
        assert_eq!(natural_cmp("abc", "ABC"), "abc".cmp("ABC"));
        assert_eq!(natural_cmp("a", "a1"), Ordering::Less);
        assert_eq!(natural_cmp("Фото0002_9", "фото2_10"), Ordering::Less);
        assert_eq!(natural_cmp("a000", "a0"), "a000".cmp("a0"));
        assert_eq!(natural_cmp("file99999999999999999999", "file100000000000000000000"), Ordering::Less);
        assert_eq!(natural_cmp("prefix00002", "prefix000010"), Ordering::Less);
        assert_eq!(natural_cmp("abcdefgh2", "abcdefgh10"), Ordering::Less);
        assert_eq!(natural_cmp("prefix0000000", "prefix0"), "prefix0000000".cmp("prefix0"));
        assert_eq!(natural_cmp("xОтчетА9", "xОтчетБ1"), Ordering::Less);
        assert_eq!(natural_cmp("😀😀😀2", "😀😀😀11"), Ordering::Less);
    }
}
