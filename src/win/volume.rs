use super::{pcwstr, wide};
use std::io;
use windows::Win32::Storage::FileSystem::{GetVolumeInformationW, SetVolumeLabelW};
use windows::core::PCWSTR;

pub(crate) struct Volume {
    pub label: String,
    pub serial: u32,
    pub filesystem: String,
}

fn root(letter: char) -> io::Result<Vec<u16>> {
    if !letter.is_ascii_alphabetic() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Select a drive letter.",
        ));
    }
    Ok(wide(&format!("{}:\\", letter.to_ascii_uppercase())))
}

pub(crate) fn read(letter: char) -> io::Result<Volume> {
    let path = root(letter)?;
    let mut label = [0; 261];
    let mut filesystem = [0; 261];
    let mut serial = 0;
    unsafe {
        GetVolumeInformationW(
            pcwstr(&path),
            Some(&mut label),
            Some(&mut serial),
            None,
            None,
            Some(&mut filesystem),
        )?;
    }
    let string =
        |data: &[u16]| String::from_utf16_lossy(data.split(|&v| v == 0).next().unwrap_or_default());
    Ok(Volume {
        label: string(&label),
        serial,
        filesystem: string(&filesystem),
    })
}

fn validate(label: &str, filesystem: &str) -> io::Result<()> {
    let max = if filesystem.eq_ignore_ascii_case("exFAT") {
        15
    } else if filesystem.to_ascii_uppercase().starts_with("FAT") {
        11
    } else {
        32
    };
    if label.encode_utf16().count() > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Volume labels for {filesystem} can have up to {max} characters."),
        ));
    }
    if label
        .chars()
        .any(|c| c.is_control() || r#"?/|¦.,;:+=<>[]()&^*"\ "#.trim_end().contains(c))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The volume label contains a reserved character.",
        ));
    }
    Ok(())
}

pub(crate) fn set(letter: char, serial: u32, label: &str) -> io::Result<()> {
    let path = root(letter)?;
    let current = read(letter)?;
    if current.serial != serial {
        return Err(io::Error::other(
            "The drive now refers to a different volume.",
        ));
    }
    validate(label, &current.filesystem)?;
    let label_wide = wide(label);
    let name = if label.is_empty() {
        PCWSTR::null()
    } else {
        pcwstr(&label_wide)
    };
    unsafe {
        SetVolumeLabelW(pcwstr(&path), name)?;
    }
    Ok(())
}

#[test]
fn p2_volume_label_validates_filesystems_and_queries_the_system_volume() {
    assert!(validate("my files", "NTFS").is_ok());
    assert!(validate("", "FAT32").is_ok());
    assert!(validate(&"a".repeat(12), "FAT32").is_err());
    assert!(validate(&"a".repeat(15), "exFAT").is_ok());
    assert!(validate(&"a".repeat(16), "exFAT").is_err());
    assert!(validate(&"a".repeat(32), "NTFS").is_ok());
    assert!(validate("bad:name", "NTFS").is_err());
    assert!(validate("invalid\\name", "NTFS").is_err());
    let letter = std::env::var("SystemDrive")
        .unwrap()
        .chars()
        .next()
        .unwrap();
    let volume = read(letter).unwrap();
    assert!(!volume.filesystem.is_empty());
    assert!(set(letter, volume.serial ^ u32::MAX, "Unused").is_err());
}
