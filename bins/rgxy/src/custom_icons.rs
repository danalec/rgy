// SPDX-License-Identifier: AGPL-3.0-only

//! Custom user icon loader for RGXY result rows and CAS action buttons.
//!
//! Icons can be customized in three ways (layered from lowest to highest priority):
//! 1. **Built-in icon styles** (`icons.style`): `system`, `minimal`, `classic`,
//!    `rounded`, `mono`, `text`, or `hidden`.
//! 2. **Drop-in files or named icon packs** under `~/.config/rgy/icons/`
//!    (`%APPDATA%\rgy\icons\` on Windows, overrideable via `RGY_ICONS_DIR`):
//!    - Root drop-in files: `folder.png`, `document.png`, `image.png`, `video.png`,
//!      `audio.png`, `application.png`, `file.png`, `cas-load.png`, `cas-save.png`
//!      (also `.ico`), plus per-extension `ext-<ext>.png` / `ext-<ext>.ico`.
//!    - Named pack directories: `icons/<pack>/` with optional `pack.json` (JSONC)
//!      and drop-in `.png`/`.ico` files, selected via `icons.style = "<pack>"`.
//! 3. **Explicit per-slot overrides** in `settings.json` / `settings.tsv`
//!    (`icons.cas_load`, `icons.cas_save`, `icons.folder`, ...): either a `.png`/`.ico`
//!    file path or a short custom glyph/label string (e.g. `"↗"`, `"↓"`, `"Open"`).

use std::path::{Path, PathBuf};

use rgy_launcher::icons::{
    CustomIconSpec, IconConfig, IconSlot, IconStyle, ResolvedIcons, decode_icon_image,
    looks_like_icon_path,
};
use rgy_launcher::theme::Rgb;
use rgy_proto::read_json;

/// Maximum byte size accepted for a custom icon file (512 KiB).
const MAX_ICON_BYTES: usize = 512 * 1024;
/// Maximum decoded pixel dimension kept in memory for crisp HiDPI rendering.
const MAX_ICON_SIDE: u32 = 48;

/// Directory holding user custom icons and named icon packs, if a config root exists.
pub fn icons_dir() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("RGY_ICONS_DIR")
        && !custom.trim().is_empty()
    {
        return Some(PathBuf::from(custom));
    }
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return Some(PathBuf::from(appdata).join("rgy").join("icons"));
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.trim().is_empty()
    {
        return Some(PathBuf::from(xdg).join("rgy").join("icons"));
    }
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok()
        .map(|h| PathBuf::from(h).join(".config").join("rgy").join("icons"))
}

/// Discover named user icon packs (subdirectories containing `pack.json` or `.png`/`.ico`).
pub fn discover_packs(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut packs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if name.starts_with('.') || IconStyle::named(name).is_some() {
            continue;
        }
        if dir_has_icon_assets(&path) {
            packs.push(name.to_string());
        }
    }
    packs.sort();
    packs
}

fn dir_has_icon_assets(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if path.file_name().and_then(|n| n.to_str()) == Some("pack.json") {
            return true;
        }
        if let Some(ext) = path.extension().and_then(|e| e.to_str())
            && (ext.eq_ignore_ascii_case("png") || ext.eq_ignore_ascii_case("ico"))
        {
            return true;
        }
    }
    false
}

/// Resolve [`IconConfig`] + on-disk icons/packs into a renderer-ready [`ResolvedIcons`].
pub fn resolve_icons(config: &IconConfig, dir: Option<&Path>) -> ResolvedIcons {
    let mut resolved = ResolvedIcons {
        style: config.builtin_style().unwrap_or(IconStyle::System),
        color: None,
        tint_mono: true,
        slots: core::array::from_fn(|_| None),
        extensions: alloc_free_btree(),
    };

    if let Some(root) = dir {
        // 1. Root drop-in files (`folder.png`, `cas-load.png`, `ext-rs.png`, ...).
        load_dropin_dir(root, &mut resolved);

        // 2. Active named icon pack (`icons/<pack>/`), when `config.style` is not built-in.
        if config.builtin_style().is_none()
            && !config.style.is_empty()
            && !config.style.contains('/')
            && !config.style.contains('\\')
            && !config.style.contains("..")
        {
            let pack_dir = root.join(&config.style);
            if pack_dir.is_dir() {
                load_pack_dir(&pack_dir, &mut resolved);
            }
        }
    }

    // 3. Explicit `icons.color` in settings overrides any pack color.
    if config.color.is_some() {
        resolved.color = config.color;
    }

    // 4. Explicit per-slot overrides in settings (`icons.cas_load`, `icons.folder`, ...).
    for (&slot, raw) in &config.overrides {
        if let Some(spec) = resolve_override_value(raw, dir, false) {
            resolved.slots[slot.index()] = Some(spec);
        }
    }

    resolved
}

