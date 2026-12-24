// SPDX-License-Identifier: AGPL-3.0-only

//! Customizable icon styles, per-slot/per-extension overrides, and a pure `no_std`
//! PNG + ICO image decoder shared across Windows, X11, and TUI front-ends.
//!
//! All types here are pure data and transformations with zero filesystem I/O so
//! `rgy-launcher` remains `no_std` + `alloc` and bare-metal clean. Host binaries
//! (`rgxy`) read user `.png`/`.ico` files and `pack.json` manifests from disk
//! and pass the resulting [`ResolvedIcons`] down to the renderers.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::results::IconKind;
use crate::theme::Rgb;

/// Logical icon slot that the user can customize individually or via an icon pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IconSlot {
    /// Directory / folder row icon.
    Folder,
    /// Document / text / PDF / office file row icon.
    Document,
    /// Raster or vector image file row icon.
    Image,
    /// Video file row icon.
    Video,
    /// Audio file row icon.
    Audio,
    /// Executable / script / application row icon.
    Application,
    /// Generic unknown file row icon.
    File,
    /// CAS header Load / Open draft button icon.
    CasLoad,
    /// CAS header Save draft button icon.
    CasSave,
}

impl IconSlot {
    /// All customizable slots in canonical display and persistence order.
    pub const ALL: &'static [IconSlot] = &[
        IconSlot::Folder,
        IconSlot::Document,
        IconSlot::Image,
        IconSlot::Video,
        IconSlot::Audio,
        IconSlot::Application,
        IconSlot::File,
        IconSlot::CasLoad,
        IconSlot::CasSave,
    ];

    /// Total number of fixed slots.
    pub const COUNT: usize = 9;

    /// Dense array index `0..COUNT`.
    pub const fn index(self) -> usize {
        match self {
            IconSlot::Folder => 0,
            IconSlot::Document => 1,
            IconSlot::Image => 2,
            IconSlot::Video => 3,
            IconSlot::Audio => 4,
            IconSlot::Application => 5,
            IconSlot::File => 6,
            IconSlot::CasLoad => 7,
            IconSlot::CasSave => 8,
        }
    }

    /// Map a result row's [`IconKind`] to its corresponding [`IconSlot`].
    pub const fn from_kind(kind: IconKind) -> IconSlot {
        match kind {
            IconKind::Folder => IconSlot::Folder,
            IconKind::Document => IconSlot::Document,
            IconKind::Image => IconSlot::Image,
            IconKind::Video => IconSlot::Video,
            IconKind::Audio => IconSlot::Audio,
            IconKind::Application => IconSlot::Application,
            IconKind::File => IconSlot::File,
        }
    }

    /// Canonical filename stem used inside `~/.config/rgy/icons/` (`<name>.png` / `<name>.ico`).
    pub const fn name(self) -> &'static str {
        match self {
            IconSlot::Folder => "folder",
            IconSlot::Document => "document",
            IconSlot::Image => "image",
            IconSlot::Video => "video",
            IconSlot::Audio => "audio",
            IconSlot::Application => "application",
            IconSlot::File => "file",
            IconSlot::CasLoad => "cas-load",
            IconSlot::CasSave => "cas-save",
        }
    }

    /// Canonical key in `settings.tsv` / `settings.json`.
    pub const fn setting_key(self) -> &'static str {
        match self {
            IconSlot::Folder => "icons.folder",
            IconSlot::Document => "icons.document",
            IconSlot::Image => "icons.image",
            IconSlot::Video => "icons.video",
            IconSlot::Audio => "icons.audio",
            IconSlot::Application => "icons.application",
            IconSlot::File => "icons.file",
            IconSlot::CasLoad => "icons.cas_load",
            IconSlot::CasSave => "icons.cas_save",
        }
    }

    /// Parse a slot name or setting key suffix (case-insensitive, `-`/`_` tolerant).
    pub fn named(raw: &str) -> Option<IconSlot> {
        let lower = raw.trim().to_ascii_lowercase();
        let trimmed = lower
            .strip_prefix("icons.")
            .or_else(|| lower.strip_prefix("icon."))
            .unwrap_or(&lower);
        match trimmed {
            "folder" | "dir" | "directory" => Some(IconSlot::Folder),
            "document" | "doc" => Some(IconSlot::Document),
            "image" | "img" | "photo" => Some(IconSlot::Image),
            "video" | "vid" | "movie" => Some(IconSlot::Video),
            "audio" | "aud" | "music" => Some(IconSlot::Audio),
            "application" | "app" | "exe" | "exec" => Some(IconSlot::Application),
            "file" | "generic" => Some(IconSlot::File),
            "cas-load" | "cas_load" | "cas.load" | "load" | "open" => Some(IconSlot::CasLoad),
            "cas-save" | "cas_save" | "cas.save" | "save" => Some(IconSlot::CasSave),
            _ => None,
        }
    }

    /// Short 3-letter typographic badge for [`IconStyle::Text`] (and TUI prefix mode).
    pub const fn text_badge(self) -> &'static str {
        match self {
            IconSlot::Folder => "DIR",
            IconSlot::Document => "DOC",
            IconSlot::Image => "IMG",
            IconSlot::Video => "VID",
            IconSlot::Audio => "AUD",
            IconSlot::Application => "APP",
            IconSlot::File => "FIL",
            IconSlot::CasLoad => "Open",
            IconSlot::CasSave => "Save",
        }
    }
}

