// SPDX-License-Identifier: Apache-2.0

//! Portable `.cas-theme` skin container format (`no_std` + `alloc`, zero external crates).
//!
//! A `.cas-theme` file is a standard ZIP archive containing:
//! - `skin.json`: UTF-8 JSON manifest (`"format": "rgy-cas-theme-v1"`) carrying the
//!   skin metadata (`name`, `author`, `description`), CAS 8-role WCAG-AA theme colors,
//!   CAS syntax palette (`preset` + optional per-token RGB overrides), and icon style /
//!   tint / per-slot & per-extension mappings.
//! - `assets/<name>.png` or `assets/<name>.ico`: optional embedded custom icon bitmaps
//!   validated through [`crate::icons::decode_icon_image`].
//!
//! Reading supports both uncompressed (`STORE`, method 0) and standard `DEFLATE`
//! (method 8, using [`crate::icons::inflate_raw`]) entries so skin authors can build
//! or tweak `.cas-theme` containers with any standard ZIP tool or with RGXY's own
//! `/cas-skin-export` command (which writes clean `STORE` ZIP archives).
//!
//! Security limits enforced on every decode:
//! - At most `64` entries per container
//! - At most `512 KiB` per asset (`128 KiB` for `skin.json`)
//! - At most `4 MiB` total unpacked size across all entries
//! - Strict safe relative entry names (no `..`, leading `/`, `\`, NUL, or control chars)
//! - CRC-32 verification on every entry

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::icons::{IconSlot, IconStyle, decode_icon_image};
use crate::theme::{CasSyntax, CasSyntaxOverrides, Rgb, Theme};

/// Canonical format version tag inside `skin.json`.
pub const CAS_SKIN_FORMAT: &str = "rgy-cas-theme-v1";
/// File extension for portable CAS skin containers.
pub const CAS_SKIN_EXT: &str = "cas-theme";

const MAX_ENTRIES: usize = 64;
const MAX_MANIFEST_BYTES: usize = 128 * 1024;
const MAX_ASSET_BYTES: usize = 512 * 1024;
const MAX_TOTAL_UNPACKED: usize = 4 * 1024 * 1024;
pub const MAX_CONTAINER_BYTES: usize = 6 * 1024 * 1024;

/// Subtle background paper pattern drawn inside the CAS sheet area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackgroundPattern {
    #[default]
    None,
    Grid,
    Dots,
    Ruled,
}

impl BackgroundPattern {
    pub const ALL: &'static [BackgroundPattern] = &[
        BackgroundPattern::None,
        BackgroundPattern::Grid,
        BackgroundPattern::Dots,
        BackgroundPattern::Ruled,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            BackgroundPattern::None => "none",
            BackgroundPattern::Grid => "grid",
            BackgroundPattern::Dots => "dots",
            BackgroundPattern::Ruled => "ruled",
        }
    }

    pub fn named(raw: &str) -> Option<BackgroundPattern> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" | "plain" | "solid" | "off" => Some(BackgroundPattern::None),
            "grid" | "graph" => Some(BackgroundPattern::Grid),
            "dots" | "dot" | "dotted" => Some(BackgroundPattern::Dots),
            "ruled" | "lines" | "notebook" => Some(BackgroundPattern::Ruled),
            _ => None,
        }
    }
}

/// Optional visual styling extracted from a `.cas-theme` skin for rendering inside CAS.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CasSkinVisual {
    pub border_radius: Option<u8>,
    pub opacity: Option<u8>,
    pub background_pattern: BackgroundPattern,
    pub font_family: Option<String>,
    pub font_size: Option<u8>,
}

/// Serialize a [`CasSkinVisual`] to compact JSON for persistence across restarts.
pub fn render_visual_json(visual: &CasSkinVisual) -> String {
    let mut fields = Vec::new();
    if let Some(r) = visual.border_radius {
        fields.push(format!("  \"border_radius\": {r}"));
    }
    if let Some(op) = visual.opacity {
        fields.push(format!("  \"opacity\": {op}"));
    }
    if visual.background_pattern != BackgroundPattern::None {
        fields.push(format!(
            "  \"background_pattern\": {}",
            json_str(visual.background_pattern.name())
        ));
    }
    if let Some(ref fam) = visual.font_family
        && !fam.trim().is_empty()
    {
        fields.push(format!("  \"font_family\": {}", json_str(fam.trim())));
    }
    if let Some(sz) = visual.font_size {
        fields.push(format!("  \"font_size\": {sz}"));
    }
    if fields.is_empty() {
        String::from("{}\n")
    } else {
        format!("{{\n{}\n}}\n", fields.join(",\n"))
    }
}

/// Parse a persisted [`CasSkinVisual`] JSON sidecar.
pub fn parse_visual_json(input: &str) -> Option<CasSkinVisual> {
    let val = parse_json(input.strip_prefix('\u{feff}').unwrap_or(input)).ok()?;
    let root = val.as_obj()?;
    let border_radius = root
        .get("border_radius")
        .and_then(JsonVal::as_i64)
        .map(|n| n.clamp(0, 24) as u8);
    let opacity = root
        .get("opacity")
        .and_then(JsonVal::as_i64)
        .map(|n| n.clamp(120, 255) as u8);
    let background_pattern = root
        .get("background_pattern")
        .and_then(JsonVal::as_str)
        .and_then(BackgroundPattern::named)
        .unwrap_or(BackgroundPattern::None);
    let font_family = root
        .get("font_family")
        .and_then(JsonVal::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(64).collect());
    let font_size = root
        .get("font_size")
        .and_then(JsonVal::as_i64)
        .map(|n| n.clamp(8, 36) as u8);
    Some(CasSkinVisual {
        border_radius,
        opacity,
        background_pattern,
        font_family,
        font_size,
    })
}

