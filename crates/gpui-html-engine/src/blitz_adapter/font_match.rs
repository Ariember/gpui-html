//! Resolve Parley's actual matched system font family and full CSS fallback stack
//! so GPUI shapes text with the same metrics Parley used for line breaking.
use gpui_html_protocol::HtmlTheme;
use peniko::FontData;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};
use style::values::computed::font::{GenericFontFamily, SingleFontFamily};

type FamilyCacheMap = HashMap<(u64, u32), Option<String>>;

static FAMILY_CACHE: LazyLock<Mutex<FamilyCacheMap>> = LazyLock::new(Default::default);

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let chunk: [u8; 2] = bytes.get(offset..offset + 2)?.try_into().ok()?;
    Some(u16::from_be_bytes(chunk))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let chunk: [u8; 4] = bytes.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_be_bytes(chunk))
}

/// Extract the OpenType typographic family name (Name ID 16, falling back to ID 1)
/// directly from an SFNT (`.ttf`/`.otf`) or TrueType Collection (`.ttc`) buffer.
fn parse_sfnt_family_name(bytes: &[u8], face_index: u32) -> Option<String> {
    let face_offset = if bytes.get(0..4) == Some(b"ttcf") {
        let num_fonts = read_u32(bytes, 8)?;
        if face_index >= num_fonts {
            return None;
        }
        read_u32(bytes, 12 + (face_index as usize).checked_mul(4)?)? as usize
    } else {
        0
    };

    let sfnt_tag = bytes.get(face_offset..face_offset + 4)?;
    if !matches!(sfnt_tag, b"\x00\x01\x00\x00" | b"OTTO" | b"true" | b"typ1") {
        return None;
    }
    let num_tables = read_u16(bytes, face_offset + 4)? as usize;
    let table_dir = face_offset + 12;

    let mut name_table: Option<(usize, usize)> = None;
    for i in 0..num_tables {
        let entry = table_dir.checked_add(i.checked_mul(16)?)?;
        if bytes.get(entry..entry + 4)? == b"name" {
            let offset = read_u32(bytes, entry + 8)? as usize;
            let length = read_u32(bytes, entry + 12)? as usize;
            if offset.checked_add(length)? <= bytes.len() {
                name_table = Some((offset, length));
            }
            break;
        }
    }
    let (name_offset, name_len) = name_table?;
    let table = bytes.get(name_offset..name_offset + name_len)?;
    let count = read_u16(table, 2)? as usize;
    let string_storage = read_u16(table, 4)? as usize;
    if string_storage > table.len() {
        return None;
    }

    // Rank candidates: prefer typographic family (16) over legacy family (1),
    // Windows Unicode (platform 3) over Mac Roman (platform 1), and en-US (0x0409).
    let mut best: Option<(u8, String)> = None;
    for i in 0..count {
        let rec = 6 + i.checked_mul(12)?;
        if rec + 12 > table.len() {
            break;
        }
        let platform_id = read_u16(table, rec)?;
        let encoding_id = read_u16(table, rec + 2)?;
        let language_id = read_u16(table, rec + 4)?;
        let name_id = read_u16(table, rec + 6)?;
        if name_id != 16 && name_id != 1 {
            continue;
        }
        let length = read_u16(table, rec + 8)? as usize;
        let str_offset = read_u16(table, rec + 10)? as usize;
        let start = string_storage.checked_add(str_offset)?;
        let raw = table.get(start..start.checked_add(length)?)?;

        let (priority, decoded) = match (platform_id, encoding_id) {
            (3, 1 | 10) | (0, _) => {
                if raw.len() % 2 != 0 {
                    continue;
                }
                let units: Vec<u16> = raw
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_be_bytes(*c))
                    .collect();
                let s = String::from_utf16_lossy(&units);
                let base = if name_id == 16 { 10 } else { 5 };
                let lang_bonus = if platform_id == 3 && language_id == 0x0409 {
                    2
                } else {
                    1
                };
                (base + lang_bonus, s)
            }
            (1, 0) => {
                let s: String = raw.iter().map(|&b| char::from(b)).collect();
                let base = if name_id == 16 { 4 } else { 2 };
                (base, s)
            }
            _ => continue,
        };

        let trimmed = decoded.trim_matches(|c: char| c == '\0' || c.is_whitespace());
        if trimmed.is_empty() || is_internal_font(trimmed) {
            continue;
        }
        if best.as_ref().is_none_or(|(p, _)| priority > *p) {
            best = Some((priority, trimmed.to_owned()));
        }
    }
    best.map(|(_, name)| name)
}

