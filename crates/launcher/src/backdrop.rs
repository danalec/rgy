// SPDX-License-Identifier: AGPL-3.0-only

//! Adaptive backdrop color analysis and theme synthesis (`#![no_std]`).
//!
//! Platform backends (`rgy-launcher-windows`, `rgy-launcher-x11`) sample a small
//! grid of pixels behind the launcher's target bounding box right before showing
//! the window. This module turns those raw RGB samples into:
//! - Median background luminance with hysteresis (`138` / `118`) so mid-gray
//!   screens never flicker between light and dark themes.
//! - Dominant chromatic hue + saturation and visual busyness (`variance`),
//!   automatically suggesting higher `alpha` opacity over detailed wallpaper/video.
//! - Best matching built-in theme suggestion plus a synthesized WCAG-AA-verified
//!   "chameleon" palette, honoring [`VisionPrefs`] when accessibility colors are set.

use crate::theme::{Rgb, Theme};
use crate::vision::{VisionPrefs, apply_vision, blend_rgb, fit_contrast};

/// How the launcher responds to backdrop pixel samples behind the bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AdaptiveMode {
    /// Backdrop sampling disabled; use configured static/OS theme only.
    #[default]
    Off,
    /// Sample on open and show a one-click / `>adapt` theme suggestion without switching automatically.
    Suggest,
    /// Automatically switch surface/palette when the launcher opens on a different backdrop.
    Auto,
}

impl AdaptiveMode {
    /// All modes in panel stepping order.
    pub const ALL: &'static [AdaptiveMode] =
        &[AdaptiveMode::Off, AdaptiveMode::Suggest, AdaptiveMode::Auto];

    /// Serialized key string (`adaptive.backdrop`).
    pub const fn name(self) -> &'static str {
        match self {
            AdaptiveMode::Off => "off",
            AdaptiveMode::Suggest => "suggest",
            AdaptiveMode::Auto => "auto",
        }
    }

    /// Parse a saved mode string (case-insensitive).
    pub fn named(raw: &str) -> Option<AdaptiveMode> {
        let s = raw.trim();
        if s.eq_ignore_ascii_case("off")
            || s.eq_ignore_ascii_case("false")
            || s.eq_ignore_ascii_case("disabled")
        {
            Some(AdaptiveMode::Off)
        } else if s.eq_ignore_ascii_case("suggest") || s.eq_ignore_ascii_case("hint") {
            Some(AdaptiveMode::Suggest)
        } else if s.eq_ignore_ascii_case("auto")
            || s.eq_ignore_ascii_case("on")
            || s.eq_ignore_ascii_case("true")
        {
            Some(AdaptiveMode::Auto)
        } else {
            None
        }
    }
}

/// Adaptive polarity strategy when reacting to the sampled backdrop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AdaptiveStrategy {
    /// Match backdrop polarity and harmonize accent/tint with the dominant hue.
    #[default]
    Harmony,
    /// Choose the opposite polarity so the launcher stands out crisply against the backdrop.
    Contrast,
}

impl AdaptiveStrategy {
    /// All strategies in panel stepping order.
    pub const ALL: &'static [AdaptiveStrategy] =
        &[AdaptiveStrategy::Harmony, AdaptiveStrategy::Contrast];

    /// Serialized key string (`adaptive.strategy`).
    pub const fn name(self) -> &'static str {
        match self {
            AdaptiveStrategy::Harmony => "harmony",
            AdaptiveStrategy::Contrast => "contrast",
        }
    }

    /// Parse a saved strategy name (case-insensitive).
    pub fn named(raw: &str) -> Option<AdaptiveStrategy> {
        let s = raw.trim();
        if s.eq_ignore_ascii_case("harmony")
            || s.eq_ignore_ascii_case("chameleon")
            || s.eq_ignore_ascii_case("match")
        {
            Some(AdaptiveStrategy::Harmony)
        } else if s.eq_ignore_ascii_case("contrast")
            || s.eq_ignore_ascii_case("invert")
            || s.eq_ignore_ascii_case("opposite")
        {
            Some(AdaptiveStrategy::Contrast)
        } else {
            None
        }
    }
}