/// Parsed contents of `skin.json` inside a `.cas-theme` container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CasSkinManifest {
    /// Human-readable skin title (e.g. `"Opal Neon"`).
    pub name: String,
    /// Optional author attribution.
    pub author: String,
    /// Optional short description.
    pub description: String,
    /// Base theme template name (`"opal"`, `"tokyo-night"`, `"inherit"`, or custom name).
    pub theme_template: String,
    /// Optional explicit 8-role WCAG-AA colour palette bundled in the skin.
    pub theme_colors: Option<Theme>,
    /// Base code-editor syntax preset (`cas.syntax`).
    pub syntax: CasSyntax,
    /// Optional per-token syntax colour overrides (`cas.syntax.*`).
    pub syntax_overrides: CasSyntaxOverrides,
    /// Icon style name (`"system"`, `"minimal"`, `"classic"`, `"rounded"`, `"mono"`, `"text"`, `"hidden"`).
    pub icon_style: String,
    /// Optional icon tint colour (`icons.color`).
    pub icon_color: Option<Rgb>,
    /// Whether monochrome PNG/ICO icon assets should be tinted with `icon_color`.
    pub tint_mono_png: bool,
    /// Optional preferred font family name for the CAS sheet.
    pub font_family: Option<String>,
    /// Optional preferred font size (`8..=36` pt).
    pub font_size: Option<u8>,
    /// Optional corner radius override (`0..=24` px).
    pub border_radius: Option<u8>,
    /// Optional pane opacity override (`80..=255`).
    pub opacity: Option<u8>,
    /// Subtle background pattern (`none`, `grid`, `dots`, `ruled`).
    pub background_pattern: BackgroundPattern,
    /// Per-slot icon mappings (`"assets/cas-load.png"` or short custom glyph like `"↗"`).
    pub icon_slots: BTreeMap<IconSlot, String>,
    /// Per-extension icon mappings (key without leading dot, e.g. `"rs"` -> `"assets/ext-rs.png"`).
    pub icon_extensions: BTreeMap<String, String>,
}

impl Default for CasSkinManifest {
    fn default() -> Self {
        Self {
            name: String::from("CAS Skin"),
            author: String::new(),
            description: String::new(),
            theme_template: String::from(Theme::INHERIT),
            theme_colors: None,
            syntax: CasSyntax::default(),
            syntax_overrides: CasSyntaxOverrides::default(),
            icon_style: String::from(IconStyle::System.name()),
            icon_color: None,
            tint_mono_png: true,
            font_family: None,
            font_size: None,
            border_radius: None,
            opacity: None,
            background_pattern: BackgroundPattern::None,
            icon_slots: BTreeMap::new(),
            icon_extensions: BTreeMap::new(),
        }
    }
}

impl CasSkinManifest {
    /// Extract rendering hints for [`crate::calc::CalcPaneView`].
    pub fn visual(&self) -> CasSkinVisual {
        CasSkinVisual {
            border_radius: self.border_radius,
            opacity: self.opacity,
            background_pattern: self.background_pattern,
            font_family: self.font_family.clone(),
            font_size: self.font_size,
        }
    }
}

/// Whether `path` ends with `.cas-theme` (ASCII case-insensitive).
pub fn has_cas_theme_ext(path: &str) -> bool {
    let trimmed = path.trim().trim_matches('"');
    let name = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty() && ext.eq_ignore_ascii_case(CAS_SKIN_EXT)
}

/// Whether `path` ends with `.cas` (ASCII case-insensitive).
pub fn has_cas_draft_ext(path: &str) -> bool {
    let trimmed = path.trim().trim_matches('"');
    let name = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty() && ext.eq_ignore_ascii_case("cas")
}

/// Three ready-to-use built-in starter skins that can be previewed, applied, or exported.
pub fn builtin_skins() -> Vec<CasSkinBundle> {
    let opal_classic = CasSkinBundle {
        manifest: CasSkinManifest {
            name: String::from("Opal Classic"),
            author: String::from("rgy"),
            description: String::from("Dark slate OpalCalc-inspired skin with One Dark syntax"),
            theme_template: String::from("opal"),
            theme_colors: Some(Theme::OPAL),
            syntax: CasSyntax::OneDark,
            icon_style: String::from(IconStyle::Classic.name()),
            background_pattern: BackgroundPattern::None,
            ..CasSkinManifest::default()
        },
        assets: BTreeMap::new(),
    };
    let notebook_ink = CasSkinBundle {
        manifest: CasSkinManifest {
            name: String::from("Notebook Ink"),
            author: String::from("rgy"),
            description: String::from("Warm ruled paper notebook with Catppuccin Latte syntax"),
            theme_template: String::from("notebook"),
            theme_colors: Some(Theme::NOTEBOOK),
            syntax: CasSyntax::Catppuccin,
            icon_style: String::from(IconStyle::Minimal.name()),
            tint_mono_png: true,
            background_pattern: BackgroundPattern::Ruled,
            border_radius: Some(8),
            ..CasSkinManifest::default()
        },
        assets: BTreeMap::new(),
    };
    let tokyo_neon = CasSkinBundle {
        manifest: CasSkinManifest {
            name: String::from("Tokyo Neon"),
            author: String::from("rgy"),
            description: String::from(
                "Graph-paper Tokyo Night skin with vivid syntax & rounded icons",
            ),
            theme_template: String::from("tokyo-night"),
            theme_colors: Theme::named("tokyo-night"),
            syntax: CasSyntax::TokyoNight,
            syntax_overrides: CasSyntaxOverrides {
                number: Some(Rgb {
                    r: 0xff,
                    g: 0x9e,
                    b: 0x64,
                }),
                command: Some(Rgb {
                    r: 0x7d,
                    g: 0xcf,
                    b: 0xff,
                }),
                ..CasSyntaxOverrides::default()
            },
            icon_style: String::from(IconStyle::Rounded.name()),
            icon_color: Some(Rgb {
                r: 0x7a,
                g: 0xa2,
                b: 0xf7,
            }),
            background_pattern: BackgroundPattern::Grid,
            border_radius: Some(12),
            ..CasSkinManifest::default()
        },
        assets: BTreeMap::new(),
    };
    alloc::vec![opal_classic, notebook_ink, tokyo_neon]
}

/// Complete decoded or ready-to-export `.cas-theme` skin bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CasSkinBundle {
    /// Manifest metadata and configuration.
    pub manifest: CasSkinManifest,
    /// Embedded binary assets keyed by safe relative path (e.g. `"assets/cas-load.png"`).
    pub assets: BTreeMap<String, Vec<u8>>,
}

/// Convert a skin name into a filesystem-safe lowercase ASCII slug (`a-z0-9-`).
pub fn slugify_skin_name(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        String::from("custom-skin")
    } else {
        out
    }
}

