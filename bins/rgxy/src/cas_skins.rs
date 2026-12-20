// SPDX-License-Identifier: Apache-2.0

//! Host I/O and native file dialogs for portable `.cas-theme` skin containers.
//!
//! A `.cas-theme` file is a self-contained ZIP archive (encoded/decoded by
//! [`rgy_launcher::cas_skin`]) containing `skin.json` plus any custom `.png`/`.ico`
//! icon assets under `assets/`.
//!
//! Default storage directory:
//! - Override: `RGY_CAS_SKINS_DIR`
//! - Windows: `%APPDATA%\rgy\cas-skins`
//! - Unix (Linux, macOS, FreeBSD, Haiku/Renku): `$XDG_CONFIG_HOME/rgy/cas-skins`
//!   or `~/.config/rgy/cas-skins`

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};

use rgy_launcher::cas_skin::{
    CAS_SKIN_EXT, CasSkinBundle, CasSkinManifest, CasSkinVisual, decode_cas_theme_zip,
    encode_cas_theme_zip_compressed, slugify_skin_name,
};
use rgy_launcher::icons::{
    CustomIconSpec, IconSlot, IconStyle, ResolvedIcons, decode_icon_image, looks_like_icon_path,
};
use rgy_launcher::settings::Settings;
use rgy_launcher::theme::Theme;

/// Maximum `.cas-theme` container size read from disk (6 MiB).
const MAX_CONTAINER_BYTES: usize = 6 * 1024 * 1024;
/// Maximum single asset size read when packing a skin (512 KiB).
const MAX_ASSET_BYTES: usize = 512 * 1024;

/// Summary entry for an installed `.cas-theme` file in [`skins_dir`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CasSkinEntry {
    /// Human-readable skin name from `skin.json` (or file stem fallback).
    pub name: String,
    /// Short summary (`preset · icon style · N assets` or manifest description).
    pub summary: String,
    /// Full path to the `.cas-theme` file on disk.
    pub path: PathBuf,
}

/// Directory storing installed/exported `.cas-theme` skin bundles.
pub fn skins_dir() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("RGY_CAS_SKINS_DIR")
        && !custom.trim().is_empty()
    {
        return Some(PathBuf::from(custom));
    }
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return Some(PathBuf::from(appdata).join("rgy").join("cas-skins"));
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.trim().is_empty()
    {
        return Some(PathBuf::from(xdg).join("rgy").join("cas-skins"));
    }
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok()
        .map(|h| {
            PathBuf::from(h)
                .join(".config")
                .join("rgy")
                .join("cas-skins")
        })
}

/// Resolve a user-typed name or path to a `.cas-theme` target path.
pub fn resolve_skin_target(raw: &str, for_export: bool) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(String::from("empty skin path"));
    }
    let p = PathBuf::from(trimmed);
    if p.is_absolute() || trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains(':') {
        if for_export && p.extension().is_none() {
            return Ok(p.with_extension(CAS_SKIN_EXT));
        }
        return Ok(p);
    }
    let dir = skins_dir().ok_or_else(|| String::from("no config directory found for cas-skins"))?;
    if p.extension().is_some() {
        Ok(dir.join(p))
    } else {
        Ok(dir.join(format!("{}.{CAS_SKIN_EXT}", slugify_skin_name(trimmed))))
    }
}

