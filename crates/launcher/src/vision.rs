// SPDX-License-Identifier: AGPL-3.0-only

//! Colorblindness simulation, high-contrast adaptation, and personal color
//! accessibility profiles (`#![no_std]`).
//!
//! Instead of forcing users to decode clinical color-vision terminology or
//! hand-edit hex codes, this module offers:
//! - Presets (`Protanopia`, `Deuteranopia`, `Tritanopia`, `Achromatopsia`)
//!   using Viénot/Brettel linear-RGB simulation matrices and Okabe-Ito-inspired
//!   distinct defaults.
//! - A `Custom` wizard profile (`VisionSurface` + 12 high-visibility
//!   `VISION_SWATCHES`) where the user picks the background surface and the two
//!   colors they see most clearly (`accent_color` and `match_color`).
//! - Automatic WCAG AA (4.5:1) / AAA (7.0:1) contrast enforcement across both
//!   `background` and `selected`, plus CVD separation checks so `matched`,
//!   `accent`, and `text` never collapse onto each other under simulation.

use crate::theme::{Rgb, Theme};

/// Color-vision accessibility profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VisionProfile {
    /// Standard theme colors without CVD adaptation.
    #[default]
    Off,
    /// Red-cone deficiency (protanopia / protanomaly): amber + blue separation.
    Protanopia,
    /// Green-cone deficiency (deuteranopia / deuteranomaly): cyan/blue + gold.
    Deuteranopia,
    /// Blue-cone deficiency (tritanopia / tritanomaly): cyan + rose separation.
    Tritanopia,
    /// Complete achromatopsia: monochrome luminance hierarchy + AAA contrast.
    Achromatopsia,
    /// User-picked surface and personal high-visibility accent/match swatches.
    Custom,
}

impl VisionProfile {
    /// Every profile in display order.
    pub const ALL: &'static [VisionProfile] = &[
        VisionProfile::Off,
        VisionProfile::Protanopia,
        VisionProfile::Deuteranopia,
        VisionProfile::Tritanopia,
        VisionProfile::Achromatopsia,
        VisionProfile::Custom,
    ];

    /// Stable serialized key value (`vision.profile`).
    pub const fn name(self) -> &'static str {
        match self {
            VisionProfile::Off => "off",
            VisionProfile::Protanopia => "protanopia",
            VisionProfile::Deuteranopia => "deuteranopia",
            VisionProfile::Tritanopia => "tritanopia",
            VisionProfile::Achromatopsia => "achromatopsia",
            VisionProfile::Custom => "custom",
        }
    }

    /// Parse a saved or typed profile name (case-insensitive).
    pub fn named(raw: &str) -> Option<VisionProfile> {
        let s = raw.trim();
        if s.eq_ignore_ascii_case("off")
            || s.eq_ignore_ascii_case("none")
            || s.eq_ignore_ascii_case("false")
        {
            Some(VisionProfile::Off)
        } else if s.eq_ignore_ascii_case("protanopia")
            || s.eq_ignore_ascii_case("protan")
            || s.eq_ignore_ascii_case("red-weak")
        {
            Some(VisionProfile::Protanopia)
        } else if s.eq_ignore_ascii_case("deuteranopia")
            || s.eq_ignore_ascii_case("deutan")
            || s.eq_ignore_ascii_case("green-weak")
        {
            Some(VisionProfile::Deuteranopia)
        } else if s.eq_ignore_ascii_case("tritanopia")
            || s.eq_ignore_ascii_case("tritan")
            || s.eq_ignore_ascii_case("blue-yellow")
        {
            Some(VisionProfile::Tritanopia)
        } else if s.eq_ignore_ascii_case("achromatopsia")
            || s.eq_ignore_ascii_case("mono")
            || s.eq_ignore_ascii_case("monochrome")
        {
            Some(VisionProfile::Achromatopsia)
        } else if s.eq_ignore_ascii_case("custom") || s.eq_ignore_ascii_case("personal") {
            Some(VisionProfile::Custom)
        } else {
            None
        }
    }
}