/// Validate a ZIP entry path against traversal, absolute prefixes, backslashes, and control chars.
pub fn is_safe_entry_path(path: &str) -> bool {
    if path.is_empty()
        || path.len() > 160
        || path.starts_with('/')
        || path.ends_with('/')
        || path.contains('\\')
        || path.contains('\0')
        || path.chars().any(|c| c.is_control())
    {
        return false;
    }
    for seg in path.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return false;
        }
    }
    true
}

/// Serialize [`CasSkinManifest`] into pretty UTF-8 JSON for `skin.json`.
pub fn render_manifest_json(m: &CasSkinManifest) -> String {
    let mut out = String::from("{\n");
    out.push_str(&format!("  \"format\": \"{}\",\n", CAS_SKIN_FORMAT));
    out.push_str(&format!("  \"name\": {},\n", json_str(&m.name)));
    if !m.author.is_empty() {
        out.push_str(&format!("  \"author\": {},\n", json_str(&m.author)));
    }
    if !m.description.is_empty() {
        out.push_str(&format!(
            "  \"description\": {},\n",
            json_str(&m.description)
        ));
    }

    // Theme block
    out.push_str("  \"theme\": {\n");
    out.push_str(&format!(
        "    \"template\": {}",
        json_str(&m.theme_template)
    ));
    if let Some(t) = m.theme_colors {
        out.push_str(",\n    \"colors\": {\n");
        out.push_str(&format!(
            "      \"background\": \"{}\",\n",
            t.background.hex()
        ));
        out.push_str(&format!("      \"text\": \"{}\",\n", t.text.hex()));
        out.push_str(&format!("      \"dim\": \"{}\",\n", t.dim.hex()));
        out.push_str(&format!("      \"accent\": \"{}\",\n", t.accent.hex()));
        out.push_str(&format!("      \"matched\": \"{}\",\n", t.matched.hex()));
        out.push_str(&format!("      \"good\": \"{}\",\n", t.good.hex()));
        out.push_str(&format!("      \"selected\": \"{}\",\n", t.selected.hex()));
        out.push_str(&format!("      \"border\": \"{}\"\n", t.border.hex()));
        out.push_str("    }\n");
    } else {
        out.push('\n');
    }
    out.push_str("  },\n");

    // Syntax block
    out.push_str("  \"syntax\": {\n");
    out.push_str(&format!("    \"preset\": {}", json_str(m.syntax.name())));
    if !m.syntax_overrides.is_empty() {
        let mut pairs = Vec::new();
        for &role in CasSyntaxOverrides::ROLES {
            if let Some(c) = m.syntax_overrides.get_role(role) {
                pairs.push(format!("      \"{}\": \"{}\"", role, c.hex()));
            }
        }
        out.push_str(",\n    \"overrides\": {\n");
        out.push_str(&pairs.join(",\n"));
        out.push_str("\n    }\n");
    } else {
        out.push('\n');
    }
    out.push_str("  },\n");

    // Icons block
    out.push_str("  \"icons\": {\n");
    out.push_str(&format!("    \"style\": {}", json_str(&m.icon_style)));
    if let Some(c) = m.icon_color {
        out.push_str(&format!(",\n    \"color\": \"{}\"", c.hex()));
    }
    if !m.tint_mono_png {
        out.push_str(",\n    \"tint_mono_png\": false");
    }
    if !m.icon_slots.is_empty() {
        out.push_str(",\n    \"slots\": {\n");
        let items: Vec<String> = m
            .icon_slots
            .iter()
            .map(|(slot, val)| format!("      {}: {}", json_str(slot.name()), json_str(val)))
            .collect();
        out.push_str(&items.join(",\n"));
        out.push_str("\n    }");
    }
    if !m.icon_extensions.is_empty() {
        out.push_str(",\n    \"extensions\": {\n");
        let items: Vec<String> = m
            .icon_extensions
            .iter()
            .map(|(ext, val)| format!("      {}: {}", json_str(ext), json_str(val)))
            .collect();
        out.push_str(&items.join(",\n"));
        out.push_str("\n    }");
    }
    let has_style = m.font_family.is_some()
        || m.font_size.is_some()
        || m.border_radius.is_some()
        || m.opacity.is_some()
        || m.background_pattern != BackgroundPattern::None;
    if has_style {
        out.push_str("\n  },\n  \"style\": {\n");
        let mut fields = Vec::new();
        if let Some(ref fam) = m.font_family {
            fields.push(format!("    \"font_family\": {}", json_str(fam)));
        }
        if let Some(sz) = m.font_size {
            fields.push(format!("    \"font_size\": {sz}"));
        }
        if let Some(r) = m.border_radius {
            fields.push(format!("    \"border_radius\": {r}"));
        }
        if let Some(op) = m.opacity {
            fields.push(format!("    \"opacity\": {op}"));
        }
        if m.background_pattern != BackgroundPattern::None {
            fields.push(format!(
                "    \"background_pattern\": {}",
                json_str(m.background_pattern.name())
            ));
        }
        out.push_str(&fields.join(",\n"));
        out.push_str("\n  }\n}\n");
    } else {
        out.push_str("\n  }\n}\n");
    }
    out
}

/// Encode a [`CasSkinBundle`] into a standard ZIP (STORE method 0) `.cas-theme` container.
pub fn encode_cas_theme_zip(bundle: &CasSkinBundle) -> Result<Vec<u8>, String> {
    encode_cas_theme_zip_compressed(bundle, false)
}