/// Result of analyzing the sampled pixels behind the launcher bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackdropAnalysis {
    /// Median perceptual luminance (`0..=255`).
    pub median_luma: u8,
    /// Dominant backdrop color (average of strongest quantized chroma/luma bucket).
    pub dominant: Rgb,
    /// Dominant saturation estimate (`0..=255`).
    pub saturation: u8,
    /// Mean absolute luma spread (`0..=255`), indicating visual busyness behind the bar.
    pub variance: u8,
    /// Classified backdrop polarity after hysteresis.
    pub is_light: bool,
    /// Recommended overlay alpha (`220..=248`) scaled up on busy backdrops.
    pub suggested_alpha: u8,
    /// Name of the closest built-in theme template for `Suggest` / `>adapt`.
    pub suggested_theme_name: &'static str,
    /// Synthesized WCAG-AA legible theme tuned to `dominant` and `strategy`.
    pub chameleon_theme: Theme,
}

#[inline]
const fn perceptual_luma(c: Rgb) -> u8 {
    // Rec. 709 integer luma approximation.
    ((2126u32 * c.r as u32 + 7152u32 * c.g as u32 + 722u32 * c.b as u32 + 5000) / 10_000) as u8
}

/// Classify whether a backdrop is light using hysteresis thresholds (`138` / `118`)
/// so medium-grey backgrounds do not flicker between dark and light themes.
pub const fn classify_is_light(median_luma: u8, prev_light: Option<bool>) -> bool {
    match prev_light {
        Some(true) => median_luma >= 118,
        Some(false) => median_luma > 138,
        None => median_luma >= 128,
    }
}

fn rgb_to_hue_sat(c: Rgb) -> (u16, u8) {
    let r = c.r as i32;
    let g = c.g as i32;
    let b = c.b as i32;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    if max == 0 || delta == 0 {
        return (0, 0);
    }
    let sat = ((delta * 255) / max) as u8;
    let mut hue60 = if max == r {
        ((g - b) * 60) / delta
    } else if max == g {
        120 + ((b - r) * 60) / delta
    } else {
        240 + ((r - g) * 60) / delta
    };
    if hue60 < 0 {
        hue60 += 360;
    }
    (hue60 as u16, sat)
}