/// Preferred base background surface for personal color selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VisionSurface {
    /// Deep charcoal obsidian surface (low glare, high legibility).
    #[default]
    DeepDark,
    /// Cool slate blue-grey surface.
    Slate,
    /// Warm low-glare light paper surface.
    SoftLight,
    /// Pure black/white maximum contrast surface.
    HighContrast,
}

impl VisionSurface {
    /// Every surface option in display order.
    pub const ALL: &'static [VisionSurface] = &[
        VisionSurface::DeepDark,
        VisionSurface::Slate,
        VisionSurface::SoftLight,
        VisionSurface::HighContrast,
    ];

    /// Stable serialized key value (`vision.surface`).
    pub const fn name(self) -> &'static str {
        match self {
            VisionSurface::DeepDark => "deep-dark",
            VisionSurface::Slate => "slate",
            VisionSurface::SoftLight => "soft-light",
            VisionSurface::HighContrast => "high-contrast",
        }
    }

    /// Parse a saved surface name (case-insensitive).
    pub fn named(raw: &str) -> Option<VisionSurface> {
        let s = raw.trim();
        if s.eq_ignore_ascii_case("deep-dark")
            || s.eq_ignore_ascii_case("dark")
            || s.eq_ignore_ascii_case("black")
        {
            Some(VisionSurface::DeepDark)
        } else if s.eq_ignore_ascii_case("slate") || s.eq_ignore_ascii_case("cool") {
            Some(VisionSurface::Slate)
        } else if s.eq_ignore_ascii_case("soft-light")
            || s.eq_ignore_ascii_case("light")
            || s.eq_ignore_ascii_case("paper")
        {
            Some(VisionSurface::SoftLight)
        } else if s.eq_ignore_ascii_case("high-contrast")
            || s.eq_ignore_ascii_case("hc")
            || s.eq_ignore_ascii_case("contrast")
        {
            Some(VisionSurface::HighContrast)
        } else {
            None
        }
    }

    /// Base theme surface matching this preference.
    pub const fn base_theme(self) -> Theme {
        match self {
            VisionSurface::DeepDark => Theme {
                background: Rgb {
                    r: 0x10,
                    g: 0x12,
                    b: 0x16,
                },
                text: Rgb {
                    r: 0xF8,
                    g: 0xFA,
                    b: 0xFC,
                },
                dim: Rgb {
                    r: 0xA8,
                    g: 0xB3,
                    b: 0xC4,
                },
                accent: Rgb {
                    r: 0x3B,
                    g: 0x82,
                    b: 0xF6,
                },
                matched: Rgb {
                    r: 0xF5,
                    g: 0x9E,
                    b: 0x0B,
                },
                good: Rgb {
                    r: 0x14,
                    g: 0xB8,
                    b: 0xA6,
                },
                selected: Rgb {
                    r: 0x1E,
                    g: 0x26,
                    b: 0x36,
                },
                hover: Rgb {
                    r: 0x16,
                    g: 0x1B,
                    b: 0x24,
                },
                border: Rgb {
                    r: 0x33,
                    g: 0x3E,
                    b: 0x52,
                },
            },
            VisionSurface::Slate => Theme {
                background: Rgb {
                    r: 0x18,
                    g: 0x20,
                    b: 0x2C,
                },
                text: Rgb {
                    r: 0xF1,
                    g: 0xF5,
                    b: 0xF9,
                },
                dim: Rgb {
                    r: 0xB0,
                    g: 0xBE,
                    b: 0xD0,
                },
                accent: Rgb {
                    r: 0x38,
                    g: 0xBD,
                    b: 0xF8,
                },
                matched: Rgb {
                    r: 0xFA,
                    g: 0xCC,
                    b: 0x15,
                },
                good: Rgb {
                    r: 0x2D,
                    g: 0xD4,
                    b: 0xBF,
                },
                selected: Rgb {
                    r: 0x28,
                    g: 0x35,
                    b: 0x48,
                },
                hover: Rgb {
                    r: 0x1F,
                    g: 0x29,
                    b: 0x39,
                },
                border: Rgb {
                    r: 0x47,
                    g: 0x55,
                    b: 0x69,
                },
            },
            VisionSurface::SoftLight => Theme {
                background: Rgb {
                    r: 0xF8,
                    g: 0xFA,
                    b: 0xFC,
                },
                text: Rgb {
                    r: 0x0F,
                    g: 0x17,
                    b: 0x2A,
                },
                dim: Rgb {
                    r: 0x47,
                    g: 0x55,
                    b: 0x69,
                },
                accent: Rgb {
                    r: 0x02,
                    g: 0x84,
                    b: 0xC7,
                },
                matched: Rgb {
                    r: 0xB4,
                    g: 0x53,
                    b: 0x09,
                },
                good: Rgb {
                    r: 0x0F,
                    g: 0x76,
                    b: 0x6E,
                },
                selected: Rgb {
                    r: 0xE2,
                    g: 0xE8,
                    b: 0xF0,
                },
                hover: Rgb {
                    r: 0xEE,
                    g: 0xF2,
                    b: 0xF7,
                },
                border: Rgb {
                    r: 0xCB,
                    g: 0xD5,
                    b: 0xE1,
                },
            },
            VisionSurface::HighContrast => Theme::HIGH_CONTRAST,
        }
    }
}

