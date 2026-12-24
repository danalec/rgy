// SPDX-License-Identifier: AGPL-3.0-only

//! Installed system font discovery and palette filtering for `Setting::CasFont`.

use rgy_launcher::text::Lang;

/// One installed font family discovered on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemFont {
    pub name: String,
    pub mono: bool,
}

/// Enumerate installed font families on the host (monospace first, then alphabetical).
#[cfg(windows)]
pub fn installed() -> Vec<SystemFont> {
    use core::ffi::c_void;
    use std::collections::BTreeMap;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct LogFontW {
        lf_height: i32,
        lf_width: i32,
        lf_escapement: i32,
        lf_orientation: i32,
        lf_weight: i32,
        lf_italic: u8,
        lf_underline: u8,
        lf_strike_out: u8,
        lf_char_set: u8,
        lf_out_precision: u8,
        lf_clip_precision: u8,
        lf_quality: u8,
        lf_pitch_and_family: u8,
        lf_face_name: [u16; 32],
    }

    const _: () = assert!(core::mem::size_of::<LogFontW>() == 92);
    const DEFAULT_CHARSET: u8 = 1;
    const FIXED_PITCH: u8 = 1;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetDC(hwnd: *mut c_void) -> *mut c_void;
        fn ReleaseDC(hwnd: *mut c_void, hdc: *mut c_void) -> i32;
    }

    type EnumProc = extern "system" fn(*const LogFontW, *const c_void, u32, isize) -> i32;

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn EnumFontFamiliesExW(
            hdc: *mut c_void,
            lp_logfont: *mut LogFontW,
            lp_proc: EnumProc,
            l_param: isize,
            dw_flags: u32,
        ) -> i32;
    }

    extern "system" fn collect(
        lf: *const LogFontW,
        _tm: *const c_void,
        _font_type: u32,
        l_param: isize,
    ) -> i32 {
        // SAFETY: `lf` is valid for the duration of the callback, and `l_param` points to the `BTreeMap` owned by `installed()`.
        let (entry, map) = unsafe {
            (
                &*lf,
                &mut *(l_param as *mut BTreeMap<String, (String, bool)>),
            )
        };
        let end = entry
            .lf_face_name
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.lf_face_name.len());
        if end == 0 {
            return 1;
        }
        let name = String::from_utf16_lossy(&entry.lf_face_name[..end]);
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.starts_with('@') {
            return 1;
        }
        let mono = (entry.lf_pitch_and_family & 0x03) == FIXED_PITCH;
        let key = trimmed.to_ascii_lowercase();
        map.entry(key)
            .and_modify(|(_, existing_mono)| *existing_mono |= mono)
            .or_insert_with(|| (trimmed.to_string(), mono));
        1
    }

    let mut found: BTreeMap<String, (String, bool)> = BTreeMap::new();
    // SAFETY: passing null HWND requests the screen DC, released before returning.
    unsafe {
        let hdc = GetDC(core::ptr::null_mut());
        if !hdc.is_null() {
            let mut query = LogFontW {
                lf_height: 0,
                lf_width: 0,
                lf_escapement: 0,
                lf_orientation: 0,
                lf_weight: 0,
                lf_italic: 0,
                lf_underline: 0,
                lf_strike_out: 0,
                lf_char_set: DEFAULT_CHARSET,
                lf_out_precision: 0,
                lf_clip_precision: 0,
                lf_quality: 0,
                lf_pitch_and_family: 0,
                lf_face_name: [0; 32],
            };
            EnumFontFamiliesExW(
                hdc,
                &mut query,
                collect,
                (&mut found as *mut BTreeMap<String, (String, bool)>) as isize,
                0,
            );
            ReleaseDC(core::ptr::null_mut(), hdc);
        }
    }
    if found.is_empty() {
        return preset_fallback();
    }
    let mut out: Vec<SystemFont> = found
        .into_values()
        .map(|(name, mono)| SystemFont { name, mono })
        .collect();
    sort_fonts(&mut out);
    out
}