fn alloc_free_btree() -> std::collections::BTreeMap<String, CustomIconSpec> {
    std::collections::BTreeMap::new()
}

fn load_dropin_dir(dir: &Path, out: &mut ResolvedIcons) {
    for &slot in IconSlot::ALL {
        let stem = slot.name();
        for ext in ["png", "ico"] {
            let candidate = dir.join(format!("{stem}.{ext}"));
            if let Some(spec) = load_image_file(&candidate) {
                out.slots[slot.index()] = Some(spec);
                break;
            }
        }
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut ext_files: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !ext.eq_ignore_ascii_case("png") && !ext.eq_ignore_ascii_case("ico") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if let Some(target_ext) = stem
            .strip_prefix("ext-")
            .or_else(|| stem.strip_prefix("ext_"))
            .map(str::to_ascii_lowercase)
            .filter(|s| !s.is_empty())
        {
            ext_files.push((target_ext, path));
        }
    }
    ext_files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    for (target_ext, path) in ext_files {
        if let Some(spec) = load_image_file(&path) {
            out.extensions.insert(target_ext, spec);
        }
    }
}

fn load_pack_dir(pack_dir: &Path, out: &mut ResolvedIcons) {
    // Load manifest first so `base` and `color` apply, then drop-in files, then manifest slots/extensions.
    let manifest_path = pack_dir.join("pack.json");
    let manifest_json = std::fs::metadata(&manifest_path)
        .ok()
        .filter(|m| m.is_file() && m.len() <= 256 * 1024)
        .and_then(|_| std::fs::read_to_string(&manifest_path).ok())
        .and_then(|raw| rgx_core::tanukijson::strip_jsonc(&raw).ok())
        .and_then(|plain| read_json(&plain));

    if let Some(json) = &manifest_json {
        if let Some(base) = json
            .get("base")
            .and_then(|v| v.as_str())
            .and_then(IconStyle::named)
        {
            out.style = base;
        }
        if let Some(rgb) = json
            .get("color")
            .or_else(|| json.get("colour"))
            .and_then(|v| v.as_str())
            .and_then(Rgb::parse)
        {
            out.color = Some(rgb);
        }
        if let Some(flag) = json.get("tint_mono_png").and_then(|v| v.as_bool()) {
            out.tint_mono = flag;
        }
    }

    load_dropin_dir(pack_dir, out);

    if let Some(json) = &manifest_json {
        if let Some(slots) = json.get("slots").and_then(|v| v.as_object()) {
            for (k, v) in slots {
                if let Some(slot) = IconSlot::named(k)
                    && let Some(val) = v.as_str()
                    && let Some(spec) = resolve_override_value(val, Some(pack_dir), true)
                {
                    out.slots[slot.index()] = Some(spec);
                }
            }
        }
        if let Some(exts) = json.get("extensions").and_then(|v| v.as_object()) {
            for (k, v) in exts {
                let ext = k.trim().trim_start_matches('.').to_ascii_lowercase();
                if !ext.is_empty()
                    && let Some(val) = v.as_str()
                    && let Some(spec) = resolve_override_value(val, Some(pack_dir), true)
                {
                    out.extensions.insert(ext, spec);
                }
            }
        }
    }
}