fn is_internal_font(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("-moz-") || lower == "bullet" || lower == "mozbullet"
}

pub(crate) fn resolved_family_name(font: &FontData) -> Option<String> {
    let key = (font.data.id(), font.index);
    {
        let cache = FAMILY_CACHE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(cached) = cache.get(&key) {
            return cached.clone();
        }
    }
    let parsed = parse_sfnt_family_name(font.data.as_ref(), font.index);
    let mut cache = FAMILY_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.len() > 512 {
        cache.clear();
    }
    cache.insert(key, parsed.clone());
    parsed
}

fn push_unique(out: &mut Vec<String>, candidate: &str) {
    let trimmed = candidate.trim();
    if trimmed.is_empty() || is_internal_font(trimmed) {
        return;
    }
    if !out
        .iter()
        .any(|existing| existing.eq_ignore_ascii_case(trimmed))
    {
        out.push(trimmed.to_owned());
    }
}

/// Build `(primary_family, fallbacks)` combining Parley's actual resolved font
/// face (first, so GPUI matches line-break metrics) with the ordered CSS
/// `font-family` list and platform CJK/Emoji fallbacks.
pub(crate) fn resolve_font_stack(
    parley_font: Option<&FontData>,
    families: &[SingleFontFamily],
    theme: &HtmlTheme,
) -> (String, Vec<String>) {
    let mut list = Vec::with_capacity(families.len() + 6);
    if let Some(resolved) = parley_font.and_then(resolved_family_name) {
        push_unique(&mut list, &resolved);
    }

    for family in families {
        match family {
            SingleFontFamily::FamilyName(name) => {
                let raw = name.name.as_ref();
                match raw.to_ascii_lowercase().as_str() {
                    "-moz-fixed" | "ui-monospace" => {
                        push_unique(&mut list, &theme.mono);
                        push_unique(&mut list, "Cascadia Mono");
                        push_unique(&mut list, "Consolas");
                    }
                    "-apple-system" | "blinkmacsystemfont" | "system-ui" | "ui-sans-serif" => {
                        push_unique(&mut list, &theme.font);
                        push_unique(&mut list, "Segoe UI");
                    }
                    "ui-serif" => {
                        push_unique(&mut list, "Georgia");
                        push_unique(&mut list, "Times New Roman");
                    }
                    _ => push_unique(&mut list, raw),
                }
            }
            SingleFontFamily::Generic(GenericFontFamily::Monospace) => {
                push_unique(&mut list, &theme.mono);
                push_unique(&mut list, "Cascadia Mono");
                push_unique(&mut list, "Consolas");
                push_unique(&mut list, "Microsoft YaHei UI");
            }
            SingleFontFamily::Generic(GenericFontFamily::Serif) => {
                push_unique(&mut list, "Georgia");
                push_unique(&mut list, "Times New Roman");
                push_unique(&mut list, "SimSun");
            }
            SingleFontFamily::Generic(GenericFontFamily::Cursive) => {
                push_unique(&mut list, "Segoe Script");
                push_unique(&mut list, "Comic Sans MS");
            }
            SingleFontFamily::Generic(GenericFontFamily::Fantasy) => {
                push_unique(&mut list, "Impact");
                push_unique(&mut list, &theme.font);
            }
            SingleFontFamily::Generic(
                GenericFontFamily::SansSerif
                | GenericFontFamily::SystemUi
                | GenericFontFamily::None,
            ) => {
                push_unique(&mut list, &theme.font);
                push_unique(&mut list, "Segoe UI");
                push_unique(&mut list, "Microsoft YaHei UI");
            }
        }
    }

    push_unique(&mut list, &theme.font);
    push_unique(&mut list, "Microsoft YaHei UI");
    push_unique(&mut list, "Segoe UI Emoji");
    push_unique(&mut list, "Segoe UI Symbol");

    let primary = if list.is_empty() {
        theme.font.clone()
    } else {
        list.remove(0)
    };
    (primary, list)
}