/// Enumerate installed font families on Unix via `fc-list`, falling back to built-in presets.
#[cfg(all(unix, not(windows)))]
pub fn installed() -> Vec<SystemFont> {
    let Ok(output) = std::process::Command::new("fc-list")
        .args([":", "family", "spacing"])
        .output()
    else {
        return preset_fallback();
    };
    if !output.status.success() {
        return preset_fallback();
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let parsed = parse_fc_list(&text);
    if parsed.is_empty() {
        preset_fallback()
    } else {
        parsed
    }
}

#[cfg(not(any(windows, unix)))]
pub fn installed() -> Vec<SystemFont> {
    preset_fallback()
}

/// Parse `fc-list : family spacing` lines (e.g. `"DejaVu Sans Mono,DejaVu Sans:spacing=100"`).
#[cfg_attr(not(any(unix, test)), allow(dead_code))]
pub fn parse_fc_list(output: &str) -> Vec<SystemFont> {
    use std::collections::BTreeMap;

    let mut found: BTreeMap<String, (String, bool)> = BTreeMap::new();
    for line in output.lines() {
        let (families_part, props) = line.split_once(':').unwrap_or((line, ""));
        let mono = props
            .split(':')
            .find_map(|p| p.trim().strip_prefix("spacing="))
            .and_then(|v| v.trim().parse::<u32>().ok())
            .is_some_and(|spacing| spacing >= 100);
        for family in families_part.split(',') {
            let trimmed = family.trim();
            if trimmed.is_empty() {
                continue;
            }
            let key = trimmed.to_ascii_lowercase();
            found
                .entry(key)
                .and_modify(|(_, existing)| *existing |= mono)
                .or_insert_with(|| (trimmed.to_string(), mono));
        }
    }
    let mut out: Vec<SystemFont> = found
        .into_values()
        .map(|(name, mono)| SystemFont { name, mono })
        .collect();
    sort_fonts(&mut out);
    out
}

fn preset_fallback() -> Vec<SystemFont> {
    let mut out: Vec<SystemFont> = rgy_launcher::settings::CAS_FONT_PRESETS
        .iter()
        .copied()
        .filter(|name| !name.eq_ignore_ascii_case("inherit"))
        .map(|name| SystemFont {
            name: name.to_string(),
            mono: name != "Segoe UI",
        })
        .collect();
    sort_fonts(&mut out);
    out
}

fn sort_fonts(fonts: &mut [SystemFont]) {
    fonts.sort_by(|a, b| {
        b.mono.cmp(&a.mono).then_with(|| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        })
    });
}

/// True when `name` is empty/`"inherit"`/`"auto"` or matches an installed font family.
pub fn is_installed(name: &str, fonts: &[SystemFont]) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case(rgy_launcher::Theme::INHERIT)
        || trimmed.eq_ignore_ascii_case("auto")
    {
        return true;
    }
    fonts.iter().any(|f| f.name.eq_ignore_ascii_case(trimmed))
}

/// Build `(family, badge)` palette rows filtered by `query`.
pub fn filter_rows(query: &str, fonts: &[SystemFont], lang: Lang) -> Vec<(String, String)> {
    let needle = query.trim().to_ascii_lowercase();
    let mut rows = Vec::new();
    let inherit = rgy_launcher::Theme::INHERIT;
    if needle.is_empty() || inherit.contains(&needle) {
        rows.push((
            inherit.to_string(),
            rgy_launcher::text::cas_font_inherit_hint(lang).to_string(),
        ));
    }
    let mut exact = needle == inherit;
    for font in fonts {
        let lower = font.name.to_ascii_lowercase();
        if !needle.is_empty() && !lower.contains(&needle) {
            continue;
        }
        if lower == needle {
            exact = true;
        }
        let tag = if font.mono {
            rgy_launcher::text::cas_font_mono_tag(lang).to_string()
        } else {
            String::new()
        };
        rows.push((font.name.clone(), tag));
    }
    let trimmed = query.trim();
    if !trimmed.is_empty() && !exact {
        rows.insert(
            0,
            (
                trimmed.to_string(),
                rgy_launcher::text::cas_font_custom_hint(lang).to_string(),
            ),
        );
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_fc_list_deduplicates_and_marks_mono() {
        let sample = "\
DejaVu Sans Mono:spacing=100\n\
DejaVu Sans,DejaVu Sans Light:\n\
dejavu sans mono:spacing=100\n\
Fira Code:spacing=100\n\
";
        let fonts = parse_fc_list(sample);
        assert_eq!(fonts.len(), 4);
        assert_eq!(fonts[0].name, "DejaVu Sans Mono");
        assert!(fonts[0].mono);
        assert_eq!(fonts[1].name, "Fira Code");
        assert!(fonts[1].mono);
        assert_eq!(fonts[2].name, "DejaVu Sans");
        assert!(!fonts[2].mono);
    }

    #[test]
    fn filter_rows_includes_inherit_filters_and_offers_custom() {
        let fonts = vec![
            SystemFont {
                name: "Consolas".to_string(),
                mono: true,
            },
            SystemFont {
                name: "Segoe UI".to_string(),
                mono: false,
            },
        ];
        let all = filter_rows("", &fonts, Lang::English);
        assert_eq!(all[0].0, "inherit");
        assert_eq!(all[1].0, "Consolas");
        assert_eq!(all[1].1, "mono");

        let filtered = filter_rows("conso", &fonts, Lang::English);
        assert_eq!(filtered[0].0, "conso");
        assert_eq!(filtered[0].1, "custom family");
        assert_eq!(filtered[1].0, "Consolas");

        let exact = filter_rows("Consolas", &fonts, Lang::English);
        assert_eq!(exact.len(), 1);
        assert_eq!(exact[0].0, "Consolas");

        assert!(is_installed("inherit", &fonts));
        assert!(is_installed("consolas", &fonts));
        assert!(!is_installed("NoSuchFont", &fonts));
    }
}