fn resolve_override_value(
    raw: &str,
    base_dir: Option<&Path>,
    confine_to_base: bool,
) -> Option<CustomIconSpec> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if looks_like_icon_path(trimmed) {
        let p = PathBuf::from(trimmed);
        if confine_to_base {
            let dir = base_dir?;
            if p.is_absolute()
                || trimmed.starts_with('/')
                || trimmed.starts_with('\\')
                || p.components().any(|c| {
                    matches!(
                        c,
                        std::path::Component::ParentDir | std::path::Component::Prefix(_)
                    )
                })
            {
                return None;
            }
            let canon_dir = std::fs::canonicalize(dir).ok()?;
            let canon_file = std::fs::canonicalize(dir.join(&p)).ok()?;
            if !canon_file.starts_with(&canon_dir) {
                return None;
            }
            return load_image_file(&canon_file);
        }
        let full = if p.is_absolute() {
            p
        } else if let Some(dir) = base_dir {
            dir.join(p)
        } else {
            p
        };
        load_image_file(&full)
    } else {
        // Cap inline glyph/badge labels to keep UI crisp.
        let glyph: String = trimmed.chars().take(8).collect();
        Some(CustomIconSpec::Glyph(glyph))
    }
}

fn load_image_file(path: &Path) -> Option<CustomIconSpec> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_ICON_BYTES as u64 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let img = decode_icon_image(&bytes, MAX_ICON_SIDE)?;
    Some(CustomIconSpec::Image(img))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgy_launcher::results::IconKind;

    fn make_1x1_png(r: u8, g: u8, b: u8, a: u8) -> Vec<u8> {
        fn crc32(bytes: &[u8]) -> u32 {
            let mut c = 0xffff_ffffu32;
            for &byte in bytes {
                c ^= byte as u32;
                for _ in 0..8 {
                    c = if c & 1 != 0 {
                        (c >> 1) ^ 0xedb8_8320
                    } else {
                        c >> 1
                    };
                }
            }
            !c
        }
        fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
            out.extend_from_slice(&(body.len() as u32).to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(body);
            let mut buf = Vec::with_capacity(4 + body.len());
            buf.extend_from_slice(kind);
            buf.extend_from_slice(body);
            out.extend_from_slice(&crc32(&buf).to_be_bytes());
        }
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&1u32.to_be_bytes());
        ihdr.extend_from_slice(&1u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        chunk(&mut out, b"IHDR", &ihdr);
        let raw = [0u8, r, g, b, a];
        let mut zlib = vec![0x78, 0x01, 0x01];
        let len = raw.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(&raw);
        zlib.extend_from_slice(&[0, 0, 0, 0]);
        chunk(&mut out, b"IDAT", &zlib);
        chunk(&mut out, b"IEND", &[]);
        out
    }

    #[test]
    fn discovers_packs_and_resolves_dropin_pack_and_overrides() {
        let dir = std::env::temp_dir().join(format!("rgy-custom-icons-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let pack = dir.join("neon-pack");
        std::fs::create_dir_all(&pack).expect("mkdir pack");

        // Root drop-in icon for `folder`.
        std::fs::write(dir.join("folder.png"), make_1x1_png(255, 0, 0, 255)).unwrap();
        // Pack manifest + custom extension PNG.
        std::fs::write(pack.join("rust.png"), make_1x1_png(222, 165, 132, 255)).unwrap();
        std::fs::write(
            pack.join("pack.json"),
            r##"{
              // Custom neon icon pack
              "base": "minimal",
              "color": "#7aa2f7",
              "slots": { "cas-load": "↗", "cas-save": "↓" },
              "extensions": { ".rs": "rust.png" }
            }"##,
        )
        .unwrap();

        assert_eq!(discover_packs(&dir), vec!["neon-pack".to_string()]);

        let mut cfg = IconConfig {
            style: String::from("neon-pack"),
            color: None,
            overrides: std::collections::BTreeMap::new(),
        };
        cfg.overrides.insert(IconSlot::CasSave, String::from("💾"));

        let resolved = resolve_icons(&cfg, Some(&dir));
        assert_eq!(resolved.style, IconStyle::Minimal);
        assert_eq!(
            resolved.color,
            Some(Rgb {
                r: 0x7a,
                g: 0xa2,
                b: 0xf7
            })
        );
        assert!(matches!(
            resolved.slot(IconSlot::Folder),
            Some(CustomIconSpec::Image(_))
        ));
        assert_eq!(
            resolved.slot(IconSlot::CasLoad),
            Some(&CustomIconSpec::Glyph(String::from("↗")))
        );
        // Settings override wins over pack.json!
        assert_eq!(
            resolved.slot(IconSlot::CasSave),
            Some(&CustomIconSpec::Glyph(String::from("💾")))
        );
        assert!(matches!(
            resolved.for_row(IconKind::Document, "main.rs"),
            Some(CustomIconSpec::Image(_))
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