/// Encode a [`CasSkinBundle`] into a `.cas-theme` ZIP container, optionally using
/// pure `no_std` RFC 1951 `DEFLATE` (method 8) whenever it reduces entry size.
pub fn encode_cas_theme_zip_compressed(
    bundle: &CasSkinBundle,
    compress: bool,
) -> Result<Vec<u8>, String> {
    if let Some(theme) = bundle.manifest.theme_colors
        && let Some(reason) = theme.wcag_report()
    {
        return Err(format!("CAS theme failed WCAG-AA check: {reason}"));
    }
    if bundle.assets.len() + 1 > MAX_ENTRIES {
        return Err(format!("too many skin assets (max {})", MAX_ENTRIES - 1));
    }

    let manifest_bytes = render_manifest_json(&bundle.manifest).into_bytes();
    let mut entries: Vec<(String, &[u8])> = Vec::with_capacity(bundle.assets.len() + 1);
    entries.push((String::from("skin.json"), manifest_bytes.as_slice()));

    let mut total = manifest_bytes.len();
    for (name, bytes) in &bundle.assets {
        if !is_safe_entry_path(name) || !name.starts_with("assets/") {
            return Err(format!("invalid asset path: {name}"));
        }
        let rel = &name["assets/".len()..];
        let lower = rel.to_ascii_lowercase();
        if rel.is_empty()
            || rel.contains('/')
            || (!lower.ends_with(".png") && !lower.ends_with(".ico"))
        {
            return Err(format!(
                "invalid asset '{name}' (must be flat .png or .ico under assets/)"
            ));
        }
        if bytes.len() > MAX_ASSET_BYTES {
            return Err(format!(
                "asset '{name}' exceeds {} KiB limit",
                MAX_ASSET_BYTES / 1024
            ));
        }
        total = total
            .checked_add(bytes.len())
            .ok_or_else(|| String::from("skin bundle size overflow"))?;
        if total > MAX_TOTAL_UNPACKED {
            return Err(String::from("skin bundle exceeds 4 MiB limit"));
        }
        if decode_icon_image(bytes, 48).is_none() {
            return Err(format!(
                "asset '{name}' is not a valid 8-bit PNG or ICO image"
            ));
        }
        entries.push((name.clone(), bytes.as_slice()));
    }

    let mut out = Vec::with_capacity(total + entries.len() * 128);
    struct CentralDirEntry {
        name: Vec<u8>,
        method: u16,
        crc: u32,
        comp_size: u32,
        uncomp_size: u32,
        local_offset: u32,
    }
    let mut cd = Vec::with_capacity(entries.len());

    for (name, data) in entries {
        let name_bytes = name.into_bytes();
        let crc = crc32(data);
        let uncomp_size = data.len() as u32;
        let deflated = if compress && data.len() >= 32 {
            let d = deflate_raw(data);
            if d.len() + 4 < data.len() {
                Some(d)
            } else {
                None
            }
        } else {
            None
        };
        let (method, payload): (u16, &[u8]) = match &deflated {
            Some(d) => (8, d.as_slice()),
            None => (0, data),
        };
        let comp_size = payload.len() as u32;
        let local_offset = out.len() as u32;

        // Local file header (30 bytes + name + payload)
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes()); // signature
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed (2.0)
        out.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 filename flag
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&comp_size.to_le_bytes());
        out.extend_from_slice(&uncomp_size.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(&name_bytes);
        out.extend_from_slice(payload);

        cd.push(CentralDirEntry {
            name: name_bytes,
            method,
            crc,
            comp_size,
            uncomp_size,
            local_offset,
        });
    }

    let cd_offset = out.len() as u32;
    for e in &cd {
        out.extend_from_slice(&0x0201_4b50u32.to_le_bytes()); // central dir signature
        out.extend_from_slice(&20u16.to_le_bytes()); // version made by
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 flag
        out.extend_from_slice(&e.method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&e.crc.to_le_bytes());
        out.extend_from_slice(&e.comp_size.to_le_bytes());
        out.extend_from_slice(&e.uncomp_size.to_le_bytes());
        out.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len
        out.extend_from_slice(&0u16.to_le_bytes()); // disk number
        out.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        out.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        out.extend_from_slice(&e.local_offset.to_le_bytes());
        out.extend_from_slice(&e.name);
    }
    let cd_size = (out.len() as u32) - cd_offset;

    // End of central directory record (22 bytes)
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk number
    out.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
    out.extend_from_slice(&(cd.len() as u16).to_le_bytes());
    out.extend_from_slice(&(cd.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // zip comment len
    Ok(out)
}

/// Decode and validate a `.cas-theme` ZIP container (supports both STORE and DEFLATE).
pub fn decode_cas_theme_zip(data: &[u8]) -> Result<CasSkinBundle, String> {
    if data.len() > MAX_CONTAINER_BYTES {
        return Err(String::from("container exceeds 6 MiB limit"));
    }
    let eocd_pos =
        find_eocd(data).ok_or_else(|| String::from("not a valid .cas-theme container"))?;
    let entry_count = le16(&data[eocd_pos + 10..eocd_pos + 12]) as usize;
    let cd_size = le32(&data[eocd_pos + 12..eocd_pos + 16]) as usize;
    let cd_offset = le32(&data[eocd_pos + 16..eocd_pos + 20]) as usize;
    if entry_count == 0 || entry_count > MAX_ENTRIES {
        return Err(format!("invalid entry count ({entry_count})"));
    }
    let cd_end = cd_offset
        .checked_add(cd_size)
        .ok_or_else(|| String::from("corrupt central directory"))?;
    if cd_end > eocd_pos {
        return Err(String::from("central directory out of bounds"));
    }

    let mut pos = cd_offset;
    let mut total_unpacked = 0usize;
    let mut manifest_raw: Option<String> = None;
    let mut assets: BTreeMap<String, Vec<u8>> = BTreeMap::new();

    for _ in 0..entry_count {
        let cd_hdr_end = pos
            .checked_add(46)
            .ok_or_else(|| String::from("central directory offset overflow"))?;
        if cd_hdr_end > cd_end || le32(&data[pos..pos + 4]) != 0x0201_4b50 {
            return Err(String::from("corrupt central directory header"));
        }
        let method = le16(&data[pos + 10..pos + 12]);
        let expected_crc = le32(&data[pos + 16..pos + 20]);
        let comp_size = le32(&data[pos + 20..pos + 24]) as usize;
        let uncomp_size = le32(&data[pos + 24..pos + 28]) as usize;
        let name_len = le16(&data[pos + 28..pos + 30]) as usize;
        let extra_len = le16(&data[pos + 30..pos + 32]) as usize;
        let comment_len = le16(&data[pos + 32..pos + 34]) as usize;
        let local_off = le32(&data[pos + 42..pos + 46]) as usize;

        let name_end = cd_hdr_end
            .checked_add(name_len)
            .ok_or_else(|| String::from("entry name offset overflow"))?;
        let next_pos = name_end
            .checked_add(extra_len)
            .and_then(|n| n.checked_add(comment_len))
            .ok_or_else(|| String::from("central directory entry overflow"))?;
        if next_pos > cd_end {
            return Err(String::from("truncated central directory entry"));
        }
        let name = core::str::from_utf8(&data[cd_hdr_end..name_end])
            .map_err(|_| String::from("non-UTF-8 entry name"))?;
        pos = next_pos;

        // Skip directory entries (e.g. `assets/`) produced by external zip tools.
        if name.ends_with('/') {
            continue;
        }
        if !is_safe_entry_path(name) {
            return Err(format!("unsafe entry path: {name}"));
        }
        let size_cap = if name == "skin.json" {
            MAX_MANIFEST_BYTES
        } else {
            MAX_ASSET_BYTES
        };
        if uncomp_size > size_cap {
            return Err(format!("entry '{name}' exceeds size limit"));
        }
        total_unpacked = total_unpacked
            .checked_add(uncomp_size)
            .ok_or_else(|| String::from("unpacked size overflow"))?;
        if total_unpacked > MAX_TOTAL_UNPACKED {
            return Err(String::from("container exceeds 4 MiB unpacked limit"));
        }

        // Read local file header to locate compressed payload.
        let local_hdr_end = local_off
            .checked_add(30)
            .ok_or_else(|| format!("local header offset overflow for '{name}'"))?;
        if local_hdr_end > data.len() || le32(&data[local_off..local_off + 4]) != 0x0403_4b50 {
            return Err(format!("corrupt local header for '{name}'"));
        }
        let l_name_len = le16(&data[local_off + 26..local_off + 28]) as usize;
        let l_extra_len = le16(&data[local_off + 28..local_off + 30]) as usize;
        let payload_start = local_hdr_end
            .checked_add(l_name_len)
            .and_then(|n| n.checked_add(l_extra_len))
            .ok_or_else(|| format!("payload start overflow for '{name}'"))?;
        let payload_end = payload_start
            .checked_add(comp_size)
            .ok_or_else(|| String::from("payload offset overflow"))?;
        if payload_end > data.len() {
            return Err(format!("truncated payload for '{name}'"));
        }
        let payload = &data[payload_start..payload_end];

        let unpacked = match method {
            0 => {
                if comp_size != uncomp_size {
                    return Err(format!("size mismatch on stored entry '{name}'"));
                }
                payload.to_vec()
            }
            8 => {
                let raw = crate::icons::inflate_raw_capped(payload, uncomp_size)
                    .ok_or_else(|| format!("deflate decode failed for '{name}'"))?;
                if raw.len() != uncomp_size {
                    return Err(format!("deflated size mismatch for '{name}'"));
                }
                raw
            }
            other => {
                return Err(format!(
                    "unsupported ZIP compression method {other} for '{name}'"
                ));
            }
        };

        if crc32(&unpacked) != expected_crc {
            return Err(format!("CRC-32 mismatch for '{name}'"));
        }

        if name == "skin.json" {
            let text = String::from_utf8(unpacked)
                .map_err(|_| String::from("skin.json is not valid UTF-8"))?;
            manifest_raw = Some(text);
        } else if let Some(rel) = name.strip_prefix("assets/") {
            let lower = rel.to_ascii_lowercase();
            if rel.is_empty()
                || rel.contains('/')
                || (!lower.ends_with(".png") && !lower.ends_with(".ico"))
            {
                return Err(format!(
                    "unsupported asset path/type: '{name}' (only flat .png/.ico under assets/)"
                ));
            }
            if decode_icon_image(&unpacked, 48).is_none() {
                return Err(format!(
                    "asset '{name}' is not a valid 8-bit PNG or ICO image"
                ));
            }
            assets.insert(name.to_string(), unpacked);
        }
    }

    let manifest_str =
        manifest_raw.ok_or_else(|| String::from("missing skin.json in container"))?;
    let manifest = parse_manifest_json(&manifest_str)?;
    Ok(CasSkinBundle { manifest, assets })
}

/// Parse and validate `skin.json` into a [`CasSkinManifest`].
pub fn parse_manifest_json(input: &str) -> Result<CasSkinManifest, String> {
    let trimmed = input.strip_prefix('\u{feff}').unwrap_or(input);
    let val = parse_json(trimmed)?;
    let root = val
        .as_obj()
        .ok_or_else(|| String::from("skin.json must be a JSON object"))?;

    match root.get("format").and_then(JsonVal::as_str) {
        Some(fmt) if fmt == CAS_SKIN_FORMAT => {}
        Some(fmt) => {
            return Err(format!(
                "unsupported skin format '{fmt}' (expected '{CAS_SKIN_FORMAT}')"
            ));
        }
        None => {
            return Err(format!(
                "missing or invalid skin format (expected '{CAS_SKIN_FORMAT}')"
            ));
        }
    }

    let mut manifest = CasSkinManifest::default();
    if let Some(name) = root.get("name").and_then(JsonVal::as_str) {
        let t = name.trim();
        if !t.is_empty() {
            manifest.name = t.chars().take(64).collect();
        }
    }
    if let Some(author) = root.get("author").and_then(JsonVal::as_str) {
        manifest.author = author.trim().chars().take(64).collect();
    }
    if let Some(desc) = root.get("description").and_then(JsonVal::as_str) {
        manifest.description = desc.trim().chars().take(160).collect();
    }

    // Theme section
    if let Some(theme_obj) = root.get("theme").and_then(JsonVal::as_obj) {
        if let Some(tpl) = theme_obj.get("template").and_then(JsonVal::as_str) {
            let t = tpl.trim();
            if !t.is_empty() && !t.contains('/') && !t.contains('\\') && !t.contains("..") {
                manifest.theme_template = t.to_string();
            }
        }
        if let Some(cols) = theme_obj.get("colors").and_then(JsonVal::as_obj) {
            let get = |role: &str| -> Result<Rgb, String> {
                cols.get(role)
                    .and_then(JsonVal::as_str)
                    .and_then(Rgb::parse)
                    .ok_or_else(|| format!("missing or invalid theme colour '{role}'"))
            };
            let theme = Theme {
                background: get("background")?,
                text: get("text")?,
                dim: get("dim")?,
                accent: get("accent")?,
                matched: get("matched")?,
                good: get("good")?,
                selected: get("selected")?,
                border: get("border")?,
            };
            if let Some(reason) = theme.wcag_report() {
                return Err(format!("theme failed WCAG-AA check: {reason}"));
            }
            manifest.theme_colors = Some(theme);
        }
    }

    // Syntax section
    if let Some(syn_obj) = root.get("syntax").and_then(JsonVal::as_obj) {
        if let Some(preset) = syn_obj
            .get("preset")
            .and_then(JsonVal::as_str)
            .and_then(CasSyntax::named)
        {
            manifest.syntax = preset;
        }
        if let Some(ov) = syn_obj.get("overrides").and_then(JsonVal::as_obj) {
            for (k, v) in ov {
                if let Some(rgb) = v.as_str().and_then(Rgb::parse) {
                    manifest.syntax_overrides.set_role(k, Some(rgb));
                }
            }
        }
    }

    // Icons section
    if let Some(ic_obj) = root.get("icons").and_then(JsonVal::as_obj) {
        if let Some(style) = ic_obj.get("style").and_then(JsonVal::as_str) {
            let t = style.trim();
            if !t.is_empty() && !t.contains('/') && !t.contains('\\') && !t.contains("..") {
                manifest.icon_style = IconStyle::named(t)
                    .map(|s| s.name().to_string())
                    .unwrap_or_else(|| t.to_string());
            }
        }
        if let Some(col) = ic_obj
            .get("color")
            .or_else(|| ic_obj.get("colour"))
            .and_then(JsonVal::as_str)
            .and_then(Rgb::parse)
        {
            manifest.icon_color = Some(col);
        }
        if let Some(flag) = ic_obj.get("tint_mono_png").and_then(JsonVal::as_bool) {
            manifest.tint_mono_png = flag;
        }
        if let Some(slots) = ic_obj.get("slots").and_then(JsonVal::as_obj) {
            for (k, v) in slots {
                if let Some(slot) = IconSlot::named(k)
                    && let Some(val) = v.as_str()
                {
                    let t = val.trim();
                    if !t.is_empty() {
                        manifest.icon_slots.insert(slot, t.to_string());
                    }
                }
            }
        }
        if let Some(exts) = ic_obj.get("extensions").and_then(JsonVal::as_obj) {
            for (k, v) in exts {
                let ext = k.trim().trim_start_matches('.').to_ascii_lowercase();
                if !ext.is_empty()
                    && let Some(val) = v.as_str()
                {
                    let t = val.trim();
                    if !t.is_empty() {
                        manifest.icon_extensions.insert(ext, t.to_string());
                    }
                }
            }
        }
    }

    // Optional visual style section
    if let Some(st_obj) = root.get("style").and_then(JsonVal::as_obj) {
        if let Some(fam) = st_obj.get("font_family").and_then(JsonVal::as_str) {
            let t = fam.trim();
            if !t.is_empty() && !t.chars().any(|c| c.is_control()) {
                manifest.font_family = Some(t.chars().take(64).collect());
            }
        }
        if let Some(sz) = st_obj.get("font_size").and_then(JsonVal::as_i64) {
            manifest.font_size = Some(sz.clamp(8, 36) as u8);
        }
        if let Some(r) = st_obj.get("border_radius").and_then(JsonVal::as_i64) {
            manifest.border_radius = Some(r.clamp(0, 24) as u8);
        }
        if let Some(op) = st_obj.get("opacity").and_then(JsonVal::as_i64) {
            manifest.opacity = Some(op.clamp(80, 255) as u8);
        }
        if let Some(pat) = st_obj
            .get("background_pattern")
            .and_then(JsonVal::as_str)
            .and_then(BackgroundPattern::named)
        {
            manifest.background_pattern = pat;
        }
    }

    Ok(manifest)
}

fn find_eocd(data: &[u8]) -> Option<usize> {
    if data.len() < 22 {
        return None;
    }
    let min_pos = data.len().saturating_sub(22 + 65535);
    let mut i = data.len() - 22;
    loop {
        if le32(&data[i..i + 4]) == 0x0605_4b50 {
            let comment_len = le16(&data[i + 20..i + 22]) as usize;
            if i + 22 + comment_len == data.len() {
                return Some(i);
            }
        }
        if i == min_pos {
            return None;
        }
        i -= 1;
    }
}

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

fn le16(b: &[u8]) -> u16 {
    (b[0] as u16) | ((b[1] as u16) << 8)
}

fn le32(b: &[u8]) -> u32 {
    (b[0] as u32) | ((b[1] as u32) << 8) | ((b[2] as u32) << 16) | ((b[3] as u32) << 24)
}

// --- Pure `no_std` RFC 1951 DEFLATE compressor (LZ77 + Fixed Huffman) ---

struct BitWriter {
    out: Vec<u8>,
    acc: u32,
    bits: u32,
}

impl BitWriter {
    fn new(cap: usize) -> Self {
        Self {
            out: Vec::with_capacity(cap),
            acc: 0,
            bits: 0,
        }
    }

    #[inline]
    fn write_lsb(&mut self, val: u32, count: u32) {
        self.acc |= (val & ((1u32 << count) - 1)) << self.bits;
        self.bits += count;
        while self.bits >= 8 {
            self.out.push((self.acc & 0xff) as u8);
            self.acc >>= 8;
            self.bits -= 8;
        }
    }

    #[inline]
    fn write_msb(&mut self, val: u32, count: u32) {
        for i in (0..count).rev() {
            self.write_lsb((val >> i) & 1, 1);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.out.push((self.acc & 0xff) as u8);
        }
        self.out
    }
}

fn emit_fixed_lit(bw: &mut BitWriter, sym: u16) {
    if sym <= 143 {
        bw.write_msb(0x30 + sym as u32, 8);
    } else if sym <= 255 {
        bw.write_msb(0x190 + (sym as u32 - 144), 9);
    } else if sym <= 279 {
        bw.write_msb(sym as u32 - 256, 7);
    } else {
        bw.write_msb(0xC0 + (sym as u32 - 280), 8);
    }
}

fn emit_fixed_match(bw: &mut BitWriter, len: usize, dist: usize) {
    const LENGTH_BASE: [usize; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LENGTH_EXTRA: [u32; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [usize; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u32; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];

    let mut li = 28usize;
    for i in 0..28 {
        if len < LENGTH_BASE[i + 1] {
            li = i;
            break;
        }
    }
    emit_fixed_lit(bw, 257 + li as u16);
    if LENGTH_EXTRA[li] > 0 {
        bw.write_lsb((len - LENGTH_BASE[li]) as u32, LENGTH_EXTRA[li]);
    }

    let mut di = 29usize;
    for i in 0..29 {
        if dist < DIST_BASE[i + 1] {
            di = i;
            break;
        }
    }
    bw.write_msb(di as u32, 5);
    if DIST_EXTRA[di] > 0 {
        bw.write_lsb((dist - DIST_BASE[di]) as u32, DIST_EXTRA[di]);
    }
}

/// Compress `data` into a raw RFC 1951 DEFLATE stream (fixed Huffman + LZ77).
pub(crate) fn deflate_raw(data: &[u8]) -> Vec<u8> {
    let mut bw = BitWriter::new(data.len() / 2 + 16);
    // Final block (BFINAL = 1), fixed Huffman (BTYPE = 01).
    bw.write_lsb(1, 1);
    bw.write_lsb(1, 2);

    const HASH_BITS: usize = 12;
    const HASH_SIZE: usize = 1 << HASH_BITS;
    let mut head = alloc::vec![u32::MAX; HASH_SIZE];
    let hash3 = |idx: usize| -> usize {
        let h = (data[idx] as usize)
            .wrapping_mul(31)
            .wrapping_add((data[idx + 1] as usize) << 4)
            .wrapping_add(data[idx + 2] as usize);
        h & (HASH_SIZE - 1)
    };

    let mut pos = 0usize;
    while pos < data.len() {
        let mut best_len = 0usize;
        let mut best_dist = 0usize;
        if pos + 3 <= data.len() {
            let h = hash3(pos);
            let prev = head[h];
            head[h] = pos as u32;
            if prev != u32::MAX {
                let p = prev as usize;
                let dist = pos - p;
                if (1..=32_768).contains(&dist) {
                    let max_len = (data.len() - pos).min(258);
                    let mut len = 0usize;
                    while len < max_len && data[p + len] == data[pos + len] {
                        len += 1;
                    }
                    if len >= 3 {
                        best_len = len;
                        best_dist = dist;
                    }
                }
            }
        }
        if best_len >= 3 {
            emit_fixed_match(&mut bw, best_len, best_dist);
            let end = (pos + best_len).min(data.len());
            for i in (pos + 1)..end {
                if i + 3 <= data.len() {
                    head[hash3(i)] = i as u32;
                }
            }
            pos = end;
        } else {
            emit_fixed_lit(&mut bw, data[pos] as u16);
            pos += 1;
        }
    }
    emit_fixed_lit(&mut bw, 256);
    bw.finish()
}

fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

// --- Minimal zero-dependency `no_std` JSON parser for `skin.json` ---

#[derive(Debug)]
enum JsonVal {
    Obj(BTreeMap<String, JsonVal>),
    Arr,
    Str(String),
    Bool(bool),
    Num(i64),
    Other,
}

impl JsonVal {
    fn as_obj(&self) -> Option<&BTreeMap<String, JsonVal>> {
        match self {
            JsonVal::Obj(m) => Some(m),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            JsonVal::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            JsonVal::Bool(b) => Some(*b),
            _ => None,
        }
    }

    fn as_i64(&self) -> Option<i64> {
        match self {
            JsonVal::Num(n) => Some(*n),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

fn parse_json(s: &str) -> Result<JsonVal, String> {
    let mut p = JsonParser {
        bytes: s.as_bytes(),
        pos: 0,
    };
    let val = p.parse_val(0)?;
    p.skip_ws();
    if p.pos != p.bytes.len() {
        return Err(String::from("trailing tokens in skin.json"));
    }
    Ok(val)
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                b'/' if self.pos + 1 < self.bytes.len() && self.bytes[self.pos + 1] == b'/' => {
                    self.pos += 2;
                    while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\n' {
                        self.pos += 1;
                    }
                }
                _ => break,
            }
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn parse_val(&mut self, depth: usize) -> Result<JsonVal, String> {
        if depth > 16 {
            return Err(String::from("skin.json nesting too deep"));
        }
        match self.peek() {
            Some(b'{') => self.parse_obj(depth + 1),
            Some(b'[') => self.parse_arr(depth + 1),
            Some(b'"') => self.parse_str().map(JsonVal::Str),
            Some(_) => {
                let start = self.pos;
                while self.pos < self.bytes.len() {
                    let b = self.bytes[self.pos];
                    if matches!(b, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n') {
                        break;
                    }
                    self.pos += 1;
                }
                let raw = core::str::from_utf8(&self.bytes[start..self.pos]).unwrap_or("");
                match raw {
                    "true" => Ok(JsonVal::Bool(true)),
                    "false" => Ok(JsonVal::Bool(false)),
                    _ => match raw.parse::<i64>() {
                        Ok(n) => Ok(JsonVal::Num(n)),
                        Err(_) => Ok(JsonVal::Other),
                    },
                }
            }
            None => Err(String::from("unexpected end of skin.json")),
        }
    }

    fn parse_obj(&mut self, depth: usize) -> Result<JsonVal, String> {
        self.pos += 1; // '{'
        let mut map = BTreeMap::new();
        loop {
            match self.peek() {
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonVal::Obj(map));
                }
                Some(b'"') => {
                    let key = self.parse_str()?;
                    if self.peek() != Some(b':') {
                        return Err(String::from("expected ':' in skin.json"));
                    }
                    self.pos += 1;
                    let val = self.parse_val(depth)?;
                    map.insert(key, val);
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {}
                        _ => return Err(String::from("expected ',' or '}' in skin.json")),
                    }
                }
                _ => return Err(String::from("expected string key or '}' in skin.json")),
            }
        }
    }

    fn parse_arr(&mut self, depth: usize) -> Result<JsonVal, String> {
        self.pos += 1; // '['
        loop {
            match self.peek() {
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonVal::Arr);
                }
                Some(_) => {
                    let _ = self.parse_val(depth)?;
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {}
                        _ => return Err(String::from("expected ',' or ']' in skin.json")),
                    }
                }
                None => return Err(String::from("unclosed '[' in skin.json")),
            }
        }
    }

    fn parse_str(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err(String::from("expected '\"'"));
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if b == b'"' {
                return Ok(out);
            }
            if b == b'\\' {
                let esc = *self
                    .bytes
                    .get(self.pos)
                    .ok_or_else(|| String::from("truncated escape"))?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        if self.pos + 4 > self.bytes.len() {
                            return Err(String::from("truncated \\u escape"));
                        }
                        let hex = core::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
                            .map_err(|_| String::from("invalid \\u escape"))?;
                        self.pos += 4;
                        let code = u32::from_str_radix(hex, 16)
                            .map_err(|_| String::from("invalid \\u hex"))?;
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        }
                    }
                    _ => out.push(esc as char),
                }
            } else if b < 0x80 {
                out.push(b as char);
            } else {
                // Multi-byte UTF-8 sequence.
                let start = self.pos - 1;
                let width = if b & 0xE0 == 0xC0 {
                    2
                } else if b & 0xF0 == 0xE0 {
                    3
                } else if b & 0xF8 == 0xF0 {
                    4
                } else {
                    return Err(String::from("invalid UTF-8 in skin.json"));
                };
                if start + width > self.bytes.len() {
                    return Err(String::from("truncated UTF-8 in skin.json"));
                }
                let s = core::str::from_utf8(&self.bytes[start..start + width])
                    .map_err(|_| String::from("invalid UTF-8 in skin.json"))?;
                out.push_str(s);
                self.pos = start + width;
            }
        }
        Err(String::from("unclosed string in skin.json"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn make_1x1_png() -> Vec<u8> {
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
        let raw = [0u8, 0x7a, 0xa2, 0xf7, 0xff];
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
    fn cas_theme_zip_roundtrips_manifest_overrides_and_png_assets() {
        let mut manifest = CasSkinManifest {
            name: String::from("Opal Neon"),
            author: String::from("danalec"),
            description: String::from("Dark slate CAS skin with custom neon icons"),
            theme_template: String::from("opal"),
            theme_colors: Some(Theme::OPAL),
            syntax: CasSyntax::TokyoNight,
            syntax_overrides: CasSyntaxOverrides {
                number: Some(Rgb {
                    r: 0xff,
                    g: 0xaa,
                    b: 0x33,
                }),
                ..CasSyntaxOverrides::default()
            },
            icon_style: String::from("minimal"),
            icon_color: Some(Rgb {
                r: 0x7a,
                g: 0xa2,
                b: 0xf7,
            }),
            icon_slots: BTreeMap::new(),
            icon_extensions: BTreeMap::new(),
            ..CasSkinManifest::default()
        };
        manifest
            .icon_slots
            .insert(IconSlot::CasLoad, String::from("assets/cas-load.png"));
        manifest
            .icon_slots
            .insert(IconSlot::CasSave, String::from("↓"));
        manifest
            .icon_extensions
            .insert(String::from("rs"), String::from("assets/ext-rs.png"));

        let mut assets = BTreeMap::new();
        assets.insert(String::from("assets/cas-load.png"), make_1x1_png());
        assets.insert(String::from("assets/ext-rs.png"), make_1x1_png());

        let bundle = CasSkinBundle { manifest, assets };
        let zip_bytes = encode_cas_theme_zip(&bundle).expect("encode .cas-theme zip");
        let decoded = decode_cas_theme_zip(&zip_bytes).expect("decode .cas-theme zip");
        assert_eq!(decoded, bundle);

        // Deflate-compressed roundtrip + size reduction on JSON manifest.
        let zip_deflated =
            encode_cas_theme_zip_compressed(&bundle, true).expect("encode deflated .cas-theme");
        let decoded_deflated =
            decode_cas_theme_zip(&zip_deflated).expect("decode deflated .cas-theme");
        assert_eq!(decoded_deflated, bundle);
        assert!(
            zip_deflated.len() <= zip_bytes.len(),
            "deflate should not inflate bundle: {} vs {}",
            zip_deflated.len(),
            zip_bytes.len()
        );
    }

    #[test]
    fn builtin_skins_and_rich_metadata_roundtrip() {
        let builtins = builtin_skins();
        assert_eq!(builtins.len(), 3);
        for mut b in builtins {
            b.manifest.font_family = Some(String::from("JetBrains Mono"));
            b.manifest.font_size = Some(13);
            b.manifest.opacity = Some(235);
            b.manifest.tint_mono_png = false;
            let z = encode_cas_theme_zip_compressed(&b, true).expect("encode builtin");
            let back = decode_cas_theme_zip(&z).expect("decode builtin");
            assert_eq!(back, b);
        }
        assert!(has_cas_theme_ext("my-skin.cas-theme"));
        assert!(has_cas_theme_ext("C:\\skins\\Opal.CAS-THEME"));
        assert!(!has_cas_theme_ext("notes.txt"));
        assert!(has_cas_draft_ext("physics.cas"));
        assert!(!has_cas_draft_ext("physics.cas-theme"));
    }

    #[test]
    fn cas_theme_zip_rejects_traversal_and_bad_wcag() {
        assert!(!is_safe_entry_path("../evil.png"));
        assert!(!is_safe_entry_path("/etc/passwd"));
        assert!(!is_safe_entry_path("assets\\evil.png"));
        assert!(is_safe_entry_path("assets/cas-load.png"));

        let mut bad_theme = Theme::OPAL;
        bad_theme.text = bad_theme.background;
        let bundle = CasSkinBundle {
            manifest: CasSkinManifest {
                theme_colors: Some(bad_theme),
                ..CasSkinManifest::default()
            },
            assets: BTreeMap::new(),
        };
        assert!(encode_cas_theme_zip(&bundle).is_err());
        assert!(parse_manifest_json("{}").is_err());
        assert!(
            crate::icons::inflate_raw_capped(
                &[0x01, 0x05, 0x00, 0xfa, 0xff, b'a', b'b', b'c', b'd', b'e'],
                4
            )
            .is_none()
        );
        let visual = CasSkinVisual {
            border_radius: Some(12),
            opacity: Some(230),
            background_pattern: BackgroundPattern::Grid,
            font_family: Some(String::from("JetBrains Mono")),
            font_size: Some(14),
        };
        assert_eq!(
            parse_visual_json(&render_visual_json(&visual)),
            Some(visual)
        );
    }
}