/// Built-in icon visual style applied to result rows and CAS action buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IconStyle {
    /// Native OS file/folder icons (Windows Shell / X11 freedesktop) + classic vector CAS icons.
    #[default]
    System,
    /// Minimalist geometric line-art icons across result rows and CAS tray arrows.
    Minimal,
    /// Crisp filled pixel-aligned retro icons (folder + floppy disk in CAS).
    Classic,
    /// Soft rounded modern vector icons harmonized with the active theme.
    Rounded,
    /// Monochrome outline icons tinted cleanly to the theme's text/accent ink.
    Mono,
    /// Compact typographic pill badges (`DIR`, `DOC`, `IMG`, ..., `Open`, `Save`).
    Text,
    /// Hide file/folder icons in search rows; keep compact text pills in CAS header.
    Hidden,
}

impl IconStyle {
    /// All built-in styles in display order.
    pub const ALL: &'static [IconStyle] = &[
        IconStyle::System,
        IconStyle::Minimal,
        IconStyle::Classic,
        IconStyle::Rounded,
        IconStyle::Mono,
        IconStyle::Text,
        IconStyle::Hidden,
    ];

    /// Canonical name written to `settings.tsv` / `settings.json`.
    pub const fn name(self) -> &'static str {
        match self {
            IconStyle::System => "system",
            IconStyle::Minimal => "minimal",
            IconStyle::Classic => "classic",
            IconStyle::Rounded => "rounded",
            IconStyle::Mono => "mono",
            IconStyle::Text => "text",
            IconStyle::Hidden => "hidden",
        }
    }

    /// Parse a built-in icon style name or common alias (case-insensitive).
    pub fn named(raw: &str) -> Option<IconStyle> {
        let lower = raw.trim().to_ascii_lowercase();
        match lower.as_str() {
            "system" | "native" | "os" | "default" => Some(IconStyle::System),
            "minimal" | "line" | "outline" => Some(IconStyle::Minimal),
            "classic" | "filled" | "retro" | "opal" => Some(IconStyle::Classic),
            "rounded" | "modern" | "soft" => Some(IconStyle::Rounded),
            "mono" | "monochrome" => Some(IconStyle::Mono),
            "text" | "badge" | "labels" | "glyph" => Some(IconStyle::Text),
            "hidden" | "none" | "off" => Some(IconStyle::Hidden),
            _ => None,
        }
    }
}

/// Persistent user icon preferences stored in [`crate::Settings`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconConfig {
    /// Either a built-in [`IconStyle`] name (`"system"`, `"minimal"`, ...) or the
    /// folder name of a custom icon pack under `~/.config/rgy/icons/<pack>/`.
    pub style: String,
    /// Optional RGB tint override for vector/monochrome icons (`icons.color`).
    pub color: Option<Rgb>,
    /// Per-slot overrides (`icons.cas_load`, `icons.folder`, ...): either a file path
    /// (`.png`/`.ico`, relative to the icons dir or absolute) or a short custom glyph/label.
    pub overrides: BTreeMap<IconSlot, String>,
}

impl Default for IconConfig {
    fn default() -> Self {
        Self {
            style: String::from(IconStyle::System.name()),
            color: None,
            overrides: BTreeMap::new(),
        }
    }
}

impl IconConfig {
    /// Built-in [`IconStyle`] if `self.style` matches one; `None` if it names a custom pack.
    pub fn builtin_style(&self) -> Option<IconStyle> {
        IconStyle::named(&self.style)
    }

    /// True if all fields equal [`IconConfig::default()`].
    pub fn is_default(&self) -> bool {
        self.style == IconStyle::System.name() && self.color.is_none() && self.overrides.is_empty()
    }
}

/// Decoded RGBA8 bitmap icon (`0xAARRGGBB` row-major pixels).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconImage {
    /// Width in pixels (`1..=256`).
    pub width: u32,
    /// Height in pixels (`1..=256`).
    pub height: u32,
    /// `width * height` pixels packed as `0xAARRGGBB`.
    pub pixels: Vec<u32>,
}

impl IconImage {
    /// Stable 64-bit FNV-1a fingerprint used to key scaled/tinted icon caches in renderers.
    pub fn cache_hash(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in self.width.to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        for b in self.height.to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        for &px in &self.pixels {
            for b in px.to_le_bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        }
        h
    }