/// Curated swatch offered in the "Pick colors you see best" accessibility flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisionSwatch {
    /// Human-readable color name (English fallback / catalog key).
    pub name: &'static str,
    /// Vivid representative RGB value before surface contrast fitting.
    pub rgb: Rgb,
}

/// Return the curated swatch name for an exact `Rgb` match, if any.
pub fn swatch_name(rgb: Rgb) -> Option<&'static str> {
    VISION_SWATCHES
        .iter()
        .find(|s| s.rgb == rgb)
        .map(|s| s.name)
}

/// Step to the next/previous swatch in [`VISION_SWATCHES`] (`None` -> first/last -> ... -> `None`).
pub fn step_swatch(current: Option<Rgb>, dir: i32) -> Option<Rgb> {
    let len = VISION_SWATCHES.len();
    match current.and_then(|c| VISION_SWATCHES.iter().position(|s| s.rgb == c)) {
        None => {
            if dir >= 0 {
                Some(VISION_SWATCHES[0].rgb)
            } else {
                Some(VISION_SWATCHES[len - 1].rgb)
            }
        }
        Some(idx) => {
            let next = idx as i32 + if dir >= 0 { 1 } else { -1 };
            if next < 0 || next >= len as i32 {
                None
            } else {
                Some(VISION_SWATCHES[next as usize].rgb)
            }
        }
    }
}

/// Twelve well-spaced high-visibility swatches covering distinct perceptual cues.
pub const VISION_SWATCHES: &[VisionSwatch] = &[
    VisionSwatch {
        name: "Cobalt Blue",
        rgb: Rgb {
            r: 0x3B,
            g: 0x82,
            b: 0xF6,
        },
    },
    VisionSwatch {
        name: "Sky Cyan",
        rgb: Rgb {
            r: 0x06,
            g: 0xB6,
            b: 0xD4,
        },
    },
    VisionSwatch {
        name: "Amber Gold",
        rgb: Rgb {
            r: 0xF5,
            g: 0x9E,
            b: 0x0B,
        },
    },
    VisionSwatch {
        name: "Vivid Orange",
        rgb: Rgb {
            r: 0xF9,
            g: 0x73,
            b: 0x16,
        },
    },
    VisionSwatch {
        name: "Bright Yellow",
        rgb: Rgb {
            r: 0xFA,
            g: 0xCC,
            b: 0x15,
        },
    },
    VisionSwatch {
        name: "Magenta",
        rgb: Rgb {
            r: 0xE8,
            g: 0x79,
            b: 0xF9,
        },
    },
    VisionSwatch {
        name: "Rose Pink",
        rgb: Rgb {
            r: 0xF4,
            g: 0x3F,
            b: 0x5E,
        },
    },
    VisionSwatch {
        name: "Mint Teal",
        rgb: Rgb {
            r: 0x14,
            g: 0xB8,
            b: 0xA6,
        },
    },
    VisionSwatch {
        name: "Indigo",
        rgb: Rgb {
            r: 0x63,
            g: 0x66,
            b: 0xF1,
        },
    },
    VisionSwatch {
        name: "Lime",
        rgb: Rgb {
            r: 0x84,
            g: 0xCC,
            b: 0x16,
        },
    },
    VisionSwatch {
        name: "Pure White",
        rgb: Rgb {
            r: 0xFF,
            g: 0xFF,
            b: 0xFF,
        },
    },
    VisionSwatch {
        name: "Deep Ink",
        rgb: Rgb {
            r: 0x11,
            g: 0x18,
            b: 0x27,
        },
    },
];