fn synthesize_chameleon_theme(dominant: Rgb, sat: u8, target_light: bool) -> Theme {
    let neutral_bg = if target_light {
        Rgb {
            r: 0xF5,
            g: 0xF6,
            b: 0xF9,
        }
    } else {
        Rgb {
            r: 0x13,
            g: 0x15,
            b: 0x1A,
        }
    };
    // Subtle background tint from backdrop hue (stronger dark tint, gentle light tint).
    let tint_weight = if sat < 24 {
        0
    } else if target_light {
        (sat as u32 / 18).min(12)
    } else {
        (sat as u32 / 10).min(24)
    };
    let background = blend_rgb(neutral_bg, dominant, tint_weight, 100);
    let selected_target = if target_light {
        Rgb {
            r: 0xDF,
            g: 0xE6,
            b: 0xF0,
        }
    } else {
        Rgb {
            r: 0x28,
            g: 0x2F,
            b: 0x3D,
        }
    };
    let selected = blend_rgb(selected_target, dominant, tint_weight + 6, 100);
    let border = if target_light {
        blend_rgb(
            background,
            Rgb {
                r: 0x94,
                g: 0xA3,
                b: 0xB8,
            },
            55,
            100,
        )
    } else {
        blend_rgb(
            background,
            Rgb {
                r: 0x64,
                g: 0x74,
                b: 0x8B,
            },
            40,
            100,
        )
    };

    let raw_accent = if sat >= 45 {
        dominant
    } else if target_light {
        Rgb {
            r: 0x02,
            g: 0x84,
            b: 0xC7,
        }
    } else {
        Rgb {
            r: 0x60,
            g: 0xA5,
            b: 0xFA,
        }
    };
    let (raw_matched, raw_good) = if target_light {
        (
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
    } else {
        (
            Rgb {
                r: 0xFB,
                g: 0xBF,
                b: 0x24,
            },
            Rgb {
                r: 0x34,
                g: 0xD3,
                b: 0x99,
            },
        )
    };

    let prefer_light_fg = !target_light;
    let raw_text = if target_light {
        Rgb {
            r: 0x11,
            g: 0x18,
            b: 0x27,
        }
    } else {
        Rgb {
            r: 0xF3,
            g: 0xF5,
            b: 0xF9,
        }
    };
    let raw_dim = if target_light {
        Rgb {
            r: 0x47,
            g: 0x55,
            b: 0x69,
        }
    } else {
        Rgb {
            r: 0x9C,
            g: 0xA8,
            b: 0xBA,
        }
    };

    let text = fit_contrast(raw_text, background, selected, 46, prefer_light_fg);
    let dim = fit_contrast(raw_dim, background, selected, 46, prefer_light_fg);
    let accent = fit_contrast(raw_accent, background, selected, 32, prefer_light_fg);
    let mut matched = fit_contrast(raw_matched, background, selected, 46, prefer_light_fg);
    let good = fit_contrast(raw_good, background, selected, 46, prefer_light_fg);
    if matched == text {
        matched = fit_contrast(
            Rgb {
                r: raw_matched.r.saturating_sub(24),
                g: raw_matched.g,
                b: raw_matched.b,
            },
            background,
            selected,
            46,
            prefer_light_fg,
        );
    }

    let mut theme = Theme {
        background,
        text,
        dim,
        accent,
        matched,
        good,
        selected,
        hover: Theme::hover_from(background, selected),
        border,
    };
    if !theme.wcag_legible() {
        // Fallback to guaranteed built-in base if edge colors collide.
        theme = if target_light {
            Theme::LIGHT
        } else {
            Theme::WARM
        };
    }
    theme
}

fn best_matching_template(dominant: Rgb, target_light: bool) -> &'static str {
    let mut best_name = if target_light { "light" } else { "midnight" };
    let mut best_score = u32::MAX;
    for &(name, t) in Theme::TEMPLATES {
        if t.is_light() != target_light {
            continue;
        }
        let dr = t.background.r as i32 - dominant.r as i32;
        let dg = t.background.g as i32 - dominant.g as i32;
        let db = t.background.b as i32 - dominant.b as i32;
        let ar = t.accent.r as i32 - dominant.r as i32;
        let ag = t.accent.g as i32 - dominant.g as i32;
        let ab = t.accent.b as i32 - dominant.b as i32;
        let dist =
            (dr * dr + dg * dg + db * db) as u32 + ((ar * ar + ag * ag + ab * ab) as u32) / 2;
        if dist < best_score {
            best_score = dist;
            best_name = name;
        }
    }
    best_name
}