    /// True if all opaque/translucent pixels are nearly neutral greyscale (saturation <= 24).
    /// Used to safely apply `icons.color` tinting only to monochrome PNG/ICO glyphs.
    pub fn is_monochrome(&self) -> bool {
        let mut seen = false;
        for &px in &self.pixels {
            let a = (px >> 24) & 0xff;
            if a < 16 {
                continue;
            }
            seen = true;
            let r = ((px >> 16) & 0xff) as i32;
            let g = ((px >> 8) & 0xff) as i32;
            let b = (px & 0xff) as i32;
            let max_c = r.max(g).max(b);
            let min_c = r.min(g).min(b);
            if max_c - min_c > 24 {
                return false;
            }
        }
        seen
    }

    /// Return a copy of this image tinted to `tint`, preserving each pixel's alpha
    /// and modulating intensity by pixel luminance (brighter stays closer to `tint`).
    pub fn tinted(&self, tint: Rgb) -> IconImage {
        let pixels = self
            .pixels
            .iter()
            .map(|&px| {
                let a = (px >> 24) & 0xff;
                if a == 0 {
                    return 0;
                }
                let r = (px >> 16) & 0xff;
                let g = (px >> 8) & 0xff;
                let b = px & 0xff;
                // Keep dark silhouettes solid in tint color while brightening highlights slightly.
                let luma = (r * 77 + g * 150 + b * 29) >> 8;
                let factor = luma.max(180);
                let nr = ((u32::from(tint.r) * factor) / 255).min(255);
                let ng = ((u32::from(tint.g) * factor) / 255).min(255);
                let nb = ((u32::from(tint.b) * factor) / 255).min(255);
                (a << 24) | (nr << 16) | (ng << 8) | nb
            })
            .collect();
        IconImage {
            width: self.width,
            height: self.height,
            pixels,
        }
    }

    /// Scale this icon to a square `target_side × target_side` image using
    /// alpha-weighted box averaging (for downscaling) or nearest/box sampling.
    pub fn scaled(&self, target_side: u32) -> IconImage {
        let side = target_side.clamp(1, 256);
        if self.width == side && self.height == side {
            return self.clone();
        }
        let mut pixels = Vec::with_capacity((side * side) as usize);
        for out_y in 0..side {
            for out_x in 0..side {
                let x0 = out_x * self.width / side;
                let x1 = ((out_x + 1) * self.width).div_ceil(side).max(x0 + 1);
                let y0 = out_y * self.height / side;
                let y1 = ((out_y + 1) * self.height).div_ceil(side).max(y0 + 1);
                let (mut r, mut g, mut b, mut a, mut n) = (0u32, 0u32, 0u32, 0u32, 0u32);
                for y in y0..y1.min(self.height) {
                    for x in x0..x1.min(self.width) {
                        let px = self.pixels[(y * self.width + x) as usize];
                        let alpha = (px >> 24) & 0xff;
                        r += ((px >> 16) & 0xff) * alpha;
                        g += ((px >> 8) & 0xff) * alpha;
                        b += (px & 0xff) * alpha;
                        a += alpha;
                        n += 1;
                    }
                }
                if n == 0 || a == 0 {
                    pixels.push(0);
                } else {
                    pixels.push(
                        ((a / n) << 24)
                            | (((r / a) & 0xff) << 16)
                            | (((g / a) & 0xff) << 8)
                            | ((b / a) & 0xff),
                    );
                }
            }
        }
        IconImage {
            width: side,
            height: side,
            pixels,
        }
    }
}

/// Resolved user override for a single icon slot or file extension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustomIconSpec {
    /// Decoded custom PNG or ICO bitmap.
    Image(IconImage),
    /// Short custom Unicode glyph or text label (e.g. `"↗"`, `"↓"`, `"RS"`, `"Open"`).
    Glyph(String),
}

/// Ready-to-paint icon configuration passed to platform renderers (`View` and `CalcPaneView`).
///
/// Renderers never touch the filesystem; all PNG/ICO decoding happens once in the host
/// binary whenever settings or packs change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedIcons {
    /// Active built-in fallback style (`System`, `Minimal`, `Classic`, `Rounded`, `Mono`, `Text`, `Hidden`).
    pub style: IconStyle,
    /// Optional tint color override for vector/monochrome icons.
    pub color: Option<Rgb>,
    /// When true and `color` is set, automatically tint monochrome PNG/ICO assets.
    pub tint_mono: bool,
    /// Per-slot user overrides indexed by [`IconSlot::index`].
    pub slots: [Option<CustomIconSpec>; IconSlot::COUNT],
    /// Optional per-extension overrides keyed by lowercased extension without leading dot (e.g. `"rs"`).
    pub extensions: BTreeMap<String, CustomIconSpec>,
}