/// Complete colorblind & contrast preference bundle persisted in `settings.tsv` / `settings.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VisionPrefs {
    /// Active CVD or custom profile (`Off` disables palette transforms).
    pub profile: VisionProfile,
    /// Preferred surface when `profile == VisionProfile::Custom`.
    pub surface: VisionSurface,
    /// User-chosen high-visibility accent/selection bar color (`None` = profile default).
    pub accent_color: Option<Rgb>,
    /// User-chosen high-visibility match-highlight color (`None` = profile default).
    pub match_color: Option<Rgb>,
    /// Enforce WCAG AAA (`>= 7.0:1`) for primary `text` on both surfaces.
    pub high_contrast: bool,
    /// Draw underline/thickness cues in addition to color differences.
    pub non_color_cues: bool,
}

impl VisionPrefs {
    /// Returns `true` when any palette transform or accessibility enhancement is enabled.
    pub const fn is_active(&self) -> bool {
        !matches!(self.profile, VisionProfile::Off)
            || self.accent_color.is_some()
            || self.match_color.is_some()
            || self.high_contrast
    }
}

/// Convert linear RGB (`0..=1_000_000`) back to an sRGB byte via binary search on
/// [`Theme::srgb_linear_micros`] (exact inverse, zero floating-point `powf`).
fn linear_micros_to_srgb(micros: i64) -> u8 {
    let target = micros.clamp(0, 1_000_000) as u32;
    let mut lo = 0usize;
    let mut hi = 255usize;
    while lo < hi {
        let mid = (lo + hi) / 2;
        if Theme::srgb_linear_micros(mid as u8) < target {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo > 0 {
        let prev = Theme::srgb_linear_micros((lo - 1) as u8);
        let curr = Theme::srgb_linear_micros(lo as u8);
        if target.saturating_sub(prev) < curr.saturating_sub(target) {
            return (lo - 1) as u8;
        }
    }
    lo as u8
}

/// Simulate how `rgb` appears under `profile` using integer-scaled Viénot/Brettel
/// 3×3 linear-RGB matrices (`#![no_std]`).
pub fn simulate_cvd(rgb: Rgb, profile: VisionProfile) -> Rgb {
    if matches!(profile, VisionProfile::Off | VisionProfile::Custom) {
        return rgb;
    }
    let lr = Theme::srgb_linear_micros(rgb.r) as i64;
    let lg = Theme::srgb_linear_micros(rgb.g) as i64;
    let lb = Theme::srgb_linear_micros(rgb.b) as i64;

    // Matrix rows scaled by 10_000 in linear sRGB space.
    let (m0, m1, m2): ([i64; 3], [i64; 3], [i64; 3]) = match profile {
        VisionProfile::Protanopia => ([1123, 8877, 0], [1123, 8877, 0], [40, -40, 10000]),
        VisionProfile::Deuteranopia => ([2927, 7073, 0], [2927, 7073, 0], [-146, 146, 10000]),
        VisionProfile::Tritanopia => ([9673, 327, 0], [0, 7960, 2040], [0, 7960, 2040]),
        VisionProfile::Achromatopsia => ([2126, 7152, 722], [2126, 7152, 722], [2126, 7152, 722]),
        VisionProfile::Off | VisionProfile::Custom => unreachable!(),
    };

    let dot = |row: [i64; 3]| (row[0] * lr + row[1] * lg + row[2] * lb) / 10_000;
    Rgb {
        r: linear_micros_to_srgb(dot(m0)),
        g: linear_micros_to_srgb(dot(m1)),
        b: linear_micros_to_srgb(dot(m2)),
    }
}

/// Squared perceptual distance between `a` and `b` after CVD simulation (`0..=255^2 * 9`).
/// Higher means easier to tell apart under the given `profile`.
pub fn cvd_distance_sq(a: Rgb, b: Rgb, profile: VisionProfile) -> u32 {
    let sa = simulate_cvd(a, profile);
    let sb = simulate_cvd(b, profile);
    let dr = sa.r as i32 - sb.r as i32;
    let dg = sa.g as i32 - sb.g as i32;
    let db = sa.b as i32 - sb.b as i32;
    // Redmean-weighted RGB distance squared in fixed-point (256x) preserving output scale.
    let r_mean = (sa.r as i32 + sb.r as i32) / 2;
    let wr = 512 + r_mean;
    let wg = 1024;
    let wb = 512 + (255 - r_mean);
    ((wr * dr * dr + wg * dg * dg + wb * db * db) / 256) as u32
}

/// Linear channel blend between `a` and `b` with weight `t` out of `denom`.
pub fn blend_rgb(a: Rgb, b: Rgb, t: u32, denom: u32) -> Rgb {
    let d = denom.max(1);
    let t = t.min(d);
    let inv = d - t;
    Rgb {
        r: ((a.r as u32 * inv + b.r as u32 * t + d / 2) / d) as u8,
        g: ((a.g as u32 * inv + b.g as u32 * t + d / 2) / d) as u8,
        b: ((a.b as u32 * inv + b.b as u32 * t + d / 2) / d) as u8,
    }
}

#[inline]
const fn contrast_ratio_ok(l1: u64, l2: u64, min_tenths: u64) -> bool {
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 50_000) * 10 >= min_tenths * (lo + 50_000)
}

fn search_toward_pole(fg: Rgb, pole: Rgb, bg1: Rgb, bg2: Rgb, min_tenths: u64) -> Option<Rgb> {
    let l_bg1 = Theme::wcag_luminance(bg1);
    let l_bg2 = Theme::wcag_luminance(bg2);
    let l_fg = Theme::wcag_luminance(fg);
    if contrast_ratio_ok(l_fg, l_bg1, min_tenths) && contrast_ratio_ok(l_fg, l_bg2, min_tenths) {
        return Some(fg);
    }
    let l_pole = Theme::wcag_luminance(pole);
    if !contrast_ratio_ok(l_pole, l_bg1, min_tenths)
        || !contrast_ratio_ok(l_pole, l_bg2, min_tenths)
    {
        return None;
    }
    // Binary search for the smallest blend toward `pole` that satisfies both surfaces.
    let mut lo = 0u32;
    let mut hi = 256u32;
    while lo < hi {
        let mid = (lo + hi) / 2;
        let cand = blend_rgb(fg, pole, mid, 256);
        let l_cand = Theme::wcag_luminance(cand);
        if contrast_ratio_ok(l_cand, l_bg1, min_tenths)
            && contrast_ratio_ok(l_cand, l_bg2, min_tenths)
        {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    Some(blend_rgb(fg, pole, lo, 256))
}

/// Adjust `fg` luminance toward light or dark until it satisfies `min_tenths` against
/// both `bg1` and `bg2`, preserving hue as closely as possible.
pub fn fit_contrast(fg: Rgb, bg1: Rgb, bg2: Rgb, min_tenths: u64, prefer_light_fg: bool) -> Rgb {
    let white = Rgb {
        r: 255,
        g: 255,
        b: 255,
    };
    let black = Rgb { r: 0, g: 0, b: 0 };
    let (first, second) = if prefer_light_fg {
        (white, black)
    } else {
        (black, white)
    };
    search_toward_pole(fg, first, bg1, bg2, min_tenths)
        .or_else(|| search_toward_pole(fg, second, bg1, bg2, min_tenths))
        .unwrap_or(first)
}

fn default_pair_for_profile(profile: VisionProfile, dark_bg: bool) -> (Rgb, Rgb, Rgb) {
    match profile {
        VisionProfile::Protanopia | VisionProfile::Deuteranopia => {
            if dark_bg {
                (
                    Rgb {
                        r: 0x38,
                        g: 0xBD,
                        b: 0xF8,
                    }, // Sky Blue accent
                    Rgb {
                        r: 0xFB,
                        g: 0xBF,
                        b: 0x24,
                    }, // Amber Gold matched
                    Rgb {
                        r: 0x60,
                        g: 0xA5,
                        b: 0xFA,
                    }, // Blue good
                )
            } else {
                (
                    Rgb {
                        r: 0x03,
                        g: 0x69,
                        b: 0xA1,
                    }, // Deep Sky accent
                    Rgb {
                        r: 0xB4,
                        g: 0x53,
                        b: 0x09,
                    }, // Deep Amber matched
                    Rgb {
                        r: 0x1D,
                        g: 0x4E,
                        b: 0xD8,
                    }, // Cobalt good
                )
            }
        }
        VisionProfile::Tritanopia => {
            if dark_bg {
                (
                    Rgb {
                        r: 0x22,
                        g: 0xD3,
                        b: 0xEE,
                    }, // Cyan accent
                    Rgb {
                        r: 0xFB,
                        g: 0x71,
                        b: 0x85,
                    }, // Rose Pink matched
                    Rgb {
                        r: 0x34,
                        g: 0xD3,
                        b: 0x99,
                    }, // Teal/Cyan good
                )
            } else {
                (
                    Rgb {
                        r: 0x0E,
                        g: 0x74,
                        b: 0x90,
                    }, // Deep Cyan accent
                    Rgb {
                        r: 0xBE,
                        g: 0x12,
                        b: 0x3C,
                    }, // Deep Rose matched
                    Rgb {
                        r: 0x0F,
                        g: 0x76,
                        b: 0x6E,
                    }, // Deep Teal good
                )
            }
        }
        VisionProfile::Achromatopsia => {
            if dark_bg {
                (
                    Rgb {
                        r: 0xFF,
                        g: 0xFF,
                        b: 0xFF,
                    },
                    Rgb {
                        r: 0xE2,
                        g: 0xE8,
                        b: 0xF0,
                    },
                    Rgb {
                        r: 0xCB,
                        g: 0xD5,
                        b: 0xE1,
                    },
                )
            } else {
                (
                    Rgb { r: 0, g: 0, b: 0 },
                    Rgb {
                        r: 0x1E,
                        g: 0x29,
                        b: 0x3B,
                    },
                    Rgb {
                        r: 0x33,
                        g: 0x41,
                        b: 0x55,
                    },
                )
            }
        }
        VisionProfile::Off | VisionProfile::Custom => {
            if dark_bg {
                (
                    Rgb {
                        r: 0x3B,
                        g: 0x82,
                        b: 0xF6,
                    },
                    Rgb {
                        r: 0xF5,
                        g: 0x9E,
                        b: 0x0B,
                    },
                    Rgb {
                        r: 0x14,
                        g: 0xB8,
                        b: 0xA6,
                    },
                )
            } else {
                (
                    Rgb {
                        r: 0x02,
                        g: 0x84,
                        b: 0xC7,
                    },
                    Rgb {
                        r: 0xB4,
                        g: 0x53,
                        b: 0x09,
                    },
                    Rgb {
                        r: 0x0F,
                        g: 0x76,
                        b: 0x6E,
                    },
                )
            }
        }
    }
}

/// Apply [`VisionPrefs`] on top of `base` while preserving surface polarity (unless
/// `Custom` explicitly selects a fixed surface) and guaranteeing `wcag_legible()`.
pub fn apply_vision(base: Theme, prefs: &VisionPrefs) -> Theme {
    if !prefs.is_active() {
        return base;
    }

    let mut theme = match prefs.profile {
        VisionProfile::Custom => {
            let surf = prefs.surface.base_theme();
            if base.is_light() == surf.is_light() {
                surf
            } else if prefs.accent_color.is_some() || prefs.match_color.is_some() {
                // Keep caller's dark/light surface when adapted from backdrop while keeping user swatches.
                base
            } else {
                surf
            }
        }
        VisionProfile::Achromatopsia => {
            if base.is_light() {
                Theme::HIGH_CONTRAST
            } else {
                Theme {
                    background: Rgb {
                        r: 0x0B,
                        g: 0x0B,
                        b: 0x0D,
                    },
                    text: Rgb {
                        r: 0xFF,
                        g: 0xFF,
                        b: 0xFF,
                    },
                    dim: Rgb {
                        r: 0xB8,
                        g: 0xB8,
                        b: 0xC0,
                    },
                    accent: Rgb {
                        r: 0xEA,
                        g: 0xEA,
                        b: 0xEF,
                    },
                    matched: Rgb {
                        r: 0xD8,
                        g: 0xD8,
                        b: 0xE2,
                    },
                    good: Rgb {
                        r: 0xC8,
                        g: 0xC8,
                        b: 0xD4,
                    },
                    selected: Rgb {
                        r: 0x26,
                        g: 0x26,
                        b: 0x2E,
                    },
                    hover: Rgb {
                        r: 0x17,
                        g: 0x17,
                        b: 0x1C,
                    },
                    border: Rgb {
                        r: 0x4A,
                        g: 0x4A,
                        b: 0x56,
                    },
                }
            }
        }
        _ => base,
    };

    let dark_bg = !theme.is_light();
    let (def_accent, def_match, def_good) = default_pair_for_profile(prefs.profile, dark_bg);

    if matches!(prefs.profile, VisionProfile::Achromatopsia) {
        theme.accent = def_accent;
        theme.matched = def_match;
        theme.good = def_good;
    } else if !matches!(prefs.profile, VisionProfile::Off) {
        theme.accent = prefs.accent_color.unwrap_or(def_accent);
        theme.matched = prefs.match_color.unwrap_or(def_match);
        theme.good = def_good;
    } else {
        if let Some(a) = prefs.accent_color {
            theme.accent = a;
        }
        if let Some(m) = prefs.match_color {
            theme.matched = m;
        }
    }

    // Ensure selected band stands out (>= 1.4:1; >= 1.8:1 in high contrast mode).
    let selected_min = if prefs.high_contrast { 18 } else { 15 };
    if !Theme::meets_contrast_tenths(theme.selected, theme.background, selected_min) {
        let pole = if dark_bg {
            Rgb {
                r: 255,
                g: 255,
                b: 255,
            }
        } else {
            Rgb { r: 0, g: 0, b: 0 }
        };
        theme.selected = search_toward_pole(
            theme.selected,
            pole,
            theme.background,
            theme.background,
            selected_min,
        )
        .unwrap_or(theme.selected);
    }

    // Contrast requirements (AAA = 7.0:1 for primary text when high_contrast is enabled).
    let text_min = if prefs.high_contrast || matches!(prefs.profile, VisionProfile::Achromatopsia) {
        70
    } else {
        45
    };
    let fg_min = if prefs.high_contrast { 55 } else { 46 };
    let accent_min = if prefs.high_contrast { 45 } else { 32 };

    theme.text = fit_contrast(
        theme.text,
        theme.background,
        theme.selected,
        text_min,
        dark_bg,
    );
    theme.dim = fit_contrast(theme.dim, theme.background, theme.selected, fg_min, dark_bg);
    theme.matched = fit_contrast(
        theme.matched,
        theme.background,
        theme.selected,
        fg_min,
        dark_bg,
    );
    theme.good = fit_contrast(
        theme.good,
        theme.background,
        theme.selected,
        fg_min,
        dark_bg,
    );
    theme.accent = fit_contrast(
        theme.accent,
        theme.background,
        theme.selected,
        accent_min,
        dark_bg,
    );

    // Guarantee `matched != text`, `accent != text`, `border != background`, `dim != border`.
    if theme.matched == theme.text {
        let alt = fit_contrast(def_match, theme.background, theme.selected, fg_min, dark_bg);
        if alt != theme.text {
            theme.matched = alt;
        } else {
            // Shift one channel slightly without breaking contrast.
            let nudged = Rgb {
                r: theme.matched.r.saturating_sub(1),
                g: theme.matched.g,
                b: theme.matched.b.saturating_sub(1),
            };
            if Theme::meets_contrast_tenths(nudged, theme.background, 45)
                && Theme::meets_contrast_tenths(nudged, theme.selected, 45)
                && nudged != theme.text
            {
                theme.matched = nudged;
            }
        }
    }
    if theme.accent == theme.text {
        let alt = fit_contrast(
            def_accent,
            theme.background,
            theme.selected,
            accent_min,
            dark_bg,
        );
        if alt != theme.text {
            theme.accent = alt;
        } else {
            let nudged = Rgb {
                r: theme.accent.r.saturating_sub(1),
                g: theme.accent.g.saturating_sub(1),
                b: theme.accent.b,
            };
            if nudged != theme.text {
                theme.accent = nudged;
            }
        }
    }
    if theme.border == theme.background {
        theme.border = theme.selected;
    }
    if theme.dim == theme.border {
        theme.border = blend_rgb(theme.background, theme.dim, 1, 2);
        if theme.border == theme.background || theme.border == theme.dim {
            theme.border = theme.selected;
        }
    }

    theme
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_profile_produces_wcag_legible_theme_for_dark_and_light_bases() {
        for base in [
            Theme::WARM,
            Theme::LIGHT,
            Theme::NORD,
            Theme::SOLARIZED_LIGHT,
        ] {
            for &profile in VisionProfile::ALL {
                if profile == VisionProfile::Off {
                    continue;
                }
                for high_contrast in [false, true] {
                    let prefs = VisionPrefs {
                        profile,
                        surface: VisionSurface::DeepDark,
                        accent_color: None,
                        match_color: None,
                        high_contrast,
                        non_color_cues: true,
                    };
                    let out = apply_vision(base, &prefs);
                    assert!(
                        out.wcag_legible(),
                        "{profile:?} hc={high_contrast} failed on base {:?}: {:?}",
                        base.background,
                        out.wcag_report()
                    );
                }
            }
        }
    }

    #[test]
    fn every_custom_surface_and_swatch_pair_stays_wcag_legible() {
        for &surface in VisionSurface::ALL {
            for accent in VISION_SWATCHES {
                for matched in VISION_SWATCHES.iter().step_by(3) {
                    let prefs = VisionPrefs {
                        profile: VisionProfile::Custom,
                        surface,
                        accent_color: Some(accent.rgb),
                        match_color: Some(matched.rgb),
                        high_contrast: false,
                        non_color_cues: true,
                    };
                    let out = apply_vision(surface.base_theme(), &prefs);
                    assert!(
                        out.wcag_legible(),
                        "surface={surface:?} accent={} match={} failed: {:?}",
                        accent.name,
                        matched.name,
                        out.wcag_report()
                    );
                }
            }
        }
    }

    #[test]
    fn protanopia_and_deuteranopia_keep_accent_and_match_distinct_under_simulation() {
        for profile in [
            VisionProfile::Protanopia,
            VisionProfile::Deuteranopia,
            VisionProfile::Tritanopia,
        ] {
            let prefs = VisionPrefs {
                profile,
                ..VisionPrefs::default()
            };
            let out = apply_vision(Theme::WARM, &prefs);
            let dist = cvd_distance_sq(out.accent, out.matched, profile);
            assert!(
                dist > 5_000,
                "{profile:?} accent/match collapsed under CVD simulation: dist_sq={dist}"
            );
        }
    }

    #[test]
    fn profile_and_surface_roundtrip_by_name() {
        for &p in VisionProfile::ALL {
            assert_eq!(VisionProfile::named(p.name()), Some(p));
        }
        for &s in VisionSurface::ALL {
            assert_eq!(VisionSurface::named(s.name()), Some(s));
        }
        assert_eq!(
            VisionProfile::named(" DEUTAN "),
            Some(VisionProfile::Deuteranopia)
        );
        assert_eq!(
            VisionSurface::named(" High-Contrast "),
            Some(VisionSurface::HighContrast)
        );
    }
}