/// List valid `.cas-theme` skin files inside `dir`, sorted by name.
pub fn list_skins(dir: &Path) -> Vec<CasSkinEntry> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let is_skin = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case(CAS_SKIN_EXT));
        if !is_skin {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.len() > MAX_CONTAINER_BYTES as u64 {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if let Ok(bundle) = decode_cas_theme_zip(&bytes) {
            let summary = if !bundle.manifest.description.is_empty() {
                bundle.manifest.description.clone()
            } else {
                format!(
                    "{} · {} · {} assets",
                    bundle.manifest.syntax.name(),
                    bundle.manifest.icon_style,
                    bundle.assets.len()
                )
            };
            out.push(CasSkinEntry {
                name: bundle.manifest.name,
                summary,
                path,
            });
        }
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

/// Export the current CAS theme, syntax palette (+ overrides), and active icon style/assets
/// into a self-contained `.cas-theme` ZIP container at `dest`.
///
/// Returns `(written_path, embedded_asset_count)`.
pub fn export_skin(
    dest: &Path,
    skin_name: &str,
    settings: &Settings,
    resolved_cas_theme: Theme,
    icons_dir: Option<&Path>,
) -> Result<(PathBuf, usize), String> {
    let mut target = dest.to_path_buf();
    if target.extension().is_none() {
        target.set_extension(CAS_SKIN_EXT);
    }

    let mut manifest = CasSkinManifest {
        name: if skin_name.trim().is_empty() {
            target
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("cas-skin")
                .to_string()
        } else {
            skin_name.trim().to_string()
        },
        author: String::new(),
        description: String::new(),
        theme_template: settings.cas_palette.template.clone(),
        theme_colors: Some(resolved_cas_theme),
        syntax: settings.cas_syntax,
        syntax_overrides: settings.cas_syntax_overrides,
        icon_style: settings.icons.style.clone(),
        icon_color: settings.icons.color,
        tint_mono_png: true,
        font_family: None,
        font_size: None,
        border_radius: None,
        opacity: None,
        background_pattern: rgy_launcher::BackgroundPattern::None,
        icon_slots: BTreeMap::new(),
        icon_extensions: BTreeMap::new(),
    };

    let mut assets: BTreeMap<String, Vec<u8>> = BTreeMap::new();

    // 1. Collect drop-in and active pack image assets from `icons_dir` (if present).
    if let Some(root) = icons_dir {
        collect_dir_assets(root, &mut manifest, &mut assets);
        if IconStyle::named(&settings.icons.style).is_none()
            && !settings.icons.style.is_empty()
            && !settings.icons.style.contains('/')
            && !settings.icons.style.contains('\\')
            && !settings.icons.style.contains("..")
        {
            let pack_dir = root.join(&settings.icons.style);
            if pack_dir.is_dir() {
                // Read optional pack.json base style so recipient falls back cleanly.
                if let Ok(raw) = std::fs::read_to_string(pack_dir.join("pack.json"))
                    && let Ok(plain) = rgx_core::tanukijson::strip_jsonc(&raw)
                    && let Some(json) = rgy_proto::read_json(&plain)
                    && let Some(base) = json
                        .get("base")
                        .and_then(|v| v.as_str())
                        .and_then(IconStyle::named)
                {
                    manifest.icon_style = base.name().to_string();
                } else {
                    manifest.icon_style = IconStyle::System.name().to_string();
                }
                collect_dir_assets(&pack_dir, &mut manifest, &mut assets);
            }
        }
    }

    // 2. Collect explicit per-slot overrides from `settings.icons.overrides` (highest priority).
    for (&slot, raw) in &settings.icons.overrides {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if looks_like_icon_path(trimmed) {
            let p = PathBuf::from(trimmed);
            let full = if p.is_absolute() {
                p
            } else if let Some(dir) = icons_dir {
                dir.join(p)
            } else {
                p
            };
            if let Some((ext, bytes)) = read_valid_asset(&full) {
                let asset_key = format!("assets/{}.{ext}", slot.name());
                manifest.icon_slots.insert(slot, asset_key.clone());
                assets.insert(asset_key, bytes);
            }
        } else {
            manifest.icon_slots.insert(slot, trimmed.to_string());
        }
    }

    let asset_count = assets.len();
    let bundle = CasSkinBundle { manifest, assets };
    let zip_bytes = encode_cas_theme_zip_compressed(&bundle, true)?;

    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| format!("cannot create directory: {e}"))?;
    }
    let tmp = target.with_extension("cas-theme.tmp");
    std::fs::write(&tmp, &zip_bytes).map_err(|e| format!("write failed: {e}"))?;
    if std::fs::rename(&tmp, &target).is_err() {
        std::fs::write(&target, &zip_bytes).map_err(|e| format!("write failed: {e}"))?;
        let _ = std::fs::remove_file(&tmp);
    }
    Ok((target, asset_count))
}