impl Default for ResolvedIcons {
    fn default() -> Self {
        Self {
            style: IconStyle::System,
            color: None,
            tint_mono: true,
            slots: core::array::from_fn(|_| None),
            extensions: BTreeMap::new(),
        }
    }
}

impl ResolvedIcons {
    /// Build a [`ResolvedIcons`] directly from an [`IconConfig`] without disk lookups
    /// (applies built-in style, color override, and any inline glyph overrides).
    pub fn from_config_memory_only(config: &IconConfig) -> Self {
        let mut resolved = Self {
            style: config.builtin_style().unwrap_or(IconStyle::System),
            color: config.color,
            tint_mono: true,
            slots: core::array::from_fn(|_| None),
            extensions: BTreeMap::new(),
        };
        for (&slot, val) in &config.overrides {
            let trimmed = val.trim();
            if !trimmed.is_empty() && !looks_like_icon_path(trimmed) {
                resolved.slots[slot.index()] = Some(CustomIconSpec::Glyph(trimmed.to_string()));
            }
        }
        resolved
    }

    /// Look up an explicit custom override for `slot`.
    pub fn slot(&self, slot: IconSlot) -> Option<&CustomIconSpec> {
        self.slots[slot.index()].as_ref()
    }

    /// Look up the best custom override for a search result row (extension match first,
    /// then the row's [`IconKind`] slot).
    pub fn for_row(&self, kind: IconKind, name: &str) -> Option<&CustomIconSpec> {
        if kind != IconKind::Folder
            && !self.extensions.is_empty()
            && let Some((_, ext)) = name.rsplit_once('.')
            && !ext.is_empty()
        {
            let lower = ext.to_ascii_lowercase();
            if let Some(spec) = self.extensions.get(&lower) {
                return Some(spec);
            }
        }
        self.slot(IconSlot::from_kind(kind))
    }

    /// Effective icon tint color for vector/monochrome drawing, honoring `self.color`.
    pub const fn tint(&self, fallback: Rgb) -> Rgb {
        match self.color {
            Some(c) => c,
            None => fallback,
        }
    }
}

/// True when an override value should be treated as an image file path rather than a glyph/label.
pub fn looks_like_icon_path(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.ends_with(".png")
        || lower.ends_with(".ico")
        || trimmed.contains('/')
        || trimmed.contains('\\')
}

/// Decode a PNG or ICO byte buffer into an [`IconImage`] scaled to at most `max_side × max_side`.
///
/// Supports:
/// - 8-bit non-interlaced PNG (greyscale, RGB, indexed palette with optional `tRNS`, RGBA)
/// - Windows `.ico` containing either an embedded PNG frame or a 32-bit BGRA DIB frame
///   (automatically picks the frame closest to `max_side`, preferring higher resolution)
pub fn decode_icon_image(data: &[u8], max_side: u32) -> Option<IconImage> {
    let cap = max_side.clamp(1, 256);
    if let Some(rgba) = decode_png_rgba(data) {
        return Some(rgba_to_icon(&rgba, cap));
    }
    if let Some(rgba) = decode_ico_rgba(data, cap) {
        return Some(rgba_to_icon(&rgba, cap));
    }
    None
}

/// Raw straight-RGBA8 image buffer produced by [`decode_png_rgba`] or [`decode_ico_rgba`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaBuffer {
    pub width: u32,
    pub height: u32,
    /// `width * height * 4` bytes in `R, G, B, A` order.
    pub bytes: Vec<u8>,
}

fn rgba_to_icon(rgba: &RgbaBuffer, max_side: u32) -> IconImage {
    let mut pixels = Vec::with_capacity((rgba.width * rgba.height) as usize);
    for chunk in rgba.bytes.as_chunks::<4>().0 {
        pixels.push(
            ((chunk[3] as u32) << 24)
                | ((chunk[0] as u32) << 16)
                | ((chunk[1] as u32) << 8)
                | (chunk[2] as u32),
        );
    }
    let img = IconImage {
        width: rgba.width,
        height: rgba.height,
        pixels,
    };
    if img.width > max_side || img.height > max_side {
        img.scaled(max_side)
    } else {
        img
    }
}

