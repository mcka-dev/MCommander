//! Installed Windows font families and their egui fallback chains.

use egui::{Context, FontData, FontDefinitions, FontFamily};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_NORMAL, DWriteCreateFactory, IDWriteFactory, IDWriteFontCollection,
    IDWriteLocalFontFileLoader,
};
use windows::core::{BOOL, Interface, PCWSTR, w};

pub const DEFAULT_UI_FONT: &str = "Segoe UI";

fn system_collection() -> Option<IDWriteFontCollection> {
    // The factory writes the collection to the supplied COM out parameter.
    unsafe {
        let factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()?;
        let mut collection = None;
        factory.GetSystemFontCollection(&mut collection, false).ok()?;
        collection
    }
}

pub fn installed_families() -> &'static [String] {
    static FAMILIES: OnceLock<Vec<String>> = OnceLock::new();
    FAMILIES.get_or_init(|| {
        let mut names = vec![DEFAULT_UI_FONT.to_owned()];
        if let Some(collection) = system_collection() {
            // DirectWrite supplies the lengths and terminates the UTF-16 names.
            unsafe {
                names.extend((0..collection.GetFontFamilyCount()).filter_map(|index| {
                    let localized = collection.GetFontFamily(index).ok()?.GetFamilyNames().ok()?;
                    let mut english = 0;
                    let mut found = BOOL::default();
                    localized.FindLocaleName(w!("en-us"), &mut english, &mut found).ok()?;
                    let index = if found.as_bool() { english } else { 0 };
                    let len = localized.GetStringLength(index).ok()? as usize;
                    let mut buffer = vec![0; len + 1];
                    localized.GetString(index, &mut buffer).ok()?;
                    String::from_utf16(&buffer[..len]).ok().filter(|name| !name.is_empty())
                }));
            }
        }
        names.sort_by_cached_key(|name| name.to_lowercase());
        names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        names
    })
}

fn installed_font_file(name: &str) -> Option<(PathBuf, u32)> {
    let collection = system_collection()?;
    let name: Vec<_> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // The reference key belongs to `file` and is valid until it is released.
    unsafe {
        let mut index = 0;
        let mut found = BOOL::default();
        collection.FindFamilyName(PCWSTR(name.as_ptr()), &mut index, &mut found).ok()?;
        if !found.as_bool() {
            return None;
        }
        let face = collection.GetFontFamily(index).ok()?
            .GetFirstMatchingFont(DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL).ok()?
            .CreateFontFace().ok()?;
        let mut count = 0;
        face.GetFiles(&mut count, None).ok()?;
        if count != 1 {
            return None;
        }
        let mut file = None;
        face.GetFiles(&mut count, Some(&mut file)).ok()?;
        let file = file?;
        let mut key = std::ptr::null_mut();
        let mut key_size = 0;
        file.GetReferenceKey(&mut key, &mut key_size).ok()?;
        let loader: IDWriteLocalFontFileLoader = file.GetLoader().ok()?.cast().ok()?;
        let len = loader.GetFilePathLengthFromKey(key, key_size).ok()? as usize;
        let mut path = vec![0; len + 1];
        loader.GetFilePathFromKey(key, key_size, &mut path).ok()?;
        Some((PathBuf::from(OsString::from_wide(&path[..len])), face.GetIndex()))
    }
}

fn read_font(path: &Path, index: u32) -> Option<FontData> {
    let bytes = std::fs::read(path).ok()?;
    // Validate with the same parser egui uses before registering the font.
    skrifa::FontRef::from_index(&bytes, index).ok()?;
    Some(FontData::from_blob(Arc::new(bytes), index))
}

fn default_definitions() -> &'static FontDefinitions {
    static FONTS: OnceLock<FontDefinitions> = OnceLock::new();
    FONTS.get_or_init(|| {
        let mut fonts = FontDefinitions::default();
        let font_dir = std::env::var_os("WINDIR").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from).join("Fonts");
        for (file, name, family, primary) in [
            ("segoeui.ttf", "segoe", FontFamily::Proportional, true),
            ("seguisym.ttf", "segoe-symbol", FontFamily::Proportional, false),
            ("consola.ttf", "consolas", FontFamily::Monospace, true),
        ] {
            if let Some(data) = read_font(&font_dir.join(file), 0) {
                let chain = fonts.families.entry(family).or_default();
                if primary {
                    chain.insert(0, name.into());
                } else {
                    chain.push(name.into());
                }
                fonts.font_data.insert(name.into(), Arc::new(data));
            }
        }
        if let Some(data) = ["SegoeIcons.ttf", "segmdl2.ttf"].iter().find_map(|file| read_font(&font_dir.join(file), 0)) {
            fonts.font_data.insert(ICON_FAMILY.into(), Arc::new(data));
            fonts.families.insert(FontFamily::Name(ICON_FAMILY.into()), vec![ICON_FAMILY.into()]);
        }
        fonts
    })
}

pub(crate) const ICON_FAMILY: &str = "windows-icons";
pub(crate) const HISTORY_FAMILY: &str = "directory-history";
pub(crate) const LISTER_FAMILIES: [&str; 3] = ["lister-ansi", "lister-oem", "lister-variable"];

/// Applies the requested fonts, or leaves the active fonts alone on failure.
pub fn set_ui_family(ctx: &Context, family: &str, history: &str, lister: &[String; 3]) -> Result<(), String> {
    let mut fonts = default_definitions().clone();
    for (name, target, fallback) in [
        ((!family.eq_ignore_ascii_case(DEFAULT_UI_FONT)).then_some(family), FontFamily::Proportional, FontFamily::Proportional),
        ((!matches!(history, "" | "0" | "1")).then_some(history), FontFamily::Name(HISTORY_FAMILY.into()), FontFamily::Proportional),
        (Some(lister[0].as_str()), FontFamily::Name(LISTER_FAMILIES[0].into()), FontFamily::Monospace),
        (Some(lister[1].as_str()), FontFamily::Name(LISTER_FAMILIES[1].into()), FontFamily::Monospace),
        (Some(lister[2].as_str()), FontFamily::Name(LISTER_FAMILIES[2].into()), FontFamily::Proportional),
    ] {
        let Some(name) = name.filter(|name| !name.is_empty()) else { continue };
        let key = format!("windows:{name}");
        if !fonts.font_data.contains_key(&key) {
            let data = installed_font_file(name).and_then(|(path, index)| read_font(&path, index))
                .ok_or_else(|| name.to_owned())?;
            fonts.font_data.insert(key.clone(), Arc::new(data));
        }
        let mut chain = fonts.families[&fallback].clone();
        chain.retain(|entry| entry != &key);
        chain.insert(0, key);
        fonts.families.insert(target, chain);
    }
    ctx.set_fonts(fonts);
    Ok(())
}