fn collect_dir_assets(
    dir: &Path,
    manifest: &mut CasSkinManifest,
    assets: &mut BTreeMap<String, Vec<u8>>,
) {
    for &slot in IconSlot::ALL {
        for ext in ["png", "ico"] {
            let candidate = dir.join(format!("{}.{ext}", slot.name()));
            if let Some((e, bytes)) = read_valid_asset(&candidate) {
                let key = format!("assets/{}.{e}", slot.name());
                manifest.icon_slots.insert(slot, key.clone());
                assets.insert(key, bytes);
                break;
            }
        }
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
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
            && let Some((e, bytes)) = read_valid_asset(&path)
        {
            let key = format!("assets/ext-{target_ext}.{e}");
            manifest.icon_extensions.insert(target_ext, key.clone());
            assets.insert(key, bytes);
        }
    }
}

fn read_valid_asset(path: &Path) -> Option<(&'static str, Vec<u8>)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_ASSET_BYTES as u64 {
        return None;
    }
    let ext = match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => "png",
        Some("ico") => "ico",
        _ => return None,
    };
    let bytes = std::fs::read(path).ok()?;
    rgy_launcher::icons::decode_icon_image(&bytes, 48)?;
    Some((ext, bytes))
}

/// Decode a `.cas-theme` file purely in memory for live preview without writing to disk.
pub fn decode_skin_preview(src: &Path) -> Result<CasSkinBundle, String> {
    let meta = std::fs::metadata(src).map_err(|e| format!("cannot read skin: {e}"))?;
    if !meta.is_file() || meta.len() > MAX_CONTAINER_BYTES as u64 {
        return Err(String::from("skin file is missing or exceeds 6 MiB limit"));
    }
    let bytes = std::fs::read(src).map_err(|e| format!("read failed: {e}"))?;
    decode_cas_theme_zip(&bytes)
}

/// Build an in-memory [`ResolvedIcons`] directly from a [`CasSkinBundle`] (for live preview).
pub fn resolve_skin_icons(bundle: &CasSkinBundle) -> ResolvedIcons {
    let mut resolved = ResolvedIcons {
        style: IconStyle::named(&bundle.manifest.icon_style).unwrap_or(IconStyle::System),
        color: bundle.manifest.icon_color,
        tint_mono: bundle.manifest.tint_mono_png,
        slots: core::array::from_fn(|_| None),
        extensions: BTreeMap::new(),
    };
    for (&slot, val) in &bundle.manifest.icon_slots {
        if let Some(bytes) = bundle.assets.get(val) {
            if let Some(img) = decode_icon_image(bytes, 48) {
                resolved.slots[slot.index()] = Some(CustomIconSpec::Image(img));
            }
        } else if !looks_like_icon_path(val) && !val.trim().is_empty() {
            let g: String = val.trim().chars().take(8).collect();
            resolved.slots[slot.index()] = Some(CustomIconSpec::Glyph(g));
        }
    }
    for (ext, val) in &bundle.manifest.icon_extensions {
        if let Some(bytes) = bundle.assets.get(val) {
            if let Some(img) = decode_icon_image(bytes, 48) {
                resolved
                    .extensions
                    .insert(ext.clone(), CustomIconSpec::Image(img));
            }
        } else if !looks_like_icon_path(val) && !val.trim().is_empty() {
            let g: String = val.trim().chars().take(8).collect();
            resolved
                .extensions
                .insert(ext.clone(), CustomIconSpec::Glyph(g));
        }
    }
    resolved
}