/// Decode a Windows `.ico` container into an [`RgbaBuffer`].
pub fn decode_ico_rgba(data: &[u8], preferred_side: u32) -> Option<RgbaBuffer> {
    if data.len() < 6 {
        return None;
    }
    let reserved = le16(&data[0..2]);
    let kind = le16(&data[2..4]);
    let count = le16(&data[4..6]) as usize;
    if reserved != 0 || kind != 1 || count == 0 || count > 64 {
        return None;
    }
    if data.len() < 6 + count * 16 {
        return None;
    }
    let mut best: Option<(u32, RgbaBuffer)> = None;
    for i in 0..count {
        let off = 6 + i * 16;
        let w = if data[off] == 0 {
            256u32
        } else {
            data[off] as u32
        };
        let bytes_in_res = le32(&data[off + 8..off + 12]) as usize;
        let img_offset = le32(&data[off + 12..off + 16]) as usize;
        let Some(end) = img_offset.checked_add(bytes_in_res) else {
            continue;
        };
        if end > data.len() {
            continue;
        }
        let slice = &data[img_offset..end];
        let decoded = decode_png_rgba(slice).or_else(|| decode_ico_dib32(slice));
        if let Some(buf) = decoded {
            let score = if w >= preferred_side {
                1000u32.saturating_sub(w - preferred_side)
            } else {
                w
            };
            let take = match &best {
                None => true,
                Some((best_score, _)) => score > *best_score,
            };
            if take {
                best = Some((score, buf));
            }
        }
    }
    best.map(|(_, buf)| buf)
}

/// Decode an uncompressed 32-bit BGRA BMP/DIB frame inside an `.ico` entry.
fn decode_ico_dib32(slice: &[u8]) -> Option<RgbaBuffer> {
    if slice.len() < 40 {
        return None;
    }
    let hdr_size = le32(&slice[0..4]) as usize;
    if hdr_size < 40 || hdr_size > slice.len() {
        return None;
    }
    let width = le32(&slice[4..8]);
    let raw_height = le32(&slice[8..12]);
    let planes = le16(&slice[12..14]);
    let bpp = le16(&slice[14..16]);
    let compression = le32(&slice[16..20]);
    // In `.ico` DIBs, biHeight is doubled (XOR + AND mask).
    let height = raw_height / 2;
    if planes != 1
        || bpp != 32
        || compression != 0
        || width == 0
        || height == 0
        || width > 512
        || height > 512
    {
        return None;
    }
    let pixel_bytes = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    let pixel_end = hdr_size.checked_add(pixel_bytes)?;
    if pixel_end > slice.len() {
        return None;
    }
    let src = &slice[hdr_size..pixel_end];
    let mut bytes = vec![0u8; pixel_bytes];
    let row_stride = width as usize * 4;
    // Bottom-up DIB rows -> top-down RGBA.
    for y in 0..height as usize {
        let src_row = (height as usize - 1 - y) * row_stride;
        let dst_row = y * row_stride;
        for x in 0..width as usize {
            let s = src_row + x * 4;
            let d = dst_row + x * 4;
            bytes[d] = src[s + 2]; // R
            bytes[d + 1] = src[s + 1]; // G
            bytes[d + 2] = src[s]; // B
            bytes[d + 3] = src[s + 3]; // A
        }
    }
    Some(RgbaBuffer {
        width,
        height,
        bytes,
    })
}

/// Decode an 8-bit non-interlaced PNG image into straight RGBA8 pixels.
///
/// Pure `no_std` + `alloc` implementation supporting colour types 0 (greyscale),
/// 2 (RGB), 3 (indexed palette + optional `tRNS`), 4 (greyscale+alpha), and 6 (RGBA).
pub fn decode_png_rgba(data: &[u8]) -> Option<RgbaBuffer> {
    const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    if data.len() < 8 || data[..8] != SIGNATURE {
        return None;
    }
    let mut pos = 8;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut colour = 0u8;
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut alpha_table: Vec<u8> = Vec::new();
    let mut idat: Vec<u8> = Vec::new();
    let mut saw_header = false;
    while pos + 8 <= data.len() {
        let length = be32(&data[pos..]) as usize;
        let kind = &data[pos + 4..pos + 8];
        let body_start = pos + 8;
        let body_end = body_start.checked_add(length)?;
        let next_pos = body_end.checked_add(4)?;
        if next_pos > data.len() {
            return None;
        }
        let body = &data[body_start..body_end];
        match kind {
            b"IHDR" => {
                if body.len() < 13 {
                    return None;
                }
                width = be32(body);
                height = be32(&body[4..]);
                colour = body[9];
                let compression = body[10];
                let filter = body[11];
                let interlace = body[12];
                if width == 0
                    || height == 0
                    || width > 1024
                    || height > 1024
                    || compression != 0
                    || filter != 0
                    || interlace != 0
                    || body[8] != 8
                {
                    return None;
                }
                if !matches!(colour, 0 | 2 | 3 | 4 | 6) {
                    return None;
                }
                saw_header = true;
            }
            b"PLTE" => {
                if !body.len().is_multiple_of(3) {
                    return None;
                }
                palette = body.as_chunks::<3>().0.to_vec();
            }
            b"tRNS" => {
                alpha_table = body.to_vec();
            }
            b"IDAT" => idat.extend_from_slice(body),
            b"IEND" => break,
            _ => {}
        }
        pos = next_pos;
    }
    if !saw_header || idat.is_empty() {
        return None;
    }
    let channels: usize = match colour {
        0 | 3 => 1,
        4 => 2,
        2 => 3,
        6 => 4,
        _ => return None,
    };
    let stride = (width as usize).checked_mul(channels)?;
    let expected = (stride + 1).checked_mul(height as usize)?;
    let raw = inflate_capped(&idat, expected)?;
    if raw.len() < expected {
        return None;
    }
    let rows = unfilter(&raw, stride, height as usize, channels)?;
    let mut bytes = Vec::with_capacity((width as usize) * (height as usize) * 4);
    for row in 0..height as usize {
        let line = &rows[row * stride..row * stride + stride];
        for col in 0..width as usize {
            let px = &line[col * channels..col * channels + channels];
            let (r, g, b, a) = match colour {
                0 => (px[0], px[0], px[0], 255),
                2 => (px[0], px[1], px[2], 255),
                3 => {
                    let index = px[0] as usize;
                    let [r, g, b] = *palette.get(index)?;
                    (r, g, b, alpha_table.get(index).copied().unwrap_or(255))
                }
                4 => (px[0], px[0], px[0], px[1]),
                _ => (px[0], px[1], px[2], px[3]),
            };
            bytes.extend_from_slice(&[r, g, b, a]);
        }
    }
    Some(RgbaBuffer {
        width,
        height,
        bytes,
    })
}