/// Analyze raw RGB pixels sampled behind the launcher bar (`None` when `samples` is empty).
pub fn analyze(
    samples: &[Rgb],
    strategy: AdaptiveStrategy,
    prev_light: Option<bool>,
) -> Option<BackdropAnalysis> {
    if samples.is_empty() {
        return None;
    }

    let mut hist = [0u32; 256];
    // 12 hue buckets (30 deg each), weighted by saturation^2.
    let mut hue_weight = [0u64; 12];
    let mut hue_r = [0u64; 12];
    let mut hue_g = [0u64; 12];
    let mut hue_b = [0u64; 12];
    let mut sum_r = 0u64;
    let mut sum_g = 0u64;
    let mut sum_b = 0u64;

    for &px in samples {
        hist[perceptual_luma(px) as usize] += 1;
        sum_r += px.r as u64;
        sum_g += px.g as u64;
        sum_b += px.b as u64;
        let (hue, sat) = rgb_to_hue_sat(px);
        if sat >= 20 {
            let bucket = ((hue / 30) as usize).min(11);
            let w = (sat as u64) * (sat as u64) + 1;
            hue_weight[bucket] += w;
            hue_r[bucket] += px.r as u64 * w;
            hue_g[bucket] += px.g as u64 * w;
            hue_b[bucket] += px.b as u64 * w;
        }
    }

    let median_target = samples.len() / 2;
    let mut seen = 0usize;
    let mut median_luma = 0u8;
    for (l, &count) in hist.iter().enumerate() {
        seen += count as usize;
        if seen > median_target {
            median_luma = l as u8;
            break;
        }
    }

    let mut diff_sum = 0u64;
    for (l, &count) in hist.iter().enumerate() {
        if count > 0 {
            diff_sum += (l as i32 - median_luma as i32).unsigned_abs() as u64 * count as u64;
        }
    }
    let variance = (diff_sum / samples.len() as u64).min(255) as u8;

    let best_bucket = hue_weight
        .iter()
        .enumerate()
        .max_by_key(|&(_, w)| *w)
        .filter(|&(_, w)| *w > 0)
        .map(|(i, _)| i);

    let dominant = match best_bucket {
        Some(b) => {
            let w = hue_weight[b];
            Rgb {
                r: (hue_r[b] / w) as u8,
                g: (hue_g[b] / w) as u8,
                b: (hue_b[b] / w) as u8,
            }
        }
        None => {
            let n = samples.len() as u64;
            Rgb {
                r: (sum_r / n) as u8,
                g: (sum_g / n) as u8,
                b: (sum_b / n) as u8,
            }
        }
    };
    let (_, saturation) = rgb_to_hue_sat(dominant);
    let is_light = classify_is_light(median_luma, prev_light);
    let target_light = match strategy {
        AdaptiveStrategy::Harmony => is_light,
        AdaptiveStrategy::Contrast => !is_light,
    };
    // Busy backdrops (variance >= 20) gently lift alpha toward 246 so text stays readable.
    let suggested_alpha = 228u16
        .saturating_add((variance as u16 / 2).min(20))
        .min(248) as u8;
    let suggested_theme_name = best_matching_template(dominant, target_light);
    let chameleon_theme = synthesize_chameleon_theme(dominant, saturation, target_light);

    Some(BackdropAnalysis {
        median_luma,
        dominant,
        saturation,
        variance,
        is_light,
        suggested_alpha,
        suggested_theme_name,
        chameleon_theme,
    })
}