/// Apply an already-decoded [`CasSkinBundle`] (used for built-in starter skins and file imports).
pub fn apply_skin_bundle(
    bundle: &CasSkinBundle,
    raw_zip: Option<&[u8]>,
    src_path: Option<&Path>,
    settings: &mut Settings,
    themes_dir: Option<&Path>,
    icons_dir: Option<&Path>,
    skins_dir: Option<&Path>,
) -> Result<(CasSkinManifest, CasSkinVisual, usize), String> {
    let slug = slugify_skin_name(&bundle.manifest.name);
    let asset_count = bundle.assets.len();

    // Backup helper before overwriting an existing installed file.
    let backup = |p: &Path| {
        if p.is_file() {
            let bak = p.with_extension(format!(
                "{}.bak",
                p.extension().and_then(|e| e.to_str()).unwrap_or("old")
            ));
            let _ = std::fs::copy(p, bak);
        }
    };

    // 1. Copy the `.cas-theme` into `cas-skins/` if imported from an external path.
    if let (Some(sdir), Some(bytes)) = (skins_dir, raw_zip) {
        let dest = sdir.join(format!("{slug}.{CAS_SKIN_EXT}"));
        if src_path != Some(dest.as_path()) {
            let _ = std::fs::create_dir_all(sdir);
            backup(&dest);
            let _ = std::fs::write(&dest, bytes);
        }
    }

    // 2. Apply CAS theme (if custom colors differ from a built-in template, install into `themes/`).
    settings.cas_palette.overrides.clear();
    let matches_builtin = Theme::named(&bundle.manifest.theme_template)
        .is_some_and(|t| bundle.manifest.theme_colors.is_none_or(|c| c == t));
    if matches_builtin
        || (Theme::is_inherit(&bundle.manifest.theme_template)
            && bundle.manifest.theme_colors.is_none())
    {
        settings.cas_palette.template = bundle.manifest.theme_template.clone();
    } else if let Some(colors) = bundle.manifest.theme_colors {
        let theme_name = format!("cas-skin-{slug}");
        if let Some(tdir) = themes_dir {
            let _ = std::fs::create_dir_all(tdir);
            let theme_path = tdir.join(format!("{theme_name}.json"));
            backup(&theme_path);
            let theme_json = format!(
                "{{\n  \"background\": \"{}\",\n  \"text\": \"{}\",\n  \"dim\": \"{}\",\n  \"accent\": \"{}\",\n  \"matched\": \"{}\",\n  \"good\": \"{}\",\n  \"selected\": \"{}\",\n  \"border\": \"{}\"\n}}\n",
                colors.background.hex(),
                colors.text.hex(),
                colors.dim.hex(),
                colors.accent.hex(),
                colors.matched.hex(),
                colors.good.hex(),
                colors.selected.hex(),
                colors.border.hex(),
            );
            std::fs::write(&theme_path, theme_json)
                .map_err(|e| format!("failed to install skin theme: {e}"))?;
            settings.cas_palette.template = theme_name;
        } else {
            settings.cas_palette.template = bundle.manifest.theme_template.clone();
            settings.cas_palette.overrides = vec![
                ("background", colors.background),
                ("text", colors.text),
                ("dim", colors.dim),
                ("accent", colors.accent),
                ("matched", colors.matched),
                ("good", colors.good),
                ("selected", colors.selected),
                ("border", colors.border),
            ];
        }
    } else {
        settings.cas_palette.template = bundle.manifest.theme_template.clone();
    }

    // 3. Apply CAS syntax preset + per-token overrides.
    settings.cas_syntax = bundle.manifest.syntax;
    settings.cas_syntax_overrides = bundle.manifest.syntax_overrides;

    // 4. Unpack embedded icon assets into `icons/cas-skin-<slug>/` and apply style/color/slots.
    settings.icons.color = bundle.manifest.icon_color;
    settings.icons.overrides.clear();

    let needs_pack = !bundle.assets.is_empty() || !bundle.manifest.icon_extensions.is_empty();
    if needs_pack && let Some(idir) = icons_dir {
        let pack_name = format!("cas-skin-{slug}");
        let pack_dir = idir.join(&pack_name);
        std::fs::create_dir_all(&pack_dir)
            .map_err(|e| format!("failed to create skin icon pack dir: {e}"))?;

        for (rel, data) in &bundle.assets {
            let file_name = rel.strip_prefix("assets/").unwrap_or(rel);
            if file_name.is_empty() || file_name.contains('/') || file_name.contains('\\') {
                continue;
            }
            std::fs::write(pack_dir.join(file_name), data)
                .map_err(|e| format!("failed to unpack icon asset '{file_name}': {e}"))?;
        }

        let mut pack_json = String::from("{\n");
        let base_style = IconStyle::named(&bundle.manifest.icon_style)
            .map(|s| s.name())
            .unwrap_or("system");
        pack_json.push_str(&format!("  \"base\": \"{base_style}\""));
        if let Some(c) = bundle.manifest.icon_color {
            pack_json.push_str(&format!(",\n  \"color\": \"{}\"", c.hex()));
        }
        if !bundle.manifest.tint_mono_png {
            pack_json.push_str(",\n  \"tint_mono_png\": false");
        }
        if !bundle.manifest.icon_slots.is_empty() {
            pack_json.push_str(",\n  \"slots\": {\n");
            let items: Vec<String> = bundle
                .manifest
                .icon_slots
                .iter()
                .map(|(slot, val)| {
                    let mapped = val.strip_prefix("assets/").unwrap_or(val);
                    format!("    \"{}\": \"{}\"", slot.name(), escape_json(mapped))
                })
                .collect();
            pack_json.push_str(&items.join(",\n"));
            pack_json.push_str("\n  }");
        }
        if !bundle.manifest.icon_extensions.is_empty() {
            pack_json.push_str(",\n  \"extensions\": {\n");
            let items: Vec<String> = bundle
                .manifest
                .icon_extensions
                .iter()
                .map(|(ext, val)| {
                    let mapped = val.strip_prefix("assets/").unwrap_or(val);
                    format!("    \"{}\": \"{}\"", escape_json(ext), escape_json(mapped))
                })
                .collect();
            pack_json.push_str(&items.join(",\n"));
            pack_json.push_str("\n  }");
        }
        pack_json.push_str("\n}\n");
        let pj_path = pack_dir.join("pack.json");
        backup(&pj_path);
        std::fs::write(&pj_path, pack_json)
            .map_err(|e| format!("failed to write pack.json: {e}"))?;

        settings.icons.style = pack_name;
    } else {
        settings.icons.style = bundle.manifest.icon_style.clone();
        for (&slot, val) in &bundle.manifest.icon_slots {
            if !looks_like_icon_path(val) {
                settings.icons.overrides.insert(slot, val.clone());
            }
        }
    }

    let visual = bundle.manifest.visual();
    Ok((bundle.manifest.clone(), visual, asset_count))
}