fn unfilter(raw: &[u8], stride: usize, height: usize, bpp: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(stride * height);
    let mut previous = vec![0u8; stride];
    for row in 0..height {
        let at = row * (stride + 1);
        let filter = raw[at];
        let line = &raw[at + 1..at + 1 + stride];
        let mut current = Vec::with_capacity(stride);
        for i in 0..stride {
            let left = if i >= bpp { current[i - bpp] } else { 0 };
            let up = previous[i];
            let up_left = if i >= bpp { previous[i - bpp] } else { 0 };
            let value = match filter {
                0 => line[i],
                1 => line[i].wrapping_add(left),
                2 => line[i].wrapping_add(up),
                3 => line[i].wrapping_add(((left as u16 + up as u16) / 2) as u8),
                4 => line[i].wrapping_add(paeth(left, up, up_left)),
                _ => return None,
            };
            current.push(value);
        }
        out.extend_from_slice(&current);
        previous = current;
    }
    Some(out)
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = a as i32 + b as i32 - c as i32;
    let pa = (p - a as i32).abs();
    let pb = (p - b as i32).abs();
    let pc = (p - c as i32).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

fn inflate_capped(data: &[u8], max_out: usize) -> Option<Vec<u8>> {
    if data.len() < 2 {
        return None;
    }
    let cmf = data[0];
    let flg = data[1];
    if cmf & 0x0f != 8 || (flg & 0x20) != 0 {
        return None;
    }
    if !(cmf as u16 * 256 + flg as u16).is_multiple_of(31) {
        return None;
    }
    inflate_raw_capped(&data[2..], max_out)
}

/// Inflate a raw RFC 1951 DEFLATE stream (without zlib header), rejecting output beyond `max_out`.
pub(crate) fn inflate_raw_capped(data: &[u8], max_out: usize) -> Option<Vec<u8>> {
    let mut bits = BitReader::new(data);
    inflate_blocks(&mut bits, max_out)
}

fn inflate_blocks(bits: &mut BitReader<'_>, max_out: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let last = bits.bits(1)?;
        let kind = bits.bits(2)?;
        match kind {
            0 => {
                bits.align();
                let len = bits.bits(16)? as usize;
                let check = bits.bits(16)? as usize;
                if len != !check & 0xffff || len > max_out.saturating_sub(out.len()) {
                    return None;
                }
                for _ in 0..len {
                    out.push(bits.byte()?);
                }
            }
            1 => {
                let (lit, dist) = fixed_tables();
                inflate_codes(bits, &lit, &dist, &mut out, max_out)?;
            }
            2 => {
                let (lit, dist) = dynamic_tables(bits)?;
                inflate_codes(bits, &lit, &dist, &mut out, max_out)?;
            }
            _ => return None,
        }
        if last == 1 {
            return Some(out);
        }
    }
}

type Table = Vec<(u8, u16)>;

fn table_from_lengths(lengths: &[u8]) -> Option<Table> {
    let mut count = [0u16; 16];
    for len in lengths {
        if *len > 15 {
            return None;
        }
        if *len > 0 {
            count[*len as usize] += 1;
        }
    }
    let mut next = [0u16; 16];
    let mut code = 0u16;
    for len in 1..16 {
        code = (code + count[len - 1]) << 1;
        next[len] = code;
    }
    let mut table = Vec::with_capacity(lengths.len());
    for len in lengths {
        if *len == 0 {
            table.push((0, 0));
            continue;
        }
        let assigned = next[*len as usize];
        next[*len as usize] += 1;
        table.push((*len, assigned));
    }
    Some(table)
}