/// Resolve the active overlay theme when adaptive backdrop and colorblind preferences compose.
///
/// In `AdaptiveMode::Auto`, the backdrop drives the dark/light surface (or chameleon tint),
/// and any [`VisionPrefs`] profile or user-picked `accent_color` / `match_color` is applied
/// right on top so accessibility cues always win.
pub fn resolve_adaptive_theme(
    base: Theme,
    analysis: Option<&BackdropAnalysis>,
    mode: AdaptiveMode,
    vision: &VisionPrefs,
) -> Theme {
    let surface_base = match (mode, analysis) {
        (AdaptiveMode::Auto, Some(a)) => a.chameleon_theme,
        _ => base,
    };
    apply_vision(surface_base, vision)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vision::VisionProfile;

    #[test]
    fn analyzes_dark_and_light_backdrops_with_hysteresis() {
        let dark_ide = [Rgb {
            r: 0x16,
            g: 0x1E,
            b: 0x2E,
        }; 64];
        let a = analyze(&dark_ide, AdaptiveStrategy::Harmony, None).unwrap();
        assert!(!a.is_light);
        assert!(a.chameleon_theme.wcag_legible());
        assert!(!a.chameleon_theme.is_light());

        let light_browser = [Rgb {
            r: 0xF8,
            g: 0xFA,
            b: 0xFC,
        }; 64];
        let b = analyze(&light_browser, AdaptiveStrategy::Harmony, Some(false)).unwrap();
        assert!(b.is_light);
        assert!(b.chameleon_theme.wcag_legible());
        assert!(b.chameleon_theme.is_light());

        let contrast_over_light =
            analyze(&light_browser, AdaptiveStrategy::Contrast, None).unwrap();
        assert!(!contrast_over_light.chameleon_theme.is_light());
        assert!(contrast_over_light.chameleon_theme.wcag_legible());

        // Mid-gray keeps previous polarity (hysteresis).
        assert!(!classify_is_light(128, Some(false)));
        assert!(classify_is_light(128, Some(true)));
    }

    #[test]
    fn busy_wallpaper_raises_suggested_alpha_and_composes_with_vision_colors() {
        let mut busy = alloc::vec::Vec::new();
        for i in 0..64 {
            if i % 2 == 0 {
                busy.push(Rgb {
                    r: 230,
                    g: 60,
                    b: 90,
                });
            } else {
                busy.push(Rgb {
                    r: 20,
                    g: 30,
                    b: 50,
                });
            }
        }
        let analysis = analyze(&busy, AdaptiveStrategy::Harmony, None).unwrap();
        assert!(analysis.suggested_alpha > 235);
        assert!(analysis.chameleon_theme.wcag_legible());

        let user_accent = Rgb {
            r: 0x06,
            g: 0xB6,
            b: 0xD4,
        };
        let user_match = Rgb {
            r: 0xFA,
            g: 0xCC,
            b: 0x15,
        };
        let prefs = VisionPrefs {
            profile: VisionProfile::Custom,
            accent_color: Some(user_accent),
            match_color: Some(user_match),
            high_contrast: true,
            non_color_cues: true,
            ..VisionPrefs::default()
        };
        let composed =
            resolve_adaptive_theme(Theme::WARM, Some(&analysis), AdaptiveMode::Auto, &prefs);
        assert!(composed.wcag_legible());
        assert!(Theme::meets_contrast_tenths(
            composed.text,
            composed.background,
            70
        ));
    }

    #[test]
    fn histogram_median_variance_and_zero_alloc_named_parsers_match() {
        let samples = [
            Rgb {
                r: 10,
                g: 10,
                b: 10,
            },
            Rgb {
                r: 200,
                g: 200,
                b: 200,
            },
            Rgb {
                r: 40,
                g: 40,
                b: 40,
            },
            Rgb {
                r: 120,
                g: 120,
                b: 120,
            },
        ];
        let mut lumas: alloc::vec::Vec<u8> = samples.iter().map(|&c| perceptual_luma(c)).collect();
        lumas.sort_unstable();
        let expected_median = lumas[lumas.len() / 2];
        let expected_var = (lumas
            .iter()
            .map(|&l| (l as i32 - expected_median as i32).unsigned_abs() as u64)
            .sum::<u64>()
            / samples.len() as u64)
            .min(255) as u8;
        let analyzed = analyze(&samples, AdaptiveStrategy::Harmony, None).unwrap();
        assert_eq!(analyzed.median_luma, expected_median);
        assert_eq!(analyzed.variance, expected_var);

        assert_eq!(
            AdaptiveMode::named("  SUGGEST "),
            Some(AdaptiveMode::Suggest)
        );
        assert_eq!(AdaptiveMode::named("on"), Some(AdaptiveMode::Auto));
        assert_eq!(
            AdaptiveStrategy::named(" Opposite "),
            Some(AdaptiveStrategy::Contrast)
        );
        assert_eq!(AdaptiveMode::named("unknown"), None);
    }
}