const ACTIVE_VISUAL_FILE: &str = ".active-visual.json";

/// Persist or clear the active skin's visual properties beside `cas-skins/`.
pub fn save_active_visual(skins_dir: Option<&Path>, visual: Option<&CasSkinVisual>) {
    let Some(dir) = skins_dir else {
        return;
    };
    let path = dir.join(ACTIVE_VISUAL_FILE);
    match visual {
        Some(v) => {
            let _ = std::fs::create_dir_all(dir);
            let body = rgy_launcher::cas_skin::render_visual_json(v);
            let _ = crate::settings_store::write_atomic(&path, &body);
        }
        None => {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Reload the active skin's persisted visual properties across restarts.
pub fn load_active_visual(skins_dir: Option<&Path>) -> Option<CasSkinVisual> {
    let path = skins_dir?.join(ACTIVE_VISUAL_FILE);
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > 16 * 1024 {
        return None;
    }
    let text = std::fs::read_to_string(&path).ok()?;
    rgy_launcher::cas_skin::parse_visual_json(&text)
}

/// Remove an installed `.cas-theme` skin archive and its unpacked `cas-skin-<slug>` theme/icon pack.
pub fn remove_skin(
    name_or_slug: &str,
    themes_dir: Option<&Path>,
    icons_dir: Option<&Path>,
    skins_dir: Option<&Path>,
) -> Result<String, String> {
    let slug = slugify_skin_name(name_or_slug);
    let mut removed = false;
    if let Some(sdir) = skins_dir {
        let p = sdir.join(format!("{slug}.{CAS_SKIN_EXT}"));
        if p.is_file() {
            std::fs::remove_file(&p).map_err(|e| format!("failed to remove skin file: {e}"))?;
            removed = true;
        }
    }
    if let Some(tdir) = themes_dir {
        let p = tdir.join(format!("cas-skin-{slug}.json"));
        if p.is_file() {
            let _ = std::fs::remove_file(&p);
            removed = true;
        }
    }
    if let Some(idir) = icons_dir {
        let d = idir.join(format!("cas-skin-{slug}"));
        if d.is_dir() {
            let _ = std::fs::remove_dir_all(&d);
            removed = true;
        }
    }
    if removed {
        Ok(slug)
    } else {
        Err(format!("skin '{slug}' not found"))
    }
}

/// Import a `.cas-theme` container, unpack its custom theme & icon assets into the user's
/// config directories, and apply all skin settings onto `settings`.
///
/// Returns `(manifest, embedded_asset_count)`.
#[cfg(test)]
pub fn import_skin(
    src: &Path,
    settings: &mut Settings,
    themes_dir: Option<&Path>,
    icons_dir: Option<&Path>,
    skins_dir: Option<&Path>,
) -> Result<(CasSkinManifest, usize), String> {
    let meta = std::fs::metadata(src).map_err(|e| format!("cannot read skin: {e}"))?;
    if !meta.is_file() || meta.len() > MAX_CONTAINER_BYTES as u64 {
        return Err(String::from("skin file is missing or exceeds 6 MiB limit"));
    }
    let bytes = std::fs::read(src).map_err(|e| format!("read failed: {e}"))?;
    let bundle = decode_cas_theme_zip(&bytes)?;
    let (manifest, _visual, count) = apply_skin_bundle(
        &bundle,
        Some(&bytes),
        Some(src),
        settings,
        themes_dir,
        icons_dir,
        skins_dir,
    )?;
    Ok((manifest, count))
}

fn escape_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Open a native Save File dialog filtered to `*.cas-theme`.
pub fn pick_export_path(
    hwnd: *mut c_void,
    initial_dir: Option<&Path>,
    default_name: Option<&str>,
    title: &str,
) -> Option<PathBuf> {
    native::pick_dialog(hwnd, initial_dir, default_name, title, true)
}

/// Open a native Open File dialog filtered to `*.cas-theme`.
pub fn pick_import_path(
    hwnd: *mut c_void,
    initial_dir: Option<&Path>,
    title: &str,
) -> Option<PathBuf> {
    native::pick_dialog(hwnd, initial_dir, None, title, false)
}

#[cfg(windows)]
mod native {
    use std::ffi::c_void;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};

    const OFN_OVERWRITEPROMPT: u32 = 0x0000_0002;
    const OFN_NOCHANGEDIR: u32 = 0x0000_0008;
    const OFN_PATHMUSTEXIST: u32 = 0x0000_0800;
    const OFN_FILEMUSTEXIST: u32 = 0x0000_1000;
    const OFN_EXPLORER: u32 = 0x0008_0000;

    #[repr(C)]
    struct OpenFileNameW {
        l_struct_size: u32,
        hwnd_owner: *mut c_void,
        h_instance: *mut c_void,
        lpstr_filter: *const u16,
        lpstr_custom_filter: *mut u16,
        n_max_cust_filter: u32,
        n_filter_index: u32,
        lpstr_file: *mut u16,
        n_max_file: u32,
        lpstr_file_title: *mut u16,
        n_max_file_title: u32,
        lpstr_initial_dir: *const u16,
        lpstr_title: *const u16,
        flags: u32,
        n_file_offset: u16,
        n_file_extension: u16,
        lpstr_def_ext: *const u16,
        l_cust_data: isize,
        lpfn_hook: *const c_void,
        lp_template_name: *const u16,
        pv_reserved: *mut c_void,
        dw_reserved: u32,
        flags_ex: u32,
    }

    #[link(name = "comdlg32")]
    unsafe extern "system" {
        fn GetOpenFileNameW(lpofn: *mut OpenFileNameW) -> i32;
        fn GetSaveFileNameW(lpofn: *mut OpenFileNameW) -> i32;
    }

    fn to_wide_z(s: &str) -> Vec<u16> {
        let mut v: Vec<u16> = s.encode_utf16().collect();
        v.push(0);
        v
    }

    fn path_to_wide_z(p: &Path) -> Vec<u16> {
        let mut v: Vec<u16> = p.as_os_str().encode_wide().collect();
        v.push(0);
        v
    }

    pub fn pick_dialog(
        hwnd: *mut c_void,
        initial_dir: Option<&Path>,
        default_name: Option<&str>,
        title: &str,
        is_save: bool,
    ) -> Option<PathBuf> {
        if let Some(dir) = initial_dir {
            let _ = std::fs::create_dir_all(dir);
        }
        let filter: Vec<u16> = "CAS Skin (*.cas-theme)\0*.cas-theme\0All Files (*.*)\0*.*\0\0"
            .encode_utf16()
            .collect();
        let def_ext = to_wide_z("cas-theme");
        let title_w = to_wide_z(title);
        let init_dir_w = initial_dir.map(path_to_wide_z);

        let mut file_buf = vec![0u16; 4096];
        if let Some(name) = default_name {
            for (dst, src) in file_buf.iter_mut().zip(name.encode_utf16()) {
                *dst = src;
            }
        }

        let mut ofn = OpenFileNameW {
            l_struct_size: core::mem::size_of::<OpenFileNameW>() as u32,
            hwnd_owner: hwnd,
            h_instance: core::ptr::null_mut(),
            lpstr_filter: filter.as_ptr(),
            lpstr_custom_filter: core::ptr::null_mut(),
            n_max_cust_filter: 0,
            n_filter_index: 1,
            lpstr_file: file_buf.as_mut_ptr(),
            n_max_file: file_buf.len() as u32,
            lpstr_file_title: core::ptr::null_mut(),
            n_max_file_title: 0,
            lpstr_initial_dir: init_dir_w
                .as_ref()
                .map_or(core::ptr::null(), |v| v.as_ptr()),
            lpstr_title: title_w.as_ptr(),
            flags: if is_save {
                OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | OFN_OVERWRITEPROMPT
            } else {
                OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | OFN_FILEMUSTEXIST
            },
            n_file_offset: 0,
            n_file_extension: 0,
            lpstr_def_ext: def_ext.as_ptr(),
            l_cust_data: 0,
            lpfn_hook: core::ptr::null(),
            lp_template_name: core::ptr::null(),
            pv_reserved: core::ptr::null_mut(),
            dw_reserved: 0,
            flags_ex: 0,
        };

        // SAFETY: `ofn` points to valid NUL-terminated UTF-16 buffers that outlive the call.
        let ok = unsafe {
            if is_save {
                GetSaveFileNameW(&mut ofn)
            } else {
                GetOpenFileNameW(&mut ofn)
            }
        };
        if ok == 0 {
            return None;
        }
        let len = file_buf.iter().position(|&c| c == 0).unwrap_or(0);
        if len == 0 {
            return None;
        }
        Some(PathBuf::from(std::ffi::OsString::from_wide(
            &file_buf[..len],
        )))
    }
}

#[cfg(not(windows))]
mod native {
    use std::ffi::c_void;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    pub fn pick_dialog(
        _hwnd: *mut c_void,
        initial_dir: Option<&Path>,
        default_name: Option<&str>,
        title: &str,
        is_save: bool,
    ) -> Option<PathBuf> {
        if let Some(dir) = initial_dir {
            let _ = std::fs::create_dir_all(dir);
        }
        let start = match (initial_dir, default_name) {
            (Some(dir), Some(name)) => Some(dir.join(name)),
            (Some(dir), None) => Some(dir.to_path_buf()),
            (None, Some(name)) => Some(PathBuf::from(name)),
            (None, None) => None,
        };

        let mut zenity = Command::new("zenity");
        zenity
            .arg("--file-selection")
            .arg(format!("--title={title}"))
            .arg("--file-filter=CAS Skin (*.cas-theme) | *.cas-theme")
            .arg("--file-filter=All files | *");
        if is_save {
            zenity.arg("--save").arg("--confirm-overwrite");
        }
        if let Some(s) = &start {
            zenity.arg(format!("--filename={}", s.display()));
        }
        match zenity.output() {
            Ok(out) => {
                if !out.status.success() {
                    return None;
                }
                let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
                return (!text.is_empty()).then(|| PathBuf::from(text));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }

        let mut kdialog = Command::new("kdialog");
        kdialog.arg("--title").arg(title);
        if is_save {
            kdialog.arg("--getsavefilename");
        } else {
            kdialog.arg("--getopenfilename");
        }
        kdialog.arg(
            start
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| String::from(".")),
        );
        kdialog.arg("*.cas-theme|CAS Skin");
        if let Ok(out) = kdialog.output()
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !text.is_empty() {
                return Some(PathBuf::from(text));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgy_launcher::theme::{CasSyntax, Rgb};

    fn make_1x1_png() -> Vec<u8> {
        fn crc32(bytes: &[u8]) -> u32 {
            let mut c = 0xffff_ffffu32;
            for &b in bytes {
                c ^= b as u32;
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
        let raw = [0u8, 0xff, 0x88, 0x00, 0xff];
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
    fn export_and_import_cas_theme_roundtrips_assets_and_settings() {
        let base = std::env::temp_dir().join(format!("rgy-cas-skins-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let src_icons = base.join("src-icons");
        let dst_themes = base.join("dst-themes");
        let dst_icons = base.join("dst-icons");
        let dst_skins = base.join("dst-skins");
        std::fs::create_dir_all(&src_icons).unwrap();
        std::fs::write(src_icons.join("cas-load.png"), make_1x1_png()).unwrap();
        std::fs::write(src_icons.join("ext-rs.png"), make_1x1_png()).unwrap();

        let mut src_settings = Settings::default();
        src_settings.cas_palette.template = String::from("opal");
        src_settings.cas_syntax = CasSyntax::TokyoNight;
        src_settings.cas_syntax_overrides.number = Some(Rgb {
            r: 0xff,
            g: 0xaa,
            b: 0x22,
        });
        src_settings.icons.style = String::from("minimal");
        src_settings.icons.color = Some(Rgb {
            r: 0x7a,
            g: 0xa2,
            b: 0xf7,
        });
        src_settings
            .icons
            .overrides
            .insert(IconSlot::CasSave, String::from("↓"));

        let out_file = base.join("my-neon.cas-theme");
        let (written, count) = export_skin(
            &out_file,
            "My Neon",
            &src_settings,
            Theme::OPAL,
            Some(&src_icons),
        )
        .expect("export .cas-theme");
        assert_eq!(written, out_file);
        assert_eq!(count, 2);

        let mut dst_settings = Settings::default();
        let (manifest, imported_count) = import_skin(
            &out_file,
            &mut dst_settings,
            Some(&dst_themes),
            Some(&dst_icons),
            Some(&dst_skins),
        )
        .expect("import .cas-theme");
        assert_eq!(manifest.name, "My Neon");
        assert_eq!(imported_count, 2);
        assert_eq!(dst_settings.cas_palette.template, "opal");
        assert_eq!(dst_settings.cas_syntax, CasSyntax::TokyoNight);
        assert_eq!(
            dst_settings.cas_syntax_overrides.number,
            src_settings.cas_syntax_overrides.number
        );
        assert_eq!(dst_settings.icons.style, "cas-skin-my-neon");
        assert!(dst_icons.join("cas-skin-my-neon/cas-load.png").is_file());
        assert!(dst_icons.join("cas-skin-my-neon/ext-rs.png").is_file());
        assert!(dst_icons.join("cas-skin-my-neon/pack.json").is_file());
        assert!(dst_skins.join("my-neon.cas-theme").is_file());

        // Verify `custom_icons::resolve_icons` loads the unpacked skin pack seamlessly!
        let resolved = crate::custom_icons::resolve_icons(&dst_settings.icons, Some(&dst_icons));
        assert_eq!(resolved.style, IconStyle::Minimal);
        assert!(matches!(
            resolved.slot(IconSlot::CasLoad),
            Some(rgy_launcher::CustomIconSpec::Image(_))
        ));
        assert_eq!(
            resolved.slot(IconSlot::CasSave),
            Some(&rgy_launcher::CustomIconSpec::Glyph(String::from("↓")))
        );

        let listed = list_skins(&dst_skins);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "My Neon");

        let _ = std::fs::remove_dir_all(&base);
    }
}