fn inflate_codes(
    bits: &mut BitReader<'_>,
    lit: &Table,
    dist: &Table,
    out: &mut Vec<u8>,
    max_out: usize,
) -> Option<()> {
    const LENGTH_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LENGTH_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];
    loop {
        let symbol = decode_symbol(bits, lit)?;
        if symbol < 256 {
            if out.len() >= max_out {
                return None;
            }
            out.push(symbol as u8);
            continue;
        }
        if symbol == 256 {
            return Some(());
        }
        let index = (symbol - 257) as usize;
        if index >= LENGTH_BASE.len() {
            return None;
        }
        let length = LENGTH_BASE[index] as usize
            + bits.bits(LENGTH_EXTRA[index] as u32).unwrap_or(0) as usize;
        if length > max_out.saturating_sub(out.len()) {
            return None;
        }
        let dsym = decode_symbol(bits, dist)? as usize;
        if dsym >= DIST_BASE.len() {
            return None;
        }
        let back =
            DIST_BASE[dsym] as usize + bits.bits(DIST_EXTRA[dsym] as u32).unwrap_or(0) as usize;
        if back == 0 || back > out.len() {
            return None;
        }
        let start = out.len() - back;
        for i in 0..length {
            let byte = out[start + i];
            out.push(byte);
        }
    }
}

fn decode_symbol(bits: &mut BitReader<'_>, table: &Table) -> Option<u16> {
    let mut code = 0u16;
    let mut first = 0u16;
    for len in 1..=15u32 {
        code |= bits.bits(1)? as u16;
        let count = table.iter().filter(|(l, _)| *l as u32 == len).count() as u16;
        if code >= first && code - first < count {
            for (symbol, (l, c)) in table.iter().enumerate() {
                if *l as u32 == len && *c == code {
                    return Some(symbol as u16);
                }
            }
        }
        first = (first + count) << 1;
        code <<= 1;
    }
    None
}

fn fixed_tables() -> (Table, Table) {
    let mut lit_lengths = [0u8; 288];
    for (i, slot) in lit_lengths.iter_mut().enumerate() {
        *slot = match i {
            0..=143 => 8,
            144..=255 => 9,
            256..=279 => 7,
            _ => 8,
        };
    }
    let dist_lengths = [5u8; 30];
    (
        table_from_lengths(&lit_lengths).unwrap_or_default(),
        table_from_lengths(&dist_lengths).unwrap_or_default(),
    )
}

fn dynamic_tables(bits: &mut BitReader<'_>) -> Option<(Table, Table)> {
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let hlit = bits.bits(5)? as usize + 257;
    let hdist = bits.bits(5)? as usize + 1;
    let hclen = bits.bits(4)? as usize + 4;
    let mut code_lengths = [0u8; 19];
    for slot in ORDER.iter().take(hclen) {
        code_lengths[*slot] = bits.bits(3)? as u8;
    }
    let code_table = table_from_lengths(&code_lengths)?;
    let total_syms = hlit + hdist;
    let mut lengths = Vec::with_capacity(total_syms);
    while lengths.len() < total_syms {
        let symbol = decode_symbol(bits, &code_table)?;
        match symbol {
            0..=15 => lengths.push(symbol as u8),
            16 => {
                let previous = *lengths.last()?;
                let repeat = 3 + bits.bits(2)? as usize;
                if repeat > total_syms - lengths.len() {
                    return None;
                }
                for _ in 0..repeat {
                    lengths.push(previous);
                }
            }
            17 => {
                let repeat = 3 + bits.bits(3)? as usize;
                if repeat > total_syms - lengths.len() {
                    return None;
                }
                lengths.resize(lengths.len() + repeat, 0);
            }
            18 => {
                let repeat = 11 + bits.bits(7)? as usize;
                if repeat > total_syms - lengths.len() {
                    return None;
                }
                lengths.resize(lengths.len() + repeat, 0);
            }
            _ => return None,
        }
    }
    if lengths.len() != hlit + hdist {
        return None;
    }
    let lit = table_from_lengths(&lengths[..hlit])?;
    let dist = table_from_lengths(&lengths[hlit..])?;
    Some((lit, dist))
}

struct BitReader<'a> {
    data: &'a [u8],
    at: usize,
    bit: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> BitReader<'a> {
        BitReader {
            data,
            at: 0,
            bit: 0,
        }
    }

    fn bits(&mut self, count: u32) -> Option<u32> {
        let mut value = 0u32;
        for i in 0..count {
            let byte = *self.data.get(self.at)?;
            let bit = (byte >> (self.bit % 8)) & 1;
            value |= (bit as u32) << i;
            self.bit += 1;
            if self.bit.is_multiple_of(8) {
                self.at += 1;
            }
        }
        Some(value)
    }

    fn align(&mut self) {
        if !self.bit.is_multiple_of(8) {
            self.at += 1;
        }
        self.bit = 0;
    }

    fn byte(&mut self) -> Option<u8> {
        let byte = *self.data.get(self.at)?;
        self.at += 1;
        Some(byte)
    }
}

fn be32(bytes: &[u8]) -> u32 {
    ((bytes[0] as u32) << 24)
        | ((bytes[1] as u32) << 16)
        | ((bytes[2] as u32) << 8)
        | bytes[3] as u32
}

fn le16(bytes: &[u8]) -> u16 {
    (bytes[0] as u16) | ((bytes[1] as u16) << 8)
}

fn le32(bytes: &[u8]) -> u32 {
    (bytes[0] as u32)
        | ((bytes[1] as u32) << 8)
        | ((bytes[2] as u32) << 16)
        | ((bytes[3] as u32) << 24)
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        let mut crc_in = Vec::with_capacity(4 + body.len());
        crc_in.extend_from_slice(kind);
        crc_in.extend_from_slice(body);
        out.extend_from_slice(&crc32(&crc_in).to_be_bytes());
    }

    fn make_2x2_png() -> Vec<u8> {
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&2u32.to_be_bytes());
        ihdr.extend_from_slice(&2u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        push_chunk(&mut out, b"IHDR", &ihdr);
        // Uncompressed stored deflate block inside zlib stream.
        let raw = [
            0u8, 255, 0, 0, 255, 0, 255, 0, 255, // row 0: red, green
            0u8, 0, 0, 255, 255, 255, 255, 255, 128, // row 1: blue, half-white
        ];
        let mut zlib = vec![0x78, 0x01, 0x01];
        let len = raw.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(&raw);
        zlib.extend_from_slice(&[0, 0, 0, 0]);
        push_chunk(&mut out, b"IDAT", &zlib);
        push_chunk(&mut out, b"IEND", &[]);
        out
    }

    #[test]
    fn icon_slots_and_styles_roundtrip() {
        assert_eq!(IconSlot::ALL.len(), IconSlot::COUNT);
        for (i, &slot) in IconSlot::ALL.iter().enumerate() {
            assert_eq!(slot.index(), i);
            assert_eq!(IconSlot::named(slot.name()), Some(slot));
            assert_eq!(IconSlot::named(slot.setting_key()), Some(slot));
        }
        for &style in IconStyle::ALL {
            assert_eq!(IconStyle::named(style.name()), Some(style));
        }
        assert_eq!(IconStyle::named("none"), Some(IconStyle::Hidden));
        assert_eq!(IconStyle::named("outline"), Some(IconStyle::Minimal));
    }

    #[test]
    fn png_and_ico_decoders_produce_argb_pixels() {
        let png = make_2x2_png();
        let img = decode_icon_image(&png, 16).expect("2x2 png decodes");
        assert_eq!(img.width, 2);
        assert_eq!(img.height, 2);
        assert_eq!(img.pixels[0], 0xffff_0000);
        assert_eq!(img.pixels[1], 0xff00_ff00);
        assert_eq!(img.pixels[2], 0xff00_00ff);
        assert_eq!(img.pixels[3], 0x80ff_ffff);

        // Wrap the PNG inside an `.ico` header and verify ICO decoding too.
        let mut ico = vec![0, 0, 1, 0, 1, 0];
        let offset = 6 + 16u32;
        ico.extend_from_slice(&[2, 2, 0, 0, 1, 0, 32, 0]);
        ico.extend_from_slice(&(png.len() as u32).to_le_bytes());
        ico.extend_from_slice(&offset.to_le_bytes());
        ico.extend_from_slice(&png);
        let from_ico = decode_icon_image(&ico, 16).expect("png-in-ico decodes");
        assert_eq!(from_ico, img);

        // Downscale test.
        let scaled = img.scaled(1);
        assert_eq!(scaled.width, 1);
        assert_eq!(scaled.height, 1);
        assert_ne!(scaled.pixels[0] >> 24, 0);
    }

    #[test]
    fn resolved_icons_prefers_extension_over_slot() {
        let mut resolved = ResolvedIcons::default();
        resolved.slots[IconSlot::Document.index()] =
            Some(CustomIconSpec::Glyph(String::from("DOC")));
        resolved.extensions.insert(
            String::from("rs"),
            CustomIconSpec::Glyph(String::from("RS")),
        );
        assert_eq!(
            resolved.for_row(IconKind::Document, "main.rs"),
            Some(&CustomIconSpec::Glyph(String::from("RS")))
        );
        assert_eq!(
            resolved.for_row(IconKind::Document, "notes.txt"),
            Some(&CustomIconSpec::Glyph(String::from("DOC")))
        );
        assert_eq!(resolved.for_row(IconKind::Folder, "main.rs"), None);
    }
}
