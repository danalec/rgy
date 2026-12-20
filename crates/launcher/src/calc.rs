// SPDX-License-Identifier: Apache-2.0

//! Pure `#![no_std]` + `alloc` CAS — multi-line math sheet, symbolic algebra, and unit/base converter.
//!
//! Zero external dependencies — compiles cleanly on `x86_64-unknown-none`.
//! Supports:
//! - Automatic detection of arithmetic/conversion/function/assignment expressions
//!   with strict guardrails so file searches, paths, dates, and `rgy` filters
//!   are never hijacked.
//! - Multi-line sheets with `ans`/`prev`, `sum`/`total`, `avg`/`mean`, `median`,
//!   `min`/`max`, `prod`, `stdev`/`stddev`, `count`, `grandtotal`, `line1..lineN`,
//!   variable assignment (`x = 10`, `x += 5`), inline user functions
//!   (`f(x, y) = x^2 + y`), and comments (`// ...` or `# ...`).
//! - Expressive syntax: implicit multiplication (`5(2)`, `2pi`, `5 cm`),
//!   Unicode & word operators (`×`, `÷`, `−`, `√`, `²`, `³`, `°`, `π`, `τ`, `φ`,
//!   `plus`, `minus`, `times`, `over`, `div`, `rem`, `and`, `or`, `not`, `nand`,
//!   `nor`, `shl`, `shr`, `ushr`), ternary `? :`, brackets `() [] {}`, postfix
//!   factorial (`5!`) & double factorial (`7!!`), percentage semantics
//!   (`100 + 15%`, `200 - 10%`, `20% of 500`, `20% off 100`, `15% onto 200`),
//!   backtick radix literals (``x`ff``, ``2`1010``, ``8`77``), `0x`/`0b`/`0o`
//!   prefixes, scientific notation (`1.5e6`), `to`/`in`/`as` conversions across
//!   bases, Roman numerals, and physical/digital/frequency/data-rate/torque
//!   dimensions (no currencies — deferred until live rates are added).
//! - Built-in math library (pure IEEE-754 approximations, no `std`/`boa_engine`),
//!   hyperbolic & special functions, number theory & combinatorics, bitwise &
//!   programmer utilities, statistics, finance, and civil ISO-8601 date/duration
//!   arithmetic (`@"YYYY-MM-DD"`, `date(...)`, `today()`, `now()`, no `chrono`).

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Active decimal separator used by RGXY Calculator for parsing and formatting numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DecimalSep {
    /// Period decimal point (`.`, e.g. `3.14`).
    #[default]
    Dot,
    /// Comma decimal point (`,`, e.g. `3,14`).
    Comma,
}

impl DecimalSep {
    /// Infer decimal separator from a BCP-47 / ISO 639 tag (e.g. `"pt-br"`, `"en"`, `"de-ch"`).
    pub fn from_lang_tag(tag: &str) -> Self {
        let lower = tag.trim().to_ascii_lowercase().replace('_', "-");
        // Regions where Spanish/German/French/Italian officially use a decimal point.
        if matches!(
            lower.as_str(),
            "es-mx"
                | "es-us"
                | "es-gt"
                | "es-hn"
                | "es-ni"
                | "es-pa"
                | "es-do"
                | "es-pr"
                | "es-sv"
                | "de-ch"
                | "fr-ch"
                | "it-ch"
        ) {
            return Self::Dot;
        }
        let primary = lower.split('-').next().unwrap_or(lower.as_str());
        if matches!(
            primary,
            "pt" | "es"
                | "fr"
                | "de"
                | "it"
                | "nl"
                | "pl"
                | "ru"
                | "uk"
                | "tr"
                | "vi"
                | "id"
                | "ro"
                | "cs"
                | "sk"
                | "hu"
                | "el"
                | "sv"
                | "da"
                | "no"
                | "nb"
                | "nn"
                | "fi"
                | "bg"
                | "hr"
                | "sr"
                | "bs"
                | "sl"
                | "lt"
                | "lv"
                | "et"
                | "ca"
                | "gl"
                | "eu"
                | "az"
                | "kk"
                | "uz"
                | "be"
                | "ka"
                | "hy"
                | "sq"
                | "mk"
                | "is"
                | "af"
        ) {
            Self::Comma
        } else {
            Self::Dot
        }
    }

    /// Resolve effective decimal separator from settings, active tab language order, and UI lang.
    pub fn resolve(
        pref: crate::settings::DecimalPoint,
        tab_langs: &crate::lang_pref::LangOrder,
        ui_lang: crate::text::Lang,
    ) -> Self {
        match pref {
            crate::settings::DecimalPoint::Dot => Self::Dot,
            crate::settings::DecimalPoint::Comma => Self::Comma,
            crate::settings::DecimalPoint::Auto => {
                if let Some(tag) = tab_langs.0.iter().find_map(|p| match p {
                    crate::lang_pref::LangPref::Tag(t) => Some(t.as_str()),
                    crate::lang_pref::LangPref::Auto => None,
                }) {
                    Self::from_lang_tag(tag)
                } else {
                    Self::from_lang_tag(ui_lang.code())
                }
            }
        }
    }
}

/// Result of evaluating an inline calculation expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalcResult {
    /// Formatted expression label shown on the left of the calc banner.
    pub display: String,
    /// Clean canonical value copied to the clipboard.
    pub copy_value: String,
    /// Secondary detail line (alternate base, unit summary, or line count).
    pub detail: String,
}

/// Syntax-highlight category for a span inside a [`CalcLine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalcSpanKind {
    Plain,
    Number,
    Operator,
    Variable,
    Function,
    Unit,
    Comment,
}

/// One row of an evaluated multi-line RGXY Calculator sheet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalcLine {
    /// Original expression text typed by the user for this line.
    pub expr: String,
    /// Tokenized spans for syntax highlighting on the left pane.
    pub spans: Vec<(String, CalcSpanKind)>,
    /// Evaluated formatted result shown on the right pane (empty for blanks/comments/errors).
    pub result: String,
}

/// Complete result of evaluating a single-line or multi-line RGXY Calculator sheet.
#[derive(Debug, Clone, PartialEq)]
pub struct CalcSheet {
    /// One entry per input line (same length and order as `input.split('\n')`).
    pub lines: Vec<CalcLine>,
    /// Optional concise inline error diagnostic per line (same length as `lines`).
    pub diagnostics: Vec<Option<String>>,
    /// Newline-joined result column text powering the selectable results box.
    pub results_text: String,
    /// Most recent non-empty result value (copied on `Ctrl+Enter` / `Ctrl+C` without selection).
    pub last_value: String,
    /// Concise footer summary (e.g., `2 lines · sum 4 · avg 2 · 0x2 · 0b10`).
    pub summary: String,
    /// Optional sampled 2D plot generated by the most recent `plot(...)` line.
    pub plot: Option<crate::cas_extras::CalcPlot>,
}

impl CalcSheet {
    /// Format evaluated sheet lines as readable `expr = result` pairs for clipboard export.
    pub fn formatted_pairs(&self) -> String {
        let mut out = Vec::new();
        for line in &self.lines {
            let expr = line.expr.trim();
            if line.result.is_empty() || expr.is_empty() {
                continue;
            }
            if line.result.starts_with('ƒ') {
                out.push(expr.to_string());
            } else if expr.contains('=') {
                out.push(format!("{expr}  // {}", line.result));
            } else {
                out.push(format!("{expr} = {}", line.result));
            }
        }
        if out.is_empty() {
            self.last_value.clone()
        } else {
            out.join("\n")
        }
    }
}

/// View payload handed to the Windows and X11 renderers for the two-column CAS pane.
#[derive(Debug, Clone, Default)]
pub struct CalcPaneView {
    /// Evaluated lines rendered in the left expression column.
    pub lines: Vec<CalcLine>,
    /// Selectable read-only text box backing the right results column.
    pub results_box: crate::query::Query,
    /// Whether keyboard navigation currently targets the results box.
    pub results_focused: bool,
    /// First visible line index (shared vertical scroll for both columns).
    pub scroll: usize,
    /// Zero-based index of the currently active line across both columns.
    pub active_line: usize,
    /// Footer summary rendered at the bottom of the pane.
    pub footer: String,
    /// Optional independent CAS theme overriding the host RGXY window theme.
    pub theme: Option<crate::theme::Theme>,
    /// Optional code-editor syntax color palette for numbers, commands, operators, and results.
    pub syntax: Option<crate::theme::CasSyntaxColors>,
    /// Optional filename of the currently loaded or saved plain-text CAS draft.
    pub draft_name: Option<String>,
    /// True when the active CAS draft has unsaved changes (`•` indicator in header).
    pub draft_dirty: bool,
    /// Per-line inline error diagnostics matching `lines`.
    pub diagnostics: Vec<Option<String>>,
    /// Optional signature hint for the enclosing CAS function under the caret.
    pub signature_hint: Option<String>,
    /// Optional 2D curve plot generated by `plot(...)`.
    pub plot: Option<crate::cas_extras::CalcPlot>,
    /// Optional skin visual styling (`border_radius`, `opacity`, `background_pattern`, `font_size`).
    pub skin: Option<crate::cas_skin::CasSkinVisual>,
}

impl PartialEq for CalcPaneView {
    fn eq(&self, other: &Self) -> bool {
        self.lines == other.lines
            && self.results_box.text() == other.results_box.text()
            && self.results_box.caret() == other.results_box.caret()
            && self.results_box.selection() == other.results_box.selection()
            && self.results_focused == other.results_focused
            && self.scroll == other.scroll
            && self.active_line == other.active_line
            && self.footer == other.footer
            && self.theme == other.theme
            && self.syntax == other.syntax
            && self.draft_name == other.draft_name
            && self.draft_dirty == other.draft_dirty
            && self.diagnostics == other.diagnostics
            && self.signature_hint == other.signature_hint
            && self.plot == other.plot
            && self.skin == other.skin
    }
}

/// Return the indentation string (`"  "` or `""`) to insert after a newline at `caret`
/// inside an RGXY Calculator expression or multi-line function definition.
pub fn next_line_indent(text: &str, caret: usize) -> &'static str {
    let mut clamped = caret.min(text.len());
    while clamped > 0 && !text.is_char_boundary(clamped) {
        clamped -= 1;
    }
    let line = text[..clamped].rsplit('\n').next().unwrap_or("");
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed == "}" || trimmed.ends_with('}') {
        return "";
    }
    if trimmed.ends_with('{') || trimmed.ends_with('=') {
        return "  ";
    }
    if line.starts_with("  ") || line.starts_with('\t') {
        return "  ";
    }
    ""
}

impl Eq for CalcPaneView {}

// ---------------------------------------------------------------------------
// Pure `#![no_std]` IEEE-754 math helpers
// ---------------------------------------------------------------------------

pub(crate) mod math {
    pub const PI: f64 = core::f64::consts::PI;
    pub const TAU: f64 = core::f64::consts::TAU;
    pub const FRAC_PI_2: f64 = core::f64::consts::FRAC_PI_2;
    pub const FRAC_PI_6: f64 = core::f64::consts::FRAC_PI_6;
    pub const E: f64 = core::f64::consts::E;
    pub const LN_2: f64 = core::f64::consts::LN_2;
    pub const LN_10: f64 = core::f64::consts::LN_10;
    pub const PHI: f64 = core::f64::consts::GOLDEN_RATIO;
    pub const SQRT_2: f64 = core::f64::consts::SQRT_2;
    pub const SQRT_3: f64 = 1.732_050_807_568_877_2;
    pub const EULER_GAMMA: f64 = core::f64::consts::EULER_GAMMA;

    const TWO_POW_52: f64 = 4_503_599_627_370_496.0;

    #[inline]
    pub fn abs(x: f64) -> f64 {
        f64::from_bits(x.to_bits() & 0x7fff_ffff_ffff_ffff)
    }

    #[inline]
    pub fn trunc(x: f64) -> f64 {
        if !x.is_finite() || abs(x) >= TWO_POW_52 {
            return x;
        }
        (x as i64) as f64
    }

    #[inline]
    pub fn floor(x: f64) -> f64 {
        if !x.is_finite() || abs(x) >= TWO_POW_52 {
            return x;
        }
        let t = trunc(x);
        if t > x { t - 1.0 } else { t }
    }

    #[inline]
    pub fn ceil(x: f64) -> f64 {
        if !x.is_finite() || abs(x) >= TWO_POW_52 {
            return x;
        }
        let t = trunc(x);
        if t < x { t + 1.0 } else { t }
    }

    #[inline]
    pub fn round(x: f64) -> f64 {
        if !x.is_finite() || abs(x) >= TWO_POW_52 {
            return x;
        }
        if x >= 0.0 {
            floor(x + 0.5)
        } else {
            ceil(x - 0.5)
        }
    }

    /// Square root via IEEE-754 exponent halving seed + Newton-Raphson iterations.
    pub fn sqrt(x: f64) -> f64 {
        if x < 0.0 || x.is_nan() {
            return f64::NAN;
        }
        if x == 0.0 || x.is_infinite() {
            return x;
        }
        // Scale subnormals into normal range so the bit-shift seed is accurate.
        let (sx, scale) = if x < 2.225_073_858_507_201_4e-308 {
            (x * 2.028_240_960_365_167e31, 2.220_446_049_250_313e-16) // 2^104, 2^-52
        } else {
            (x, 1.0)
        };
        let bits = sx.to_bits();
        let seed_bits = (bits >> 1) + 0x1ff8_0000_0000_0000;
        let mut g = f64::from_bits(seed_bits);
        for _ in 0..6 {
            g = 0.5 * (g + sx / g);
        }
        g * scale
    }

    pub fn cbrt(x: f64) -> f64 {
        if x == 0.0 || !x.is_finite() {
            return x;
        }
        let neg = x < 0.0;
        let ax = abs(x);
        let mut g = exp(ln(ax) / 3.0);
        for _ in 0..3 {
            g = (2.0 * g + ax / (g * g)) / 3.0;
        }
        if neg { -g } else { g }
    }

    /// Scale `x` by `2^k` via IEEE-754 exponent manipulation (finite `k`).
    #[inline]
    fn ldexp(mut x: f64, mut k: i32) -> f64 {
        if x == 0.0 || !x.is_finite() {
            return x;
        }
        while k > 512 {
            x *= f64::from_bits((1023u64 + 512) << 52);
            k -= 512;
        }
        while k < -512 {
            x *= f64::from_bits((1023u64 - 512) << 52);
            k += 512;
        }
        let factor = f64::from_bits(((1023i32 + k) as u64) << 52);
        x * factor
    }

    /// Exponential via `x = k * ln(2) + r` range reduction and degree-13 Taylor series.
    pub fn exp(x: f64) -> f64 {
        if x.is_nan() {
            return f64::NAN;
        }
        if x > 709.782_712_893_384 {
            return f64::INFINITY;
        }
        if x < -745.133_219_101_941_2 {
            return 0.0;
        }
        let k = round(x / LN_2) as i32;
        let r = x - (k as f64) * LN_2;
        let mut term = 1.0f64;
        let mut sum = 1.0f64;
        for n in 1..=13 {
            term *= r / (n as f64);
            sum += term;
        }
        ldexp(sum, k)
    }

    /// Natural logarithm via `x = m * 2^e` (`m` in `[sqrt(2)/2, sqrt(2))`) and atanh series.
    pub fn ln(x: f64) -> f64 {
        if x < 0.0 || x.is_nan() {
            return f64::NAN;
        }
        if x == 0.0 {
            return f64::NEG_INFINITY;
        }
        if x.is_infinite() {
            return f64::INFINITY;
        }
        let mut bits = x.to_bits();
        let mut exp_bias = ((bits >> 52) & 0x7ff) as i32;
        if exp_bias == 0 {
            // Normalize subnormal.
            let scaled = x * f64::from_bits((1023u64 + 64) << 52);
            return ln(scaled) - 64.0 * LN_2;
        }
        exp_bias -= 1023;
        bits = (bits & 0x800f_ffff_ffff_ffff) | (1023u64 << 52);
        let mut m = f64::from_bits(bits);
        if m >= core::f64::consts::SQRT_2 {
            m *= 0.5;
            exp_bias += 1;
        }
        let u = (m - 1.0) / (m + 1.0);
        let u2 = u * u;
        let mut p = u;
        let mut s = u;
        for k in 1..=9 {
            p *= u2;
            s += p / ((2 * k + 1) as f64);
        }
        2.0 * s + (exp_bias as f64) * LN_2
    }

    #[inline]
    pub fn log10(x: f64) -> f64 {
        ln(x) / LN_10
    }

    #[inline]
    pub fn log2(x: f64) -> f64 {
        ln(x) / LN_2
    }

    #[inline]
    pub fn exp2(x: f64) -> f64 {
        exp(x * LN_2)
    }

    /// Accurate `exp(x) - 1` for small `|x|`.
    pub fn expm1(x: f64) -> f64 {
        if abs(x) < 1e-4 {
            let mut term = x;
            let mut sum = x;
            for n in 2..=8 {
                term *= x / (n as f64);
                sum += term;
            }
            sum
        } else {
            exp(x) - 1.0
        }
    }

    /// Accurate `ln(1 + x)` for small `|x|`.
    pub fn ln1p(x: f64) -> f64 {
        if x < -1.0 || x.is_nan() {
            return f64::NAN;
        }
        if x == -1.0 {
            return f64::NEG_INFINITY;
        }
        if abs(x) < 1e-4 {
            let mut term = x;
            let mut sum = x;
            for n in 2..=10 {
                term *= -x;
                sum += term / (n as f64);
            }
            sum
        } else {
            ln(1.0 + x)
        }
    }

    pub fn sinh(x: f64) -> f64 {
        if !x.is_finite() {
            return x;
        }
        if abs(x) < 1e-4 {
            let e = expm1(x);
            0.5 * (e + e / (e + 1.0))
        } else {
            0.5 * (exp(x) - exp(-x))
        }
    }

    pub fn cosh(x: f64) -> f64 {
        if !x.is_finite() {
            return abs(x);
        }
        0.5 * (exp(x) + exp(-x))
    }

    pub fn tanh(x: f64) -> f64 {
        if x.is_nan() {
            return f64::NAN;
        }
        if x > 20.0 {
            return 1.0;
        }
        if x < -20.0 {
            return -1.0;
        }
        if abs(x) < 1e-4 {
            let e2 = expm1(2.0 * x);
            e2 / (e2 + 2.0)
        } else {
            let ep = exp(x);
            let en = exp(-x);
            (ep - en) / (ep + en)
        }
    }

    pub fn asinh(x: f64) -> f64 {
        if !x.is_finite() {
            return x;
        }
        let neg = x < 0.0;
        let ax = abs(x);
        let res = if ax > 1e8 {
            ln(ax) + LN_2
        } else {
            ln1p(ax + (ax * ax) / (1.0 + sqrt(1.0 + ax * ax)))
        };
        if neg { -res } else { res }
    }

    pub fn acosh(x: f64) -> f64 {
        if x < 1.0 || x.is_nan() {
            return f64::NAN;
        }
        if x > 1e8 {
            ln(x) + LN_2
        } else {
            ln(x + sqrt((x - 1.0) * (x + 1.0)))
        }
    }

    pub fn atanh(x: f64) -> f64 {
        if abs(x) > 1.0 || x.is_nan() {
            return f64::NAN;
        }
        if x == 1.0 {
            return f64::INFINITY;
        }
        if x == -1.0 {
            return f64::NEG_INFINITY;
        }
        0.5 * (ln1p(x) - ln1p(-x))
    }

    /// Overflow-safe Euclidean norm of one or more values.
    pub fn hypot_slice(vals: &[f64]) -> f64 {
        let mut max_abs = 0.0f64;
        for &v in vals {
            let a = abs(v);
            if a.is_nan() {
                return f64::NAN;
            }
            if a > max_abs {
                max_abs = a;
            }
        }
        if max_abs == 0.0 || max_abs.is_infinite() {
            return max_abs;
        }
        let mut sum = 0.0f64;
        for &v in vals {
            let r = v / max_abs;
            sum += r * r;
        }
        max_abs * sqrt(sum)
    }

    /// Natural log of `|Gamma(z)|` via Lanczos approximation (`g = 7`, `n = 9`).
    pub fn lgamma(z: f64) -> f64 {
        const P: [f64; 9] = [
            0.999_999_999_999_809_9,
            676.520_368_121_885_1,
            -1_259.139_216_722_402_8,
            771.323_428_777_653_1,
            -176.615_029_162_140_6,
            12.507_343_278_686_905,
            -0.138_571_095_265_720_12,
            9.984_369_578_019_572e-6,
            1.505_632_735_149_311_6e-7,
        ];
        if !z.is_finite() {
            return f64::NAN;
        }
        if z < 0.5 {
            let s = abs(sin(PI * z));
            if s < 1e-15 {
                return f64::INFINITY;
            }
            return ln(PI / s) - lgamma(1.0 - z);
        }
        let zm = z - 1.0;
        let mut x = P[0];
        for (i, &c) in P.iter().enumerate().skip(1) {
            x += c / (zm + i as f64);
        }
        let t = zm + 7.5;
        0.5 * ln(TAU) + (zm + 0.5) * ln(t) - t + ln(x)
    }

    /// Gauss error function via Abramowitz & Stegun 7.1.26 (max error ~1.5e-7).
    pub fn erf(x: f64) -> f64 {
        if x.is_nan() {
            return f64::NAN;
        }
        if x.is_infinite() {
            return if x > 0.0 { 1.0 } else { -1.0 };
        }
        const A1: f64 = 0.254_829_592;
        const A2: f64 = -0.284_496_736;
        const A3: f64 = 1.421_413_741;
        const A4: f64 = -1.453_152_027;
        const A5: f64 = 1.061_405_429;
        const P: f64 = 0.327_591_1;
        let sign = if x < 0.0 { -1.0 } else { 1.0 };
        let ax = abs(x);
        let t = 1.0 / (1.0 + P * ax);
        let poly = ((((A5 * t + A4) * t + A3) * t + A2) * t + A1) * t;
        let y = 1.0 - poly * exp(-ax * ax);
        sign * y
    }

    #[inline]
    pub fn erfc(x: f64) -> f64 {
        1.0 - erf(x)
    }

    pub fn double_factorial(n: f64) -> Option<f64> {
        if !n.is_finite() || n < 0.0 || n > 300.0 {
            return None;
        }
        let k = super::round_exact_i64(n)?;
        let mut res = 1.0f64;
        let mut i = k;
        while i > 1 {
            res *= i as f64;
            i -= 2;
        }
        res.is_finite().then_some(res)
    }

    pub fn gcd_u64(mut a: u64, mut b: u64) -> u64 {
        while b != 0 {
            let t = a % b;
            a = b;
            b = t;
        }
        a
    }

    pub fn lcm_u64(a: u64, b: u64) -> Option<u64> {
        if a == 0 || b == 0 {
            return Some(0);
        }
        let g = gcd_u64(a, b);
        (a / g).checked_mul(b)
    }

    pub fn ncr(n: u64, k: u64) -> Option<f64> {
        if k > n {
            return Some(0.0);
        }
        let k = k.min(n - k);
        if k > 1000 {
            let lg = lgamma((n + 1) as f64) - lgamma((k + 1) as f64) - lgamma((n - k + 1) as f64);
            let out = exp(lg);
            return out.is_finite().then_some(out);
        }
        let mut res = 1.0f64;
        for i in 1..=k {
            res = res * ((n - k + i) as f64) / (i as f64);
            if !res.is_finite() {
                return None;
            }
        }
        Some(res)
    }

    pub fn npr(n: u64, k: u64) -> Option<f64> {
        if k > n {
            return Some(0.0);
        }
        let mut res = 1.0f64;
        for i in 0..k {
            res *= (n - i) as f64;
            if !res.is_finite() {
                return None;
            }
        }
        Some(res)
    }

    #[inline]
    fn mod_mul(a: u64, b: u64, m: u64) -> u64 {
        (((a as u128) * (b as u128)) % (m as u128)) as u64
    }

    fn mod_pow(mut base: u64, mut exp: u64, m: u64) -> u64 {
        let mut res = 1u64 % m;
        base %= m;
        while exp > 0 {
            if exp & 1 == 1 {
                res = mod_mul(res, base, m);
            }
            exp >>= 1;
            if exp > 0 {
                base = mod_mul(base, base, m);
            }
        }
        res
    }

    /// Deterministic Miller-Rabin primality test exact for all `u64`.
    pub fn is_prime(n: u64) -> bool {
        if n < 2 {
            return false;
        }
        const SMALL: [u64; 12] = [2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37];
        for &p in &SMALL {
            if n == p {
                return true;
            }
            if n.is_multiple_of(p) {
                return false;
            }
        }
        let mut d = n - 1;
        let mut s = 0u32;
        while d & 1 == 0 {
            d >>= 1;
            s += 1;
        }
        for &a in &SMALL {
            let mut x = mod_pow(a, d, n);
            if x == 1 || x == n - 1 {
                continue;
            }
            let mut composite = true;
            for _ in 1..s {
                x = mod_mul(x, x, n);
                if x == n - 1 {
                    composite = false;
                    break;
                }
            }
            if composite {
                return false;
            }
        }
        true
    }

    pub fn next_prime(n: u64) -> Option<u64> {
        if n < 2 {
            return Some(2);
        }
        let mut cand = n.checked_add(1)?;
        if cand.is_multiple_of(2) {
            cand = cand.checked_add(1)?;
        }
        loop {
            if is_prime(cand) {
                return Some(cand);
            }
            cand = cand.checked_add(2)?;
        }
    }

    pub fn fib(n: u64) -> Option<f64> {
        if n > 1476 {
            return None;
        }
        if n <= 186 {
            let mut a = 0u128;
            let mut b = 1u128;
            for _ in 0..n {
                let c = a + b;
                a = b;
                b = c;
            }
            return Some(a as f64);
        }
        let mut a = 0.0f64;
        let mut b = 1.0f64;
        for _ in 0..n {
            let c = a + b;
            a = b;
            b = c;
        }
        a.is_finite().then_some(a)
    }

    pub fn pow_int(base: f64, exp: i64) -> Option<f64> {
        let abs_e = exp.unsigned_abs();
        if abs_e > 1024 {
            return None;
        }
        let mut res = 1.0f64;
        let mut b = base;
        let mut p = abs_e;
        while p > 0 {
            if p & 1 == 1 {
                res *= b;
            }
            p >>= 1;
            if p > 0 {
                b *= b;
            }
        }
        if exp < 0 {
            if res == 0.0 {
                return None;
            }
            Some(1.0 / res)
        } else {
            Some(res)
        }
    }

    pub fn powf(base: f64, exp_val: f64) -> Option<f64> {
        if !base.is_finite() || !exp_val.is_finite() {
            return None;
        }
        if let Some(e) = super::round_exact_i64(exp_val)
            && e.unsigned_abs() <= 1024
        {
            return pow_int(base, e);
        }
        if base == 0.0 {
            return (exp_val > 0.0).then_some(0.0);
        }
        if base < 0.0 {
            return None;
        }
        let out = exp(exp_val * ln(base));
        out.is_finite().then_some(out)
    }

    /// Reduce angle modulo `2π` and map to `[−π/4, π/4]` returning `(quadrant, r)`.
    fn reduce_trig(x: f64) -> (i64, f64) {
        let q = round(x / FRAC_PI_2);
        let r = x - q * FRAC_PI_2;
        ((q as i64).rem_euclid(4), r)
    }

    fn sin_poly(r: f64) -> f64 {
        let r2 = r * r;
        let mut term = r;
        let mut sum = r;
        for n in 1..=7 {
            term *= -r2 / (((2 * n) * (2 * n + 1)) as f64);
            sum += term;
        }
        sum
    }

    fn cos_poly(r: f64) -> f64 {
        let r2 = r * r;
        let mut term = 1.0f64;
        let mut sum = 1.0f64;
        for n in 1..=7 {
            term *= -r2 / (((2 * n - 1) * (2 * n)) as f64);
            sum += term;
        }
        sum
    }

    pub fn sin(x: f64) -> f64 {
        if !x.is_finite() {
            return f64::NAN;
        }
        let (q, r) = reduce_trig(x);
        match q {
            0 => sin_poly(r),
            1 => cos_poly(r),
            2 => -sin_poly(r),
            _ => -cos_poly(r),
        }
    }

    pub fn cos(x: f64) -> f64 {
        if !x.is_finite() {
            return f64::NAN;
        }
        let (q, r) = reduce_trig(x);
        match q {
            0 => cos_poly(r),
            1 => -sin_poly(r),
            2 => -cos_poly(r),
            _ => sin_poly(r),
        }
    }

    pub fn tan(x: f64) -> f64 {
        let c = cos(x);
        if abs(c) < 1e-15 { f64::NAN } else { sin(x) / c }
    }

    pub fn atan(mut x: f64) -> f64 {
        if x.is_nan() {
            return f64::NAN;
        }
        let neg = x < 0.0;
        if neg {
            x = -x;
        }
        let mut invert = false;
        if x > 1.0 {
            x = 1.0 / x;
            invert = true;
        }
        const TAN_PI_12: f64 = 0.267_949_192_431_122_7;
        const SQRT_3: f64 = 1.732_050_807_568_877_2;
        let mut shift = false;
        if x > TAN_PI_12 {
            x = (SQRT_3 * x - 1.0) / (SQRT_3 + x);
            shift = true;
        }
        let x2 = x * x;
        let mut p = x;
        let mut s = x;
        for k in 1..=9 {
            p *= -x2;
            s += p / ((2 * k + 1) as f64);
        }
        if shift {
            s += FRAC_PI_6;
        }
        if invert {
            s = FRAC_PI_2 - s;
        }
        if neg { -s } else { s }
    }

    pub fn atan2(y: f64, x: f64) -> f64 {
        if x > 0.0 {
            atan(y / x)
        } else if x < 0.0 && y >= 0.0 {
            atan(y / x) + PI
        } else if x < 0.0 && y < 0.0 {
            atan(y / x) - PI
        } else if x == 0.0 && y > 0.0 {
            FRAC_PI_2
        } else if x == 0.0 && y < 0.0 {
            -FRAC_PI_2
        } else {
            0.0
        }
    }

    pub fn asin(x: f64) -> f64 {
        if abs(x) > 1.0 || x.is_nan() {
            return f64::NAN;
        }
        atan2(x, sqrt((1.0 - x) * (1.0 + x)))
    }

    pub fn acos(x: f64) -> f64 {
        if abs(x) > 1.0 || x.is_nan() {
            return f64::NAN;
        }
        atan2(sqrt((1.0 - x) * (1.0 + x)), x)
    }

    /// Lanczos approximation (`g = 7`, `n = 9`) for the Gamma function.
    pub fn gamma(z: f64) -> f64 {
        const P: [f64; 9] = [
            0.999_999_999_999_809_9,
            676.520_368_121_885_1,
            -1_259.139_216_722_402_8,
            771.323_428_777_653_1,
            -176.615_029_162_140_6,
            12.507_343_278_686_905,
            -0.138_571_095_265_720_12,
            9.984_369_578_019_572e-6,
            1.505_632_735_149_311_6e-7,
        ];
        if !z.is_finite() {
            return f64::NAN;
        }
        if z < 0.5 {
            let s = sin(PI * z);
            if abs(s) < 1e-15 {
                return f64::NAN;
            }
            return PI / (s * gamma(1.0 - z));
        }
        let zm = z - 1.0;
        let mut x = P[0];
        for (i, &c) in P.iter().enumerate().skip(1) {
            x += c / (zm + i as f64);
        }
        let t = zm + 7.5;
        sqrt(TAU) * powf(t, zm + 0.5).unwrap_or(f64::NAN) * exp(-t) * x
    }

    pub fn factorial(n: f64) -> Option<f64> {
        if !n.is_finite() || n < 0.0 || n > 170.0 {
            return None;
        }
        if let Some(k) = super::round_exact_i64(n) {
            let mut res = 1.0f64;
            for i in 2..=k {
                res *= i as f64;
            }
            return res.is_finite().then_some(res);
        }
        let g = gamma(n + 1.0);
        g.is_finite().then_some(g)
    }

    #[inline]
    pub fn fmod(n: f64, base: f64) -> Option<f64> {
        if base == 0.0 || !n.is_finite() || !base.is_finite() {
            return None;
        }
        let out = n - base * floor(n / base);
        out.is_finite().then_some(out)
    }

    #[inline]
    pub fn tmod(n: f64, base: f64) -> Option<f64> {
        if base == 0.0 || !n.is_finite() || !base.is_finite() {
            return None;
        }
        let out = n % base;
        out.is_finite().then_some(out)
    }
}

// ---------------------------------------------------------------------------
// Pure `#![no_std]` proleptic Gregorian civil calendar (Howard Hinnant)
// ---------------------------------------------------------------------------

fn days_from_civil(y: i64, m: u32, d: u32) -> Option<i64> {
    if !(1..=12).contains(&m) {
        return None;
    }
    let max_day = days_in_month(y, m);
    if d < 1 || d > max_day {
        return None;
    }
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = m as i64 + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0);
            if leap { 29 } else { 28 }
        }
        _ => 0,
    }
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

fn parse_uint(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn parse_iso_date_ms(raw: &str) -> Option<i64> {
    let s = raw
        .trim()
        .strip_suffix('Z')
        .or_else(|| raw.trim().strip_suffix('z'))
        .unwrap_or(raw.trim());
    let (date_part, time_part) = if let Some((d, t)) = s
        .split_once('T')
        .or_else(|| s.split_once('t'))
        .or_else(|| s.split_once(' '))
    {
        (d, Some(t.trim()))
    } else {
        (s, None)
    };
    let mut dp = date_part.split('-');
    let y_s = dp.next()?;
    let m_s = dp.next()?;
    let d_s = dp.next()?;
    if dp.next().is_some() || y_s.len() != 4 {
        return None;
    }
    let y = y_s.parse::<i64>().ok()?;
    let m = parse_uint(m_s)?;
    let d = parse_uint(d_s)?;
    let days = days_from_civil(y, m, d)?;
    let mut h = 0i64;
    let mut min = 0i64;
    let mut sec = 0i64;
    if let Some(t) = time_part {
        let mut tp = t.split(':');
        h = parse_uint(tp.next()?)? as i64;
        min = parse_uint(tp.next()?)? as i64;
        if let Some(sec_part) = tp.next() {
            let sec_clean = sec_part.split('.').next().unwrap_or(sec_part);
            sec = parse_uint(sec_clean)? as i64;
        }
        if tp.next().is_some()
            || !(0..24).contains(&h)
            || !(0..60).contains(&min)
            || !(0..60).contains(&sec)
        {
            return None;
        }
    }
    let total_secs = days
        .checked_mul(86_400)?
        .checked_add(h * 3600 + min * 60 + sec)?;
    total_secs.checked_mul(1000)
}

fn format_date_ms(ms: i64) -> String {
    let total_secs = ms.div_euclid(1000);
    let days = total_secs.div_euclid(86_400);
    let sod = total_secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    if sod == 0 {
        format!("{y:04}-{m:02}-{d:02}")
    } else {
        let h = sod / 3600;
        let min = (sod % 3600) / 60;
        let s = sod % 60;
        format!("{y:04}-{m:02}-{d:02} {h:02}:{min:02}:{s:02}")
    }
}

fn is_leap_year(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0)
}

fn ymd_hms_from_ms(ms: i64) -> (i64, u32, u32, u32, u32, u32) {
    let total_secs = ms.div_euclid(1000);
    let days = total_secs.div_euclid(86_400);
    let sod = total_secs.rem_euclid(86_400) as u32;
    let (y, m, d) = civil_from_days(days);
    let h = sod / 3600;
    let min = (sod % 3600) / 60;
    let s = sod % 60;
    (y, m, d, h, min, s)
}

fn ms_from_ymd_hms(y: i64, m: u32, d: u32, h: u32, min: u32, s: u32) -> Option<i64> {
    if h >= 24 || min >= 60 || s >= 60 {
        return None;
    }
    let days = days_from_civil(y, m, d)?;
    let total_secs = days
        .checked_mul(86_400)?
        .checked_add((h as i64) * 3600 + (min as i64) * 60 + (s as i64))?;
    total_secs.checked_mul(1000)
}

/// ISO weekday: 1 = Monday .. 7 = Sunday (Unix epoch 1970-01-01 was Thursday = 4).
fn weekday_from_ms(ms: i64) -> u32 {
    let days = ms.div_euclid(1000).div_euclid(86_400);
    ((days + 3).rem_euclid(7) + 1) as u32
}

fn day_of_year(y: i64, m: u32, d: u32) -> u32 {
    let mut sum = d;
    for mm in 1..m {
        sum += days_in_month(y, mm);
    }
    sum
}

fn add_months_ms(ms: i64, delta_months: i64) -> Option<i64> {
    let (y, m, d, h, min, s) = ymd_hms_from_ms(ms);
    let total = y.checked_mul(12)?.checked_add((m - 1) as i64)?;
    let new_total = total.checked_add(delta_months)?;
    let ny = new_total.div_euclid(12);
    let nm = (new_total.rem_euclid(12) + 1) as u32;
    let nd = d.min(days_in_month(ny, nm));
    let sub_ms = ms.rem_euclid(1000);
    ms_from_ymd_hms(ny, nm, nd, h, min, s)?.checked_add(sub_ms)
}

// ---------------------------------------------------------------------------
// Units & dimensions (no currencies — deferred until live rates are added)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dim {
    Data,
    Length,
    Area,
    Volume,
    Mass,
    Temp,
    Duration,
    Speed,
    Energy,
    Power,
    Pressure,
    Force,
    Angle,
    Frequency,
    DataRate,
    Torque,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Unit {
    // Data (bytes)
    Bit = 0,
    Kbit = 1,
    Mbit = 2,
    Gbit = 3,
    Tbit = 4,
    Bytes = 5,
    KiB = 6,
    MiB = 7,
    GiB = 8,
    TiB = 9,
    PiB = 10,
    KB = 11,
    MB = 12,
    GB = 13,
    TB = 14,
    PB = 15,
    // Length (meters)
    Nm = 16,
    Um = 17,
    Mm = 18,
    Cm = 19,
    M = 20,
    Km = 21,
    In = 22,
    Ft = 23,
    Yd = 24,
    Mi = 25,
    Nmi = 26,
    Au = 27,
    Ly = 28,
    // Area (m^2)
    Mm2 = 29,
    Cm2 = 30,
    M2 = 31,
    Km2 = 32,
    Ft2 = 33,
    Acre = 34,
    Ha = 35,
    // Volume (liters)
    Ml = 36,
    L = 37,
    M3 = 38,
    Tsp = 39,
    Tbsp = 40,
    FlOz = 41,
    Cup = 42,
    Pt = 43,
    Qt = 44,
    Gal = 45,
    // Mass (grams)
    Ug = 46,
    Mg = 47,
    G = 48,
    Kg = 49,
    Tonne = 50,
    Oz = 51,
    Lb = 52,
    Stone = 53,
    // Temperature
    C = 54,
    F = 55,
    K = 56,
    // Duration (seconds)
    Ns = 57,
    Us = 58,
    Ms = 59,
    S = 60,
    Min = 61,
    H = 62,
    D = 63,
    Wk = 64,
    Month = 65,
    Year = 66,
    // Speed (m/s)
    Mps = 67,
    Kph = 68,
    Mph = 69,
    Kn = 70,
    // Energy (joules)
    J = 71,
    Kj = 72,
    Cal = 73,
    Kcal = 74,
    Wh = 75,
    Kwh = 76,
    // Power (watts)
    W = 77,
    Kw = 78,
    Mw = 79,
    Hp = 80,
    // Pressure (pascals)
    Pa = 81,
    Kpa = 82,
    Bar = 83,
    Psi = 84,
    Atm = 85,
    // Force (newtons)
    N = 86,
    Lbf = 87,
    // Angle (radians)
    Rad = 88,
    Deg = 89,
    Grad = 90,
    Turn = 91,
    // Frequency (hertz)
    Hz = 92,
    KHz = 93,
    MHz = 94,
    GHz = 95,
    Rpm = 96,
    // Data rate (bits/sec)
    Bps = 97,
    Kbps = 98,
    Mbps = 99,
    Gbps = 100,
    KBps = 101,
    MBps = 102,
    GBps = 103,
    // Torque (newton-meters)
    NewtonMeter = 104,
    FtLb = 105,
    // Milliwatt (case-sensitive `"mW"`, outside baked vocab IDs `0..=105`)
    MilliWatt = 106,
}

impl Unit {
    /// Decode a canonical `u8` unit ID from `calc_vocab.rgyi18n` (`0..=105`).
    const fn from_id(id: u8) -> Option<Unit> {
        match id {
            0 => Some(Unit::Bit),
            1 => Some(Unit::Kbit),
            2 => Some(Unit::Mbit),
            3 => Some(Unit::Gbit),
            4 => Some(Unit::Tbit),
            5 => Some(Unit::Bytes),
            6 => Some(Unit::KiB),
            7 => Some(Unit::MiB),
            8 => Some(Unit::GiB),
            9 => Some(Unit::TiB),
            10 => Some(Unit::PiB),
            11 => Some(Unit::KB),
            12 => Some(Unit::MB),
            13 => Some(Unit::GB),
            14 => Some(Unit::TB),
            15 => Some(Unit::PB),
            16 => Some(Unit::Nm),
            17 => Some(Unit::Um),
            18 => Some(Unit::Mm),
            19 => Some(Unit::Cm),
            20 => Some(Unit::M),
            21 => Some(Unit::Km),
            22 => Some(Unit::In),
            23 => Some(Unit::Ft),
            24 => Some(Unit::Yd),
            25 => Some(Unit::Mi),
            26 => Some(Unit::Nmi),
            27 => Some(Unit::Au),
            28 => Some(Unit::Ly),
            29 => Some(Unit::Mm2),
            30 => Some(Unit::Cm2),
            31 => Some(Unit::M2),
            32 => Some(Unit::Km2),
            33 => Some(Unit::Ft2),
            34 => Some(Unit::Acre),
            35 => Some(Unit::Ha),
            36 => Some(Unit::Ml),
            37 => Some(Unit::L),
            38 => Some(Unit::M3),
            39 => Some(Unit::Tsp),
            40 => Some(Unit::Tbsp),
            41 => Some(Unit::FlOz),
            42 => Some(Unit::Cup),
            43 => Some(Unit::Pt),
            44 => Some(Unit::Qt),
            45 => Some(Unit::Gal),
            46 => Some(Unit::Ug),
            47 => Some(Unit::Mg),
            48 => Some(Unit::G),
            49 => Some(Unit::Kg),
            50 => Some(Unit::Tonne),
            51 => Some(Unit::Oz),
            52 => Some(Unit::Lb),
            53 => Some(Unit::Stone),
            54 => Some(Unit::C),
            55 => Some(Unit::F),
            56 => Some(Unit::K),
            57 => Some(Unit::Ns),
            58 => Some(Unit::Us),
            59 => Some(Unit::Ms),
            60 => Some(Unit::S),
            61 => Some(Unit::Min),
            62 => Some(Unit::H),
            63 => Some(Unit::D),
            64 => Some(Unit::Wk),
            65 => Some(Unit::Month),
            66 => Some(Unit::Year),
            67 => Some(Unit::Mps),
            68 => Some(Unit::Kph),
            69 => Some(Unit::Mph),
            70 => Some(Unit::Kn),
            71 => Some(Unit::J),
            72 => Some(Unit::Kj),
            73 => Some(Unit::Cal),
            74 => Some(Unit::Kcal),
            75 => Some(Unit::Wh),
            76 => Some(Unit::Kwh),
            77 => Some(Unit::W),
            78 => Some(Unit::Kw),
            79 => Some(Unit::Mw),
            80 => Some(Unit::Hp),
            81 => Some(Unit::Pa),
            82 => Some(Unit::Kpa),
            83 => Some(Unit::Bar),
            84 => Some(Unit::Psi),
            85 => Some(Unit::Atm),
            86 => Some(Unit::N),
            87 => Some(Unit::Lbf),
            88 => Some(Unit::Rad),
            89 => Some(Unit::Deg),
            90 => Some(Unit::Grad),
            91 => Some(Unit::Turn),
            92 => Some(Unit::Hz),
            93 => Some(Unit::KHz),
            94 => Some(Unit::MHz),
            95 => Some(Unit::GHz),
            96 => Some(Unit::Rpm),
            97 => Some(Unit::Bps),
            98 => Some(Unit::Kbps),
            99 => Some(Unit::Mbps),
            100 => Some(Unit::Gbps),
            101 => Some(Unit::KBps),
            102 => Some(Unit::MBps),
            103 => Some(Unit::GBps),
            104 => Some(Unit::NewtonMeter),
            105 => Some(Unit::FtLb),
            _ => None,
        }
    }

    /// Parse a unit using universal SI symbols plus the active multilingual [`VocabChain`].
    fn parse_with_vocab(raw: &str, vocab: &crate::calc_vocab::VocabChain) -> Option<Unit> {
        if let Some(u) = Self::parse(raw) {
            return Some(u);
        }
        let folded = fold_ident_ascii(raw);
        vocab.lookup_unit(&folded).and_then(Self::from_id)
    }

    /// Parse a conversion target unit using SI symbols plus the active [`VocabChain`].
    fn parse_target_with_vocab(raw: &str, vocab: &crate::calc_vocab::VocabChain) -> Option<Unit> {
        if raw.eq_ignore_ascii_case("in") {
            Some(Unit::In)
        } else {
            Self::parse_with_vocab(raw, vocab)
        }
    }
    fn parse(raw: &str) -> Option<Unit> {
        // Case-sensitive disambiguations before falling through to lowercase aliases.
        match raw {
            "Nm" => return Some(Unit::NewtonMeter),
            "mW" => return Some(Unit::MilliWatt),
            "KBps" | "kBps" => return Some(Unit::KBps),
            "MBps" | "mBps" => return Some(Unit::MBps),
            "GBps" | "gBps" => return Some(Unit::GBps),
            _ => {}
        }
        let folded = fold_ident_ascii(raw);
        match folded.as_str() {
            "bit" | "bits" => Some(Unit::Bit),
            "kbit" | "kbits" => Some(Unit::Kbit),
            "mbit" | "mbits" => Some(Unit::Mbit),
            "gbit" | "gbits" => Some(Unit::Gbit),
            "tbit" | "tbits" => Some(Unit::Tbit),
            "b" | "byte" | "bytes" => Some(Unit::Bytes),
            "kib" => Some(Unit::KiB),
            "mib" => Some(Unit::MiB),
            "gib" => Some(Unit::GiB),
            "tib" => Some(Unit::TiB),
            "pib" => Some(Unit::PiB),
            "kb" => Some(Unit::KB),
            "mb" => Some(Unit::MB),
            "gb" => Some(Unit::GB),
            "tb" => Some(Unit::TB),
            "pb" => Some(Unit::PB),
            "nm" | "nanometro" | "nanometros" => Some(Unit::Nm),
            "um" | "micrometro" | "micrometros" => Some(Unit::Um),
            "mm" | "milimetro" | "milimetros" => Some(Unit::Mm),
            "cm" | "centimetro" | "centimetros" => Some(Unit::Cm),
            "m" | "meter" | "meters" | "metro" | "metros" => Some(Unit::M),
            "km" | "quilometro" | "quilometros" => Some(Unit::Km),
            "inch" | "inches" | "polegada" | "polegadas" => Some(Unit::In),
            "ft" | "foot" | "feet" | "pe" | "pes" => Some(Unit::Ft),
            "yd" | "yard" | "yards" | "jarda" | "jardas" => Some(Unit::Yd),
            "mi" | "mile" | "miles" | "milha" | "milhas" => Some(Unit::Mi),
            "nmi" => Some(Unit::Nmi),
            "au" => Some(Unit::Au),
            "ly" => Some(Unit::Ly),
            "mm2" | "sqmm" => Some(Unit::Mm2),
            "cm2" | "sqcm" => Some(Unit::Cm2),
            "m2" | "sqm" => Some(Unit::M2),
            "km2" | "sqkm" => Some(Unit::Km2),
            "ft2" | "sqft" => Some(Unit::Ft2),
            "ac" | "acre" | "acres" => Some(Unit::Acre),
            "ha" | "hectare" | "hectares" => Some(Unit::Ha),
            "ml" | "cc" | "mililitro" | "mililitros" => Some(Unit::Ml),
            "l" | "liter" | "liters" | "litre" | "litres" | "litro" | "litros" => Some(Unit::L),
            "m3" => Some(Unit::M3),
            "tsp" => Some(Unit::Tsp),
            "tbsp" => Some(Unit::Tbsp),
            "floz" => Some(Unit::FlOz),
            "cup" | "cups" | "xicara" | "xicaras" => Some(Unit::Cup),
            "pt" | "pint" | "pints" => Some(Unit::Pt),
            "qt" | "quart" | "quarts" => Some(Unit::Qt),
            "gal" | "gallon" | "gallons" | "galao" | "galoes" => Some(Unit::Gal),
            "ug" => Some(Unit::Ug),
            "mg" | "miligrama" | "miligramas" => Some(Unit::Mg),
            "g" | "gram" | "grams" | "grama" | "gramas" => Some(Unit::G),
            "kg" | "kilogram" | "kilograms" | "quilo" | "quilos" | "quilograma" | "quilogramas" => {
                Some(Unit::Kg)
            }
            "t" | "tonne" | "tonnes" | "tonelada" | "toneladas" => Some(Unit::Tonne),
            "oz" | "ounce" | "ounces" | "onca" | "oncas" => Some(Unit::Oz),
            "lb" | "lbs" | "libra" | "libras" => Some(Unit::Lb),
            "st" | "stone" | "stones" => Some(Unit::Stone),
            "c" | "degc" | "celsius" => Some(Unit::C),
            "f" | "degf" | "fahrenheit" => Some(Unit::F),
            "k" | "kelvin" => Some(Unit::K),
            "ns" => Some(Unit::Ns),
            "us" => Some(Unit::Us),
            "ms" | "milissegundo" | "milissegundos" => Some(Unit::Ms),
            "s" | "sec" | "secs" | "second" | "seconds" | "segundo" | "segundos" => Some(Unit::S),
            "min" | "mins" | "minute" | "minutes" | "minuto" | "minutos" => Some(Unit::Min),
            "h" | "hr" | "hrs" | "hour" | "hours" | "hora" | "horas" => Some(Unit::H),
            "d" | "day" | "days" | "dia" | "dias" => Some(Unit::D),
            "wk" | "wks" | "week" | "weeks" | "semana" | "semanas" => Some(Unit::Wk),
            "mo" | "month" | "months" | "mes" | "meses" => Some(Unit::Month),
            "yr" | "yrs" | "year" | "years" | "ano" | "anos" => Some(Unit::Year),
            "mps" => Some(Unit::Mps),
            "kph" | "kmh" => Some(Unit::Kph),
            "mph" => Some(Unit::Mph),
            "kn" | "knot" | "knots" => Some(Unit::Kn),
            "j" | "joule" | "joules" => Some(Unit::J),
            "kj" => Some(Unit::Kj),
            "cal" | "caloria" | "calorias" => Some(Unit::Cal),
            "kcal" | "quilocaloria" | "quilocalorias" => Some(Unit::Kcal),
            "wh" => Some(Unit::Wh),
            "kwh" => Some(Unit::Kwh),
            "w" | "watt" | "watts" => Some(Unit::W),
            "kw" | "quilowatt" | "quilowatts" => Some(Unit::Kw),
            "mw" => Some(Unit::Mw),
            "hp" => Some(Unit::Hp),
            "pa" => Some(Unit::Pa),
            "kpa" => Some(Unit::Kpa),
            "bar" => Some(Unit::Bar),
            "psi" => Some(Unit::Psi),
            "atm" => Some(Unit::Atm),
            "n" | "newton" | "newtons" => Some(Unit::N),
            "lbf" => Some(Unit::Lbf),
            "rad" | "radian" | "radians" | "radiano" | "radianos" => Some(Unit::Rad),
            "deg" | "degree" | "degrees" | "grau" | "graus" => Some(Unit::Deg),
            "grad" | "gon" => Some(Unit::Grad),
            "turn" | "turns" | "rev" | "revs" | "volta" | "voltas" => Some(Unit::Turn),
            "hz" | "hertz" => Some(Unit::Hz),
            "khz" => Some(Unit::KHz),
            "mhz" => Some(Unit::MHz),
            "ghz" => Some(Unit::GHz),
            "rpm" => Some(Unit::Rpm),
            "bps" => Some(Unit::Bps),
            "kbps" | "kbitps" => Some(Unit::Kbps),
            "mbps" | "mbitps" => Some(Unit::Mbps),
            "gbps" | "gbitps" => Some(Unit::Gbps),
            "kb_s" | "kbyps" => Some(Unit::KBps),
            "mb_s" | "mbyps" => Some(Unit::MBps),
            "gb_s" | "gbyps" => Some(Unit::GBps),
            "n_m" | "newtonm" | "newtonmeter" => Some(Unit::NewtonMeter),
            "ftlb" | "ft_lb" => Some(Unit::FtLb),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Unit::Bit => "bit",
            Unit::Kbit => "kbit",
            Unit::Mbit => "Mbit",
            Unit::Gbit => "Gbit",
            Unit::Tbit => "Tbit",
            Unit::Bytes => "B",
            Unit::KiB => "KiB",
            Unit::MiB => "MiB",
            Unit::GiB => "GiB",
            Unit::TiB => "TiB",
            Unit::PiB => "PiB",
            Unit::KB => "KB",
            Unit::MB => "MB",
            Unit::GB => "GB",
            Unit::TB => "TB",
            Unit::PB => "PB",
            Unit::Nm => "nm",
            Unit::Um => "µm",
            Unit::Mm => "mm",
            Unit::Cm => "cm",
            Unit::M => "m",
            Unit::Km => "km",
            Unit::In => "in",
            Unit::Ft => "ft",
            Unit::Yd => "yd",
            Unit::Mi => "mi",
            Unit::Nmi => "nmi",
            Unit::Au => "AU",
            Unit::Ly => "ly",
            Unit::Mm2 => "mm²",
            Unit::Cm2 => "cm²",
            Unit::M2 => "m²",
            Unit::Km2 => "km²",
            Unit::Ft2 => "ft²",
            Unit::Acre => "ac",
            Unit::Ha => "ha",
            Unit::Ml => "mL",
            Unit::L => "L",
            Unit::M3 => "m³",
            Unit::Tsp => "tsp",
            Unit::Tbsp => "tbsp",
            Unit::FlOz => "floz",
            Unit::Cup => "cup",
            Unit::Pt => "pt",
            Unit::Qt => "qt",
            Unit::Gal => "gal",
            Unit::Ug => "µg",
            Unit::Mg => "mg",
            Unit::G => "g",
            Unit::Kg => "kg",
            Unit::Tonne => "t",
            Unit::Oz => "oz",
            Unit::Lb => "lb",
            Unit::Stone => "st",
            Unit::C => "°C",
            Unit::F => "°F",
            Unit::K => "K",
            Unit::Ns => "ns",
            Unit::Us => "µs",
            Unit::Ms => "ms",
            Unit::S => "s",
            Unit::Min => "min",
            Unit::H => "h",
            Unit::D => "d",
            Unit::Wk => "wk",
            Unit::Month => "mo",
            Unit::Year => "yr",
            Unit::Mps => "m/s",
            Unit::Kph => "km/h",
            Unit::Mph => "mph",
            Unit::Kn => "kn",
            Unit::J => "J",
            Unit::Kj => "kJ",
            Unit::Cal => "cal",
            Unit::Kcal => "kcal",
            Unit::Wh => "Wh",
            Unit::Kwh => "kWh",
            Unit::W => "W",
            Unit::Kw => "kW",
            Unit::Mw => "MW",
            Unit::MilliWatt => "mW",
            Unit::Hp => "hp",
            Unit::Pa => "Pa",
            Unit::Kpa => "kPa",
            Unit::Bar => "bar",
            Unit::Psi => "psi",
            Unit::Atm => "atm",
            Unit::N => "N",
            Unit::Lbf => "lbf",
            Unit::Rad => "rad",
            Unit::Deg => "deg",
            Unit::Grad => "grad",
            Unit::Turn => "turn",
            Unit::Hz => "Hz",
            Unit::KHz => "kHz",
            Unit::MHz => "MHz",
            Unit::GHz => "GHz",
            Unit::Rpm => "rpm",
            Unit::Bps => "bps",
            Unit::Kbps => "kbps",
            Unit::Mbps => "Mbps",
            Unit::Gbps => "Gbps",
            Unit::KBps => "KB/s",
            Unit::MBps => "MB/s",
            Unit::GBps => "GB/s",
            Unit::NewtonMeter => "Nm",
            Unit::FtLb => "ft-lb",
        }
    }

    fn dim(self) -> Dim {
        match self {
            Unit::Bit
            | Unit::Kbit
            | Unit::Mbit
            | Unit::Gbit
            | Unit::Tbit
            | Unit::Bytes
            | Unit::KiB
            | Unit::MiB
            | Unit::GiB
            | Unit::TiB
            | Unit::PiB
            | Unit::KB
            | Unit::MB
            | Unit::GB
            | Unit::TB
            | Unit::PB => Dim::Data,
            Unit::Nm
            | Unit::Um
            | Unit::Mm
            | Unit::Cm
            | Unit::M
            | Unit::Km
            | Unit::In
            | Unit::Ft
            | Unit::Yd
            | Unit::Mi
            | Unit::Nmi
            | Unit::Au
            | Unit::Ly => Dim::Length,
            Unit::Mm2 | Unit::Cm2 | Unit::M2 | Unit::Km2 | Unit::Ft2 | Unit::Acre | Unit::Ha => {
                Dim::Area
            }
            Unit::Ml
            | Unit::L
            | Unit::M3
            | Unit::Tsp
            | Unit::Tbsp
            | Unit::FlOz
            | Unit::Cup
            | Unit::Pt
            | Unit::Qt
            | Unit::Gal => Dim::Volume,
            Unit::Ug
            | Unit::Mg
            | Unit::G
            | Unit::Kg
            | Unit::Tonne
            | Unit::Oz
            | Unit::Lb
            | Unit::Stone => Dim::Mass,
            Unit::C | Unit::F | Unit::K => Dim::Temp,
            Unit::Ns
            | Unit::Us
            | Unit::Ms
            | Unit::S
            | Unit::Min
            | Unit::H
            | Unit::D
            | Unit::Wk
            | Unit::Month
            | Unit::Year => Dim::Duration,
            Unit::Mps | Unit::Kph | Unit::Mph | Unit::Kn => Dim::Speed,
            Unit::J | Unit::Kj | Unit::Cal | Unit::Kcal | Unit::Wh | Unit::Kwh => Dim::Energy,
            Unit::W | Unit::Kw | Unit::Mw | Unit::MilliWatt | Unit::Hp => Dim::Power,
            Unit::Pa | Unit::Kpa | Unit::Bar | Unit::Psi | Unit::Atm => Dim::Pressure,
            Unit::N | Unit::Lbf => Dim::Force,
            Unit::Rad | Unit::Deg | Unit::Grad | Unit::Turn => Dim::Angle,
            Unit::Hz | Unit::KHz | Unit::MHz | Unit::GHz | Unit::Rpm => Dim::Frequency,
            Unit::Bps
            | Unit::Kbps
            | Unit::Mbps
            | Unit::Gbps
            | Unit::KBps
            | Unit::MBps
            | Unit::GBps => Dim::DataRate,
            Unit::NewtonMeter | Unit::FtLb => Dim::Torque,
        }
    }

    fn linear_factor(self) -> f64 {
        match self {
            Unit::Bit => 0.125,
            Unit::Kbit => 125.0,
            Unit::Mbit => 125_000.0,
            Unit::Gbit => 125_000_000.0,
            Unit::Tbit => 125_000_000_000.0,
            Unit::Bytes => 1.0,
            Unit::KiB => 1024.0,
            Unit::MiB => 1024.0 * 1024.0,
            Unit::GiB => 1024.0 * 1024.0 * 1024.0,
            Unit::TiB => 1024.0 * 1024.0 * 1024.0 * 1024.0,
            Unit::PiB => 1024.0 * 1024.0 * 1024.0 * 1024.0 * 1024.0,
            Unit::KB => 1000.0,
            Unit::MB => 1_000_000.0,
            Unit::GB => 1_000_000_000.0,
            Unit::TB => 1_000_000_000_000.0,
            Unit::PB => 1_000_000_000_000_000.0,
            Unit::Nm => 1e-9,
            Unit::Um => 1e-6,
            Unit::Mm => 0.001,
            Unit::Cm => 0.01,
            Unit::M => 1.0,
            Unit::Km => 1000.0,
            Unit::In => 0.0254,
            Unit::Ft => 0.3048,
            Unit::Yd => 0.9144,
            Unit::Mi => 1609.344,
            Unit::Nmi => 1852.0,
            Unit::Au => 149_597_870_700.0,
            Unit::Ly => 9.460_730_472_580_8e15,
            Unit::Mm2 => 1e-6,
            Unit::Cm2 => 1e-4,
            Unit::M2 => 1.0,
            Unit::Km2 => 1e6,
            Unit::Ft2 => 0.092_903_04,
            Unit::Acre => 4_046.856_422_4,
            Unit::Ha => 10_000.0,
            Unit::Ml => 0.001,
            Unit::L => 1.0,
            Unit::M3 => 1000.0,
            Unit::Tsp => 0.004_928_921_593_75,
            Unit::Tbsp => 0.014_786_764_781_25,
            Unit::FlOz => 0.029_573_529_562_5,
            Unit::Cup => 0.236_588_236_5,
            Unit::Pt => 0.473_176_473,
            Unit::Qt => 0.946_352_946,
            Unit::Gal => 3.785_411_784,
            Unit::Ug => 1e-6,
            Unit::Mg => 0.001,
            Unit::G => 1.0,
            Unit::Kg => 1000.0,
            Unit::Tonne => 1_000_000.0,
            Unit::Oz => 28.349_523_125,
            Unit::Lb => 453.592_37,
            Unit::Stone => 6_350.293_18,
            Unit::C | Unit::F | Unit::K => 1.0,
            Unit::Ns => 1e-9,
            Unit::Us => 1e-6,
            Unit::Ms => 0.001,
            Unit::S => 1.0,
            Unit::Min => 60.0,
            Unit::H => 3600.0,
            Unit::D => 86_400.0,
            Unit::Wk => 604_800.0,
            Unit::Month => 30.436_875 * 86_400.0,
            Unit::Year => 365.25 * 86_400.0,
            Unit::Mps => 1.0,
            Unit::Kph => 1.0 / 3.6,
            Unit::Mph => 0.447_04,
            Unit::Kn => 0.514_444_444_444_444_5,
            Unit::J => 1.0,
            Unit::Kj => 1000.0,
            Unit::Cal => 4.184,
            Unit::Kcal => 4184.0,
            Unit::Wh => 3600.0,
            Unit::Kwh => 3_600_000.0,
            Unit::W => 1.0,
            Unit::Kw => 1000.0,
            Unit::Mw => 1_000_000.0,
            Unit::MilliWatt => 0.001,
            Unit::Hp => 745.699_871_582_270_2,
            Unit::Pa => 1.0,
            Unit::Kpa => 1000.0,
            Unit::Bar => 100_000.0,
            Unit::Psi => 6_894.757_293_168,
            Unit::Atm => 101_325.0,
            Unit::N => 1.0,
            Unit::Lbf => 4.448_221_615_260_5,
            Unit::Rad => 1.0,
            Unit::Deg => math::PI / 180.0,
            Unit::Grad => math::PI / 200.0,
            Unit::Turn => math::TAU,
            Unit::Hz => 1.0,
            Unit::KHz => 1000.0,
            Unit::MHz => 1_000_000.0,
            Unit::GHz => 1_000_000_000.0,
            Unit::Rpm => 1.0 / 60.0,
            Unit::Bps => 1.0,
            Unit::Kbps => 1000.0,
            Unit::Mbps => 1_000_000.0,
            Unit::Gbps => 1_000_000_000.0,
            Unit::KBps => 8000.0,
            Unit::MBps => 8_000_000.0,
            Unit::GBps => 8_000_000_000.0,
            Unit::NewtonMeter => 1.0,
            Unit::FtLb => 1.355_817_948_331_4,
        }
    }
}

impl core::fmt::Display for Unit {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.label())
    }
}

// ---------------------------------------------------------------------------
// Values & formatting
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BaseFmt {
    Dec,
    Hex,
    Bin,
    Oct,
}

#[derive(Debug, Clone)]
enum Val {
    Num {
        v: f64,
        unit: Option<Unit>,
        is_percent: bool,
        base_fmt: BaseFmt,
    },
    Date(i64),
    Str(String),
    Sym(crate::cas::Expr),
}

impl Val {
    fn num(v: f64) -> Self {
        Val::Num {
            v,
            unit: None,
            is_percent: false,
            base_fmt: BaseFmt::Dec,
        }
    }

    fn num_unit(v: f64, unit: Unit) -> Self {
        Val::Num {
            v,
            unit: Some(unit),
            is_percent: false,
            base_fmt: BaseFmt::Dec,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            Val::Num { v, .. } => Some(*v),
            Val::Sym(e) => e.as_f64(),
            _ => None,
        }
    }

    fn to_cas_expr(&self) -> Option<crate::cas::Expr> {
        match self {
            Val::Num { v, unit: None, .. } => Some(crate::cas::Expr::from_f64(*v)),
            Val::Sym(e) => Some(e.clone()),
            _ => None,
        }
    }

    fn format_with(&self, decimal: DecimalSep) -> String {
        match self {
            Val::Num {
                v,
                unit,
                is_percent,
                base_fmt,
            } => {
                if *base_fmt != BaseFmt::Dec
                    && unit.is_none()
                    && let Some(n) = round_exact_i64(*v)
                {
                    return format_base(n, *base_fmt);
                }
                if *is_percent && unit.is_none() {
                    let s = format_number_with(*v * 100.0, decimal);
                    return format!("{s}%");
                }
                let s = format_number_with(*v, decimal);
                if let Some(u) = unit {
                    format!("{s} {}", u.label())
                } else {
                    s
                }
            }
            Val::Date(ms) => format_date_ms(*ms),
            Val::Str(s) => format!("\"{s}\""),
            Val::Sym(e) => e.format_with(decimal),
        }
    }
}

fn format_base(n: i64, base: BaseFmt) -> String {
    match base {
        BaseFmt::Hex => {
            if n < 0 {
                format!("-0x{:x}", n.unsigned_abs())
            } else {
                format!("0x{:x}", n)
            }
        }
        BaseFmt::Bin => {
            if n < 0 {
                format!("-0b{:b}", n.unsigned_abs())
            } else {
                format!("0b{:b}", n)
            }
        }
        BaseFmt::Oct => {
            if n < 0 {
                format!("-0o{:o}", n.unsigned_abs())
            } else {
                format!("0o{:o}", n)
            }
        }
        BaseFmt::Dec => n.to_string(),
    }
}

pub(crate) fn round_exact_i64(val: f64) -> Option<i64> {
    const TWO_POW_63: f64 = 9_223_372_036_854_775_808.0;
    if !val.is_finite() || !(-TWO_POW_63..TWO_POW_63).contains(&val) {
        return None;
    }
    let nearest = if math::abs(val) <= 9_007_199_254_740_992.0 {
        math::round(val) as i64
    } else {
        val as i64
    };
    if math::abs(val - (nearest as f64)) < 1e-9 {
        Some(nearest)
    } else {
        None
    }
}

fn int_base_detail(val: f64) -> String {
    match round_exact_i64(val) {
        Some(n) if n >= 0 => format!("0x{:x} · 0b{:b}", n, n),
        _ => String::new(),
    }
}

fn unit_detail(val: f64, unit: Unit) -> String {
    match unit.dim() {
        Dim::Data => {
            let bytes = val * unit.linear_factor();
            if bytes >= 0.0 && bytes <= (u64::MAX as f64) {
                crate::settings::size_text(bytes as u64)
            } else {
                String::new()
            }
        }
        _ => String::new(),
    }
}

pub(crate) fn format_number_with(val: f64, decimal: DecimalSep) -> String {
    if !val.is_finite() {
        return String::new();
    }
    if val == 0.0 {
        return String::from("0");
    }
    let ax = math::abs(val);
    if (0.5..1e15).contains(&ax)
        && let Some(int) = round_exact_i64(val)
    {
        return int.to_string();
    }
    let mut out = if !(1e-6..1e15).contains(&ax) {
        let s = format!("{val:.8e}");
        if let Some((mant, exp)) = s.split_once('e') {
            let m = mant.trim_end_matches('0').trim_end_matches('.');
            format!("{m}e{exp}")
        } else {
            s
        }
    } else {
        let s = format!("{val:.8}");
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        if trimmed == "-0" {
            String::from("0")
        } else {
            trimmed.to_string()
        }
    };
    if decimal == DecimalSep::Comma {
        out = out.replace('.', ",");
    }
    out
}

/// Format a finite number with locale-appropriate thousands separators when `|val| >= 10_000`.
/// Keeps small values and scientific notation unchanged; used only for summary/display labels.
fn format_number_grouped(val: f64, decimal: DecimalSep) -> String {
    let raw = format_number_with(val, decimal);
    if !val.is_finite() || math::abs(val) < 10_000.0 || raw.contains('e') || raw.contains('E') {
        return raw;
    }
    let (neg, unsigned) = match raw.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, raw.as_str()),
    };
    let dec_ch = match decimal {
        DecimalSep::Dot => '.',
        DecimalSep::Comma => ',',
    };
    let group_ch = match decimal {
        DecimalSep::Dot => ',',
        DecimalSep::Comma => '.',
    };
    let (int_part, frac_part) = match unsigned.split_once(dec_ch) {
        Some((i, f)) => (i, Some(f)),
        None => (unsigned, None),
    };
    if int_part.len() <= 3 || !int_part.bytes().all(|b| b.is_ascii_digit()) {
        return raw;
    }
    let mut grouped = String::with_capacity(raw.len() + int_part.len() / 3);
    if neg {
        grouped.push('-');
    }
    let rem = int_part.len() % 3;
    for (idx, b) in int_part.bytes().enumerate() {
        if idx > 0 && (idx == rem || (idx > rem && (idx - rem).is_multiple_of(3))) {
            grouped.push(group_ch);
        }
        grouped.push(b as char);
    }
    if let Some(frac) = frac_part {
        grouped.push(dec_ch);
        grouped.push_str(frac);
    }
    grouped
}

fn format_roman(mut n: i64) -> Option<String> {
    if !(1..=3999).contains(&n) {
        return None;
    }
    const TABLE: &[(i64, &str)] = &[
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut out = String::new();
    for &(v, sym) in TABLE {
        while n >= v {
            out.push_str(sym);
            n -= v;
        }
    }
    Some(out)
}

fn format_radix(n: i64, radix: u32) -> Option<String> {
    if !(2..=36).contains(&radix) {
        return None;
    }
    if n == 0 {
        return Some(String::from("0"));
    }
    let neg = n < 0;
    let mut v = n.unsigned_abs();
    let r = radix as u64;
    let mut digits = Vec::new();
    while v > 0 {
        let d = (v % r) as u8;
        let ch = if d < 10 {
            (b'0' + d) as char
        } else {
            (b'a' + (d - 10)) as char
        };
        digits.push(ch);
        v /= r;
    }
    if neg {
        digits.push('-');
    }
    digits.reverse();
    Some(digits.into_iter().collect())
}

fn parse_radix_str(raw: &str, radix: u32) -> Option<f64> {
    if !(2..=36).contains(&radix) {
        return None;
    }
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let neg = if bytes[i] == b'-' {
        i += 1;
        true
    } else if bytes[i] == b'+' {
        i += 1;
        false
    } else {
        false
    };
    let mut int_val = 0.0f64;
    let mut frac_val = 0.0f64;
    let mut frac_scale = 1.0f64;
    let mut seen_dot = false;
    let mut digits = 0usize;
    let bf = radix as f64;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'_' {
            i += 1;
            continue;
        }
        if c == b'.' && !seen_dot {
            seen_dot = true;
            i += 1;
            continue;
        }
        let d = digit_for_base(c)?;
        if d >= radix {
            return None;
        }
        digits += 1;
        if seen_dot {
            frac_scale *= bf;
            frac_val += (d as f64) / frac_scale;
        } else {
            int_val = int_val * bf + (d as f64);
        }
        i += 1;
    }
    if digits == 0 {
        return None;
    }
    let out = if neg {
        -(int_val + frac_val)
    } else {
        int_val + frac_val
    };
    out.is_finite().then_some(out)
}

// ---------------------------------------------------------------------------
// Lexer & syntax-highlight spans
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Tok {
    Num { val: f64, base_fmt: BaseFmt },
    Ident(String),
    Str(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Caret,
    Bang,
    Tilde,
    At,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Prime,
    Eq,
    EqEq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    Shl,
    Shr,
    UShr,
    BitAnd,
    BitOr,
    AndAnd,
    OrOr,
    Question,
    Colon,
    Sqrt,
    Pow2,
    Pow3,
    DegSym,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    CaretEq,
}

fn split_comment(line: &str) -> (&str, Option<&str>) {
    let bytes = line.as_bytes();
    let mut in_quote = false;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => in_quote = !in_quote,
            b'/' if !in_quote && i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                return (&line[..i], Some(&line[i..]));
            }
            b'#' if !in_quote => {
                return (&line[..i], Some(&line[i..]));
            }
            _ => {}
        }
        i += 1;
    }
    (line, None)
}

fn is_latin_ident_start(ch: char) -> bool {
    crate::calc_vocab::is_unicode_ident_start(ch)
}

fn is_latin_ident_cont(ch: char) -> bool {
    crate::calc_vocab::is_unicode_ident_cont(ch)
}

/// Canonical Unicode identifier normalizer (ASCII lowercase, diacritic/script folding).
pub(crate) fn fold_ident_ascii(s: &str) -> String {
    crate::calc_vocab::fold_ident_unicode(s)
}

/// Written unary functions allowed without parentheses when `natural_mode` is active.
fn is_written_unary_fn(folded: &str) -> bool {
    matches!(
        folded,
        "raiz"
            | "raiz3"
            | "raizcubica"
            | "dobro"
            | "triplo"
            | "quadruplo"
            | "metade"
            | "terco"
            | "quadrado"
            | "cubo"
            | "inverso"
            | "fatorial"
            | "seno"
            | "sen"
            | "dseno"
            | "dsen"
            | "cosseno"
            | "tangente"
            | "double"
            | "triple"
            | "quadruple"
            | "half"
            | "third"
            | "square"
            | "cube"
            | "reciprocal"
            | "factorial"
            | "sqrt"
            | "cbrt"
    )
}

fn is_keyword_op(lower: &str) -> bool {
    matches!(
        lower,
        "to" | "in"
            | "as"
            | "of"
            | "off"
            | "onto"
            | "mod"
            | "rem"
            | "div"
            | "xor"
            | "bitxor"
            | "and"
            | "or"
            | "not"
            | "bitand"
            | "bitor"
            | "nand"
            | "nor"
            | "shl"
            | "shr"
            | "ushr"
            | "plus"
            | "minus"
            | "times"
            | "over"
    )
}

fn is_reserved_name(lower: &str) -> bool {
    matches!(
        lower,
        "pi" | "tau"
            | "e"
            | "phi"
            | "ln2"
            | "ln10"
            | "sqrt2"
            | "sqrt3"
            | "euler"
            | "egamma"
            | "c_light"
            | "speed_of_light"
            | "g_earth"
            | "g_grav"
            | "big_g"
            | "h_planck"
            | "hbar"
            | "k_b"
            | "k_boltz"
            | "n_a"
            | "avogadro"
            | "na"
            | "r_gas"
            | "gas_const"
            | "e_charge"
            | "q_e"
            | "eps0"
            | "epsilon_0"
            | "mu0"
            | "mu_0"
            | "sigma_sb"
            | "stefan_boltzmann"
            | "g0"
            | "g_std"
            | "m_e"
            | "m_p"
            | "m_n"
            | "atm_pa"
            | "au_dist"
            | "ev_j"
            | "planck"
            | "boltzmann"
            | "true"
            | "false"
            | "ans"
            | "prev"
            | "sum"
            | "total"
            | "avg"
            | "mean"
            | "median"
            | "min"
            | "max"
            | "prod"
            | "stdev"
            | "stddev"
            | "count"
            | "grandtotal"
    )
}

fn is_builtin_fn(lower: &str) -> bool {
    matches!(
        lower,
        "sin"
            | "cos"
            | "tan"
            | "sec"
            | "csc"
            | "cot"
            | "asin"
            | "acos"
            | "atan"
            | "atan2"
            | "asec"
            | "acsc"
            | "acot"
            | "dsin"
            | "dcos"
            | "dtan"
            | "dsec"
            | "dcsc"
            | "dcot"
            | "dasin"
            | "dacos"
            | "datan"
            | "datan2"
            | "sinh"
            | "cosh"
            | "tanh"
            | "sech"
            | "csch"
            | "coth"
            | "asinh"
            | "acosh"
            | "atanh"
            | "deg"
            | "rad2deg"
            | "rad"
            | "deg2rad"
            | "sqrt"
            | "cbrt"
            | "root"
            | "pow"
            | "exp"
            | "exp2"
            | "expm1"
            | "ln"
            | "ln1p"
            | "log1p"
            | "log"
            | "log10"
            | "log2"
            | "hypot"
            | "lgamma"
            | "erf"
            | "erfc"
            | "sinc"
            | "sigmoid"
            | "logit"
            | "abs"
            | "gabs"
            | "sign"
            | "round"
            | "roundm"
            | "floor"
            | "ceil"
            | "ceiling"
            | "trunc"
            | "frac"
            | "clamp"
            | "lerp"
            | "invlerp"
            | "remap"
            | "step"
            | "smoothstep"
            | "idiv"
            | "rem"
            | "wrap"
            | "factorial"
            | "dfact"
            | "gamma"
            | "gcd"
            | "lcm"
            | "ncr"
            | "choose"
            | "comb"
            | "npr"
            | "perm"
            | "fib"
            | "isprime"
            | "nextprime"
            | "mod"
            | "modulus"
            | "fmod"
            | "tmod"
            | "min"
            | "max"
            | "average"
            | "mean"
            | "median"
            | "sum"
            | "prod"
            | "product"
            | "geomean"
            | "harmmean"
            | "rms"
            | "var"
            | "variance"
            | "vars"
            | "stdev"
            | "stddev"
            | "stdevs"
            | "range"
            | "percentile"
            | "pct"
            | "pctchg"
            | "normpdf"
            | "normcdf"
            | "zif"
            | "if"
            | "se"
            | "f2c"
            | "c2f"
            | "c2k"
            | "k2c"
            | "f2k"
            | "k2f"
            | "hex"
            | "bin"
            | "oct"
            | "dec"
            | "base"
            | "frombase"
            | "bitand"
            | "bitor"
            | "bitxor"
            | "bitnot"
            | "shl"
            | "shr"
            | "ushr"
            | "rol"
            | "rol32"
            | "ror"
            | "ror32"
            | "rol64"
            | "ror64"
            | "popcount"
            | "bitcount"
            | "clz"
            | "clz32"
            | "ctz"
            | "bitlen"
            | "bswap16"
            | "bswap32"
            | "mask"
            | "setbit"
            | "clearbit"
            | "togglebit"
            | "getbit"
            | "align"
            | "ispow2"
            | "nextpow2"
            | "rgb"
            | "roman"
            | "compound"
            | "fv"
            | "pv"
            | "pmt"
            | "cagr"
            | "rule72"
            | "discount"
            | "markup"
            | "margin"
            | "tip"
            | "date"
            | "now"
            | "today"
            | "year"
            | "month"
            | "day"
            | "hour"
            | "minute"
            | "second"
            | "weekday"
            | "dayofyear"
            | "isleap"
            | "daysinmonth"
            | "datediff"
            | "adddays"
            | "addweeks"
            | "addmonths"
            | "addyears"
            | "unix"
            | "fromunix"
            | "raiz"
            | "raiz3"
            | "raizcubica"
            | "sen"
            | "seno"
            | "dsen"
            | "dseno"
            | "cosseno"
            | "tangente"
            | "arcsen"
            | "arcoseno"
            | "arccos"
            | "arcocosseno"
            | "arctan"
            | "arcotangente"
            | "fatorial"
            | "media"
            | "soma"
            | "mediana"
            | "arredondar"
            | "arredonda"
            | "piso"
            | "chao"
            | "teto"
            | "potencia"
            | "pot"
            | "logaritmo"
            | "mdc"
            | "mmc"
            | "primo"
            | "eprimo"
            | "porcentagem"
            | "porcento"
            | "hoje"
            | "agora"
            | "dobro"
            | "double"
            | "triplo"
            | "triple"
            | "quadruplo"
            | "quadruple"
            | "metade"
            | "half"
            | "terco"
            | "third"
            | "quadrado"
            | "square"
            | "cubo"
            | "cube"
            | "inverso"
            | "reciprocal"
    ) || crate::cas::is_cas_fn_name(lower)
}

fn digit_for_base(c: u8) -> Option<u32> {
    match c {
        b'0'..=b'9' => Some((c - b'0') as u32),
        b'a'..=b'z' => Some((c - b'a') as u32 + 10),
        b'A'..=b'Z' => Some((c - b'A') as u32 + 10),
        _ => None,
    }
}

/// Parse backtick base literals: ``2`1010``, ``x`ff``, ``8`-77``, ``16`1a.8``.
fn parse_backtick_radix(
    input: &str,
    start: usize,
    decimal: DecimalSep,
) -> Option<(f64, BaseFmt, usize)> {
    let bytes = input.as_bytes();
    let tick = if start + 3 <= bytes.len() && bytes[start + 1] == b'`' {
        start + 1
    } else if start + 4 <= bytes.len()
        && bytes[start].is_ascii_digit()
        && bytes[start + 1].is_ascii_digit()
        && bytes[start + 2] == b'`'
    {
        start + 2
    } else {
        return None;
    };
    let (base, base_fmt) = if tick == start + 1 {
        let bch = bytes[start].to_ascii_lowercase();
        if bch == b'x' {
            (16u32, BaseFmt::Hex)
        } else {
            let b = digit_for_base(bch)?;
            if !(2..=36).contains(&b) {
                return None;
            }
            let fmt = match b {
                2 => BaseFmt::Bin,
                8 => BaseFmt::Oct,
                16 => BaseFmt::Hex,
                _ => BaseFmt::Dec,
            };
            (b, fmt)
        }
    } else {
        let b = ((bytes[start] - b'0') as u32) * 10 + (bytes[start + 1] - b'0') as u32;
        if !(2..=36).contains(&b) {
            return None;
        }
        let fmt = match b {
            2 => BaseFmt::Bin,
            8 => BaseFmt::Oct,
            16 => BaseFmt::Hex,
            _ => BaseFmt::Dec,
        };
        (b, fmt)
    };
    let mut i = tick + 1;
    let neg = if i < bytes.len() && bytes[i] == b'-' {
        i += 1;
        true
    } else {
        false
    };
    let mut int_val = 0.0f64;
    let mut frac_val = 0.0f64;
    let mut frac_scale = 1.0f64;
    let mut seen_dot = false;
    let mut digits = 0usize;
    let bf = base as f64;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'_' {
            i += 1;
            continue;
        }
        let is_dec_sep = (c == b'.')
            || (decimal == DecimalSep::Comma
                && c == b','
                && i + 1 < bytes.len()
                && digit_for_base(bytes[i + 1]).is_some_and(|d| d < base));
        if is_dec_sep && !seen_dot {
            seen_dot = true;
            i += 1;
            continue;
        }
        match digit_for_base(c) {
            Some(d) if d < base => {
                digits += 1;
                if seen_dot {
                    frac_scale *= bf;
                    frac_val += (d as f64) / frac_scale;
                } else {
                    int_val = int_val * bf + (d as f64);
                }
                i += 1;
            }
            _ => break,
        }
    }
    if digits == 0 {
        return None;
    }
    let out = if neg {
        -(int_val + frac_val)
    } else {
        int_val + frac_val
    };
    out.is_finite().then_some((out, base_fmt, i))
}

/// Match European thousands-dot grouping followed by decimal comma (e.g. `1.000,50`).
fn match_comma_thousands(bytes: &[u8]) -> Option<usize> {
    let mut i = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 || i > 3 || i >= bytes.len() || bytes[i] != b'.' {
        return None;
    }
    let mut groups = 0usize;
    while i < bytes.len() && bytes[i] == b'.' {
        let gstart = i + 1;
        let mut j = gstart;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j - gstart != 3 {
            return None;
        }
        groups += 1;
        i = j;
    }
    if groups > 0 && i + 1 < bytes.len() && bytes[i] == b',' && bytes[i + 1].is_ascii_digit() {
        let mut j = i + 1;
        while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b'_') {
            j += 1;
        }
        Some(j)
    } else {
        None
    }
}

fn parse_number_token(
    input: &str,
    start: usize,
    decimal: DecimalSep,
) -> Option<(f64, BaseFmt, usize)> {
    let rest = &input[start..];
    let bytes = rest.as_bytes();
    if let Some((v, fmt, end)) = parse_backtick_radix(input, start, decimal) {
        return Some((v, fmt, end));
    }
    if rest.starts_with("0x") || rest.starts_with("0X") {
        let mut end = 2usize;
        while end < bytes.len() && (bytes[end].is_ascii_hexdigit() || bytes[end] == b'_') {
            end += 1;
        }
        let cleaned: String = rest[2..end].chars().filter(|c| *c != '_').collect();
        if cleaned.is_empty() {
            return None;
        }
        let val = u64::from_str_radix(&cleaned, 16).ok()? as f64;
        return Some((val, BaseFmt::Dec, start + end));
    }
    if rest.starts_with("0b") || rest.starts_with("0B") {
        let mut end = 2usize;
        while end < bytes.len() && matches!(bytes[end], b'0' | b'1' | b'_') {
            end += 1;
        }
        let cleaned: String = rest[2..end].chars().filter(|c| *c != '_').collect();
        if cleaned.is_empty() {
            return None;
        }
        let val = u64::from_str_radix(&cleaned, 2).ok()? as f64;
        return Some((val, BaseFmt::Dec, start + end));
    }
    if rest.starts_with("0o") || rest.starts_with("0O") {
        let mut end = 2usize;
        while end < bytes.len() && matches!(bytes[end], b'0'..=b'7' | b'_') {
            end += 1;
        }
        let cleaned: String = rest[2..end].chars().filter(|c| *c != '_').collect();
        if cleaned.is_empty() {
            return None;
        }
        let val = u64::from_str_radix(&cleaned, 8).ok()? as f64;
        return Some((val, BaseFmt::Dec, start + end));
    }

    let (mut end, thousands_comma) = if decimal == DecimalSep::Comma
        && let Some(t_end) = match_comma_thousands(bytes)
    {
        (t_end, true)
    } else {
        let mut e = 0usize;
        let mut seps = 0usize;
        let mut digits = 0usize;
        while e < bytes.len() {
            let b = bytes[e];
            if b.is_ascii_digit() {
                digits += 1;
                e += 1;
            } else if seps == 0
                && (b == b'.'
                    || (decimal == DecimalSep::Comma
                        && b == b','
                        && e + 1 < bytes.len()
                        && bytes[e + 1].is_ascii_digit()))
            {
                seps += 1;
                e += 1;
            } else if b == b'_' {
                e += 1;
            } else {
                break;
            }
        }
        if digits == 0 {
            return None;
        }
        (e, false)
    };
    // Optional scientific notation exponent (`1.5e6`, `1,5e6`, `2e-3`).
    if end < bytes.len() && matches!(bytes[end], b'e' | b'E') {
        let exp_start = end;
        let mut j = end + 1;
        if j < bytes.len() && matches!(bytes[j], b'+' | b'-') {
            j += 1;
        }
        let exp_digits_start = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > exp_digits_start {
            end = j;
        } else {
            end = exp_start;
        }
    }
    let cleaned: String = if thousands_comma {
        rest[..end]
            .chars()
            .filter(|c| *c != '_' && *c != '.')
            .map(|c| if c == ',' { '.' } else { c })
            .collect()
    } else {
        rest[..end]
            .chars()
            .filter(|c| *c != '_')
            .map(|c| if c == ',' { '.' } else { c })
            .collect()
    };
    let val: f64 = cleaned.parse().ok()?;
    val.is_finite().then_some((val, BaseFmt::Dec, start + end))
}

pub(crate) fn tokenize_with_vocab(
    raw_input: &str,
    decimal: DecimalSep,
    vocab: &crate::calc_vocab::VocabChain,
) -> Option<Vec<Tok>> {
    let normalized = crate::calc_vocab::normalize_input_chars(raw_input);
    let input = normalized.as_str();
    let bytes = input.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'"' {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() && bytes[j] != b'"' {
                j += 1;
            }
            if j >= bytes.len() {
                return None;
            }
            out.push(Tok::Str(input[start..j].to_string()));
            i = j + 1;
            continue;
        }
        // Check backtick radix first (handles `x`ff, `a`10, `2`1010, `16`1a.8, etc.).
        if (i + 2 < bytes.len() && bytes[i + 1] == b'`')
            || (i + 3 < bytes.len()
                && bytes[i].is_ascii_digit()
                && bytes[i + 1].is_ascii_digit()
                && bytes[i + 2] == b'`')
        {
            let (val, base_fmt, next) = parse_backtick_radix(input, i, decimal)?;
            out.push(Tok::Num { val, base_fmt });
            i = next;
            continue;
        }
        // Three-character operators.
        if i + 2 < bytes.len() && &bytes[i..i + 3] == b">>>" {
            out.push(Tok::UShr);
            i += 3;
            continue;
        }
        // Two-character operators.
        if i + 1 < bytes.len() {
            let pair = &bytes[i..i + 2];
            let two = match pair {
                b"**" => Some(Tok::Caret),
                b"==" => Some(Tok::EqEq),
                b"!=" => Some(Tok::NotEq),
                b"<=" => Some(Tok::LtEq),
                b">=" => Some(Tok::GtEq),
                b"<<" => Some(Tok::Shl),
                b">>" => Some(Tok::Shr),
                b"&&" => Some(Tok::AndAnd),
                b"||" => Some(Tok::OrOr),
                b"+=" => Some(Tok::PlusEq),
                b"-=" => Some(Tok::MinusEq),
                b"*=" => Some(Tok::StarEq),
                b"/=" => Some(Tok::SlashEq),
                b"^=" => Some(Tok::CaretEq),
                _ => None,
            };
            if let Some(tok) = two {
                out.push(tok);
                i += 2;
                continue;
            }
        }
        if b >= 0x80 {
            let ch = input[i..].chars().next()?;
            let next = i + ch.len_utf8();
            let followed_by_ident = input[next..]
                .chars()
                .next()
                .is_some_and(is_latin_ident_cont);
            match ch {
                '×' | '·' => out.push(Tok::Star),
                '÷' => out.push(Tok::Slash),
                '−' => out.push(Tok::Minus),
                '≠' => out.push(Tok::NotEq),
                '≤' => out.push(Tok::LtEq),
                '≥' => out.push(Tok::GtEq),
                'π' if !followed_by_ident => out.push(Tok::Ident(String::from("pi"))),
                'τ' if !followed_by_ident => out.push(Tok::Ident(String::from("tau"))),
                'φ' if !followed_by_ident => out.push(Tok::Ident(String::from("phi"))),
                '∞' if !followed_by_ident => out.push(Tok::Ident(String::from("inf"))),
                '√' => out.push(Tok::Sqrt),
                '²' => out.push(Tok::Pow2),
                '³' => out.push(Tok::Pow3),
                '°' => out.push(Tok::DegSym),
                _ if is_latin_ident_start(ch) => {
                    let start = i;
                    let mut cur = next;
                    while cur < bytes.len() {
                        let Some(c) = input[cur..].chars().next() else {
                            break;
                        };
                        if !is_latin_ident_cont(c) {
                            break;
                        }
                        cur += c.len_utf8();
                    }
                    let word = &input[start..cur];
                    let norm = fold_ident_ascii(word);
                    if let Some(segs) = vocab.segment_spaceless(&norm) {
                        for (seg, _) in segs {
                            out.push(Tok::Ident(seg));
                        }
                    } else {
                        out.push(Tok::Ident(word.to_string()));
                    }
                    i = cur;
                    continue;
                }
                _ => return None,
            }
            i = next;
            continue;
        }
        match b {
            b'+' => {
                out.push(Tok::Plus);
                i += 1;
            }
            b'-' => {
                out.push(Tok::Minus);
                i += 1;
            }
            b'*' => {
                out.push(Tok::Star);
                i += 1;
            }
            b'/' => {
                out.push(Tok::Slash);
                i += 1;
            }
            b'%' => {
                out.push(Tok::Percent);
                i += 1;
            }
            b'^' => {
                out.push(Tok::Caret);
                i += 1;
            }
            b'!' => {
                out.push(Tok::Bang);
                i += 1;
            }
            b'~' => {
                out.push(Tok::Tilde);
                i += 1;
            }
            b'@' => {
                out.push(Tok::At);
                i += 1;
            }
            b'?' => {
                out.push(Tok::Question);
                i += 1;
            }
            b':' => {
                out.push(Tok::Colon);
                i += 1;
            }
            b'(' => {
                out.push(Tok::LParen);
                i += 1;
            }
            b')' => {
                out.push(Tok::RParen);
                i += 1;
            }
            b'[' => {
                out.push(Tok::LBracket);
                i += 1;
            }
            b']' => {
                out.push(Tok::RBracket);
                i += 1;
            }
            b'\'' => {
                out.push(Tok::Prime);
                i += 1;
            }
            b'{' => {
                out.push(Tok::LBrace);
                i += 1;
            }
            b'}' => {
                out.push(Tok::RBrace);
                i += 1;
            }
            b';' => {
                out.push(Tok::Comma);
                i += 1;
            }
            b',' if decimal == DecimalSep::Comma
                && !matches!(out.last(), Some(Tok::Num { .. }))
                && i + 1 < bytes.len()
                && bytes[i + 1].is_ascii_digit() =>
            {
                let (val, base_fmt, next) = parse_number_token(input, i, decimal)?;
                out.push(Tok::Num { val, base_fmt });
                i = next;
            }
            b',' => {
                out.push(Tok::Comma);
                i += 1;
            }
            b'=' => {
                out.push(Tok::Eq);
                i += 1;
            }
            b'<' => {
                out.push(Tok::Lt);
                i += 1;
            }
            b'>' => {
                out.push(Tok::Gt);
                i += 1;
            }
            b'&' => {
                out.push(Tok::BitAnd);
                i += 1;
            }
            b'|' => {
                out.push(Tok::BitOr);
                i += 1;
            }
            b'0'..=b'9' | b'.' => {
                if b == b'.' && matches!(out.last(), Some(Tok::Num { .. })) {
                    return None;
                }
                let (val, base_fmt, next) = parse_number_token(input, i, decimal)?;
                out.push(Tok::Num { val, base_fmt });
                i = next;
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let start = i;
                while i < bytes.len() {
                    let Some(c) = input[i..].chars().next() else {
                        break;
                    };
                    if !is_latin_ident_cont(c) {
                        break;
                    }
                    i += c.len_utf8();
                }
                out.push(Tok::Ident(input[start..i].to_string()));
            }
            _ => return None,
        }
    }
    Some(combine_multiword_units(out, vocab))
}

/// Collapse 2..=4 consecutive identifier tokens that form a single CLDR multi-word unit
/// (e.g. `quilometros por hora` -> `Kph`, `metros quadrados` -> `M2`, `fluid ounces` -> `FlOz`).
fn combine_multiword_units(tokens: Vec<Tok>, vocab: &crate::calc_vocab::VocabChain) -> Vec<Tok> {
    if tokens.len() < 2 {
        return tokens;
    }
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    while i < tokens.len() {
        let mut matched_len = 0usize;
        let mut matched_phrase = String::new();
        if matches!(tokens[i], Tok::Ident(_)) {
            let max_span = 4.min(tokens.len() - i);
            for span in (2..=max_span).rev() {
                if !tokens[i..i + span]
                    .iter()
                    .all(|t| matches!(t, Tok::Ident(_)))
                {
                    continue;
                }
                let mut joined = String::new();
                for (k, t) in tokens[i..i + span].iter().enumerate() {
                    if k > 0 {
                        joined.push(' ');
                    }
                    if let Tok::Ident(w) = t {
                        joined.push_str(&fold_ident_ascii(w));
                    }
                }
                if vocab.lookup_unit(&joined).is_some() {
                    matched_len = span;
                    matched_phrase = joined;
                    break;
                }
            }
        }
        if matched_len > 0 {
            out.push(Tok::Ident(matched_phrase));
            i += matched_len;
        } else {
            out.push(tokens[i].clone());
            i += 1;
        }
    }
    out
}

/// Tokenize one formatted CAS result line (right column) into syntax-highlighted spans
/// so numbers, symbolic functions (`sin`, `sqrt`, `ln`), operators, variables, and units
/// share the same colorful code-editor palette as the left expression column.
pub fn highlight_result(raw: &str) -> Vec<(String, CalcSpanKind)> {
    let mut spans = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            spans.push((raw[start..i].to_string(), CalcSpanKind::Plain));
        } else if b == b'0'
            && i + 2 < bytes.len()
            && matches!(bytes[i + 1], b'x' | b'X' | b'b' | b'B' | b'o' | b'O')
        {
            let start = i;
            i += 2;
            while i < bytes.len()
                && (bytes[i].is_ascii_hexdigit() || bytes[i] == b'_' || bytes[i] == b'.')
            {
                i += 1;
            }
            spans.push((raw[start..i].to_string(), CalcSpanKind::Number));
        } else if b.is_ascii_digit() {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_digit()
                    || ((bytes[i] == b'.' || bytes[i] == b',')
                        && i + 1 < bytes.len()
                        && bytes[i + 1].is_ascii_digit()))
            {
                i += 1;
            }
            if i + 1 < bytes.len() && matches!(bytes[i], b'e' | b'E') {
                let mut j = i + 1;
                if j < bytes.len() && matches!(bytes[j], b'+' | b'-') {
                    j += 1;
                }
                if j < bytes.len() && bytes[j].is_ascii_digit() {
                    while j < bytes.len() && bytes[j].is_ascii_digit() {
                        j += 1;
                    }
                    i = j;
                }
            }
            spans.push((raw[start..i].to_string(), CalcSpanKind::Number));
        } else if raw[i..].chars().next().is_some_and(is_latin_ident_start) {
            let start = i;
            while i < bytes.len() {
                let Some(c) = raw[i..].chars().next() else {
                    break;
                };
                if !is_latin_ident_cont(c) {
                    break;
                }
                i += c.len_utf8();
            }
            let word = &raw[start..i];
            let lower = fold_ident_ascii(word);
            let followed_by_paren = i < bytes.len() && bytes[i] == b'(';
            let is_single_char = word.chars().count() == 1;
            let kind = if followed_by_paren || is_builtin_fn(&lower) {
                CalcSpanKind::Function
            } else if Unit::parse(word).is_some()
                && !matches!(lower.as_str(), "i" | "e" | "x" | "y" | "z")
            {
                CalcSpanKind::Unit
            } else if matches!(
                lower.as_str(),
                "true" | "false" | "inf" | "pi" | "e" | "i" | "tau" | "phi"
            ) || is_single_char
                || (word.starts_with('C')
                    && word.len() <= 3
                    && word[1..].bytes().all(|c| c.is_ascii_digit()))
            {
                CalcSpanKind::Variable
            } else {
                CalcSpanKind::Unit
            };
            spans.push((word.to_string(), kind));
        } else {
            let ch = raw[i..].chars().next().unwrap();
            let next = i + ch.len_utf8();
            let kind = match ch {
                'ƒ' => CalcSpanKind::Function,
                'π' | 'τ' | 'φ' | '∞' => CalcSpanKind::Variable,
                '°' | '%' => CalcSpanKind::Unit,
                '+' | '-' | '*' | '/' | '^' | '=' | '<' | '>' | '≤' | '≥' | '≠' | '×' | '·'
                | '÷' | '−' | '√' | '!' | '²' | '³' => CalcSpanKind::Operator,
                _ => CalcSpanKind::Plain,
            };
            spans.push((raw[i..next].to_string(), kind));
            i = next;
        }
    }
    spans
}

/// Produce syntax-highlighted spans for one expression line (never fails).
fn highlight_expr(
    raw: &str,
    vars: &BTreeMap<String, Val>,
    formulas: &BTreeMap<String, Vec<Tok>>,
    fns: &BTreeMap<String, UserFn>,
    decimal: DecimalSep,
    vocab: &crate::calc_vocab::VocabChain,
) -> Vec<(String, CalcSpanKind)> {
    let (body, comment) = split_comment(raw);
    let mut spans: Vec<(String, CalcSpanKind)> = Vec::new();
    let bytes = body.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            spans.push((body[start..i].to_string(), CalcSpanKind::Plain));
        } else if b == b'"' {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i] != b'"' {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            spans.push((body[start..i].to_string(), CalcSpanKind::Number));
        } else if i + 2 < bytes.len() && bytes[i + 1] == b'`' {
            if let Some((_, _, next)) = parse_backtick_radix(body, i, decimal) {
                spans.push((body[i..next].to_string(), CalcSpanKind::Number));
                i = next;
            } else {
                spans.push((body[i..i + 1].to_string(), CalcSpanKind::Plain));
                i += 1;
            }
        } else if b.is_ascii_digit()
            || ((b == b'.' || (decimal == DecimalSep::Comma && b == b','))
                && i + 1 < bytes.len()
                && bytes[i + 1].is_ascii_digit())
        {
            if let Some((_, _, next)) = parse_number_token(body, i, decimal) {
                spans.push((body[i..next].to_string(), CalcSpanKind::Number));
                i = next;
            } else {
                spans.push((body[i..i + 1].to_string(), CalcSpanKind::Number));
                i += 1;
            }
        } else if body[i..].chars().next().is_some_and(is_latin_ident_start) {
            let start = i;
            while i < bytes.len() {
                let Some(c) = body[i..].chars().next() else {
                    break;
                };
                if !is_latin_ident_cont(c) {
                    break;
                }
                i += c.len_utf8();
            }
            let word = &body[start..i];
            let lower = fold_ident_ascii(word);
            let mut look = i;
            while look < bytes.len() && bytes[look].is_ascii_whitespace() {
                look += 1;
            }
            let followed_by_paren = look < bytes.len() && matches!(bytes[look], b'(' | b'[' | b'{');
            let kind = if is_keyword_op(&lower)
                || ((!followed_by_paren && matches!(lower.as_str(), "if" | "se"))
                    || matches!(
                        lower.as_str(),
                        "fn" | "func"
                            | "def"
                            | "return"
                            | "retorna"
                            | "retornar"
                            | "then"
                            | "entao"
                            | "else"
                            | "senao"
                            | "mais"
                            | "menos"
                            | "vezes"
                            | "dividido"
                            | "multiplicado"
                            | "elevado"
                            | "por"
                            | "cento"
                            | "de"
                            | "da"
                            | "do"
                            | "em"
                            | "para"
                            | "modulo"
                            | "resto"
                    )) {
                CalcSpanKind::Operator
            } else if is_builtin_fn(&lower)
                || crate::cas::resolve_cas_fn_name(&lower, vocab).is_some()
                || fns.contains_key(&lower)
                || followed_by_paren
            {
                CalcSpanKind::Function
            } else if is_reserved_name(&lower)
                || vars.contains_key(&lower)
                || formulas.contains_key(&lower)
                || lower.starts_with("line") && parse_uint(&lower[4..]).is_some()
            {
                CalcSpanKind::Variable
            } else if Unit::parse_target_with_vocab(word, vocab).is_some()
                || matches!(lower.as_str(), "hex" | "bin" | "oct" | "dec" | "roman")
            {
                CalcSpanKind::Unit
            } else if vocab.lookup_kw(&lower).is_some() {
                CalcSpanKind::Operator
            } else {
                CalcSpanKind::Plain
            };
            spans.push((word.to_string(), kind));
        } else {
            let ch = body[i..].chars().next().unwrap();
            let next = i + ch.len_utf8();
            let kind = match ch {
                'π' | 'τ' | 'φ' => CalcSpanKind::Variable,
                '°' => CalcSpanKind::Unit,
                '×' | '·' | '÷' | '−' | '≠' | '≤' | '≥' | '√' | '²' | '³' => {
                    CalcSpanKind::Operator
                }
                _ if matches!(
                    b,
                    b'+' | b'-'
                        | b'*'
                        | b'/'
                        | b'%'
                        | b'^'
                        | b'!'
                        | b'~'
                        | b'@'
                        | b'='
                        | b'<'
                        | b'>'
                        | b'&'
                        | b'|'
                        | b'?'
                        | b':'
                ) =>
                {
                    CalcSpanKind::Operator
                }
                _ => CalcSpanKind::Plain,
            };
            spans.push((body[i..next].to_string(), kind));
            i = next;
        }
    }
    if let Some(c) = comment {
        spans.push((c.to_string(), CalcSpanKind::Comment));
    }
    spans
}

// ---------------------------------------------------------------------------
// Sheet evaluation state & recursive descent parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) enum FnStep {
    Assign {
        name: String,
        expr: Vec<Tok>,
    },
    CompoundAssign {
        name: String,
        op: CompoundOp,
        expr: Vec<Tok>,
    },
    Expr(Vec<Tok>),
    Return(Vec<Tok>),
}

#[derive(Debug, Clone)]
pub(crate) struct UserFn {
    pub(crate) params: Vec<String>,
    pub(crate) steps: Vec<FnStep>,
}

struct SheetState<'v> {
    vars: BTreeMap<String, Val>,
    formulas: BTreeMap<String, Vec<Tok>>,
    fns: BTreeMap<String, UserFn>,
    line_vals: Vec<Option<Val>>,
    ans: Option<Val>,
    block_sum: f64,
    block_count: usize,
    block_values: Vec<f64>,
    grand_total: f64,
    now_ms: i64,
    decimal: DecimalSep,
    vocab: &'v crate::calc_vocab::VocabChain,
}

impl<'v> SheetState<'v> {
    fn new(now_ms: i64, decimal: DecimalSep, vocab: &'v crate::calc_vocab::VocabChain) -> Self {
        Self {
            vars: BTreeMap::new(),
            formulas: BTreeMap::new(),
            fns: BTreeMap::new(),
            line_vals: Vec::new(),
            ans: None,
            block_sum: 0.0,
            block_count: 0,
            block_values: Vec::new(),
            grand_total: 0.0,
            now_ms,
            decimal,
            vocab,
        }
    }

    fn build_cas_snapshots(
        &self,
        locals: &BTreeMap<String, Val>,
    ) -> (
        BTreeMap<String, crate::cas::Expr>,
        Option<crate::cas::Expr>,
        Vec<Option<crate::cas::Expr>>,
    ) {
        let mut vars = BTreeMap::new();
        for (k, v) in &self.vars {
            if let Some(e) = v.to_cas_expr() {
                vars.insert(k.clone(), e);
            }
        }
        for (k, v) in locals {
            if let Some(e) = v.to_cas_expr() {
                vars.insert(k.clone(), e);
            }
        }
        let ans = self.ans.as_ref().and_then(Val::to_cas_expr);
        let line_vals = self
            .line_vals
            .iter()
            .map(|o| o.as_ref().and_then(Val::to_cas_expr))
            .collect();
        (vars, ans, line_vals)
    }

    fn resolve_var(&self, lower: &str) -> Option<Val> {
        match lower {
            "pi" => Some(Val::num(math::PI)),
            "tau" => Some(Val::num(math::TAU)),
            "e" => Some(Val::num(math::E)),
            "phi" => Some(Val::num(math::PHI)),
            "ln2" => Some(Val::num(math::LN_2)),
            "ln10" => Some(Val::num(math::LN_10)),
            "sqrt2" => Some(Val::num(math::SQRT_2)),
            "sqrt3" => Some(Val::num(math::SQRT_3)),
            "euler" | "egamma" => Some(Val::num(math::EULER_GAMMA)),
            "c_light" => Some(Val::num(299_792_458.0)),
            "g_earth" => Some(Val::num(9.806_65)),
            "avogadro" | "na" => Some(Val::num(6.022_140_76e23)),
            "planck" => Some(Val::num(6.626_070_15e-34)),
            "boltzmann" => Some(Val::num(1.380_649e-23)),
            other if crate::cas_extras::physical_constant(other).is_some() => {
                crate::cas_extras::physical_constant(other).map(|(v, _, _)| Val::num(v))
            }
            "true" => Some(Val::num(1.0)),
            "false" => Some(Val::num(0.0)),
            "ans" | "prev" => self.ans.clone(),
            "sum" | "total" => Some(Val::num(self.block_sum)),
            "avg" | "mean" => {
                (self.block_count > 0).then(|| Val::num(self.block_sum / (self.block_count as f64)))
            }
            "median" => stats_median(&self.block_values).map(Val::num),
            "min" => self
                .block_values
                .iter()
                .copied()
                .reduce(f64::min)
                .map(Val::num),
            "max" => self
                .block_values
                .iter()
                .copied()
                .reduce(f64::max)
                .map(Val::num),
            "prod" => (!self.block_values.is_empty()).then(|| {
                let p = self.block_values.iter().copied().fold(1.0, |a, b| a * b);
                Val::num(p)
            }),
            "stdev" | "stddev" => stats_variance(&self.block_values, false)
                .map(math::sqrt)
                .map(Val::num),
            "count" => Some(Val::num(self.block_count as f64)),
            "grandtotal" => Some(Val::num(self.grand_total)),
            _ => {
                if let Some(rest) = lower.strip_prefix("line")
                    && let Some(idx) = parse_uint(rest)
                    && idx >= 1
                {
                    return self.line_vals.get((idx - 1) as usize)?.clone();
                }
                if let Some(v) = self.vars.get(lower) {
                    return Some(v.clone());
                }
                match lower {
                    "soma" => Some(Val::num(self.block_sum)),
                    "media" => (self.block_count > 0)
                        .then(|| Val::num(self.block_sum / (self.block_count as f64))),
                    "mediana" => stats_median(&self.block_values).map(Val::num),
                    "contagem" => Some(Val::num(self.block_count as f64)),
                    "totalgeral" => Some(Val::num(self.grand_total)),
                    _ => None,
                }
            }
        }
    }
}

const MAX_DEPTH: usize = 48;

struct Parser<'a, 'v> {
    tokens: &'a [Tok],
    pos: usize,
    depth: usize,
    state: &'a SheetState<'v>,
    locals: &'a BTreeMap<String, Val>,
    natural_mode: bool,
}

impl<'a, 'v> Parser<'a, 'v> {
    fn new(
        tokens: &'a [Tok],
        depth: usize,
        state: &'a SheetState<'v>,
        locals: &'a BTreeMap<String, Val>,
        natural_mode: bool,
    ) -> Self {
        Self {
            tokens,
            pos: 0,
            depth,
            state,
            locals,
            natural_mode,
        }
    }

    fn peek(&self) -> Option<&'a Tok> {
        self.tokens.get(self.pos)
    }

    fn peek_ident_lower(&self) -> Option<String> {
        match self.peek() {
            Some(Tok::Ident(s)) => Some(s.to_ascii_lowercase()),
            _ => None,
        }
    }

    fn at_end(&self) -> bool {
        self.pos >= self.tokens.len()
    }

    fn parse_top(&mut self) -> Option<Val> {
        if self.depth >= MAX_DEPTH {
            return None;
        }
        let val = self.parse_conversion()?;
        if !self.at_end() {
            return None;
        }
        Some(val)
    }

    fn is_valid_conversion_target(&self, raw: &str) -> bool {
        Unit::parse_target_with_vocab(raw, self.state.vocab).is_some()
            || matches!(
                raw.to_ascii_lowercase().as_str(),
                "hex" | "bin" | "oct" | "dec" | "roman"
            )
    }

    fn starts_conversion_at(&self, pos: usize) -> bool {
        use crate::calc_vocab::CalcKw;
        let Some(Tok::Ident(word)) = self.tokens.get(pos) else {
            return false;
        };
        let folded = fold_ident_ascii(word);
        let is_infix = matches!(folded.as_str(), "to" | "in" | "as" | "em" | "para")
            || self.state.vocab.lookup_kw(&folded) == Some(CalcKw::ConvInfix);
        if is_infix
            && let Some(Tok::Ident(target)) = self.tokens.get(pos + 1)
            && self.is_valid_conversion_target(target)
        {
            return true;
        }
        if self.state.vocab.lookup_kw(&folded) == Some(CalcKw::ConvObj)
            && let Some(Tok::Ident(target)) = self.tokens.get(pos + 1)
            && self.is_valid_conversion_target(target)
        {
            return true;
        }
        if self.is_valid_conversion_target(word)
            && let Some(Tok::Ident(post)) = self.tokens.get(pos + 1)
            && self.state.vocab.lookup_kw(&fold_ident_ascii(post)) == Some(CalcKw::ConvPost)
        {
            return true;
        }
        false
    }

    /// Lowest precedence: SVO `expr (to|in|as|<ConvInfix>) target` and SOV
    /// `expr <ConvObj>? target <ConvPost>` conversions.
    fn parse_conversion(&mut self) -> Option<Val> {
        use crate::calc_vocab::CalcKw;
        let mut lhs = self.parse_ternary()?;
        while let Some(Tok::Ident(word)) = self.peek() {
            let folded = fold_ident_ascii(word);
            let is_en_conv = matches!(folded.as_str(), "to" | "in" | "as");
            let is_vocab_infix = matches!(folded.as_str(), "em" | "para")
                || self.state.vocab.lookup_kw(&folded) == Some(CalcKw::ConvInfix);
            if is_en_conv {
                self.pos += 1;
                let Some(Tok::Ident(target)) = self.peek() else {
                    return None;
                };
                self.pos += 1;
                lhs = convert_val_with(&lhs, target, self.state.vocab)?;
                continue;
            }
            if is_vocab_infix
                && let Some(Tok::Ident(target)) = self.tokens.get(self.pos + 1)
                && self.is_valid_conversion_target(target)
            {
                self.pos += 2;
                lhs = convert_val_with(&lhs, target, self.state.vocab)?;
                continue;
            }
            // SOV with object particle: `<lhs> <ConvObj> <target> <ConvPost>?`
            if self.state.vocab.lookup_kw(&folded) == Some(CalcKw::ConvObj)
                && let Some(Tok::Ident(target)) = self.tokens.get(self.pos + 1)
                && self.is_valid_conversion_target(target)
            {
                self.pos += 2;
                if let Some(Tok::Ident(post)) = self.peek()
                    && self.state.vocab.lookup_kw(&fold_ident_ascii(post)) == Some(CalcKw::ConvPost)
                {
                    self.pos += 1;
                }
                lhs = convert_val_with(&lhs, target, self.state.vocab)?;
                continue;
            }
            // SOV postposition without explicit object particle: `<lhs> <target> <ConvPost>`
            if self.is_valid_conversion_target(word)
                && let Some(Tok::Ident(post)) = self.tokens.get(self.pos + 1)
                && self.state.vocab.lookup_kw(&fold_ident_ascii(post)) == Some(CalcKw::ConvPost)
            {
                let target = word;
                self.pos += 2;
                lhs = convert_val_with(&lhs, target, self.state.vocab)?;
                continue;
            }
            break;
        }
        Some(lhs)
    }

    /// Short-circuit ternary conditional: `cond ? then_expr : else_expr` (right-associative).
    fn parse_ternary(&mut self) -> Option<Val> {
        let cond = self.parse_or()?;
        if matches!(self.peek(), Some(Tok::Question)) {
            if self.depth + 1 >= MAX_DEPTH {
                return None;
            }
            let then_start = self.pos + 1;
            let mut i = then_start;
            let mut paren = 0isize;
            let mut brace = 0isize;
            let mut bracket = 0isize;
            let mut q_depth = 0usize;
            let mut colon_idx: Option<usize> = None;
            while i < self.tokens.len() {
                match &self.tokens[i] {
                    Tok::LParen => paren += 1,
                    Tok::RParen => {
                        if paren == 0 {
                            break;
                        }
                        paren -= 1;
                    }
                    Tok::LBrace => brace += 1,
                    Tok::RBrace => {
                        if brace == 0 {
                            break;
                        }
                        brace -= 1;
                    }
                    Tok::LBracket => bracket += 1,
                    Tok::RBracket => {
                        if bracket == 0 {
                            break;
                        }
                        bracket -= 1;
                    }
                    Tok::Question if paren == 0 && brace == 0 && bracket == 0 => q_depth += 1,
                    Tok::Colon if paren == 0 && brace == 0 && bracket == 0 => {
                        if q_depth == 0 {
                            colon_idx = Some(i);
                            break;
                        }
                        q_depth -= 1;
                    }
                    _ => {}
                }
                i += 1;
            }
            let colon = colon_idx?;
            let else_start = colon + 1;
            let mut end_idx = else_start;
            let mut paren2 = 0isize;
            let mut brace2 = 0isize;
            let mut if_depth = 0usize;
            while end_idx < self.tokens.len() {
                match &self.tokens[end_idx] {
                    Tok::LParen => paren2 += 1,
                    Tok::RParen => {
                        if paren2 == 0 {
                            break;
                        }
                        paren2 -= 1;
                    }
                    Tok::LBrace => brace2 += 1,
                    Tok::RBrace => {
                        if brace2 == 0 {
                            break;
                        }
                        brace2 -= 1;
                    }
                    Tok::Comma if paren2 == 0 && brace2 == 0 => break,
                    Tok::Ident(w) if paren2 == 0 && brace2 == 0 => {
                        let f = fold_ident_ascii(w);
                        if matches!(f.as_str(), "if" | "se")
                            && !matches!(self.tokens.get(end_idx + 1), Some(Tok::LParen))
                        {
                            if_depth += 1;
                        } else if matches!(f.as_str(), "else" | "senao") {
                            if if_depth == 0 {
                                break;
                            }
                            if_depth -= 1;
                        } else if matches!(f.as_str(), "then" | "entao") && if_depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                end_idx += 1;
            }
            let then_toks = &self.tokens[then_start..colon];
            let else_toks = &self.tokens[else_start..end_idx];
            if then_toks.is_empty() || else_toks.is_empty() {
                return None;
            }
            self.pos = end_idx;
            let branch = if cond.as_f64()? != 0.0 {
                then_toks
            } else {
                else_toks
            };
            return Parser::new(
                branch,
                self.depth + 1,
                self.state,
                self.locals,
                self.natural_mode,
            )
            .parse_top();
        }
        Some(cond)
    }

    /// Percentage helpers: `20% of 500` -> `100`, `20% off 500` -> `400`, `15% onto 200` -> `230`.
    fn parse_of(&mut self) -> Option<Val> {
        let lhs = self.parse_mul()?;
        match self.peek_ident_lower().as_deref() {
            Some("of") => {
                self.pos += 1;
                let rhs = self.parse_mul()?;
                let a = lhs.as_f64()?;
                if let Val::Num { v: b, unit, .. } = rhs {
                    let res = a * b;
                    return res.is_finite().then_some(Val::Num {
                        v: res,
                        unit,
                        is_percent: false,
                        base_fmt: BaseFmt::Dec,
                    });
                }
                None
            }
            Some("off") => {
                self.pos += 1;
                let rhs = self.parse_mul()?;
                let a = lhs.as_f64()?;
                if let Val::Num { v: b, unit, .. } = rhs {
                    let res = b * (1.0 - a);
                    return res.is_finite().then_some(Val::Num {
                        v: res,
                        unit,
                        is_percent: false,
                        base_fmt: BaseFmt::Dec,
                    });
                }
                None
            }
            Some("onto") => {
                self.pos += 1;
                let rhs = self.parse_mul()?;
                let a = lhs.as_f64()?;
                if let Val::Num { v: b, unit, .. } = rhs {
                    let res = b * (1.0 + a);
                    return res.is_finite().then_some(Val::Num {
                        v: res,
                        unit,
                        is_percent: false,
                        base_fmt: BaseFmt::Dec,
                    });
                }
                None
            }
            _ => Some(lhs),
        }
    }

    fn parse_or(&mut self) -> Option<Val> {
        let mut lhs = self.parse_and()?;
        loop {
            let is_nor = match self.peek() {
                Some(Tok::OrOr) => false,
                Some(Tok::Ident(s)) if s.eq_ignore_ascii_case("or") => false,
                Some(Tok::Ident(s)) if s.eq_ignore_ascii_case("nor") => true,
                _ => break,
            };
            self.pos += 1;
            let rhs = self.parse_and()?;
            let a = lhs.as_f64()? != 0.0;
            let b = rhs.as_f64()? != 0.0;
            let res = if is_nor { !(a || b) } else { a || b };
            lhs = Val::num(if res { 1.0 } else { 0.0 });
        }
        Some(lhs)
    }

    fn parse_and(&mut self) -> Option<Val> {
        let mut lhs = self.parse_bitor()?;
        loop {
            let is_nand = match self.peek() {
                Some(Tok::AndAnd) => false,
                Some(Tok::Ident(s)) if s.eq_ignore_ascii_case("and") => false,
                Some(Tok::Ident(s)) if s.eq_ignore_ascii_case("nand") => true,
                _ => break,
            };
            self.pos += 1;
            let rhs = self.parse_bitor()?;
            let a = lhs.as_f64()? != 0.0;
            let b = rhs.as_f64()? != 0.0;
            let res = if is_nand { !(a && b) } else { a && b };
            lhs = Val::num(if res { 1.0 } else { 0.0 });
        }
        Some(lhs)
    }

    fn parse_bitor(&mut self) -> Option<Val> {
        let mut lhs = self.parse_xor()?;
        loop {
            match self.peek() {
                Some(Tok::BitOr) => {}
                Some(Tok::Ident(s)) if s.eq_ignore_ascii_case("bitor") => {}
                _ => break,
            }
            self.pos += 1;
            let rhs = self.parse_xor()?;
            let a = round_exact_i64(lhs.as_f64()?)?;
            let b = round_exact_i64(rhs.as_f64()?)?;
            lhs = Val::num((a | b) as f64);
        }
        Some(lhs)
    }

    fn parse_xor(&mut self) -> Option<Val> {
        let mut lhs = self.parse_bitand()?;
        while matches!(self.peek_ident_lower().as_deref(), Some("xor" | "bitxor")) {
            self.pos += 1;
            let rhs = self.parse_bitand()?;
            let a = round_exact_i64(lhs.as_f64()?)?;
            let b = round_exact_i64(rhs.as_f64()?)?;
            lhs = Val::num((a ^ b) as f64);
        }
        Some(lhs)
    }

    fn parse_bitand(&mut self) -> Option<Val> {
        let mut lhs = self.parse_cmp()?;
        loop {
            match self.peek() {
                Some(Tok::BitAnd) => {}
                Some(Tok::Ident(s)) if s.eq_ignore_ascii_case("bitand") => {}
                _ => break,
            }
            self.pos += 1;
            let rhs = self.parse_cmp()?;
            let a = round_exact_i64(lhs.as_f64()?)?;
            let b = round_exact_i64(rhs.as_f64()?)?;
            lhs = Val::num((a & b) as f64);
        }
        Some(lhs)
    }

    fn parse_cmp(&mut self) -> Option<Val> {
        let mut lhs = self.parse_shift()?;
        let mut chained = false;
        let mut all_ok = true;
        while let Some(op) = self.peek() {
            let kind = match op {
                Tok::EqEq => 0,
                Tok::NotEq => 1,
                Tok::Lt => 2,
                Tok::LtEq => 3,
                Tok::Gt => 4,
                Tok::GtEq => 5,
                _ => break,
            };
            self.pos += 1;
            let rhs = self.parse_shift()?;
            let ok = match (&lhs, &rhs) {
                (Val::Date(a), Val::Date(b)) => match kind {
                    0 => a == b,
                    1 => a != b,
                    2 => a < b,
                    3 => a <= b,
                    4 => a > b,
                    _ => a >= b,
                },
                (Val::Num { v: a, unit: ua, .. }, Val::Num { v: b, unit: ub, .. }) => {
                    let (na, nb) = match (ua, ub) {
                        (None, None) => (*a, *b),
                        (Some(u1), Some(u2)) if u1.dim() == u2.dim() && u1.dim() == Dim::Temp => {
                            (temp_to_celsius(*a, *u1)?, temp_to_celsius(*b, *u2)?)
                        }
                        (Some(u1), Some(u2)) if u1.dim() == u2.dim() => {
                            (*a * u1.linear_factor(), *b * u2.linear_factor())
                        }
                        _ => return None,
                    };
                    let tol = 1e-12 * math::abs(na).max(math::abs(nb)).max(1e-30);
                    match kind {
                        0 => math::abs(na - nb) <= tol,
                        1 => math::abs(na - nb) > tol,
                        2 => na < nb,
                        3 => na <= nb,
                        4 => na > nb,
                        _ => na >= nb,
                    }
                }
                _ => return None,
            };
            chained = true;
            all_ok = all_ok && ok;
            lhs = rhs;
        }
        if chained {
            Some(Val::num(if all_ok { 1.0 } else { 0.0 }))
        } else {
            Some(lhs)
        }
    }

    fn parse_shift(&mut self) -> Option<Val> {
        let mut lhs = self.parse_add()?;
        loop {
            let mode = match self.peek() {
                Some(Tok::Shl) => 0u8,
                Some(Tok::Shr) => 1u8,
                Some(Tok::UShr) => 2u8,
                Some(Tok::Ident(s)) if s.eq_ignore_ascii_case("shl") => 0u8,
                Some(Tok::Ident(s)) if s.eq_ignore_ascii_case("shr") => 1u8,
                Some(Tok::Ident(s)) if s.eq_ignore_ascii_case("ushr") => 2u8,
                _ => break,
            };
            self.pos += 1;
            let rhs = self.parse_add()?;
            let a = round_exact_i64(lhs.as_f64()?)?;
            let b = round_exact_i64(rhs.as_f64()?)?;
            if !(0..=63).contains(&b) {
                return None;
            }
            let out = match mode {
                0 => a.wrapping_shl(b as u32) as f64,
                1 => a.wrapping_shr(b as u32) as f64,
                _ => ((a as u64).wrapping_shr(b as u32)) as f64,
            };
            lhs = Val::num(out);
        }
        Some(lhs)
    }

    fn parse_add(&mut self) -> Option<Val> {
        let mut lhs = self.parse_of()?;
        loop {
            let is_add = match self.peek() {
                Some(Tok::Plus) => true,
                Some(Tok::Minus) => false,
                Some(Tok::Ident(s)) if s.eq_ignore_ascii_case("plus") => true,
                Some(Tok::Ident(s)) if s.eq_ignore_ascii_case("minus") => false,
                _ => break,
            };
            self.pos += 1;
            let rhs = self.parse_of()?;
            lhs = eval_add_sub(lhs, rhs, is_add)?;
        }
        Some(lhs)
    }

    fn parse_mul(&mut self) -> Option<Val> {
        let mut lhs = self.parse_unary()?;
        loop {
            match self.peek() {
                Some(Tok::Star) => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    lhs = eval_mul(lhs, rhs)?;
                }
                Some(Tok::Ident(id)) if id.eq_ignore_ascii_case("times") => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    lhs = eval_mul(lhs, rhs)?;
                }
                Some(Tok::Slash) => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    lhs = eval_div(lhs, rhs)?;
                }
                Some(Tok::Ident(id)) if id.eq_ignore_ascii_case("over") => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    lhs = eval_div(lhs, rhs)?;
                }
                Some(Tok::Percent) => {
                    // Binary modulo only when `%` is followed by a non-sign operand
                    // (so `10% + 5` evaluates as `0.1 + 5`, while `10 % 3` is modulo).
                    if self.pos + 1 < self.tokens.len() && self.starts_modulo_rhs(self.pos + 1) {
                        self.pos += 1;
                        let rhs = self.parse_unary()?;
                        let a = lhs.as_f64()?;
                        let b = rhs.as_f64()?;
                        lhs = Val::num(math::tmod(a, b)?);
                    } else {
                        break;
                    }
                }
                Some(Tok::Ident(id)) if id.eq_ignore_ascii_case("mod") => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    let a = lhs.as_f64()?;
                    let b = rhs.as_f64()?;
                    lhs = Val::num(math::fmod(a, b)?);
                }
                Some(Tok::Ident(id)) if id.eq_ignore_ascii_case("rem") => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    let a = lhs.as_f64()?;
                    let b = rhs.as_f64()?;
                    lhs = Val::num(math::tmod(a, b)?);
                }
                Some(Tok::Ident(id)) if id.eq_ignore_ascii_case("div") => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    let a = lhs.as_f64()?;
                    let b = rhs.as_f64()?;
                    if b == 0.0 {
                        return None;
                    }
                    let q = math::floor(a / b);
                    if !q.is_finite() {
                        return None;
                    }
                    lhs = Val::num(q);
                }
                Some(tok) if self.starts_implicit_mul(tok) => {
                    let rhs = self.parse_unary()?;
                    lhs = eval_mul(lhs, rhs)?;
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn starts_modulo_rhs(&self, idx: usize) -> bool {
        match self.tokens.get(idx) {
            Some(Tok::Ident(s)) => !is_keyword_op(&s.to_ascii_lowercase()),
            Some(
                Tok::Num { .. }
                | Tok::LParen
                | Tok::LBracket
                | Tok::Str(_)
                | Tok::Tilde
                | Tok::At
                | Tok::Sqrt,
            ) => true,
            _ => false,
        }
    }

    fn starts_implicit_mul(&self, tok: &Tok) -> bool {
        use crate::calc_vocab::CalcKw;
        match tok {
            Tok::Num { .. } | Tok::LParen | Tok::LBracket | Tok::Sqrt => true,
            Tok::Ident(s) => {
                let lower = fold_ident_ascii(s);
                if is_keyword_op(&lower)
                    || matches!(lower.as_str(), "then" | "entao" | "else" | "senao")
                    || matches!(
                        self.state.vocab.lookup_kw(&lower),
                        Some(CalcKw::KwThen | CalcKw::KwElse | CalcKw::ConvPost)
                    )
                {
                    return false;
                }
                if self.starts_conversion_at(self.pos) {
                    return false;
                }
                true
            }
            _ => false,
        }
    }

    fn parse_power(&mut self) -> Option<Val> {
        let base = self.parse_postfix()?;
        if matches!(self.peek(), Some(Tok::Caret)) {
            if self.depth >= MAX_DEPTH {
                return None;
            }
            self.depth += 1;
            self.pos += 1;
            let exp_val = self.parse_unary();
            self.depth -= 1;
            let exp = exp_val?;
            match (base, exp) {
                (
                    Val::Num {
                        v: b, unit: None, ..
                    },
                    Val::Num {
                        v: e, unit: None, ..
                    },
                ) => return Some(Val::num(math::powf(b, e)?)),
                (b, e) if matches!(b, Val::Sym(_)) || matches!(e, Val::Sym(_)) => {
                    let be = b.to_cas_expr()?;
                    let ee = e.to_cas_expr()?;
                    return Some(Val::Sym(crate::cas::Expr::pow(be, ee)));
                }
                _ => return None,
            }
        }
        Some(base)
    }

    fn parse_unary(&mut self) -> Option<Val> {
        match self.peek() {
            Some(Tok::Minus) => {
                if self.depth >= MAX_DEPTH {
                    return None;
                }
                self.depth += 1;
                self.pos += 1;
                let inner = self.parse_unary();
                self.depth -= 1;
                match inner? {
                    Val::Num {
                        v,
                        unit,
                        is_percent,
                        base_fmt,
                    } => Some(Val::Num {
                        v: -v,
                        unit,
                        is_percent,
                        base_fmt,
                    }),
                    Val::Sym(e) => Some(Val::Sym(crate::cas::Expr::neg(e))),
                    _ => None,
                }
            }
            Some(Tok::Plus) => {
                if self.depth >= MAX_DEPTH {
                    return None;
                }
                self.depth += 1;
                self.pos += 1;
                let inner = self.parse_unary();
                self.depth -= 1;
                inner
            }
            Some(Tok::Tilde) => {
                if self.depth >= MAX_DEPTH {
                    return None;
                }
                self.depth += 1;
                self.pos += 1;
                let inner = self.parse_unary();
                self.depth -= 1;
                let n = round_exact_i64(inner?.as_f64()?)?;
                Some(Val::num((!n) as f64))
            }
            Some(Tok::Bang) => {
                if self.depth >= MAX_DEPTH {
                    return None;
                }
                self.depth += 1;
                self.pos += 1;
                let inner = self.parse_unary();
                self.depth -= 1;
                let v = inner?.as_f64()?;
                Some(Val::num(if v == 0.0 { 1.0 } else { 0.0 }))
            }
            Some(Tok::Ident(s)) if s.eq_ignore_ascii_case("not") => {
                if self.depth >= MAX_DEPTH {
                    return None;
                }
                self.depth += 1;
                self.pos += 1;
                let inner = self.parse_unary();
                self.depth -= 1;
                let v = inner?.as_f64()?;
                Some(Val::num(if v == 0.0 { 1.0 } else { 0.0 }))
            }
            Some(Tok::Ident(s)) if self.natural_mode => {
                let folded = fold_ident_ascii(s);
                if is_written_unary_fn(&folded)
                    && !matches!(self.tokens.get(self.pos + 1), Some(Tok::LParen))
                    && !self.locals.contains_key(&folded)
                    && !self.state.vars.contains_key(&folded)
                    && !self.state.formulas.contains_key(&folded)
                {
                    if self.depth >= MAX_DEPTH {
                        return None;
                    }
                    self.depth += 1;
                    self.pos += 1;
                    if let Some(Tok::Ident(conn)) = self.peek()
                        && matches!(fold_ident_ascii(conn).as_str(), "de" | "da" | "do" | "of")
                    {
                        self.pos += 1;
                    }
                    let arg = self.parse_unary();
                    self.depth -= 1;
                    return self.call_fn(&folded, alloc::vec![arg?]);
                }
                self.parse_power()
            }
            Some(Tok::Sqrt) => {
                if self.depth >= MAX_DEPTH {
                    return None;
                }
                self.depth += 1;
                self.pos += 1;
                let inner = self.parse_unary();
                self.depth -= 1;
                match inner? {
                    Val::Sym(e) => Some(Val::Sym(crate::cas::Expr::pow(
                        e,
                        crate::cas::Expr::Rat(crate::cas::Rat { num: 1, den: 2 }),
                    ))),
                    other => {
                        let v = math::sqrt(other.as_f64()?);
                        v.is_finite().then_some(Val::num(v))
                    }
                }
            }
            Some(Tok::At) => {
                self.pos += 1;
                let inner = self.parse_postfix()?;
                match inner {
                    Val::Str(s) => Some(Val::Date(parse_iso_date_ms(&s)?)),
                    _ => None,
                }
            }
            _ => self.parse_power(),
        }
    }

    fn parse_postfix(&mut self) -> Option<Val> {
        let mut val = self.parse_primary()?;
        loop {
            match self.peek() {
                Some(Tok::Bang) => {
                    self.pos += 1;
                    let is_double = matches!(self.peek(), Some(Tok::Bang));
                    if is_double {
                        self.pos += 1;
                    }
                    match val {
                        Val::Num { v, unit: None, .. } => {
                            let res = if is_double {
                                math::double_factorial(v)?
                            } else {
                                math::factorial(v)?
                            };
                            val = Val::num(res);
                        }
                        _ => return None,
                    }
                }
                Some(Tok::Pow2) => {
                    self.pos += 1;
                    match val {
                        Val::Num { v, unit: None, .. } => {
                            let res = v * v;
                            val = res.is_finite().then_some(Val::num(res))?;
                        }
                        Val::Sym(e) => {
                            val = Val::Sym(crate::cas::Expr::pow(e, crate::cas::Expr::int(2)));
                        }
                        _ => return None,
                    }
                }
                Some(Tok::Pow3) => {
                    self.pos += 1;
                    match val {
                        Val::Num { v, unit: None, .. } => {
                            let res = v * v * v;
                            val = res.is_finite().then_some(Val::num(res))?;
                        }
                        Val::Sym(e) => {
                            val = Val::Sym(crate::cas::Expr::pow(e, crate::cas::Expr::int(3)));
                        }
                        _ => return None,
                    }
                }
                Some(Tok::DegSym) => {
                    self.pos += 1;
                    match val {
                        Val::Num {
                            v,
                            unit: None,
                            is_percent: false,
                            base_fmt,
                        } => {
                            let unit = match self.peek() {
                                Some(Tok::Ident(s)) if s.eq_ignore_ascii_case("c") => {
                                    self.pos += 1;
                                    Unit::C
                                }
                                Some(Tok::Ident(s)) if s.eq_ignore_ascii_case("f") => {
                                    self.pos += 1;
                                    Unit::F
                                }
                                _ => Unit::Deg,
                            };
                            val = Val::Num {
                                v,
                                unit: Some(unit),
                                is_percent: false,
                                base_fmt,
                            };
                        }
                        _ => return None,
                    }
                }
                Some(Tok::Percent) => {
                    // Treat `%` as postfix percent unless followed by a non-sign operand.
                    let followed_by_operand =
                        self.pos + 1 < self.tokens.len() && self.starts_modulo_rhs(self.pos + 1);
                    if followed_by_operand {
                        break;
                    }
                    self.pos += 1;
                    match val {
                        Val::Num { v, unit: None, .. } => {
                            val = Val::Num {
                                v: v / 100.0,
                                unit: None,
                                is_percent: true,
                                base_fmt: BaseFmt::Dec,
                            };
                        }
                        _ => return None,
                    }
                }
                Some(Tok::Ident(unit_word)) => {
                    let lower = fold_ident_ascii(unit_word);
                    if is_keyword_op(&lower) || self.starts_conversion_at(self.pos) {
                        break;
                    }
                    // Imaginary literal shorthand: `4i`, `2.5i` when `i` is not shadowed.
                    if let Val::Num {
                        v,
                        unit: None,
                        is_percent: false,
                        base_fmt: BaseFmt::Dec,
                    } = val
                        && lower == "i"
                        && !self.locals.contains_key("i")
                        && !self.state.vars.contains_key("i")
                        && !self.state.formulas.contains_key("i")
                        && !matches!(self.tokens.get(self.pos + 1), Some(Tok::LParen))
                    {
                        self.pos += 1;
                        val = Val::Sym(crate::cas::Expr::mul(
                            crate::cas::Expr::from_f64(v),
                            crate::cas::Expr::imag_i(),
                        ));
                        continue;
                    }
                    // Consume immediately attached unit after a unitless number (`5 cm`, `5cm`, `100 キロ`).
                    if let Val::Num {
                        v,
                        unit: None,
                        is_percent: false,
                        base_fmt,
                    } = val
                        && !self.locals.contains_key(&lower)
                        && !self.state.vars.contains_key(&lower)
                        && !self.state.formulas.contains_key(&lower)
                        && !is_reserved_name(&lower)
                        && !matches!(self.tokens.get(self.pos + 1), Some(Tok::LParen))
                        && let Some(u) = Unit::parse_with_vocab(unit_word, self.state.vocab)
                    {
                        self.pos += 1;
                        val = Val::Num {
                            v,
                            unit: Some(u),
                            is_percent: false,
                            base_fmt,
                        };
                        continue;
                    }
                    break;
                }
                _ => break,
            }
        }
        Some(val)
    }

    fn parse_primary(&mut self) -> Option<Val> {
        let tok = self.peek()?;
        self.pos += 1;
        match tok {
            Tok::Num { val, .. } => Some(Val::Num {
                v: *val,
                unit: None,
                is_percent: false,
                base_fmt: BaseFmt::Dec,
            }),
            Tok::Str(s) => Some(Val::Str(s.clone())),
            Tok::LParen => {
                if self.depth >= MAX_DEPTH {
                    return None;
                }
                self.depth += 1;
                let inner = self.parse_conversion();
                self.depth -= 1;
                let val = inner?;
                if !matches!(self.peek(), Some(Tok::RParen)) {
                    return None;
                }
                self.pos += 1;
                Some(val)
            }
            Tok::LBracket => {
                if self.depth >= MAX_DEPTH {
                    return None;
                }
                let start = self.pos - 1;
                let mut depth_b = 1isize;
                let mut has_top_comma = false;
                let mut has_nested_bracket = false;
                let mut j = self.pos;
                let mut close_idx = None;
                while j < self.tokens.len() {
                    match &self.tokens[j] {
                        Tok::LBracket => {
                            if depth_b == 1 {
                                has_nested_bracket = true;
                            }
                            depth_b += 1;
                        }
                        Tok::RBracket => {
                            depth_b -= 1;
                            if depth_b == 0 {
                                close_idx = Some(j);
                                break;
                            }
                        }
                        Tok::Comma if depth_b == 1 => has_top_comma = true,
                        _ => {}
                    }
                    j += 1;
                }
                let close = close_idx?;
                if close == self.pos || has_top_comma || has_nested_bracket {
                    // Vector / matrix literal (`[]`, `[1, 2, 3]`, `[[1, 2], [3, 4]]`).
                    let slice = &self.tokens[start..=close];
                    self.pos = close + 1;
                    let (vars, ans, line_vals) = self.state.build_cas_snapshots(self.locals);
                    let env = crate::cas::CasEnv {
                        vars: &vars,
                        fns: &self.state.fns,
                        ans: ans.as_ref(),
                        line_vals: &line_vals,
                        decimal: self.state.decimal,
                        vocab: self.state.vocab,
                    };
                    let expr = crate::cas::parse_sym_expr(
                        slice,
                        &env,
                        &alloc::collections::BTreeSet::new(),
                    )?;
                    return Some(Val::Sym(expr));
                }
                // Single-element bracket grouping: `[2 + 3] * 4`.
                self.depth += 1;
                let inner = self.parse_conversion();
                self.depth -= 1;
                let val = inner?;
                if !matches!(self.peek(), Some(Tok::RBracket)) {
                    return None;
                }
                self.pos += 1;
                Some(val)
            }
            Tok::LBrace => {
                if self.depth >= MAX_DEPTH {
                    return None;
                }
                self.depth += 1;
                let inner = self.parse_conversion();
                self.depth -= 1;
                let val = inner?;
                if !matches!(self.peek(), Some(Tok::RBrace)) {
                    return None;
                }
                self.pos += 1;
                Some(val)
            }
            Tok::Ident(name) => {
                use crate::calc_vocab::CalcKw;
                let lower = fold_ident_ascii(name);
                let is_if_kw = matches!(lower.as_str(), "if" | "se")
                    || self.state.vocab.lookup_kw(&lower) == Some(CalcKw::KwIf);
                // Short-circuit `if(cond, then, else)` / `se(cond; then; else)` (and localized
                // `KwIf` equivalents) so recursive user functions never evaluate the untaken branch.
                if is_if_kw && matches!(self.peek(), Some(Tok::LParen)) {
                    if self.depth + 1 >= MAX_DEPTH {
                        return None;
                    }
                    self.pos += 1;
                    let mut arg_slices: Vec<&'a [Tok]> = Vec::new();
                    let mut seg_start = self.pos;
                    let mut paren = 0isize;
                    let mut brace = 0isize;
                    let mut close_idx: Option<usize> = None;
                    let mut i = self.pos;
                    while i < self.tokens.len() {
                        match &self.tokens[i] {
                            Tok::LParen => paren += 1,
                            Tok::RParen => {
                                if paren == 0 && brace == 0 {
                                    arg_slices.push(&self.tokens[seg_start..i]);
                                    close_idx = Some(i);
                                    break;
                                }
                                paren -= 1;
                            }
                            Tok::LBrace => brace += 1,
                            Tok::RBrace => brace -= 1,
                            Tok::Comma if paren == 0 && brace == 0 => {
                                arg_slices.push(&self.tokens[seg_start..i]);
                                seg_start = i + 1;
                            }
                            _ => {}
                        }
                        i += 1;
                    }
                    let close = close_idx?;
                    self.pos = close + 1;
                    if arg_slices.len() != 3 || arg_slices.iter().any(|s| s.is_empty()) {
                        return None;
                    }
                    let cond = Parser::new(
                        arg_slices[0],
                        self.depth + 1,
                        self.state,
                        self.locals,
                        self.natural_mode,
                    )
                    .parse_top()?;
                    let branch = if cond.as_f64()? != 0.0 {
                        arg_slices[1]
                    } else {
                        arg_slices[2]
                    };
                    return Parser::new(
                        branch,
                        self.depth + 1,
                        self.state,
                        self.locals,
                        self.natural_mode,
                    )
                    .parse_top();
                }
                // Short-circuit keyword conditional: `if cond then a else b` (any language).
                if is_if_kw
                    && !self.locals.contains_key(&lower)
                    && !self.state.vars.contains_key(&lower)
                {
                    if self.depth + 1 >= MAX_DEPTH {
                        return None;
                    }
                    let cond_start = self.pos;
                    let mut i = cond_start;
                    let mut paren = 0isize;
                    let mut brace = 0isize;
                    let mut if_depth = 0usize;
                    let mut then_idx: Option<usize> = None;
                    let mut else_idx: Option<usize> = None;
                    while i < self.tokens.len() {
                        match &self.tokens[i] {
                            Tok::LParen => paren += 1,
                            Tok::RParen => {
                                if paren == 0 {
                                    break;
                                }
                                paren -= 1;
                            }
                            Tok::LBrace => brace += 1,
                            Tok::RBrace => {
                                if brace == 0 {
                                    break;
                                }
                                brace -= 1;
                            }
                            Tok::Ident(w) if paren == 0 && brace == 0 => {
                                let f = fold_ident_ascii(w);
                                let kw = self.state.vocab.lookup_kw(&f);
                                let w_if =
                                    matches!(f.as_str(), "if" | "se") || kw == Some(CalcKw::KwIf);
                                let w_then = matches!(f.as_str(), "then" | "entao")
                                    || kw == Some(CalcKw::KwThen);
                                let w_else = matches!(f.as_str(), "else" | "senao")
                                    || kw == Some(CalcKw::KwElse);
                                if w_if && !matches!(self.tokens.get(i + 1), Some(Tok::LParen)) {
                                    if_depth += 1;
                                } else if w_then && if_depth == 0 && then_idx.is_none() {
                                    then_idx = Some(i);
                                } else if w_else {
                                    if if_depth == 0 {
                                        else_idx = Some(i);
                                        break;
                                    }
                                    if_depth -= 1;
                                }
                            }
                            _ => {}
                        }
                        i += 1;
                    }
                    if let (Some(ti), Some(ei)) = (then_idx, else_idx) {
                        let else_start = ei + 1;
                        let mut end_idx = else_start;
                        let mut p2 = 0isize;
                        let mut b2 = 0isize;
                        while end_idx < self.tokens.len() {
                            match &self.tokens[end_idx] {
                                Tok::LParen => p2 += 1,
                                Tok::RParen => {
                                    if p2 == 0 {
                                        break;
                                    }
                                    p2 -= 1;
                                }
                                Tok::LBrace => b2 += 1,
                                Tok::RBrace => {
                                    if b2 == 0 {
                                        break;
                                    }
                                    b2 -= 1;
                                }
                                Tok::Comma | Tok::Colon if p2 == 0 && b2 == 0 => break,
                                _ => {}
                            }
                            end_idx += 1;
                        }
                        let cond_toks = &self.tokens[cond_start..ti];
                        let then_toks = &self.tokens[ti + 1..ei];
                        let else_toks = &self.tokens[else_start..end_idx];
                        if cond_toks.is_empty() || then_toks.is_empty() || else_toks.is_empty() {
                            return None;
                        }
                        self.pos = end_idx;
                        let cond = Parser::new(
                            cond_toks,
                            self.depth + 1,
                            self.state,
                            self.locals,
                            self.natural_mode,
                        )
                        .parse_top()?;
                        let branch = if cond.as_f64()? != 0.0 {
                            then_toks
                        } else {
                            else_toks
                        };
                        return Parser::new(
                            branch,
                            self.depth + 1,
                            self.state,
                            self.locals,
                            self.natural_mode,
                        )
                        .parse_top();
                    }
                }
                if matches!(self.peek(), Some(Tok::LParen)) {
                    if let Some(canon) = crate::cas::resolve_cas_fn_name(&lower, self.state.vocab)
                        && !self.state.fns.contains_key(&lower)
                    {
                        if self.depth + 1 >= MAX_DEPTH {
                            return None;
                        }
                        self.pos += 1;
                        let arg_slices =
                            crate::cas::collect_paren_arg_slices(self.tokens, &mut self.pos)?;
                        let (vars, ans, line_vals) = self.state.build_cas_snapshots(self.locals);
                        let env = crate::cas::CasEnv {
                            vars: &vars,
                            fns: &self.state.fns,
                            ans: ans.as_ref(),
                            line_vals: &line_vals,
                            decimal: self.state.decimal,
                            vocab: self.state.vocab,
                        };
                        let res = crate::cas::eval_cas_call(canon, &arg_slices, &env)?;
                        return Some(Val::Sym(res));
                    }
                    self.pos += 1;
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Some(Tok::RParen)) {
                        loop {
                            if self.depth >= MAX_DEPTH {
                                return None;
                            }
                            self.depth += 1;
                            let arg = self.parse_conversion();
                            self.depth -= 1;
                            args.push(arg?);
                            if matches!(self.peek(), Some(Tok::Comma)) {
                                self.pos += 1;
                            } else {
                                break;
                            }
                        }
                    }
                    if !matches!(self.peek(), Some(Tok::RParen)) {
                        return None;
                    }
                    self.pos += 1;
                    return self.call_fn(&lower, args);
                }
                if let Some(v) = self.locals.get(&lower) {
                    return Some(v.clone());
                }
                if let Some(v) = self.state.resolve_var(&lower) {
                    return Some(v);
                }
                if let Some(formula) = self.state.formulas.get(&lower) {
                    if self.depth + 1 >= MAX_DEPTH {
                        return None;
                    }
                    return Parser::new(
                        formula,
                        self.depth + 1,
                        self.state,
                        self.locals,
                        self.natural_mode,
                    )
                    .parse_top();
                }
                // Bare unit acts as a unit factor of 1 (e.g. `cm as mm`).
                if let Some(u) = Unit::parse_with_vocab(name, self.state.vocab) {
                    return Some(Val::num_unit(1.0, u));
                }
                // Bare imaginary unit `i` when not shadowed by a user variable or formula.
                if lower == "i" {
                    return Some(Val::Sym(crate::cas::Expr::imag_i()));
                }
                None
            }
            _ => None,
        }
    }

    fn call_fn(&self, name: &str, args: Vec<Val>) -> Option<Val> {
        let folded = fold_ident_ascii(name);
        if let Some(user_fn) = self.state.fns.get(&folded) {
            if args.len() != user_fn.params.len() || self.depth + 1 >= MAX_DEPTH {
                return None;
            }
            let mut sub_locals = BTreeMap::new();
            for (p, v) in user_fn.params.iter().zip(args) {
                sub_locals.insert(p.clone(), v);
            }
            let mut last: Option<Val> = None;
            for step in &user_fn.steps {
                match step {
                    FnStep::Assign { name, expr } => {
                        let val = Parser::new(
                            expr,
                            self.depth + 1,
                            self.state,
                            &sub_locals,
                            self.natural_mode,
                        )
                        .parse_top()?;
                        sub_locals.insert(name.clone(), val.clone());
                        sub_locals.insert(String::from("ans"), val.clone());
                        sub_locals.insert(String::from("prev"), val.clone());
                        last = Some(val);
                    }
                    FnStep::CompoundAssign { name, op, expr } => {
                        let prev = sub_locals
                            .get(name)
                            .cloned()
                            .or_else(|| self.state.vars.get(name).cloned())?;
                        let rhs = Parser::new(
                            expr,
                            self.depth + 1,
                            self.state,
                            &sub_locals,
                            self.natural_mode,
                        )
                        .parse_top()?;
                        let val = apply_compound_op(prev, *op, rhs)?;
                        sub_locals.insert(name.clone(), val.clone());
                        sub_locals.insert(String::from("ans"), val.clone());
                        sub_locals.insert(String::from("prev"), val.clone());
                        last = Some(val);
                    }
                    FnStep::Expr(expr) => {
                        let val = Parser::new(
                            expr,
                            self.depth + 1,
                            self.state,
                            &sub_locals,
                            self.natural_mode,
                        )
                        .parse_top()?;
                        sub_locals.insert(String::from("ans"), val.clone());
                        sub_locals.insert(String::from("prev"), val.clone());
                        last = Some(val);
                    }
                    FnStep::Return(expr) => {
                        return Parser::new(
                            expr,
                            self.depth + 1,
                            self.state,
                            &sub_locals,
                            self.natural_mode,
                        )
                        .parse_top();
                    }
                }
            }
            return last;
        }
        call_builtin(&folded, &args, self.state.now_ms)
    }
}

fn eval_add_sub(lhs: Val, rhs: Val, is_add: bool) -> Option<Val> {
    match (lhs, rhs) {
        (Val::Date(ms), Val::Num { v, unit, .. }) => {
            let secs = match unit {
                None => v,
                Some(u) if u.dim() == Dim::Duration => v * u.linear_factor(),
                _ => return None,
            };
            let delta = round_exact_i64(secs * 1000.0)?;
            let out = if is_add {
                ms.checked_add(delta)?
            } else {
                ms.checked_sub(delta)?
            };
            Some(Val::Date(out))
        }
        (Val::Num { v, unit, .. }, Val::Date(ms)) if is_add => {
            let secs = match unit {
                None => v,
                Some(u) if u.dim() == Dim::Duration => v * u.linear_factor(),
                _ => return None,
            };
            let delta = round_exact_i64(secs * 1000.0)?;
            Some(Val::Date(ms.checked_add(delta)?))
        }
        (Val::Date(a), Val::Date(b)) if !is_add => {
            let secs = (a.checked_sub(b)? as f64) / 1000.0;
            Some(Val::num_unit(secs, Unit::S))
        }
        (
            Val::Num {
                v: a,
                unit: ua,
                is_percent: pa,
                ..
            },
            Val::Num {
                v: b,
                unit: ub,
                is_percent: pb,
                ..
            },
        ) => {
            if !pa && pb && ub.is_none() {
                let res = if is_add { a * (1.0 + b) } else { a * (1.0 - b) };
                return res.is_finite().then_some(Val::Num {
                    v: res,
                    unit: ua,
                    is_percent: false,
                    base_fmt: BaseFmt::Dec,
                });
            }
            let (na, nb, out_u) = match (ua, ub) {
                (None, None) => (a, b, None),
                (Some(u1), Some(u2)) if u1.dim() == u2.dim() && u1.dim() != Dim::Temp => {
                    (a, b * u2.linear_factor() / u1.linear_factor(), Some(u1))
                }
                _ => return None,
            };
            let res = if is_add { na + nb } else { na - nb };
            res.is_finite().then_some(Val::Num {
                v: res,
                unit: out_u,
                is_percent: false,
                base_fmt: BaseFmt::Dec,
            })
        }
        (a, b) if matches!(a, Val::Sym(_)) || matches!(b, Val::Sym(_)) => {
            let ea = a.to_cas_expr()?;
            let eb = b.to_cas_expr()?;
            let res = if is_add {
                crate::cas::Expr::add(ea, eb)
            } else {
                crate::cas::Expr::sub(ea, eb)
            };
            Some(Val::Sym(res))
        }
        _ => None,
    }
}

fn eval_mul(lhs: Val, rhs: Val) -> Option<Val> {
    match (lhs, rhs) {
        (Val::Num { v: a, unit: ua, .. }, Val::Num { v: b, unit: ub, .. }) => {
            let out_u = match (ua, ub) {
                (None, None) => None,
                (Some(u), None) | (None, Some(u)) => Some(u),
                (Some(_), Some(_)) => return None,
            };
            let res = a * b;
            res.is_finite().then_some(Val::Num {
                v: res,
                unit: out_u,
                is_percent: false,
                base_fmt: BaseFmt::Dec,
            })
        }
        (a, b) if matches!(a, Val::Sym(_)) || matches!(b, Val::Sym(_)) => {
            let ea = a.to_cas_expr()?;
            let eb = b.to_cas_expr()?;
            Some(Val::Sym(crate::cas::Expr::mul(ea, eb)))
        }
        _ => None,
    }
}

fn eval_div(lhs: Val, rhs: Val) -> Option<Val> {
    match (lhs, rhs) {
        (Val::Num { v: a, unit: ua, .. }, Val::Num { v: b, unit: ub, .. }) => {
            if b == 0.0 {
                return None;
            }
            let (res, out_u) = match (ua, ub) {
                (u, None) => (a / b, u),
                (Some(u1), Some(u2)) if u1.dim() == u2.dim() && u1.dim() != Dim::Temp => {
                    ((a * u1.linear_factor()) / (b * u2.linear_factor()), None)
                }
                _ => return None,
            };
            res.is_finite().then_some(Val::Num {
                v: res,
                unit: out_u,
                is_percent: false,
                base_fmt: BaseFmt::Dec,
            })
        }
        (a, b) if matches!(a, Val::Sym(_)) || matches!(b, Val::Sym(_)) => {
            let ea = a.to_cas_expr()?;
            let eb = b.to_cas_expr()?;
            if eb.is_zero() {
                return None;
            }
            Some(Val::Sym(crate::cas::Expr::div(ea, eb)))
        }
        _ => None,
    }
}

fn temp_to_celsius(v: f64, u: Unit) -> Option<f64> {
    match u {
        Unit::C => Some(v),
        Unit::F => Some((v - 32.0) * (5.0 / 9.0)),
        Unit::K => Some(v - 273.15),
        _ => None,
    }
}

fn convert_val_with(
    val: &Val,
    target_raw: &str,
    vocab: &crate::calc_vocab::VocabChain,
) -> Option<Val> {
    let lower = target_raw.to_ascii_lowercase();
    let Val::Num { v, unit, .. } = val else {
        return None;
    };
    if lower == "roman" {
        if unit.is_some() {
            return None;
        }
        let n = round_exact_i64(*v)?;
        return format_roman(n).map(Val::Str);
    }
    if matches!(lower.as_str(), "hex" | "bin" | "oct" | "dec") {
        if unit.is_some() {
            return None;
        }
        round_exact_i64(*v)?;
        let base_fmt = match lower.as_str() {
            "hex" => BaseFmt::Hex,
            "bin" => BaseFmt::Bin,
            "oct" => BaseFmt::Oct,
            _ => BaseFmt::Dec,
        };
        return Some(Val::Num {
            v: *v,
            unit: None,
            is_percent: false,
            base_fmt,
        });
    }
    let src = (*unit)?;
    let dst = Unit::parse_target_with_vocab(target_raw, vocab)?;
    if src.dim() != dst.dim() {
        return None;
    }
    let converted = if src.dim() == Dim::Temp {
        let celsius = temp_to_celsius(*v, src)?;
        match dst {
            Unit::C => celsius,
            Unit::F => celsius * (9.0 / 5.0) + 32.0,
            Unit::K => celsius + 273.15,
            _ => return None,
        }
    } else {
        *v * src.linear_factor() / dst.linear_factor()
    };
    converted
        .is_finite()
        .then_some(Val::num_unit(converted, dst))
}

fn angle_rad(val: &Val) -> Option<f64> {
    match val {
        Val::Num { v, unit, .. } => match unit {
            None | Some(Unit::Rad) => Some(*v),
            Some(Unit::Deg) => Some(*v * math::PI / 180.0),
            Some(Unit::Grad) => Some(*v * math::PI / 200.0),
            Some(Unit::Turn) => Some(*v * math::TAU),
            _ => None,
        },
        _ => None,
    }
}

fn stats_median(vals: &[f64]) -> Option<f64> {
    if vals.is_empty() {
        return None;
    }
    let mut sorted = vals.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(core::cmp::Ordering::Equal));
    let n = sorted.len();
    if n % 2 == 1 {
        Some(sorted[n / 2])
    } else {
        Some(0.5 * (sorted[n / 2 - 1] + sorted[n / 2]))
    }
}

fn stats_variance(vals: &[f64], sample: bool) -> Option<f64> {
    let min_len = if sample { 2 } else { 1 };
    if vals.len() < min_len {
        return None;
    }
    let mean = vals.iter().copied().sum::<f64>() / (vals.len() as f64);
    let ss = vals
        .iter()
        .copied()
        .map(|x| {
            let d = x - mean;
            d * d
        })
        .sum::<f64>();
    let denom = if sample {
        (vals.len() - 1) as f64
    } else {
        vals.len() as f64
    };
    let out = ss / denom;
    out.is_finite().then_some(out)
}

fn collect_nums(args: &[Val]) -> Option<Vec<f64>> {
    let mut out = Vec::with_capacity(args.len());
    for a in args {
        let v = a.as_f64()?;
        if !v.is_finite() {
            return None;
        }
        out.push(v);
    }
    Some(out)
}

fn as_nonneg_u64(v: f64) -> Option<u64> {
    let i = round_exact_i64(v)?;
    (i >= 0).then_some(i as u64)
}

fn call_builtin(name: &str, args: &[Val], now_ms: i64) -> Option<Val> {
    let num1 = || (args.len() == 1).then(|| args[0].as_f64()).flatten();
    let num2 = || {
        (args.len() == 2)
            .then(|| Some((args[0].as_f64()?, args[1].as_f64()?)))
            .flatten()
    };
    let num3 = || {
        (args.len() == 3)
            .then(|| Some((args[0].as_f64()?, args[1].as_f64()?, args[2].as_f64()?)))
            .flatten()
    };
    let fin = |v: f64| v.is_finite().then_some(Val::num(v));
    let pct_val = |v: f64| {
        v.is_finite().then_some(Val::Num {
            v,
            unit: None,
            is_percent: true,
            base_fmt: BaseFmt::Dec,
        })
    };
    let date_arg = |idx: usize| match args.get(idx)? {
        Val::Date(ms) => Some(*ms),
        Val::Str(s) => parse_iso_date_ms(s),
        _ => None,
    };
    let canonical = match name {
        "raiz" => "sqrt",
        "raiz3" | "raizcubica" => "cbrt",
        "sen" | "seno" => "sin",
        "dsen" | "dseno" => "dsin",
        "cosseno" => "cos",
        "tangente" => "tan",
        "arcsen" | "arcoseno" => "asin",
        "arccos" | "arcocosseno" => "acos",
        "arctan" | "arcotangente" => "atan",
        "fatorial" => "factorial",
        "media" => "mean",
        "soma" => "sum",
        "mediana" => "median",
        "arredondar" | "arredonda" => "round",
        "piso" | "chao" => "floor",
        "teto" => "ceil",
        "potencia" | "pot" => "pow",
        "logaritmo" => "log10",
        "mdc" => "gcd",
        "mmc" => "lcm",
        "primo" | "eprimo" => "isprime",
        "porcentagem" | "porcento" => "pct",
        "hoje" => "today",
        "agora" => "now",
        other => other,
    };
    match canonical {
        "dobro" | "double" => fin(num1()? * 2.0),
        "triplo" | "triple" => fin(num1()? * 3.0),
        "quadruplo" | "quadruple" => fin(num1()? * 4.0),
        "metade" | "half" => fin(num1()? / 2.0),
        "terco" | "third" => fin(num1()? / 3.0),
        "quadrado" | "square" => {
            let x = num1()?;
            fin(x * x)
        }
        "cubo" | "cube" => {
            let x = num1()?;
            fin(x * x * x)
        }
        "inverso" | "reciprocal" => {
            let x = num1()?;
            if x == 0.0 { None } else { fin(1.0 / x) }
        }
        // Trig (supports explicit angle units like `sin(90°)` / `sin(1 turn)`).
        "sin" if args.len() == 1 => fin(math::sin(angle_rad(&args[0])?)),
        "cos" if args.len() == 1 => fin(math::cos(angle_rad(&args[0])?)),
        "tan" if args.len() == 1 => fin(math::tan(angle_rad(&args[0])?)),
        "sec" if args.len() == 1 => {
            let c = math::cos(angle_rad(&args[0])?);
            if math::abs(c) < 1e-15 {
                None
            } else {
                fin(1.0 / c)
            }
        }
        "csc" if args.len() == 1 => {
            let s = math::sin(angle_rad(&args[0])?);
            if math::abs(s) < 1e-15 {
                None
            } else {
                fin(1.0 / s)
            }
        }
        "cot" if args.len() == 1 => {
            let s = math::sin(angle_rad(&args[0])?);
            if math::abs(s) < 1e-15 {
                None
            } else {
                fin(math::cos(angle_rad(&args[0])?) / s)
            }
        }
        "asin" => fin(math::asin(num1()?)),
        "acos" => fin(math::acos(num1()?)),
        "atan" => fin(math::atan(num1()?)),
        "atan2" => {
            let (y, x) = num2()?;
            fin(math::atan2(y, x))
        }
        "asec" => {
            let x = num1()?;
            if math::abs(x) < 1.0 {
                None
            } else {
                fin(math::acos(1.0 / x))
            }
        }
        "acsc" => {
            let x = num1()?;
            if math::abs(x) < 1.0 {
                None
            } else {
                fin(math::asin(1.0 / x))
            }
        }
        "acot" => fin(math::FRAC_PI_2 - math::atan(num1()?)),
        "dsin" => fin(math::sin(num1()? * math::PI / 180.0)),
        "dcos" => fin(math::cos(num1()? * math::PI / 180.0)),
        "dtan" => fin(math::tan(num1()? * math::PI / 180.0)),
        "dsec" => {
            let c = math::cos(num1()? * math::PI / 180.0);
            if math::abs(c) < 1e-15 {
                None
            } else {
                fin(1.0 / c)
            }
        }
        "dcsc" => {
            let s = math::sin(num1()? * math::PI / 180.0);
            if math::abs(s) < 1e-15 {
                None
            } else {
                fin(1.0 / s)
            }
        }
        "dcot" => {
            let r = num1()? * math::PI / 180.0;
            let s = math::sin(r);
            if math::abs(s) < 1e-15 {
                None
            } else {
                fin(math::cos(r) / s)
            }
        }
        "dasin" => fin(math::asin(num1()?) * 180.0 / math::PI),
        "dacos" => fin(math::acos(num1()?) * 180.0 / math::PI),
        "datan" => fin(math::atan(num1()?) * 180.0 / math::PI),
        "datan2" => {
            let (y, x) = num2()?;
            fin(math::atan2(y, x) * 180.0 / math::PI)
        }
        // Hyperbolic.
        "sinh" => fin(math::sinh(num1()?)),
        "cosh" => fin(math::cosh(num1()?)),
        "tanh" => fin(math::tanh(num1()?)),
        "sech" => fin(1.0 / math::cosh(num1()?)),
        "csch" => {
            let s = math::sinh(num1()?);
            if s == 0.0 { None } else { fin(1.0 / s) }
        }
        "coth" => {
            let t = math::tanh(num1()?);
            if t == 0.0 { None } else { fin(1.0 / t) }
        }
        "asinh" => fin(math::asinh(num1()?)),
        "acosh" => fin(math::acosh(num1()?)),
        "atanh" => fin(math::atanh(num1()?)),
        // Angle conversions.
        "deg" | "rad2deg" => fin(num1()? * 180.0 / math::PI),
        "rad" | "deg2rad" => fin(num1()? * math::PI / 180.0),
        // Exp / Log / Special.
        "sqrt" => fin(math::sqrt(num1()?)),
        "cbrt" => fin(math::cbrt(num1()?)),
        "root" => {
            let (n, r) = num2()?;
            if r == 0.0 {
                return None;
            }
            math::powf(n, 1.0 / r).map(Val::num)
        }
        "pow" => match args.len() {
            1 => math::powf(10.0, args[0].as_f64()?).map(Val::num),
            2 => math::powf(args[0].as_f64()?, args[1].as_f64()?).map(Val::num),
            _ => None,
        },
        "exp" => fin(math::exp(num1()?)),
        "exp2" => fin(math::exp2(num1()?)),
        "expm1" => fin(math::expm1(num1()?)),
        "ln" => fin(math::ln(num1()?)),
        "ln1p" | "log1p" => fin(math::ln1p(num1()?)),
        "log" => match args.len() {
            1 => fin(math::log10(args[0].as_f64()?)),
            2 => fin(math::ln(args[0].as_f64()?) / math::ln(args[1].as_f64()?)),
            _ => None,
        },
        "log10" => fin(math::log10(num1()?)),
        "log2" => fin(math::log2(num1()?)),
        "hypot" if !args.is_empty() => fin(math::hypot_slice(&collect_nums(args)?)),
        "lgamma" => fin(math::lgamma(num1()?)),
        "erf" => fin(math::erf(num1()?)),
        "erfc" => fin(math::erfc(num1()?)),
        "sinc" => {
            let x = num1()?;
            if x == 0.0 {
                fin(1.0)
            } else {
                fin(math::sin(x) / x)
            }
        }
        "sigmoid" => {
            let x = num1()?;
            if x >= 0.0 {
                fin(1.0 / (1.0 + math::exp(-x)))
            } else {
                let e = math::exp(x);
                fin(e / (1.0 + e))
            }
        }
        "logit" => {
            let p = num1()?;
            if !(0.0 < p && p < 1.0) {
                None
            } else {
                fin(math::ln(p / (1.0 - p)))
            }
        }
        // Rounding / Clamping / Interpolation.
        "abs" => fin(math::abs(num1()?)),
        "gabs" => {
            let n = num1()?;
            if n == 0.0 {
                return None;
            }
            fin(if math::abs(n) < 1.0 { 1.0 / n } else { n })
        }
        "sign" => {
            let n = num1()?;
            fin(if n > 0.0 {
                1.0
            } else if n < 0.0 {
                -1.0
            } else {
                0.0
            })
        }
        "round" => match args.len() {
            1 => fin(math::round(args[0].as_f64()?)),
            2 => {
                let (n, d) = (args[0].as_f64()?, args[1].as_f64()?);
                let p = math::powf(10.0, d)?;
                fin(math::round(n * p) / p)
            }
            _ => None,
        },
        "roundm" => {
            let (n, order) = num2()?;
            let p = math::powf(10.0, -order)?;
            fin(math::round(n / p) * p)
        }
        "floor" => fin(math::floor(num1()?)),
        "ceil" | "ceiling" => fin(math::ceil(num1()?)),
        "trunc" => fin(math::trunc(num1()?)),
        "frac" => {
            let n = num1()?;
            fin(n - math::trunc(n))
        }
        "clamp" => {
            let (x, lo, hi) = num3()?;
            if lo > hi {
                None
            } else {
                fin(x.max(lo).min(hi))
            }
        }
        "lerp" => {
            let (a, b, t) = num3()?;
            fin(a + (b - a) * t)
        }
        "invlerp" => {
            let (a, b, v) = num3()?;
            if a == b { None } else { fin((v - a) / (b - a)) }
        }
        "remap" if args.len() == 5 => {
            let v = args[0].as_f64()?;
            let a = args[1].as_f64()?;
            let b = args[2].as_f64()?;
            let c = args[3].as_f64()?;
            let d = args[4].as_f64()?;
            if a == b {
                None
            } else {
                fin(c + (v - a) * (d - c) / (b - a))
            }
        }
        "step" => {
            let (edge, x) = num2()?;
            fin(if x < edge { 0.0 } else { 1.0 })
        }
        "smoothstep" => {
            let (e0, e1, x) = num3()?;
            if e0 == e1 {
                None
            } else {
                let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
                fin(t * t * (3.0 - 2.0 * t))
            }
        }
        "idiv" => {
            let (a, b) = num2()?;
            if b == 0.0 {
                None
            } else {
                fin(math::floor(a / b))
            }
        }
        "rem" | "tmod" => {
            let (n, base) = num2()?;
            math::tmod(n, base).map(Val::num)
        }
        "wrap" => {
            let (x, lo, hi) = num3()?;
            let span = hi - lo;
            if span <= 0.0 {
                None
            } else {
                fin(lo + math::fmod(x - lo, span)?)
            }
        }
        // Number theory & combinatorics.
        "factorial" => math::factorial(num1()?).map(Val::num),
        "dfact" => math::double_factorial(num1()?).map(Val::num),
        "gamma" => fin(math::gamma(num1()?)),
        "gcd" if args.len() >= 2 => {
            let nums = collect_nums(args)?;
            let mut g = round_exact_i64(nums[0])?.unsigned_abs();
            for &x in &nums[1..] {
                g = math::gcd_u64(g, round_exact_i64(x)?.unsigned_abs());
            }
            fin(g as f64)
        }
        "lcm" if args.len() >= 2 => {
            let nums = collect_nums(args)?;
            let mut l = round_exact_i64(nums[0])?.unsigned_abs();
            for &x in &nums[1..] {
                l = math::lcm_u64(l, round_exact_i64(x)?.unsigned_abs())?;
            }
            fin(l as f64)
        }
        "ncr" | "choose" | "comb" => {
            let (n, k) = num2()?;
            math::ncr(as_nonneg_u64(n)?, as_nonneg_u64(k)?).map(Val::num)
        }
        "npr" | "perm" => {
            let (n, k) = num2()?;
            math::npr(as_nonneg_u64(n)?, as_nonneg_u64(k)?).map(Val::num)
        }
        "fib" => math::fib(as_nonneg_u64(num1()?)?).map(Val::num),
        "isprime" => {
            let n = round_exact_i64(num1()?)?;
            fin(if n >= 2 && math::is_prime(n as u64) {
                1.0
            } else {
                0.0
            })
        }
        "nextprime" => {
            let n = round_exact_i64(num1()?)?;
            let p = if n < 2 {
                2
            } else {
                math::next_prime(n as u64)?
            };
            fin(p as f64)
        }
        "mod" | "modulus" | "fmod" => {
            let (n, base) = num2()?;
            math::fmod(n, base).map(Val::num)
        }
        // Statistics.
        "min" if !args.is_empty() => {
            let nums = collect_nums(args)?;
            fin(nums.into_iter().reduce(f64::min)?)
        }
        "max" if !args.is_empty() => {
            let nums = collect_nums(args)?;
            fin(nums.into_iter().reduce(f64::max)?)
        }
        "average" | "mean" if !args.is_empty() => {
            let nums = collect_nums(args)?;
            fin(nums.iter().copied().sum::<f64>() / (nums.len() as f64))
        }
        "median" if !args.is_empty() => fin(stats_median(&collect_nums(args)?)?),
        "sum" if !args.is_empty() => {
            let nums = collect_nums(args)?;
            fin(nums.into_iter().sum::<f64>())
        }
        "prod" | "product" if !args.is_empty() => {
            let nums = collect_nums(args)?;
            fin(nums.into_iter().fold(1.0, |a, b| a * b))
        }
        "geomean" if !args.is_empty() => {
            let nums = collect_nums(args)?;
            let mut log_sum = 0.0;
            for x in &nums {
                if *x <= 0.0 {
                    return None;
                }
                log_sum += math::ln(*x);
            }
            fin(math::exp(log_sum / (nums.len() as f64)))
        }
        "harmmean" if !args.is_empty() => {
            let nums = collect_nums(args)?;
            let mut inv_sum = 0.0;
            for x in &nums {
                if *x == 0.0 {
                    return None;
                }
                inv_sum += 1.0 / *x;
            }
            fin((nums.len() as f64) / inv_sum)
        }
        "rms" if !args.is_empty() => {
            let nums = collect_nums(args)?;
            let ss = nums.iter().copied().map(|x| x * x).sum::<f64>();
            fin(math::sqrt(ss / (nums.len() as f64)))
        }
        "var" | "variance" if !args.is_empty() => fin(stats_variance(&collect_nums(args)?, false)?),
        "vars" if args.len() >= 2 => fin(stats_variance(&collect_nums(args)?, true)?),
        "stdev" | "stddev" if !args.is_empty() => {
            fin(math::sqrt(stats_variance(&collect_nums(args)?, false)?))
        }
        "stdevs" if args.len() >= 2 => fin(math::sqrt(stats_variance(&collect_nums(args)?, true)?)),
        "range" if !args.is_empty() => {
            let nums = collect_nums(args)?;
            let lo = nums.iter().copied().reduce(f64::min)?;
            let hi = nums.iter().copied().reduce(f64::max)?;
            fin(hi - lo)
        }
        "percentile" if args.len() >= 2 => {
            let p = args[0].as_f64()?;
            if !(0.0..=100.0).contains(&p) {
                return None;
            }
            let mut vals = collect_nums(&args[1..])?;
            vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(core::cmp::Ordering::Equal));
            if vals.len() == 1 {
                return fin(vals[0]);
            }
            let idx = (p / 100.0) * ((vals.len() - 1) as f64);
            let lo = math::floor(idx) as usize;
            let hi = (lo + 1).min(vals.len() - 1);
            let frac = idx - (lo as f64);
            fin(vals[lo] + (vals[hi] - vals[lo]) * frac)
        }
        "pct" => {
            let (part, whole) = num2()?;
            if whole == 0.0 {
                None
            } else {
                pct_val(part / whole)
            }
        }
        "pctchg" => {
            let (old, new) = num2()?;
            if old == 0.0 {
                None
            } else {
                pct_val((new - old) / old)
            }
        }
        "normpdf" => {
            let (x, mu, sigma) = match args.len() {
                1 => (args[0].as_f64()?, 0.0, 1.0),
                3 => (args[0].as_f64()?, args[1].as_f64()?, args[2].as_f64()?),
                _ => return None,
            };
            if sigma <= 0.0 {
                return None;
            }
            let z = (x - mu) / sigma;
            fin(math::exp(-0.5 * z * z) / (sigma * math::sqrt(math::TAU)))
        }
        "normcdf" => {
            let (x, mu, sigma) = match args.len() {
                1 => (args[0].as_f64()?, 0.0, 1.0),
                3 => (args[0].as_f64()?, args[1].as_f64()?, args[2].as_f64()?),
                _ => return None,
            };
            if sigma <= 0.0 {
                return None;
            }
            let z = (x - mu) / (sigma * math::SQRT_2);
            fin(0.5 * (1.0 + math::erf(z)))
        }
        // Conditional & temperature shortcuts.
        "zif" | "if" if args.len() == 3 => {
            let cond = args[0].as_f64()? != 0.0;
            Some(if cond {
                args[1].clone()
            } else {
                args[2].clone()
            })
        }
        "f2c" => fin((num1()? - 32.0) * 5.0 / 9.0),
        "c2f" => fin(num1()? * 9.0 / 5.0 + 32.0),
        "c2k" => fin(num1()? + 273.15),
        "k2c" => fin(num1()? - 273.15),
        "f2k" => fin((num1()? + 459.67) * 5.0 / 9.0),
        "k2f" => fin(num1()? * 9.0 / 5.0 - 459.67),
        // Bases, bitwise & programmer functions.
        "hex" => {
            let n = num1()?;
            round_exact_i64(n)?;
            Some(Val::Num {
                v: n,
                unit: None,
                is_percent: false,
                base_fmt: BaseFmt::Hex,
            })
        }
        "bin" => {
            let n = num1()?;
            round_exact_i64(n)?;
            Some(Val::Num {
                v: n,
                unit: None,
                is_percent: false,
                base_fmt: BaseFmt::Bin,
            })
        }
        "oct" => {
            let n = num1()?;
            round_exact_i64(n)?;
            Some(Val::Num {
                v: n,
                unit: None,
                is_percent: false,
                base_fmt: BaseFmt::Oct,
            })
        }
        "dec" => {
            let n = num1()?;
            Some(Val::num(n))
        }
        "base" => {
            let (n, r) = num2()?;
            let ni = round_exact_i64(n)?;
            let ri = round_exact_i64(r)?;
            if !(2..=36).contains(&ri) {
                return None;
            }
            format_radix(ni, ri as u32).map(Val::Str)
        }
        "frombase" if args.len() == 2 => match (&args[0], args[1].as_f64()) {
            (Val::Str(s), Some(r)) => {
                let ri = round_exact_i64(r)?;
                if !(2..=36).contains(&ri) {
                    return None;
                }
                parse_radix_str(s, ri as u32).map(Val::num)
            }
            _ => None,
        },
        "bitand" => {
            let (a, b) = num2()?;
            fin((round_exact_i64(a)? & round_exact_i64(b)?) as f64)
        }
        "bitor" => {
            let (a, b) = num2()?;
            fin((round_exact_i64(a)? | round_exact_i64(b)?) as f64)
        }
        "bitxor" => {
            let (a, b) = num2()?;
            fin((round_exact_i64(a)? ^ round_exact_i64(b)?) as f64)
        }
        "bitnot" => fin((!round_exact_i64(num1()?)?) as f64),
        "shl" => {
            let (a, b) = num2()?;
            let bi = round_exact_i64(b)?;
            if !(0..=63).contains(&bi) {
                return None;
            }
            fin(round_exact_i64(a)?.wrapping_shl(bi as u32) as f64)
        }
        "shr" => {
            let (a, b) = num2()?;
            let bi = round_exact_i64(b)?;
            if !(0..=63).contains(&bi) {
                return None;
            }
            fin(round_exact_i64(a)?.wrapping_shr(bi as u32) as f64)
        }
        "ushr" => {
            let (a, b) = num2()?;
            let bi = round_exact_i64(b)?;
            if !(0..=63).contains(&bi) {
                return None;
            }
            fin(((round_exact_i64(a)? as u64).wrapping_shr(bi as u32)) as f64)
        }
        "rol" | "rol32" => {
            let (a, b) = num2()?;
            let x = round_exact_i64(a)? as u32;
            let k = round_exact_i64(b)?.rem_euclid(32) as u32;
            fin(x.rotate_left(k) as f64)
        }
        "ror" | "ror32" => {
            let (a, b) = num2()?;
            let x = round_exact_i64(a)? as u32;
            let k = round_exact_i64(b)?.rem_euclid(32) as u32;
            fin(x.rotate_right(k) as f64)
        }
        "rol64" => {
            let (a, b) = num2()?;
            let x = round_exact_i64(a)? as u64;
            let k = round_exact_i64(b)?.rem_euclid(64) as u32;
            fin(x.rotate_left(k) as f64)
        }
        "ror64" => {
            let (a, b) = num2()?;
            let x = round_exact_i64(a)? as u64;
            let k = round_exact_i64(b)?.rem_euclid(64) as u32;
            fin(x.rotate_right(k) as f64)
        }
        "popcount" | "bitcount" => fin((round_exact_i64(num1()?)? as u64).count_ones() as f64),
        "clz" | "clz32" => fin((round_exact_i64(num1()?)? as u32).leading_zeros() as f64),
        "ctz" => fin((round_exact_i64(num1()?)? as u64).trailing_zeros() as f64),
        "bitlen" => {
            let x = as_nonneg_u64(num1()?)?;
            fin((64 - x.leading_zeros()) as f64)
        }
        "bswap16" => fin((round_exact_i64(num1()?)? as u16).swap_bytes() as f64),
        "bswap32" => fin((round_exact_i64(num1()?)? as u32).swap_bytes() as f64),
        "mask" => {
            let bits = as_nonneg_u64(num1()?)?;
            if bits > 63 {
                return None;
            }
            let m = if bits == 64 {
                u64::MAX
            } else {
                (1u64 << bits) - 1
            };
            fin(m as f64)
        }
        "setbit" => {
            let (a, b) = num2()?;
            let bi = as_nonneg_u64(b)?;
            if bi > 62 {
                return None;
            }
            fin((round_exact_i64(a)? | (1i64 << bi)) as f64)
        }
        "clearbit" => {
            let (a, b) = num2()?;
            let bi = as_nonneg_u64(b)?;
            if bi > 62 {
                return None;
            }
            fin((round_exact_i64(a)? & !(1i64 << bi)) as f64)
        }
        "togglebit" => {
            let (a, b) = num2()?;
            let bi = as_nonneg_u64(b)?;
            if bi > 62 {
                return None;
            }
            fin((round_exact_i64(a)? ^ (1i64 << bi)) as f64)
        }
        "getbit" => {
            let (a, b) = num2()?;
            let bi = as_nonneg_u64(b)?;
            if bi > 63 {
                return None;
            }
            fin((((round_exact_i64(a)? as u64) >> bi) & 1) as f64)
        }
        "align" => {
            let (n, a) = num2()?;
            let nu = as_nonneg_u64(n)?;
            let au = as_nonneg_u64(a)?;
            if au == 0 {
                return None;
            }
            let rem = nu % au;
            let aligned = if rem == 0 {
                nu
            } else {
                nu.checked_add(au - rem)?
            };
            fin(aligned as f64)
        }
        "ispow2" => {
            let n = round_exact_i64(num1()?)?;
            fin(if n > 0 && (n as u64).is_power_of_two() {
                1.0
            } else {
                0.0
            })
        }
        "nextpow2" => {
            let n = as_nonneg_u64(num1()?)?;
            let p = if n <= 1 {
                1u64
            } else {
                n.checked_next_power_of_two()?
            };
            fin(p as f64)
        }
        "rgb" => {
            let (r, g, b) = num3()?;
            let ri = round_exact_i64(r)?;
            let gi = round_exact_i64(g)?;
            let bi = round_exact_i64(b)?;
            if !(0..=255).contains(&ri) || !(0..=255).contains(&gi) || !(0..=255).contains(&bi) {
                return None;
            }
            let packed = ((ri << 16) | (gi << 8) | bi) as f64;
            Some(Val::Num {
                v: packed,
                unit: None,
                is_percent: false,
                base_fmt: BaseFmt::Hex,
            })
        }
        "roman" => format_roman(round_exact_i64(num1()?)?).map(Val::Str),
        // Finance.
        "compound" | "fv" => {
            let (principal, rate, periods) = num3()?;
            fin(principal * math::powf(1.0 + rate, periods)?)
        }
        "pv" => {
            let (future, rate, periods) = num3()?;
            let denom = math::powf(1.0 + rate, periods)?;
            if denom == 0.0 {
                None
            } else {
                fin(future / denom)
            }
        }
        "pmt" => {
            let (principal, rate, periods) = num3()?;
            if periods <= 0.0 {
                return None;
            }
            if rate == 0.0 {
                return fin(principal / periods);
            }
            let f = math::powf(1.0 + rate, periods)?;
            fin(principal * rate * f / (f - 1.0))
        }
        "cagr" => {
            let (start, end, years) = num3()?;
            if start <= 0.0 || end <= 0.0 || years <= 0.0 {
                None
            } else {
                pct_val(math::powf(end / start, 1.0 / years)? - 1.0)
            }
        }
        "rule72" => {
            let r = num1()?;
            if r <= 0.0 {
                return None;
            }
            // Accept both decimal rate (`0.08`) and percent-like (`8`).
            let pct_r = if r < 1.0 { r * 100.0 } else { r };
            fin(72.0 / pct_r)
        }
        "discount" => {
            let (price, rate) = num2()?;
            fin(price * (1.0 - rate))
        }
        "markup" => {
            let (cost, rate) = num2()?;
            fin(cost * (1.0 + rate))
        }
        "margin" => {
            let (cost, price) = num2()?;
            if price == 0.0 {
                None
            } else {
                pct_val((price - cost) / price)
            }
        }
        "tip" => match args.len() {
            2 => {
                let (bill, rate) = (args[0].as_f64()?, args[1].as_f64()?);
                fin(bill * (1.0 + rate))
            }
            3 => {
                let (bill, rate, people) =
                    (args[0].as_f64()?, args[1].as_f64()?, args[2].as_f64()?);
                if people <= 0.0 {
                    None
                } else {
                    fin(bill * (1.0 + rate) / people)
                }
            }
            _ => None,
        },
        // Dates & calendar.
        "date" if args.len() == 1 => match &args[0] {
            Val::Str(s) => Some(Val::Date(parse_iso_date_ms(s)?)),
            _ => None,
        },
        "date" if args.len() == 3 => {
            let y = round_exact_i64(args[0].as_f64()?)?;
            let m = as_nonneg_u64(args[1].as_f64()?)? as u32;
            let d = as_nonneg_u64(args[2].as_f64()?)? as u32;
            Some(Val::Date(ms_from_ymd_hms(y, m, d, 0, 0, 0)?))
        }
        "now" if args.is_empty() => Some(Val::Date(now_ms)),
        "today" if args.is_empty() => {
            let days = now_ms.div_euclid(1000).div_euclid(86_400);
            Some(Val::Date(days.checked_mul(86_400_000)?))
        }
        "year" if args.len() == 1 => fin(ymd_hms_from_ms(date_arg(0)?).0 as f64),
        "month" if args.len() == 1 => fin(ymd_hms_from_ms(date_arg(0)?).1 as f64),
        "day" if args.len() == 1 => fin(ymd_hms_from_ms(date_arg(0)?).2 as f64),
        "hour" if args.len() == 1 => fin(ymd_hms_from_ms(date_arg(0)?).3 as f64),
        "minute" if args.len() == 1 => fin(ymd_hms_from_ms(date_arg(0)?).4 as f64),
        "second" if args.len() == 1 => fin(ymd_hms_from_ms(date_arg(0)?).5 as f64),
        "weekday" if args.len() == 1 => fin(weekday_from_ms(date_arg(0)?) as f64),
        "dayofyear" if args.len() == 1 => {
            let (y, m, d, _, _, _) = ymd_hms_from_ms(date_arg(0)?);
            fin(day_of_year(y, m, d) as f64)
        }
        "isleap" if args.len() == 1 => {
            let y = round_exact_i64(args[0].as_f64()?)?;
            fin(if is_leap_year(y) { 1.0 } else { 0.0 })
        }
        "daysinmonth" if args.len() == 2 => {
            let y = round_exact_i64(args[0].as_f64()?)?;
            let m = as_nonneg_u64(args[1].as_f64()?)? as u32;
            if !(1..=12).contains(&m) {
                None
            } else {
                fin(days_in_month(y, m) as f64)
            }
        }
        "datediff" if args.len() == 2 => {
            let d1 = date_arg(0)?;
            let d2 = date_arg(1)?;
            let days = (d2.checked_sub(d1)? as f64) / 86_400_000.0;
            Some(Val::num_unit(days, Unit::D))
        }
        "adddays" if args.len() == 2 => {
            let ms = date_arg(0)?;
            let n = args[1].as_f64()?;
            let delta = round_exact_i64(n * 86_400_000.0)?;
            Some(Val::Date(ms.checked_add(delta)?))
        }
        "addweeks" if args.len() == 2 => {
            let ms = date_arg(0)?;
            let n = args[1].as_f64()?;
            let delta = round_exact_i64(n * 7.0 * 86_400_000.0)?;
            Some(Val::Date(ms.checked_add(delta)?))
        }
        "addmonths" if args.len() == 2 => {
            let ms = date_arg(0)?;
            let n = round_exact_i64(args[1].as_f64()?)?;
            Some(Val::Date(add_months_ms(ms, n)?))
        }
        "addyears" if args.len() == 2 => {
            let ms = date_arg(0)?;
            let n = round_exact_i64(args[1].as_f64()?)?;
            Some(Val::Date(add_months_ms(ms, n.checked_mul(12)?)?))
        }
        "unix" if args.len() == 1 => fin((date_arg(0)? as f64) / 1000.0),
        "fromunix" if args.len() == 1 => {
            let secs = args[0].as_f64()?;
            let ms = round_exact_i64(secs * 1000.0)?;
            Some(Val::Date(ms))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Strict auto-detection guardrails (never hijack file search)
// ---------------------------------------------------------------------------

const RGY_FILTER_PREFIXES: &[&str] = &[
    "ext:",
    "type:",
    "kind:",
    "in:",
    "dir:",
    "size:",
    "mtime:",
    "modified:",
    "re:",
    "path:",
    "limit:",
    "sort:",
    "grep:",
    "content:",
    "regex:",
    "multiline:",
    "ml:",
    "dotall:",
    "multiline-dotall:",
    "sym:",
    "symbol:",
    "fuzzy:",
    "fz:",
    "jpath:",
    "json:",
    "fact:",
    "sem:",
    "hybrid:",
    "lex:",
    "file:",
    "folder:",
    "doc:",
    "pic:",
    "video:",
    "audio:",
    "star:",
    "links:",
    "symlinks:",
    "cloud:",
];

fn is_path_or_command_query(trimmed: &str) -> bool {
    if trimmed.starts_with('/')
        || trimmed.starts_with('>')
        || trimmed.starts_with('\'')
        || trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.starts_with("~/")
        || trimmed.contains('\\')
        || trimmed.contains("!/")
    {
        return true;
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
    {
        return true;
    }
    for word in trimmed.split_whitespace() {
        let lower = word.to_ascii_lowercase();
        if RGY_FILTER_PREFIXES.iter().any(|p| lower.starts_with(p)) {
            return true;
        }
    }
    false
}

fn looks_like_bare_date(trimmed: &str) -> bool {
    if trimmed.contains(char::is_whitespace) {
        return false;
    }
    let sep = if trimmed.contains('-') {
        '-'
    } else if trimmed.contains('/') {
        '/'
    } else {
        return false;
    };
    let parts: Vec<&str> = trimmed.split(sep).collect();
    match parts.as_slice() {
        [y, m, d] => {
            if let (Some(yv), Some(mv), Some(dv)) = (parse_uint(y), parse_uint(m), parse_uint(d)) {
                if y.len() == 4
                    && (1900..=2100).contains(&yv)
                    && (1..=12).contains(&mv)
                    && (1..=31).contains(&dv)
                {
                    return true;
                }
                if d.len() == 4
                    && (1900..=2100).contains(&dv)
                    && (1..=12).contains(&mv)
                    && (1..=31).contains(&yv)
                {
                    return true;
                }
            }
            false
        }
        [y, m] => {
            if let (Some(yv), Some(mv)) = (parse_uint(y), parse_uint(m)) {
                y.len() == 4 && (1900..=2100).contains(&yv) && (1..=12).contains(&mv)
            } else {
                false
            }
        }
        _ => false,
    }
}

/// True when tokenized line contains a real calculation construct (not just a bare
/// filename token, number, unit, or identifier).
fn has_calc_construct_with(tokens: &[Tok], vocab: &crate::calc_vocab::VocabChain) -> bool {
    use crate::calc_vocab::CalcKw;
    if tokens.is_empty() {
        return false;
    }
    let is_target = |t: &str| {
        Unit::parse_target_with_vocab(t, vocab).is_some()
            || matches!(
                t.to_ascii_lowercase().as_str(),
                "hex" | "bin" | "oct" | "dec" | "roman"
            )
    };
    for (i, tok) in tokens.iter().enumerate() {
        match tok {
            Tok::Plus
            | Tok::Minus
            | Tok::Star
            | Tok::Slash
            | Tok::Percent
            | Tok::Caret
            | Tok::Bang
            | Tok::Tilde
            | Tok::At
            | Tok::Eq
            | Tok::EqEq
            | Tok::NotEq
            | Tok::Lt
            | Tok::LtEq
            | Tok::Gt
            | Tok::GtEq
            | Tok::Shl
            | Tok::Shr
            | Tok::UShr
            | Tok::BitAnd
            | Tok::BitOr
            | Tok::AndAnd
            | Tok::OrOr
            | Tok::Question
            | Tok::Sqrt
            | Tok::Pow2
            | Tok::Pow3
            | Tok::DegSym
            | Tok::PlusEq
            | Tok::MinusEq
            | Tok::StarEq
            | Tok::SlashEq
            | Tok::CaretEq => return true,
            Tok::Num {
                base_fmt: BaseFmt::Hex | BaseFmt::Bin | BaseFmt::Oct,
                ..
            } => return true,
            Tok::Ident(s) => {
                let lower = fold_ident_ascii(s);
                if is_keyword_op(&lower) {
                    return true;
                }
                let kw = vocab.lookup_kw(&lower);
                // SVO conversion: `<lhs> (em|para|<ConvInfix>) <target>`
                if (matches!(lower.as_str(), "em" | "para") || kw == Some(CalcKw::ConvInfix))
                    && matches!(tokens.get(i + 1), Some(Tok::Ident(target)) if is_target(target))
                {
                    return true;
                }
                // SOV conversion with object particle: `<lhs> <ConvObj> <target>`
                if kw == Some(CalcKw::ConvObj)
                    && matches!(tokens.get(i + 1), Some(Tok::Ident(target)) if is_target(target))
                {
                    return true;
                }
                // SOV conversion without object particle: `<lhs> <target> <ConvPost>`
                if is_target(s)
                    && matches!(tokens.get(i + 1), Some(Tok::Ident(post))
                        if vocab.lookup_kw(&fold_ident_ascii(post)) == Some(CalcKw::ConvPost))
                {
                    return true;
                }
                // Conditional: `if ... then ...` in any active language.
                if (matches!(lower.as_str(), "if" | "se") || kw == Some(CalcKw::KwIf))
                    && tokens.iter().skip(i + 1).any(|t| {
                        matches!(t, Tok::Ident(w)
                            if matches!(fold_ident_ascii(w).as_str(), "then" | "entao")
                                || vocab.lookup_kw(&fold_ident_ascii(w)) == Some(CalcKw::KwThen))
                    })
                {
                    return true;
                }
                if matches!(tokens.get(i + 1), Some(Tok::LParen)) {
                    return true;
                }
                // `2pi`, `2 sqrt(9)`, etc. — exclude bare `512mb` (number + single unit)
                if i > 0
                    && matches!(tokens[i - 1], Tok::Num { .. })
                    && Unit::parse_with_vocab(s, vocab).is_none()
                    && matches!(lower.as_str(), "pi" | "tau" | "e" | "phi" | "ans" | "prev")
                {
                    return true;
                }
            }
            Tok::LParen
                if i > 0
                    && matches!(
                        tokens[i - 1],
                        Tok::Num { .. } | Tok::RParen | Tok::RBracket | Tok::Ident(_)
                    ) =>
            {
                return true;
            }
            Tok::LBracket => {
                // Recognize matrix/vector literals (`[1, 2]`, `[[1, 2], [3, 4]]`) as calc
                // constructs while ignoring single-word filename tags like `[draft]`.
                if matches!(tokens.get(i + 1), Some(Tok::LBracket)) {
                    return true;
                }
                let mut d = 1isize;
                for t in &tokens[i + 1..] {
                    match t {
                        Tok::LBracket => d += 1,
                        Tok::RBracket => {
                            d -= 1;
                            if d == 0 {
                                break;
                            }
                        }
                        Tok::Comma if d == 1 => return true,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    false
}

/// Detect `ident = expr`, `ident op= expr`, `fname(p1, p2) = expr`, or `[fn|func|def] fname(...) = ...`.
#[derive(Debug, Clone, Copy)]
pub(crate) enum CompoundOp {
    Add,
    Sub,
    Mul,
    Div,
    Pow,
}

fn apply_compound_op(prev: Val, op: CompoundOp, rhs: Val) -> Option<Val> {
    match op {
        CompoundOp::Add => eval_add_sub(prev, rhs, true),
        CompoundOp::Sub => eval_add_sub(prev, rhs, false),
        CompoundOp::Mul => eval_mul(prev, rhs),
        CompoundOp::Div => eval_div(prev, rhs),
        CompoundOp::Pow => match (prev, rhs) {
            (
                Val::Num {
                    v: b, unit: None, ..
                },
                Val::Num {
                    v: e, unit: None, ..
                },
            ) => math::powf(b, e).map(Val::num),
            _ => None,
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FnBlockStyle {
    Braced,
    Indented,
}

struct PendingFn {
    name: String,
    params: Vec<String>,
    style: FnBlockStyle,
    steps: Vec<FnStep>,
    pending_line: Vec<Tok>,
    brace_depth: usize,
}

/// Map a [`CalcKw`] into its canonical operator/function token when `natural_mode` is active.
fn kw_to_natural_tok(
    kw: crate::calc_vocab::CalcKw,
    prev_is_unary: bool,
    next_tok: Option<&Tok>,
    vocab: &crate::calc_vocab::VocabChain,
) -> Option<Tok> {
    use crate::calc_vocab::CalcKw;
    match kw {
        CalcKw::OpPlus => Some(Tok::Plus),
        CalcKw::OpMinus => Some(Tok::Minus),
        CalcKw::OpMul => Some(Tok::Star),
        CalcKw::OpDiv => Some(Tok::Slash),
        CalcKw::OpPow => Some(Tok::Caret),
        CalcKw::OpMod => Some(Tok::Ident(String::from("mod"))),
        CalcKw::OpPct => Some(Tok::Percent),
        CalcKw::OpOf if !prev_is_unary => Some(Tok::Ident(String::from("of"))),
        CalcKw::ConvInfix => {
            let is_target = matches!(next_tok, Some(Tok::Ident(target))
            if Unit::parse_target_with_vocab(target, vocab).is_some()
                || matches!(
                    target.to_ascii_lowercase().as_str(),
                    "hex" | "bin" | "oct" | "dec" | "roman"
                ));
            is_target.then(|| Tok::Ident(String::from("to")))
        }
        CalcKw::FnSqrt => Some(Tok::Ident(String::from("sqrt"))),
        CalcKw::FnCbrt => Some(Tok::Ident(String::from("cbrt"))),
        CalcKw::FnFact => Some(Tok::Ident(String::from("factorial"))),
        CalcKw::FnSum => Some(Tok::Ident(String::from("sum"))),
        CalcKw::FnAvg => Some(Tok::Ident(String::from("mean"))),
        CalcKw::FnMedian => Some(Tok::Ident(String::from("median"))),
        CalcKw::FnToday => Some(Tok::Ident(String::from("today"))),
        CalcKw::FnNow => Some(Tok::Ident(String::from("now"))),
        _ => None,
    }
}

/// Normalize written multilingual operator phrases and keywords when `natural_mode` is active.
fn normalize_natural_tokens_with(
    tokens: &[Tok],
    vocab: &crate::calc_vocab::VocabChain,
) -> Vec<Tok> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    let ident_folded = |tok: Option<&Tok>| -> Option<String> {
        match tok {
            Some(Tok::Ident(s)) => Some(fold_ident_ascii(s)),
            _ => None,
        }
    };
    while i < tokens.len() {
        let cur = ident_folded(tokens.get(i));
        let nxt = ident_folded(tokens.get(i + 1));
        let nxt2 = ident_folded(tokens.get(i + 2));
        let nxt3 = ident_folded(tokens.get(i + 3));

        // Multi-word PT/EN operators and functions.
        if cur.as_deref() == Some("dividido") && nxt.as_deref() == Some("por") {
            out.push(Tok::Slash);
            i += 2;
            continue;
        }
        if cur.as_deref() == Some("multiplicado") && nxt.as_deref() == Some("por") {
            out.push(Tok::Star);
            i += 2;
            continue;
        }
        if cur.as_deref() == Some("elevado") && matches!(nxt.as_deref(), Some("a" | "ao")) {
            out.push(Tok::Caret);
            i += 2;
            if matches!(nxt2.as_deref(), Some("potencia")) {
                i += 1;
                if matches!(nxt3.as_deref(), Some("de" | "da")) {
                    i += 1;
                }
            }
            continue;
        }
        if cur.as_deref() == Some("por") && nxt.as_deref() == Some("cento") {
            out.push(Tok::Percent);
            i += 2;
            continue;
        }
        if cur.as_deref() == Some("raiz") && nxt.as_deref() == Some("quadrada") {
            out.push(Tok::Ident(String::from("raiz")));
            i += 2;
            if matches!(nxt2.as_deref(), Some("de" | "da" | "do")) {
                out.push(Tok::Ident(String::from("de")));
                i += 1;
            }
            continue;
        }
        if cur.as_deref() == Some("raiz") && nxt.as_deref() == Some("cubica") {
            out.push(Tok::Ident(String::from("raiz3")));
            i += 2;
            if matches!(nxt2.as_deref(), Some("de" | "da" | "do")) {
                out.push(Tok::Ident(String::from("de")));
                i += 1;
            }
            continue;
        }
        if cur.as_deref() == Some("square") && nxt.as_deref() == Some("root") {
            out.push(Tok::Ident(String::from("sqrt")));
            i += 2;
            if nxt2.as_deref() == Some("of") {
                out.push(Tok::Ident(String::from("of")));
                i += 1;
            }
            continue;
        }
        if cur.as_deref() == Some("cube") && nxt.as_deref() == Some("root") {
            out.push(Tok::Ident(String::from("cbrt")));
            i += 2;
            if nxt2.as_deref() == Some("of") {
                out.push(Tok::Ident(String::from("of")));
                i += 1;
            }
            continue;
        }

        // Multilingual multi-word operator/function lookup (2..=4 words) from `calc_vocab`.
        if matches!(tokens[i], Tok::Ident(_)) {
            let prev_is_unary = ident_folded(out.last()).is_some_and(|p| is_written_unary_fn(&p));
            let max_span = 4.min(tokens.len() - i);
            let mut matched = None;
            for span in (2..=max_span).rev() {
                if !tokens[i..i + span]
                    .iter()
                    .all(|t| matches!(t, Tok::Ident(_)))
                {
                    continue;
                }
                let mut joined = String::new();
                for (k, t) in tokens[i..i + span].iter().enumerate() {
                    if k > 0 {
                        joined.push(' ');
                    }
                    if let Tok::Ident(w) = t {
                        joined.push_str(&fold_ident_ascii(w));
                    }
                }
                if let Some(kw) = vocab.lookup_kw(&joined)
                    && let Some(tok) =
                        kw_to_natural_tok(kw, prev_is_unary, tokens.get(i + span), vocab)
                {
                    matched = Some((span, tok));
                    break;
                }
            }
            if let Some((span, tok)) = matched {
                out.push(tok);
                i += span;
                continue;
            }
        }

        // Single-word written operators (PT baseline + active 126-language `calc_vocab`).
        if let Some(ref word) = cur {
            let prev_is_unary = ident_folded(out.last()).is_some_and(|p| is_written_unary_fn(&p));
            if let Some(kw) = vocab.lookup_kw(word)
                && let Some(tok) = kw_to_natural_tok(kw, prev_is_unary, tokens.get(i + 1), vocab)
            {
                out.push(tok);
                i += 1;
                continue;
            }
            match word.as_str() {
                "mais" => {
                    out.push(Tok::Plus);
                    i += 1;
                    continue;
                }
                "menos" => {
                    out.push(Tok::Minus);
                    i += 1;
                    continue;
                }
                "vezes" => {
                    out.push(Tok::Star);
                    i += 1;
                    continue;
                }
                "modulo" | "resto" => {
                    out.push(Tok::Ident(String::from("mod")));
                    i += 1;
                    continue;
                }
                "em" | "para" => {
                    let is_target = matches!(tokens.get(i + 1), Some(Tok::Ident(target))
                    if Unit::parse_target_with_vocab(target, vocab).is_some()
                        || matches!(
                            target.to_ascii_lowercase().as_str(),
                            "hex" | "bin" | "oct" | "dec" | "roman"
                        ));
                    if is_target {
                        out.push(Tok::Ident(String::from("to")));
                        i += 1;
                        continue;
                    }
                }
                "de" | "da" | "do" if !prev_is_unary => {
                    out.push(Tok::Ident(String::from("of")));
                    i += 1;
                    continue;
                }
                _ => {}
            }
        }
        out.push(tokens[i].clone());
        i += 1;
    }
    out
}

enum Stmt<'a> {
    Blank,
    Assign {
        name: String,
        expr: &'a [Tok],
    },
    CompoundAssign {
        name: String,
        op: CompoundOp,
        expr: &'a [Tok],
    },
    FnDef {
        name: String,
        params: Vec<String>,
        body: &'a [Tok],
    },
    Expr(&'a [Tok]),
}

/// Match `[fn|func|def] fname(p1, p2, ...) = rest` (0 or more params).
fn classify_fn_header(tokens: &[Tok]) -> Option<(String, Vec<String>, &[Tok])> {
    let start = match tokens.first() {
        Some(Tok::Ident(kw))
            if matches!(fold_ident_ascii(kw).as_str(), "fn" | "func" | "def")
                && matches!(tokens.get(1), Some(Tok::Ident(_)))
                && matches!(tokens.get(2), Some(Tok::LParen)) =>
        {
            1
        }
        _ => 0,
    };
    if tokens.len() < start + 4 {
        return None;
    }
    let Tok::Ident(ref fname) = tokens[start] else {
        return None;
    };
    if !matches!(tokens.get(start + 1), Some(Tok::LParen)) {
        return None;
    }
    let mut params = Vec::new();
    let mut i = start + 2;
    let mut ok = true;
    if !matches!(tokens.get(i), Some(Tok::RParen)) {
        loop {
            match tokens.get(i) {
                Some(Tok::Ident(p)) => {
                    params.push(fold_ident_ascii(p));
                    i += 1;
                }
                _ => {
                    ok = false;
                    break;
                }
            }
            match tokens.get(i) {
                Some(Tok::Comma) => i += 1,
                Some(Tok::RParen) => break,
                _ => {
                    ok = false;
                    break;
                }
            }
        }
    }
    if ok
        && matches!(tokens.get(i), Some(Tok::RParen))
        && matches!(tokens.get(i + 1), Some(Tok::Eq))
    {
        return Some((fold_ident_ascii(fname), params, &tokens[i + 2..]));
    }
    None
}

fn classify_stmt_with(tokens: &[Tok], natural_mode: bool) -> Stmt<'_> {
    if tokens.is_empty() {
        return Stmt::Blank;
    }
    if let Some((name, params, body)) = classify_fn_header(tokens) {
        return Stmt::FnDef { name, params, body };
    }
    if tokens.len() >= 2
        && let Tok::Ident(ref name) = tokens[0]
    {
        let folded = fold_ident_ascii(name);
        if matches!(tokens[1], Tok::Eq) {
            return Stmt::Assign {
                name: folded,
                expr: &tokens[2..],
            };
        }
        if natural_mode
            && matches!(tokens[1], Tok::Colon)
            && tokens.len() >= 3
            && !matches!(tokens[2], Tok::Colon)
            && !is_reserved_name(&folded)
        {
            return Stmt::Assign {
                name: folded,
                expr: &tokens[2..],
            };
        }
        let op = match tokens[1] {
            Tok::PlusEq => Some(CompoundOp::Add),
            Tok::MinusEq => Some(CompoundOp::Sub),
            Tok::StarEq => Some(CompoundOp::Mul),
            Tok::SlashEq => Some(CompoundOp::Div),
            Tok::CaretEq => Some(CompoundOp::Pow),
            _ => None,
        };
        if let Some(op) = op {
            return Stmt::CompoundAssign {
                name: folded,
                op,
                expr: &tokens[2..],
            };
        }
    }
    Stmt::Expr(tokens)
}

fn classify_fn_step(
    raw_tokens: &[Tok],
    natural_mode: bool,
    vocab: &crate::calc_vocab::VocabChain,
) -> Option<FnStep> {
    if raw_tokens.is_empty() {
        return None;
    }
    if let Some(Tok::Ident(kw)) = raw_tokens.first() {
        let folded = fold_ident_ascii(kw);
        if matches!(folded.as_str(), "return" | "retorna" | "retornar")
            || vocab.lookup_kw(&folded) == Some(crate::calc_vocab::CalcKw::KwReturn)
        {
            let rest = &raw_tokens[1..];
            if rest.is_empty() {
                return None;
            }
            let norm = if natural_mode {
                normalize_natural_tokens_with(rest, vocab)
            } else {
                rest.to_vec()
            };
            return Some(FnStep::Return(norm));
        }
    }
    let norm = if natural_mode {
        normalize_natural_tokens_with(raw_tokens, vocab)
    } else {
        raw_tokens.to_vec()
    };
    match classify_stmt_with(&norm, natural_mode) {
        Stmt::Assign { name, expr } if !is_reserved_name(&name) && !expr.is_empty() => {
            Some(FnStep::Assign {
                name,
                expr: expr.to_vec(),
            })
        }
        Stmt::CompoundAssign { name, op, expr } if !is_reserved_name(&name) && !expr.is_empty() => {
            Some(FnStep::CompoundAssign {
                name,
                op,
                expr: expr.to_vec(),
            })
        }
        Stmt::Expr(expr) if !expr.is_empty() => Some(FnStep::Expr(expr.to_vec())),
        _ => None,
    }
}

fn format_fn_badge(params: &[String]) -> String {
    format!("ƒ({})", params.join(", "))
}

/// Evaluate whether `body` is a single-line braced function body `{ ... }` and return the inner slice.
fn unwrap_single_line_braces(body: &[Tok]) -> Option<&[Tok]> {
    if body.len() >= 2
        && matches!(body.first(), Some(Tok::LBrace))
        && matches!(body.last(), Some(Tok::RBrace))
    {
        let mut depth = 0isize;
        for (idx, tok) in body.iter().enumerate() {
            match tok {
                Tok::LBrace => depth += 1,
                Tok::RBrace => {
                    depth -= 1;
                    if depth == 0 && idx + 1 != body.len() {
                        return None;
                    }
                }
                _ => {}
            }
        }
        return (depth == 0).then_some(&body[1..body.len() - 1]);
    }
    None
}

fn fn_header_is_braced_open(body: &[Tok]) -> bool {
    matches!(body, [Tok::LBrace])
}

/// Check if line 1 qualifies strictly as a mathematical construct so `natural_mode` can be enabled
/// safely for subsequent lines without ever hijacking file search.
fn first_line_unlocks_natural_mode(
    raw_lines: &[&str],
    decimal: DecimalSep,
    vocab: &crate::calc_vocab::VocabChain,
) -> bool {
    let Some(first_code) = raw_lines
        .iter()
        .map(|l| split_comment(l).0.trim())
        .find(|s| !s.is_empty())
    else {
        return false;
    };
    if is_path_or_command_query(first_code) || looks_like_bare_date(first_code) {
        return false;
    }
    let Some(tokens) = tokenize_with_vocab(first_code, decimal, vocab) else {
        return false;
    };
    if classify_fn_header(&tokens).is_some() {
        return true;
    }
    if matches!(
        tokens.first(),
        Some(Tok::Ident(kw)) if matches!(fold_ident_ascii(kw).as_str(), "fn" | "func" | "def")
    ) {
        return false;
    }
    has_calc_construct_with(&tokens, vocab)
}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// True when a tokenized line should continue onto the next line (unclosed `(` or trailing
/// binary/keyword operator). Postfix operators (`%`, `!`, `²`, `³`, `°`) do not continue.
fn needs_continuation(tokens: &[Tok]) -> bool {
    let mut paren_depth = 0isize;
    let mut bracket_depth = 0isize;
    for tok in tokens {
        match tok {
            Tok::LParen => paren_depth += 1,
            Tok::RParen => paren_depth -= 1,
            Tok::LBracket => bracket_depth += 1,
            Tok::RBracket => bracket_depth -= 1,
            _ => {}
        }
    }
    if paren_depth > 0 || bracket_depth > 0 {
        return true;
    }
    match tokens.last() {
        Some(
            Tok::Plus
            | Tok::Minus
            | Tok::Star
            | Tok::Slash
            | Tok::Caret
            | Tok::Eq
            | Tok::PlusEq
            | Tok::MinusEq
            | Tok::StarEq
            | Tok::SlashEq
            | Tok::CaretEq
            | Tok::EqEq
            | Tok::NotEq
            | Tok::Lt
            | Tok::LtEq
            | Tok::Gt
            | Tok::GtEq
            | Tok::Shl
            | Tok::Shr
            | Tok::UShr
            | Tok::BitAnd
            | Tok::BitOr
            | Tok::AndAnd
            | Tok::OrOr
            | Tok::Question
            | Tok::Colon
            | Tok::Comma,
        ) => true,
        Some(Tok::Ident(s)) => is_keyword_op(&s.to_ascii_lowercase()),
        _ => false,
    }
}

/// True when `tokens` references a multi-line sheet aggregate (`ans`, `sum`, `line1`, ...).
fn is_sheet_aggregate_ident(tokens: &[Tok]) -> bool {
    tokens.iter().any(|tok| match tok {
        Tok::Ident(s) => {
            let lower = fold_ident_ascii(s);
            matches!(
                lower.as_str(),
                "ans"
                    | "prev"
                    | "sum"
                    | "total"
                    | "soma"
                    | "avg"
                    | "mean"
                    | "media"
                    | "median"
                    | "mediana"
                    | "min"
                    | "max"
                    | "prod"
                    | "stdev"
                    | "stddev"
                    | "count"
                    | "contagem"
                    | "grandtotal"
                    | "totalgeral"
            ) || (lower.starts_with("line") && parse_uint(&lower[4..]).is_some_and(|idx| idx >= 1))
        }
        _ => false,
    })
}

/// True when a line starts with an operator that implicitly applies to `ans`
/// (e.g. `* 3`, `/ 2`, `to m`, `plus 5`). Unary `+`/`-` are excluded so `-5` stays `-5`.
fn starts_with_implicit_ans_op(tokens: &[Tok]) -> bool {
    match tokens.first() {
        Some(Tok::Star | Tok::Slash | Tok::Caret | Tok::Percent) => true,
        Some(Tok::Ident(s)) => matches!(
            s.to_ascii_lowercase().as_str(),
            "to" | "in" | "as" | "mod" | "rem" | "div" | "times" | "over" | "plus" | "minus"
        ),
        _ => false,
    }
}

/// Return `true` when `expr` is syntactically balanced, has no top-level comma,
/// and references at least one identifier so it can be stored as a deferred formula.
fn expr_can_be_lazy_formula(expr: &[Tok]) -> bool {
    if expr.is_empty() {
        return false;
    }
    let mut paren_depth = 0isize;
    let mut bracket_depth = 0isize;
    let mut brace_depth = 0isize;
    let mut has_ident = false;
    for tok in expr {
        match tok {
            Tok::LParen => paren_depth += 1,
            Tok::RParen => {
                paren_depth -= 1;
                if paren_depth < 0 {
                    return false;
                }
            }
            Tok::LBracket => bracket_depth += 1,
            Tok::RBracket => {
                bracket_depth -= 1;
                if bracket_depth < 0 {
                    return false;
                }
            }
            Tok::LBrace => brace_depth += 1,
            Tok::RBrace => {
                brace_depth -= 1;
                if brace_depth < 0 {
                    return false;
                }
            }
            Tok::Comma if paren_depth == 0 && bracket_depth == 0 => return false,
            Tok::Ident(_) => has_ident = true,
            _ => {}
        }
    }
    paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 && has_ident
}

/// Produce a short, localized inline diagnostic explaining why `tokens` failed to evaluate.
fn diagnose_failed_tokens(
    tokens: &[Tok],
    state: &SheetState<'_>,
    natural_mode: bool,
) -> Option<String> {
    if tokens.is_empty() {
        return None;
    }
    let (d_div0, d_unit, d_unclosed, d_unknown) = state.vocab.diags();
    let mut paren = 0isize;
    let mut bracket = 0isize;
    let mut brace = 0isize;
    for tok in tokens {
        match tok {
            Tok::LParen => paren += 1,
            Tok::RParen => {
                paren -= 1;
                if paren < 0 {
                    return Some(String::from("unmatched )"));
                }
            }
            Tok::LBracket => bracket += 1,
            Tok::RBracket => {
                bracket -= 1;
                if bracket < 0 {
                    return Some(String::from("unmatched ]"));
                }
            }
            Tok::LBrace => brace += 1,
            Tok::RBrace => {
                brace -= 1;
                if brace < 0 {
                    return Some(String::from("unmatched }"));
                }
            }
            _ => {}
        }
    }
    if paren > 0 {
        return Some(d_unclosed.to_string());
    }
    if bracket > 0 {
        return Some(String::from("unclosed ["));
    }
    if brace > 0 {
        return Some(String::from("unclosed {"));
    }

    // Check explicit division/modulo by zero (literal 0 or expression evaluating to 0).
    let empty_locals = BTreeMap::new();
    for i in 0..tokens.len() {
        let is_div_op = matches!(tokens[i], Tok::Slash)
            || matches!(&tokens[i], Tok::Ident(w) if matches!(fold_ident_ascii(w).as_str(), "mod" | "rem" | "div"));
        if is_div_op && i + 1 < tokens.len() {
            match &tokens[i + 1] {
                Tok::Num { val, .. } if *val == 0.0 => return Some(d_div0.to_string()),
                _ => {
                    // Isolate only the immediate divisor operand so `10 / 5 - 5` is not `10 / (5 - 5)`.
                    let mut end = i + 1;
                    let mut paren = 0isize;
                    while end < tokens.len() {
                        match tokens[end] {
                            Tok::LParen | Tok::LBracket | Tok::LBrace => paren += 1,
                            Tok::RParen | Tok::RBracket | Tok::RBrace => {
                                if paren == 0 {
                                    break;
                                }
                                paren -= 1;
                            }
                            Tok::Plus
                            | Tok::Minus
                            | Tok::Comma
                            | Tok::EqEq
                            | Tok::NotEq
                            | Tok::Lt
                            | Tok::LtEq
                            | Tok::Gt
                            | Tok::GtEq
                            | Tok::AndAnd
                            | Tok::OrOr
                                if paren == 0 && end > i + 1 =>
                            {
                                break;
                            }
                            _ => {}
                        }
                        end += 1;
                    }
                    let slice = &tokens[i + 1..end];
                    if !slice.is_empty()
                        && let Some(rhs) =
                            Parser::new(slice, 0, state, &empty_locals, natural_mode).parse_top()
                        && rhs.as_f64() == Some(0.0)
                    {
                        return Some(d_div0.to_string());
                    }
                }
            }
        }
    }

    // Check conversion or binary unit dimension mismatch.
    for i in 0..tokens.len() {
        if let Tok::Ident(kw) = &tokens[i]
            && (matches!(
                fold_ident_ascii(kw).as_str(),
                "to" | "in" | "as" | "em" | "para"
            ) || matches!(
                state.vocab.lookup_kw(&fold_ident_ascii(kw)),
                Some(crate::calc_vocab::CalcKw::ConvInfix | crate::calc_vocab::CalcKw::ConvObj)
            ))
            && i > 0
            && i + 1 < tokens.len()
            && let Tok::Ident(target) = &tokens[i + 1]
            && let Some(dst_u) = Unit::parse_target_with_vocab(target, state.vocab)
            && let Some(lhs) =
                Parser::new(&tokens[..i], 0, state, &empty_locals, natural_mode).parse_top()
            && let Val::Num {
                unit: Some(src_u), ..
            } = lhs
            && src_u.dim() != dst_u.dim()
        {
            return Some(d_unit.to_string());
        }
    }
    let mut seen_dims: Vec<Dim> = Vec::new();
    for (i, tok) in tokens.iter().enumerate() {
        if let Tok::Ident(w) = tok
            && i > 0
            && matches!(tokens[i - 1], Tok::Num { .. })
            && let Some(u) = Unit::parse_with_vocab(w, state.vocab)
        {
            if !seen_dims.is_empty() && !seen_dims.contains(&u.dim()) {
                return Some(d_unit.to_string());
            }
            seen_dims.push(u.dim());
        }
    }

    // Check for unknown identifier or function name.
    let assign_lhs = if tokens.len() >= 2
        && matches!(
            tokens[1],
            Tok::Eq
                | Tok::PlusEq
                | Tok::MinusEq
                | Tok::StarEq
                | Tok::SlashEq
                | Tok::CaretEq
                | Tok::Colon
        ) {
        Some(0usize)
    } else {
        None
    };
    for (i, tok) in tokens.iter().enumerate() {
        if Some(i) == assign_lhs {
            continue;
        }
        let Tok::Ident(name) = tok else {
            continue;
        };
        let folded = fold_ident_ascii(name);
        let after_conv = i > 0
            && matches!(&tokens[i - 1], Tok::Ident(prev)
            if matches!(fold_ident_ascii(prev).as_str(), "to" | "in" | "as" | "em" | "para")
                || matches!(
                    state.vocab.lookup_kw(&fold_ident_ascii(prev)),
                    Some(crate::calc_vocab::CalcKw::ConvInfix | crate::calc_vocab::CalcKw::ConvObj)
                ));
        if after_conv {
            if Unit::parse_target_with_vocab(name, state.vocab).is_some()
                || matches!(folded.as_str(), "hex" | "bin" | "oct" | "dec" | "roman")
            {
                continue;
            }
            return Some(format!("{d_unknown}: {name}"));
        }
        if is_keyword_op(&folded)
            || is_reserved_name(&folded)
            || is_builtin_fn(&folded)
            || state.vocab.lookup_kw(&folded).is_some()
            || matches!(
                folded.as_str(),
                "if" | "se"
                    | "then"
                    | "entao"
                    | "else"
                    | "senao"
                    | "fn"
                    | "func"
                    | "def"
                    | "return"
                    | "retorna"
                    | "retornar"
                    | "em"
                    | "para"
                    | "de"
                    | "da"
                    | "do"
                    | "soma"
                    | "media"
                    | "mediana"
                    | "contagem"
                    | "totalgeral"
            )
            || (folded.starts_with("line") && parse_uint(&folded[4..]).is_some_and(|n| n >= 1))
            || state.vars.contains_key(&folded)
            || state.formulas.contains_key(&folded)
            || state.fns.contains_key(&folded)
            || Unit::parse_with_vocab(name, state.vocab).is_some()
        {
            continue;
        }
        return Some(format!("{d_unknown}: {name}"));
    }

    if has_calc_construct_with(tokens, state.vocab) {
        Some(String::from("invalid expr"))
    } else {
        None
    }
}

/// Silently load user-defined variables, formulas, and functions from a prelude script
/// (e.g. `calc.rgy`) into `state`, leaving sheet aggregates and `ans` clean.
fn load_prelude_into_state(prelude: &str, decimal: DecimalSep, state: &mut SheetState<'_>) {
    if prelude.trim().is_empty() {
        return;
    }
    let vocab = state.vocab;
    let empty_locals = BTreeMap::new();
    let mut pending_tokens: Vec<Tok> = Vec::new();
    let mut pending_fn: Option<PendingFn> = None;

    for raw in prelude.split('\n') {
        let (code, _) = split_comment(raw);
        let code_trimmed = code.trim();
        let is_indented = code.starts_with(' ') || code.starts_with('\t');

        let mut consumed_by_fn = false;
        if let Some(mut pfn) = pending_fn.take() {
            match pfn.style {
                FnBlockStyle::Braced => {
                    consumed_by_fn = true;
                    if code_trimmed.is_empty() {
                        pending_fn = Some(pfn);
                    } else if let Some(tokens) = tokenize_with_vocab(code_trimmed, decimal, vocab) {
                        if matches!(tokens.last(), Some(Tok::RBrace)) {
                            let before = &tokens[..tokens.len() - 1];
                            pfn.pending_line.extend_from_slice(before);
                            if !pfn.pending_line.is_empty() {
                                let step_toks = core::mem::take(&mut pfn.pending_line);
                                if let Some(step) = classify_fn_step(&step_toks, true, vocab) {
                                    pfn.steps.push(step);
                                }
                            }
                            if !pfn.steps.is_empty() {
                                state.fns.insert(
                                    pfn.name,
                                    UserFn {
                                        params: pfn.params,
                                        steps: pfn.steps,
                                    },
                                );
                            }
                        } else {
                            pfn.pending_line.extend(tokens);
                            if !needs_continuation(&pfn.pending_line) {
                                let step_toks = core::mem::take(&mut pfn.pending_line);
                                if let Some(step) = classify_fn_step(&step_toks, true, vocab) {
                                    pfn.steps.push(step);
                                }
                            }
                            pending_fn = Some(pfn);
                        }
                    } else {
                        pending_fn = Some(pfn);
                    }
                }
                FnBlockStyle::Indented => {
                    if code_trimmed.is_empty() {
                        if pfn.steps.is_empty() && pfn.pending_line.is_empty() {
                            pending_fn = Some(pfn);
                        } else {
                            if !pfn.pending_line.is_empty() {
                                let step_toks = core::mem::take(&mut pfn.pending_line);
                                if let Some(step) = classify_fn_step(&step_toks, true, vocab) {
                                    pfn.steps.push(step);
                                }
                            }
                            if !pfn.steps.is_empty() {
                                state.fns.insert(
                                    pfn.name,
                                    UserFn {
                                        params: pfn.params,
                                        steps: pfn.steps,
                                    },
                                );
                            }
                        }
                        consumed_by_fn = true;
                    } else if is_indented {
                        consumed_by_fn = true;
                        if let Some(tokens) = tokenize_with_vocab(code_trimmed, decimal, vocab) {
                            pfn.pending_line.extend(tokens);
                            if !needs_continuation(&pfn.pending_line) {
                                let step_toks = core::mem::take(&mut pfn.pending_line);
                                if let Some(step) = classify_fn_step(&step_toks, true, vocab) {
                                    pfn.steps.push(step);
                                }
                            }
                        }
                        pending_fn = Some(pfn);
                    } else {
                        if !pfn.pending_line.is_empty() {
                            let step_toks = core::mem::take(&mut pfn.pending_line);
                            if let Some(step) = classify_fn_step(&step_toks, true, vocab) {
                                pfn.steps.push(step);
                            }
                        }
                        if !pfn.steps.is_empty() {
                            state.fns.insert(
                                pfn.name,
                                UserFn {
                                    params: pfn.params,
                                    steps: pfn.steps,
                                },
                            );
                        }
                    }
                }
            }
        }
        if consumed_by_fn {
            continue;
        }
        if code_trimmed.is_empty() {
            pending_tokens.clear();
            continue;
        }
        let Some(raw_tokens) = tokenize_with_vocab(code_trimmed, decimal, vocab) else {
            pending_tokens.clear();
            continue;
        };
        pending_tokens.extend(normalize_natural_tokens_with(&raw_tokens, vocab));

        if let Some((name, params, body)) = classify_fn_header(&pending_tokens)
            && !is_reserved_name(&name)
        {
            if body.is_empty() {
                pending_fn = Some(PendingFn {
                    name,
                    params,
                    style: FnBlockStyle::Indented,
                    steps: Vec::new(),
                    pending_line: Vec::new(),
                    brace_depth: 0,
                });
                pending_tokens.clear();
                continue;
            } else if fn_header_is_braced_open(body) {
                pending_fn = Some(PendingFn {
                    name,
                    params,
                    style: FnBlockStyle::Braced,
                    steps: Vec::new(),
                    pending_line: Vec::new(),
                    brace_depth: 1,
                });
                pending_tokens.clear();
                continue;
            } else if let Some(inner) = unwrap_single_line_braces(body) {
                if let Some(step) = classify_fn_step(inner, true, vocab) {
                    state.fns.insert(
                        name,
                        UserFn {
                            params,
                            steps: alloc::vec![step],
                        },
                    );
                }
                pending_tokens.clear();
                continue;
            } else if !needs_continuation(&pending_tokens) {
                if let Some(step) = classify_fn_step(body, true, vocab) {
                    state.fns.insert(
                        name,
                        UserFn {
                            params,
                            steps: alloc::vec![step],
                        },
                    );
                }
                pending_tokens.clear();
                continue;
            }
        }

        if !pending_tokens.is_empty() && !needs_continuation(&pending_tokens) {
            let combined = core::mem::take(&mut pending_tokens);
            match classify_stmt_with(&combined, true) {
                Stmt::Assign { name, expr } if !is_reserved_name(&name) && !expr.is_empty() => {
                    if let Some(val) = Parser::new(expr, 0, state, &empty_locals, true).parse_top()
                    {
                        state.formulas.remove(&name);
                        state.vars.insert(name, val);
                    } else if expr_can_be_lazy_formula(expr) {
                        state.vars.remove(&name);
                        state.formulas.insert(name, expr.to_vec());
                    }
                }
                Stmt::FnDef { name, params, body }
                    if !is_reserved_name(&name) && !body.is_empty() =>
                {
                    if let Some(step) = classify_fn_step(body, true, vocab) {
                        state.fns.insert(
                            name,
                            UserFn {
                                params,
                                steps: alloc::vec![step],
                            },
                        );
                    }
                }
                _ => {}
            }
        }
    }

    if let Some(mut pfn) = pending_fn
        && pfn.style == FnBlockStyle::Indented
    {
        if !pfn.pending_line.is_empty() {
            let step_toks = core::mem::take(&mut pfn.pending_line);
            if let Some(step) = classify_fn_step(&step_toks, true, vocab) {
                pfn.steps.push(step);
            }
        }
        if !pfn.steps.is_empty() {
            state.fns.insert(
                pfn.name,
                UserFn {
                    params: pfn.params,
                    steps: pfn.steps,
                },
            );
        }
    }
}

/// Evaluate an RGXY Calculator sheet with full multilingual context (`tab_langs`, `ui_lang`,
/// and automatic non-Latin script detection), persistent prelude (`calc.rgy`), clock, decimal
/// separator, and optional offline currency rates (`currencies.json`).
pub fn evaluate_sheet_with_rates(
    prelude: &str,
    input: &str,
    now_ms: i64,
    decimal: DecimalSep,
    tab_langs: &crate::lang_pref::LangOrder,
    ui_lang: crate::text::Lang,
    currencies: Option<&crate::cas_extras::CurrencyTable>,
) -> Option<CalcSheet> {
    let trimmed_start = input.trim_start();
    if trimmed_start.is_empty() {
        return None;
    }
    let explicit = trimmed_start.starts_with('=');
    let body = if explicit {
        trimmed_start.strip_prefix('=').unwrap_or(trimmed_start)
    } else {
        input
    };
    let raw_lines: Vec<&str> = body.split('\n').collect();

    let vocab = if prelude.is_empty() {
        crate::calc_vocab::VocabChain::for_context(body, tab_langs, ui_lang)
    } else {
        let mut combined = String::with_capacity(prelude.len() + body.len() + 1);
        combined.push_str(prelude);
        combined.push('\n');
        combined.push_str(body);
        crate::calc_vocab::VocabChain::for_context(&combined, tab_langs, ui_lang)
    };
    let mut state = SheetState::new(now_ms, decimal, &vocab);
    load_prelude_into_state(prelude, decimal, &mut state);
    let mut sheet_plot: Option<crate::cas_extras::CalcPlot> = None;

    if !explicit {
        if raw_lines.len() == 1 {
            let first_non_empty = split_comment(raw_lines[0]).0.trim();
            if first_non_empty.is_empty()
                || is_path_or_command_query(first_non_empty)
                || looks_like_bare_date(first_non_empty)
            {
                return None;
            }
            // Allow unambiguous single-line offline currency conversions when rates are loaded.
            let is_currency = currencies.is_some_and(|rates| {
                crate::cas_extras::try_eval_currency_line(first_non_empty, decimal, rates).is_some()
            });
            // Reject single-line queries that carry no math operator/construct.
            let first_tokens = if is_currency {
                Vec::new()
            } else {
                tokenize_with_vocab(first_non_empty, decimal, &vocab)?
            };
            if !is_currency && !has_calc_construct_with(&first_tokens, &vocab) {
                return None;
            }
            // Require single-line unprefixed input to evaluate cleanly so typing
            // something like `foo-bar` never hijacks filename search.
            let locals = BTreeMap::new();
            let valid = if is_currency {
                true
            } else {
                match classify_stmt_with(&first_tokens, false) {
                    Stmt::Assign { name, expr } => {
                        !is_reserved_name(&name)
                            && !expr.is_empty()
                            && Parser::new(expr, 0, &state, &locals, false)
                                .parse_top()
                                .is_some()
                    }
                    Stmt::CompoundAssign { .. } => false,
                    Stmt::FnDef { name, body, .. } => {
                        !is_reserved_name(&name)
                            && !body.is_empty()
                            && !fn_header_is_braced_open(body)
                    }
                    Stmt::Expr(expr) => {
                        let is_extra_call = expr.len() >= 2
                            && matches!(expr.get(1), Some(Tok::LParen))
                            && matches!(expr.last(), Some(Tok::RParen))
                            && matches!(
                                &expr[0],
                                Tok::Ident(n)
                                    if n.eq_ignore_ascii_case("plot")
                                        || n.eq_ignore_ascii_case("steps")
                                        || n.eq_ignore_ascii_case("dim")
                                        || n.eq_ignore_ascii_case("unit_check")
                                        || n.eq_ignore_ascii_case("units")
                                        || n.eq_ignore_ascii_case("constants")
                            );
                        is_extra_call
                            || Parser::new(expr, 0, &state, &locals, false)
                                .parse_top()
                                .is_some()
                    }
                    Stmt::Blank => false,
                }
            };
            if !valid {
                return None;
            }
        } else if raw_lines.iter().any(|l| {
            let code = split_comment(l).0.trim();
            !code.is_empty() && is_path_or_command_query(code)
        }) {
            return None;
        }
    }

    let natural_mode = explicit
        || (raw_lines.len() > 1 && first_line_unlocks_natural_mode(&raw_lines, decimal, &vocab));

    let empty_locals = BTreeMap::new();
    let mut lines = Vec::with_capacity(raw_lines.len());
    let mut diagnostics: Vec<Option<String>> = Vec::with_capacity(raw_lines.len());
    let mut results = Vec::with_capacity(raw_lines.len());
    let mut pending_tokens: Vec<Tok> = Vec::new();
    let mut pending_fn: Option<PendingFn> = None;
    let mut last_value = String::new();
    let mut last_val_opt: Option<Val> = None;
    let mut last_was_currency = false;
    let mut any_valid = false;
    let mut any_calc_construct = false;

    for raw in &raw_lines {
        let (code, _) = split_comment(raw);
        let code_trimmed = code.trim();
        let is_indented = code.starts_with(' ') || code.starts_with('\t');
        let spans = highlight_expr(
            raw,
            &state.vars,
            &state.formulas,
            &state.fns,
            decimal,
            &vocab,
        );
        let mut line_val: Option<Val> = None;
        let mut result_str = String::new();
        let mut line_diag: Option<String> = None;

        // Check whether an open multi-line function block consumes or closes on this line.
        let mut consumed_by_fn = false;
        if let Some(mut pfn) = pending_fn.take() {
            match pfn.style {
                FnBlockStyle::Braced => {
                    consumed_by_fn = true;
                    if code_trimmed.is_empty() {
                        pending_fn = Some(pfn);
                    } else if let Some(tokens) = tokenize_with_vocab(code_trimmed, decimal, &vocab)
                    {
                        let mut closed_at: Option<usize> = None;
                        for (ti, tok) in tokens.iter().enumerate() {
                            match tok {
                                Tok::LBrace => pfn.brace_depth += 1,
                                Tok::RBrace => {
                                    pfn.brace_depth = pfn.brace_depth.saturating_sub(1);
                                    if pfn.brace_depth == 0 {
                                        closed_at = Some(ti);
                                        break;
                                    }
                                }
                                _ => {}
                            }
                        }
                        if let Some(end_idx) = closed_at {
                            let before = &tokens[..end_idx];
                            pfn.pending_line.extend_from_slice(before);
                            if !pfn.pending_line.is_empty() {
                                let step_toks = core::mem::take(&mut pfn.pending_line);
                                if let Some(step) =
                                    classify_fn_step(&step_toks, natural_mode, &vocab)
                                {
                                    pfn.steps.push(step);
                                }
                            }
                            if !pfn.steps.is_empty() {
                                state.fns.insert(
                                    pfn.name,
                                    UserFn {
                                        params: pfn.params,
                                        steps: pfn.steps,
                                    },
                                );
                                any_valid = true;
                                any_calc_construct = true;
                            }
                        } else {
                            pfn.pending_line.extend(tokens);
                            if !needs_continuation(&pfn.pending_line) {
                                let step_toks = core::mem::take(&mut pfn.pending_line);
                                if let Some(step) =
                                    classify_fn_step(&step_toks, natural_mode, &vocab)
                                {
                                    pfn.steps.push(step);
                                }
                            }
                            pending_fn = Some(pfn);
                        }
                    } else {
                        pending_fn = Some(pfn);
                    }
                }
                FnBlockStyle::Indented => {
                    if code_trimmed.is_empty() {
                        if pfn.steps.is_empty() && pfn.pending_line.is_empty() {
                            pending_fn = Some(pfn);
                        } else {
                            if !pfn.pending_line.is_empty() {
                                let step_toks = core::mem::take(&mut pfn.pending_line);
                                if let Some(step) =
                                    classify_fn_step(&step_toks, natural_mode, &vocab)
                                {
                                    pfn.steps.push(step);
                                }
                            }
                            if !pfn.steps.is_empty() {
                                state.fns.insert(
                                    pfn.name,
                                    UserFn {
                                        params: pfn.params,
                                        steps: pfn.steps,
                                    },
                                );
                                any_valid = true;
                                any_calc_construct = true;
                            }
                        }
                        consumed_by_fn = true;
                    } else if is_indented {
                        consumed_by_fn = true;
                        if let Some(tokens) = tokenize_with_vocab(code_trimmed, decimal, &vocab) {
                            pfn.pending_line.extend(tokens);
                            if !needs_continuation(&pfn.pending_line) {
                                let step_toks = core::mem::take(&mut pfn.pending_line);
                                if let Some(step) =
                                    classify_fn_step(&step_toks, natural_mode, &vocab)
                                {
                                    pfn.steps.push(step);
                                }
                            }
                        }
                        pending_fn = Some(pfn);
                    } else {
                        // First non-indented non-empty line closes the indented function block
                        // and is then evaluated normally below.
                        if !pfn.pending_line.is_empty() {
                            let step_toks = core::mem::take(&mut pfn.pending_line);
                            if let Some(step) = classify_fn_step(&step_toks, natural_mode, &vocab) {
                                pfn.steps.push(step);
                            }
                        }
                        if !pfn.steps.is_empty() {
                            state.fns.insert(
                                pfn.name,
                                UserFn {
                                    params: pfn.params,
                                    steps: pfn.steps,
                                },
                            );
                            any_valid = true;
                            any_calc_construct = true;
                        }
                    }
                }
            }
        }

        if consumed_by_fn {
            state.line_vals.push(None);
            results.push(String::new());
            diagnostics.push(None);
            lines.push(CalcLine {
                expr: (*raw).to_string(),
                spans,
                result: String::new(),
            });
            continue;
        }

        if code_trimmed.is_empty() {
            // Blank line resets the current block aggregates (`total`, `avg`, `median`, ...)
            // and discards any unfinished multi-line expression continuation.
            state.block_sum = 0.0;
            state.block_count = 0;
            state.block_values.clear();
            pending_tokens.clear();
        } else if let Some(raw_tokens) = tokenize_with_vocab(code_trimmed, decimal, &vocab) {
            let tokens = if natural_mode {
                normalize_natural_tokens_with(&raw_tokens, &vocab)
            } else {
                raw_tokens
            };
            let mut used_implicit_ans = false;
            if pending_tokens.is_empty()
                && state.ans.is_some()
                && starts_with_implicit_ans_op(&tokens)
            {
                pending_tokens.push(Tok::Ident(String::from("ans")));
                used_implicit_ans = true;
            }
            pending_tokens.extend(tokens);

            // Handle multi-line function headers immediately before `needs_continuation`
            // so trailing `=` on `f(x) =` opens an indented function block cleanly.
            let handled_fn_header = if let Some((name, params, body)) =
                classify_fn_header(&pending_tokens)
                && !is_reserved_name(&name)
            {
                if body.is_empty() {
                    let badge = format_fn_badge(&params);
                    pending_fn = Some(PendingFn {
                        name,
                        params,
                        style: FnBlockStyle::Indented,
                        steps: Vec::new(),
                        pending_line: Vec::new(),
                        brace_depth: 0,
                    });
                    pending_tokens.clear();
                    result_str = badge;
                    any_valid = true;
                    any_calc_construct = true;
                    true
                } else if fn_header_is_braced_open(body) {
                    let badge = format_fn_badge(&params);
                    pending_fn = Some(PendingFn {
                        name,
                        params,
                        style: FnBlockStyle::Braced,
                        steps: Vec::new(),
                        pending_line: Vec::new(),
                        brace_depth: 1,
                    });
                    pending_tokens.clear();
                    result_str = badge;
                    any_valid = true;
                    any_calc_construct = true;
                    true
                } else if let Some(inner) = unwrap_single_line_braces(body) {
                    if let Some(step) = classify_fn_step(inner, natural_mode, &vocab) {
                        let badge = format_fn_badge(&params);
                        state.fns.insert(
                            name,
                            UserFn {
                                params,
                                steps: alloc::vec![step],
                            },
                        );
                        pending_tokens.clear();
                        result_str = badge;
                        any_valid = true;
                        any_calc_construct = true;
                    } else {
                        pending_tokens.clear();
                    }
                    true
                } else if !needs_continuation(&pending_tokens) {
                    let badge = format_fn_badge(&params);
                    if let Some(step) = classify_fn_step(body, natural_mode, &vocab) {
                        state.fns.insert(
                            name,
                            UserFn {
                                params,
                                steps: alloc::vec![step],
                            },
                        );
                        result_str = badge;
                        any_valid = true;
                        any_calc_construct = true;
                    }
                    pending_tokens.clear();
                    true
                } else {
                    false
                }
            } else {
                false
            };

            if !handled_fn_header
                && !pending_tokens.is_empty()
                && !needs_continuation(&pending_tokens)
            {
                let combined = core::mem::take(&mut pending_tokens);
                let line_has_construct = has_calc_construct_with(&combined, &vocab)
                    || used_implicit_ans
                    || is_sheet_aggregate_ident(&combined)
                    || natural_mode;
                match classify_stmt_with(&combined, natural_mode) {
                    Stmt::Blank => {}
                    Stmt::Assign { name, expr } => {
                        if !is_reserved_name(&name) && !expr.is_empty() {
                            if let Some(val) =
                                Parser::new(expr, 0, &state, &empty_locals, natural_mode)
                                    .parse_top()
                            {
                                result_str = val.format_with(decimal);
                                if let Some(n) = val.as_f64()
                                    && n.is_finite()
                                {
                                    state.block_sum += n;
                                    state.block_count += 1;
                                    state.block_values.push(n);
                                    state.grand_total += n;
                                }
                                state.formulas.remove(&name);
                                state.vars.insert(name, val.clone());
                                state.ans = Some(val.clone());
                                last_value = result_str.clone();
                                last_val_opt = Some(val.clone());
                                line_val = Some(val);
                                any_valid = true;
                                any_calc_construct |= line_has_construct;
                            } else if (explicit || raw_lines.len() > 1)
                                && expr_can_be_lazy_formula(expr)
                            {
                                state.vars.remove(&name);
                                state.formulas.insert(name, expr.to_vec());
                                result_str = String::from("ƒ");
                                any_valid = true;
                                any_calc_construct |= line_has_construct;
                            } else {
                                line_diag = diagnose_failed_tokens(expr, &state, natural_mode);
                            }
                        }
                    }
                    Stmt::CompoundAssign { name, op, expr } => {
                        if !is_reserved_name(&name) && !expr.is_empty() {
                            if let Some(prev) = state.vars.get(&name).cloned().or_else(|| {
                                let formula = state.formulas.get(&name)?;
                                Parser::new(formula, 0, &state, &empty_locals, natural_mode)
                                    .parse_top()
                            }) && let Some(rhs) =
                                Parser::new(expr, 0, &state, &empty_locals, natural_mode)
                                    .parse_top()
                                && let Some(val) = apply_compound_op(prev, op, rhs)
                            {
                                result_str = val.format_with(decimal);
                                if let Some(n) = val.as_f64()
                                    && n.is_finite()
                                {
                                    state.block_sum += n;
                                    state.block_count += 1;
                                    state.block_values.push(n);
                                    state.grand_total += n;
                                }
                                state.formulas.remove(&name);
                                state.vars.insert(name, val.clone());
                                state.ans = Some(val.clone());
                                last_value = result_str.clone();
                                last_val_opt = Some(val.clone());
                                line_val = Some(val);
                                any_valid = true;
                                any_calc_construct |= line_has_construct;
                            } else {
                                line_diag = diagnose_failed_tokens(&combined, &state, natural_mode);
                            }
                        }
                    }
                    Stmt::FnDef { name, params, body } => {
                        if !body.is_empty() && !is_reserved_name(&name) {
                            let badge = format_fn_badge(&params);
                            if let Some(step) = classify_fn_step(body, natural_mode, &vocab) {
                                state.fns.insert(
                                    name,
                                    UserFn {
                                        params,
                                        steps: alloc::vec![step],
                                    },
                                );
                                result_str = badge;
                                any_valid = true;
                                any_calc_construct |= line_has_construct;
                            } else {
                                line_diag = diagnose_failed_tokens(body, &state, natural_mode);
                            }
                        }
                    }
                    Stmt::Expr(expr) => {
                        if let Some(rates) = currencies
                            && let Some((cur_str, cur_num)) =
                                crate::cas_extras::try_eval_currency_line(
                                    code_trimmed,
                                    decimal,
                                    rates,
                                )
                        {
                            result_str = cur_str;
                            let val = Val::num(cur_num);
                            state.ans = Some(val.clone());
                            last_value = result_str.clone();
                            last_val_opt = Some(val.clone());
                            last_was_currency = true;
                            line_val = Some(val);
                            any_valid = true;
                            any_calc_construct = true;
                        } else if expr.len() >= 3
                            && matches!(&expr[0], Tok::Ident(n) if n.eq_ignore_ascii_case("constants"))
                            && matches!(expr.get(1), Some(Tok::LParen))
                            && matches!(expr.last(), Some(Tok::RParen))
                        {
                            result_str = crate::cas_extras::constants_summary();
                            last_value = result_str.clone();
                            any_valid = true;
                            any_calc_construct = true;
                        } else if let Some(dim_res) =
                            crate::cas_extras::try_eval_dim_call(expr, decimal)
                        {
                            match dim_res {
                                Ok(s) => {
                                    result_str = s;
                                    last_value = result_str.clone();
                                    any_valid = true;
                                    any_calc_construct = true;
                                }
                                Err(err) => {
                                    line_diag = Some(String::from(err));
                                }
                            }
                        } else {
                            let (vars, ans, lvals) = state.build_cas_snapshots(&empty_locals);
                            let env = crate::cas::CasEnv {
                                vars: &vars,
                                fns: &state.fns,
                                ans: ans.as_ref(),
                                line_vals: &lvals,
                                decimal,
                                vocab: state.vocab,
                            };
                            let handled_extra = if let Some((plot, badge)) =
                                crate::cas_extras::try_eval_plot_call(expr, &env, decimal)
                            {
                                sheet_plot = Some(plot);
                                result_str = badge;
                                last_value = result_str.clone();
                                any_valid = true;
                                any_calc_construct = true;
                                true
                            } else if let Some(steps_str) =
                                crate::cas_extras::try_eval_steps_call(expr, &env, decimal)
                            {
                                result_str = steps_str;
                                last_value = result_str.clone();
                                any_valid = true;
                                any_calc_construct = true;
                                true
                            } else {
                                false
                            };
                            if !handled_extra {
                                if let Some(val) =
                                    Parser::new(expr, 0, &state, &empty_locals, natural_mode)
                                        .parse_top()
                                {
                                    result_str = val.format_with(decimal);
                                    if let Some(n) = val.as_f64()
                                        && n.is_finite()
                                    {
                                        state.block_sum += n;
                                        state.block_count += 1;
                                        state.block_values.push(n);
                                        state.grand_total += n;
                                    }
                                    state.ans = Some(val.clone());
                                    last_value = result_str.clone();
                                    last_val_opt = Some(val.clone());
                                    last_was_currency = false;
                                    line_val = Some(val);
                                    any_valid = true;
                                    any_calc_construct |= line_has_construct;
                                } else {
                                    line_diag = diagnose_failed_tokens(expr, &state, natural_mode);
                                }
                            }
                        }
                    }
                }
            }
        } else if let Some(rates) = currencies
            && let Some((cur_str, cur_num)) =
                crate::cas_extras::try_eval_currency_line(code_trimmed, decimal, rates)
        {
            result_str = cur_str;
            let val = Val::num(cur_num);
            state.ans = Some(val.clone());
            last_value = result_str.clone();
            last_val_opt = Some(val.clone());
            last_was_currency = true;
            line_val = Some(val);
            any_valid = true;
            any_calc_construct = true;
        }

        state.line_vals.push(line_val);
        results.push(result_str.clone());
        diagnostics.push(line_diag);
        lines.push(CalcLine {
            expr: (*raw).to_string(),
            spans,
            result: result_str,
        });
    }

    // If an unclosed paren/brace or trailing operator remained on the final line, attach a hint.
    if !pending_tokens.is_empty()
        && let Some(last_diag) = diagnostics.last_mut()
        && last_diag.is_none()
    {
        *last_diag = diagnose_failed_tokens(&pending_tokens, &state, natural_mode);
    }

    // Finalize an indented function block at EOF, or report unclosed `{` for braced blocks.
    if let Some(mut pfn) = pending_fn {
        match pfn.style {
            FnBlockStyle::Indented => {
                if !pfn.pending_line.is_empty() {
                    let step_toks = core::mem::take(&mut pfn.pending_line);
                    if let Some(step) = classify_fn_step(&step_toks, natural_mode, &vocab) {
                        pfn.steps.push(step);
                    }
                }
                if !pfn.steps.is_empty() {
                    state.fns.insert(
                        pfn.name,
                        UserFn {
                            params: pfn.params,
                            steps: pfn.steps,
                        },
                    );
                    any_valid = true;
                    any_calc_construct = true;
                }
            }
            FnBlockStyle::Braced => {
                if let Some(last_diag) = diagnostics.last_mut()
                    && last_diag.is_none()
                {
                    *last_diag = Some(String::from("unclosed {"));
                }
            }
        }
    }

    if !explicit && (!any_valid || !any_calc_construct) {
        return None;
    }

    let mut summary_parts = Vec::new();
    if state.block_count > 1 {
        summary_parts.push(format!(
            "sum {}",
            format_number_grouped(state.block_sum, decimal)
        ));
        summary_parts.push(format!(
            "avg {}",
            format_number_grouped(state.block_sum / (state.block_count as f64), decimal)
        ));
    }
    if let Some(Val::Num {
        v,
        unit,
        is_percent: false,
        base_fmt: BaseFmt::Dec,
    }) = last_val_opt
    {
        if math::abs(v) >= 10_000.0 {
            let grouped = format_number_grouped(v, decimal);
            if let Some(u) = unit {
                summary_parts.push(format!("{grouped} {}", u.label()));
            } else {
                summary_parts.push(grouped);
            }
        }
        if let Some(u) = unit {
            let d = unit_detail(v, u);
            if !d.is_empty() {
                summary_parts.push(d);
            }
        } else if !last_was_currency {
            let d = int_base_detail(v);
            if !d.is_empty() {
                summary_parts.push(d);
            }
        }
    } else if let Some(Val::Num {
        v,
        unit: None,
        base_fmt: BaseFmt::Hex | BaseFmt::Bin | BaseFmt::Oct,
        ..
    }) = last_val_opt
        && let Some(n) = round_exact_i64(v)
    {
        summary_parts.push(format!("dec {n}"));
    } else if let Some(Val::Sym(ref expr)) = last_val_opt {
        match expr {
            crate::cas::Expr::Mat(rows) => {
                let r = rows.len();
                let c = rows.first().map_or(0, Vec::len);
                summary_parts.push(format!("{r}×{c} matrix"));
            }
            crate::cas::Expr::Vec(items) => {
                summary_parts.push(format!("{}-vec", items.len()));
            }
            crate::cas::Expr::Rat(r) if !r.is_int() => {
                summary_parts.push(format!("≈ {}", format_number_with(r.as_f64(), decimal)));
            }
            other if !matches!(other, crate::cas::Expr::Rat(_) | crate::cas::Expr::Float(_)) => {
                if let Some(z) = other.eval_const_complex() {
                    if z.is_real() {
                        summary_parts.push(format!("≈ {}", format_number_with(z.re, decimal)));
                    } else {
                        summary_parts
                            .push(format!("|z| = {}", format_number_with(z.abs(), decimal)));
                    }
                }
            }
            _ => {}
        }
    }

    Some(CalcSheet {
        lines,
        diagnostics,
        results_text: results.join("\n"),
        last_value,
        summary: summary_parts.join(" · "),
        plot: sheet_plot,
    })
}

/// Evaluate an RGXY Calculator sheet with full multilingual context (`tab_langs`, `ui_lang`,
/// and automatic non-Latin script detection), persistent prelude (`calc.rgy`), clock, and
/// decimal separator.
pub fn evaluate_sheet_with_context(
    prelude: &str,
    input: &str,
    now_ms: i64,
    decimal: DecimalSep,
    tab_langs: &crate::lang_pref::LangOrder,
    ui_lang: crate::text::Lang,
) -> Option<CalcSheet> {
    evaluate_sheet_with_rates(prelude, input, now_ms, decimal, tab_langs, ui_lang, None)
}

/// Evaluate an RGXY Calculator sheet with a persistent prelude library (e.g. `calc.rgy`),
/// explicit Unix epoch ms clock for `now()`, and explicit [`DecimalSep`].
pub fn evaluate_sheet_with_prelude(
    prelude: &str,
    input: &str,
    now_ms: i64,
    decimal: DecimalSep,
) -> Option<CalcSheet> {
    evaluate_sheet_with_context(
        prelude,
        input,
        now_ms,
        decimal,
        &crate::lang_pref::LangOrder::default(),
        crate::text::Lang::English,
    )
}

/// Evaluate an RGXY Calculator sheet (single-line or multi-line) with explicit Unix epoch ms
/// clock for `now()` and explicit [`DecimalSep`].
///
/// Returns `None` when the input does not qualify as a calculation (paths, filters,
/// bare dates, plain filenames, or incomplete non-`=` single-line queries).
pub fn evaluate_sheet_with(input: &str, now_ms: i64, decimal: DecimalSep) -> Option<CalcSheet> {
    evaluate_sheet_with_prelude("", input, now_ms, decimal)
}

/// Evaluate an RGXY Calculator sheet with an explicit Unix epoch ms clock (period decimal).
pub fn evaluate_sheet_at(input: &str, now_ms: i64) -> Option<CalcSheet> {
    evaluate_sheet_with(input, now_ms, DecimalSep::Dot)
}

/// Evaluate an RGXY Calculator sheet without a live wall clock (uses Unix epoch 0 for `now()`).
pub fn evaluate_sheet(input: &str) -> Option<CalcSheet> {
    evaluate_sheet_at(input, 0)
}

/// Evaluate an inline expression returning a single [`CalcResult`].
///
/// Returns `None` for non-calc queries, incomplete trailing operators, NaN/Inf,
/// or division by zero so partial typing never flashes bogus errors.
pub fn evaluate(input: &str) -> Option<CalcResult> {
    let sheet = evaluate_sheet(input)?;
    if sheet.last_value.is_empty() {
        return None;
    }
    let display = sheet
        .lines
        .iter()
        .rev()
        .find(|l| !l.result.is_empty())
        .map(|l| format!("= {}", l.expr.trim()))
        .unwrap_or_else(|| input.trim().to_string());
    Some(CalcResult {
        display,
        copy_value: sheet.last_value,
        detail: sheet.summary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_calc_and_incomplete_queries_return_none() {
        assert!(evaluate("invoice").is_none());
        assert!(evaluate("=").is_none());
        assert!(evaluate("=   ").is_none());
        assert!(evaluate("= 1 +").is_none());
        assert!(evaluate("= 10 / 0").is_none());
        // Strict auto-detect guardrails: never hijack filenames, dates, units, or filters.
        assert!(evaluate_sheet("2026").is_none());
        assert!(evaluate_sheet("3.14").is_none());
        assert!(evaluate_sheet("2026-12-18").is_none());
        assert!(evaluate_sheet("18/12/2026").is_none());
        assert!(evaluate_sheet("main.rs").is_none());
        assert!(evaluate_sheet("512mb").is_none());
        assert!(evaluate_sheet("pi").is_none());
        assert!(evaluate_sheet("ans").is_none());
        assert!(evaluate_sheet("ext:rs 1+1").is_none());
        assert!(evaluate_sheet("/home/user/1+1").is_none());
        assert!(evaluate_sheet("C:/a/1+1.txt").is_none());
        assert!(evaluate_sheet("foo-bar").is_none());
    }

    #[test]
    fn evaluates_arithmetic_and_precedence() {
        let r = evaluate("= 1450 * 0.15 + (10 - 2) * 3").expect("evaluates");
        assert_eq!(r.copy_value, "241.5");
        let p = evaluate("= 2^10 - 24").expect("power");
        assert_eq!(p.copy_value, "1000");
        let u = evaluate("= -5 + 12").expect("unary");
        assert_eq!(u.copy_value, "7");
        // Auto-detect without `=` prefix:
        assert_eq!(evaluate_sheet("1 + 1").unwrap().last_value, "2");
        assert_eq!(evaluate_sheet("5(2)").unwrap().last_value, "10");
        assert_eq!(evaluate_sheet("5!").unwrap().last_value, "120");
    }

    #[test]
    fn evaluates_radices_and_conversions() {
        let h = evaluate("= 0xff").expect("hex");
        assert_eq!(h.copy_value, "255");
        assert!(h.detail.contains("0xff"), "{}", h.detail);

        let to_hex = evaluate("= 255 to hex").expect("to hex");
        assert_eq!(to_hex.copy_value, "0xff");

        let to_bin = evaluate("= 10 to bin").expect("to bin");
        assert_eq!(to_bin.copy_value, "0b1010");

        // Backtick base notation:
        assert_eq!(evaluate_sheet("x`ff").unwrap().last_value, "255");
        assert_eq!(evaluate_sheet("2`1010").unwrap().last_value, "10");

        let data = evaluate("= 512 MiB to GiB").expect("data");
        assert_eq!(data.copy_value, "0.5 GiB");

        let sum_data = evaluate("= 1 GiB + 512 MiB to MiB").expect("sum data");
        assert_eq!(sum_data.copy_value, "1536 MiB");

        let temp = evaluate("= 100 C to F").expect("temp");
        assert_eq!(temp.copy_value, "212 °F");

        let dist = evaluate("= 5 km to m").expect("dist");
        assert_eq!(dist.copy_value, "5000 m");

        let as_mm = evaluate_sheet("5 cm as mm").expect("as mm");
        assert_eq!(as_mm.last_value, "50 mm");

        let in_days = evaluate_sheet("48 h in days").expect("in days");
        assert_eq!(in_days.last_value, "2 d");

        // Mismatched dimensions fail cleanly.
        assert!(evaluate("= 5 km to GiB").is_none());

        // Currencies are intentionally deferred.
        assert!(evaluate_sheet("10 usd in eur").is_none());

        // Multi-byte UTF-8 after spaces must never panic.
        assert!(evaluate("= 1 abá").is_none());
        assert!(evaluate("= 1 🔥").is_none());

        // Deep nesting must return None cleanly instead of overflowing the stack.
        let deep = format!("={}1{}", "(".repeat(250), ")".repeat(250));
        assert!(evaluate(&deep).is_none());

        // Precision drift near exact integers rounds cleanly and 2^63 does not wrap to i64::MAX.
        let drift = evaluate("= 1000 * 0.29 to hex").expect("float drift rounds cleanly");
        assert_eq!(drift.copy_value, "0x122");
        assert!(evaluate("= 2^63 to hex").is_none());
    }

    #[test]
    fn evaluates_multiline_ans_vars_funcs_percent_and_dates() {
        let sheet = evaluate_sheet("1 + 1\nans * 3 // triple\nans + 10%").expect("sheet");
        assert_eq!(sheet.results_text, "2\n6\n6.6");
        assert_eq!(sheet.last_value, "6.6");
        assert!(sheet.summary.contains("sum 14.6"), "{}", sheet.summary);
        assert!(sheet.summary.contains("avg"), "{}", sheet.summary);

        let vars = evaluate_sheet("x = 10\nf(a, b) = a^2 + b\nf(x, 5)").expect("vars & fn");
        assert_eq!(vars.results_text, "10\nƒ(a, b)\n105");
        assert_eq!(vars.last_value, "105");

        let pct = evaluate_sheet("20% of 500").expect("percent of");
        assert_eq!(pct.last_value, "100");
        assert_eq!(evaluate_sheet("100 + 15%").unwrap().last_value, "115");
        assert_eq!(evaluate_sheet("200 - 10%").unwrap().last_value, "180");

        let trig = evaluate_sheet("dsin(30)").expect("dsin");
        assert_eq!(trig.last_value, "0.5");
        assert_eq!(evaluate_sheet("sqrt(16)").unwrap().last_value, "4");
        assert_eq!(evaluate_sheet("log2(1024)").unwrap().last_value, "10");

        let dt = evaluate_sheet(r#"@"2026-12-25" - @"2026-12-18" in days"#).expect("date diff");
        assert_eq!(dt.last_value, "7 d");
        let dt_add = evaluate_sheet(r#"@"2026-12-18" + 7 days"#).expect("date add");
        assert_eq!(dt_add.last_value, "2026-12-25");

        // Multi-line sheets auto-detect when any later line uses a sheet aggregate.
        let sheet_agg = evaluate_sheet("10\n20\n\nline1 + 5\nsum").expect("multi-line aggregate");
        assert_eq!(sheet_agg.results_text, "10\n20\n\n15\n15");
        assert_eq!(sheet_agg.last_value, "15");
    }

    #[test]
    fn evaluates_multiline_continuation_implicit_ans_and_non_calc_guardrails() {
        // Trailing binary operator continues onto the next line.
        let cont = evaluate_sheet("1+2+\n2+2").expect("trailing + continues");
        assert_eq!(cont.results_text, "\n7");
        assert_eq!(cont.last_value, "7");

        // Editing line 1 starting with a bare number keeps the sheet alive.
        let bare_first = evaluate_sheet("1\n2+2").expect("bare line 1 + calc line 2");
        assert_eq!(bare_first.results_text, "1\n4");
        assert_eq!(bare_first.last_value, "4");

        // Leading blank line with calc on line 2 still auto-detects.
        let blank_first = evaluate_sheet("\n2+2").expect("blank line 1 + calc line 2");
        assert_eq!(blank_first.results_text, "\n4");
        assert_eq!(blank_first.last_value, "4");

        // Unclosed paren continues across lines.
        let parens = evaluate_sheet("(10 + 20\n+ 30) * 2").expect("open paren continues");
        assert_eq!(parens.results_text, "\n120");

        // Assignment with trailing operator continues across lines.
        let assign_cont = evaluate_sheet("x = 1 + 2 +\n3\nx * 2").expect("assign continuation");
        assert_eq!(assign_cont.results_text, "\n6\n12");

        // Leading operator on a new line implicitly applies to `ans`.
        let imp_mul = evaluate_sheet("10\n* 3").expect("implicit ans mul");
        assert_eq!(imp_mul.results_text, "10\n30");
        let imp_conv = evaluate_sheet("5 km\nto m").expect("implicit ans conversion");
        assert_eq!(imp_conv.results_text, "5 km\n5000 m");

        // Bare numbers followed by an aggregate auto-detect cleanly.
        let bare_sum = evaluate_sheet("10\n20\nsum").expect("bare numbers + sum");
        assert_eq!(bare_sum.results_text, "10\n20\n30");

        // Strict non-calc multi-line guardrails remain intact.
        assert!(evaluate_sheet("10\n20").is_none());
        assert!(evaluate_sheet("foo\nbar").is_none());
        assert!(evaluate_sheet("fn main()\nlet x = 1").is_none());
    }

    #[test]
    fn evaluates_block_sum_after_explicit_first_line() {
        let blocks = evaluate_sheet("=10\n20\n\nline1 + 5\nsum").expect("blocks");
        assert_eq!(blocks.results_text, "10\n20\n\n15\n15");
    }

    #[test]
    fn evaluates_expanded_operators_and_compound_assignments() {
        // Unicode operators & symbols.
        assert_eq!(evaluate_sheet("6 × 7").unwrap().last_value, "42");
        assert_eq!(evaluate_sheet("20 ÷ 4").unwrap().last_value, "5");
        assert_eq!(evaluate_sheet("10 − 3").unwrap().last_value, "7");
        assert_eq!(evaluate_sheet("√81").unwrap().last_value, "9");
        assert_eq!(evaluate_sheet("5²").unwrap().last_value, "25");
        assert_eq!(evaluate_sheet("3³").unwrap().last_value, "27");
        assert_eq!(evaluate_sheet("5 ≤ 5").unwrap().last_value, "1");
        assert_eq!(evaluate_sheet("5 ≥ 6").unwrap().last_value, "0");
        assert_eq!(evaluate_sheet("5 ≠ 6").unwrap().last_value, "1");
        assert_eq!(evaluate_sheet("sin(90°)").unwrap().last_value, "1");
        assert_eq!(evaluate_sheet("100°C to F").unwrap().last_value, "212 °F");
        assert_eq!(evaluate_sheet("100°C == 212°F").unwrap().last_value, "1");
        assert_eq!(evaluate_sheet("2π / τ").unwrap().last_value, "1");

        // Natural-language word operators.
        assert_eq!(evaluate_sheet("10 plus 5").unwrap().last_value, "15");
        assert_eq!(evaluate_sheet("10 minus 3").unwrap().last_value, "7");
        assert_eq!(evaluate_sheet("6 times 7").unwrap().last_value, "42");
        assert_eq!(evaluate_sheet("20 over 4").unwrap().last_value, "5");
        assert_eq!(evaluate_sheet("17 div 5").unwrap().last_value, "3");
        assert_eq!(evaluate_sheet("17 rem 5").unwrap().last_value, "2");
        assert_eq!(evaluate_sheet("1 and 0").unwrap().last_value, "0");
        assert_eq!(evaluate_sheet("1 or 0").unwrap().last_value, "1");
        assert_eq!(evaluate_sheet("not 0").unwrap().last_value, "1");
        assert_eq!(evaluate_sheet("1 nand 1").unwrap().last_value, "0");
        assert_eq!(evaluate_sheet("0 nor 0").unwrap().last_value, "1");
        assert_eq!(evaluate_sheet("1 shl 4").unwrap().last_value, "16");
        assert_eq!(evaluate_sheet("16 shr 2").unwrap().last_value, "4");
        assert_eq!(evaluate_sheet("-1 >>> 60").unwrap().last_value, "15");
        assert_eq!(evaluate_sheet("-1 ushr 60").unwrap().last_value, "15");

        // Prefix logical NOT, double factorial, ternary, percentage off/onto & bugfix.
        assert_eq!(evaluate_sheet("!0").unwrap().last_value, "1");
        assert_eq!(evaluate_sheet("!5").unwrap().last_value, "0");
        assert_eq!(evaluate_sheet("7!!").unwrap().last_value, "105");
        assert_eq!(evaluate_sheet("6!!").unwrap().last_value, "48");
        assert_eq!(evaluate_sheet("10 > 5 ? 42 : 99").unwrap().last_value, "42");
        assert_eq!(evaluate_sheet("2 > 5 ? 42 : 99").unwrap().last_value, "99");
        assert_eq!(evaluate_sheet("20% off 100").unwrap().last_value, "80");
        assert_eq!(evaluate_sheet("15% onto 200").unwrap().last_value, "230");
        assert_eq!(evaluate_sheet("10% + 5").unwrap().last_value, "5.1");
        assert_eq!(evaluate_sheet("100 + 15% + 20").unwrap().last_value, "135");

        // Compound assignments.
        let ca = evaluate_sheet("x = 10\nx += 5\nx -= 3\nx *= 2\nx /= 4\nx ^= 2").unwrap();
        assert_eq!(ca.results_text, "10\n15\n12\n24\n6\n36");
        assert_eq!(ca.last_value, "36");
    }

    #[test]
    fn evaluates_expanded_math_stats_programmer_finance_and_dates() {
        // Hyperbolic, reciprocal trig, special & rounding/interpolation.
        assert_eq!(evaluate_sheet("sinh(0)").unwrap().last_value, "0");
        assert_eq!(evaluate_sheet("cosh(0)").unwrap().last_value, "1");
        assert_eq!(evaluate_sheet("tanh(0)").unwrap().last_value, "0");
        assert_eq!(
            evaluate_sheet("asinh(sinh(1.5))").unwrap().last_value,
            "1.5"
        );
        assert_eq!(
            evaluate_sheet("acosh(cosh(1.5))").unwrap().last_value,
            "1.5"
        );
        assert_eq!(
            evaluate_sheet("atanh(tanh(0.5))").unwrap().last_value,
            "0.5"
        );
        assert_eq!(evaluate_sheet("dsec(60)").unwrap().last_value, "2");
        assert_eq!(evaluate_sheet("dcsc(30)").unwrap().last_value, "2");
        assert_eq!(evaluate_sheet("dcot(45)").unwrap().last_value, "1");
        assert_eq!(evaluate_sheet("exp2(10)").unwrap().last_value, "1024");
        assert_eq!(evaluate_sheet("hypot(3, 4)").unwrap().last_value, "5");
        assert_eq!(evaluate_sheet("sinc(0)").unwrap().last_value, "1");
        assert_eq!(evaluate_sheet("sigmoid(0)").unwrap().last_value, "0.5");
        assert_eq!(evaluate_sheet("logit(0.5)").unwrap().last_value, "0");
        assert_eq!(
            evaluate_sheet("round(3.14159, 2)").unwrap().last_value,
            "3.14"
        );
        assert_eq!(evaluate_sheet("frac(3.25)").unwrap().last_value, "0.25");
        assert_eq!(evaluate_sheet("clamp(15, 0, 10)").unwrap().last_value, "10");
        assert_eq!(
            evaluate_sheet("lerp(10, 20, 0.25)").unwrap().last_value,
            "12.5"
        );
        assert_eq!(
            evaluate_sheet("invlerp(10, 20, 15)").unwrap().last_value,
            "0.5"
        );
        assert_eq!(
            evaluate_sheet("remap(5, 0, 10, 100, 200)")
                .unwrap()
                .last_value,
            "150"
        );
        assert_eq!(
            evaluate_sheet("wrap(370, 0, 360)").unwrap().last_value,
            "10"
        );

        let erf0 = evaluate_sheet("erf(0)")
            .unwrap()
            .last_value
            .parse::<f64>()
            .unwrap();
        assert!(erf0.abs() < 1e-6);
        let erfc0 = evaluate_sheet("erfc(0)")
            .unwrap()
            .last_value
            .parse::<f64>()
            .unwrap();
        assert!((erfc0 - 1.0).abs() < 1e-6);
        let lg5 = evaluate_sheet("lgamma(5)")
            .unwrap()
            .last_value
            .parse::<f64>()
            .unwrap();
        assert!((lg5 - math::ln(24.0)).abs() < 1e-6);

        // Scientific formatting for very small/large constants.
        assert!(
            evaluate_sheet("planck * 1")
                .unwrap()
                .last_value
                .contains('e')
        );
        assert!(
            evaluate_sheet("avogadro * 1")
                .unwrap()
                .last_value
                .contains('e')
        );

        // Number theory & combinatorics.
        assert_eq!(evaluate_sheet("gcd(48, 18, 12)").unwrap().last_value, "6");
        assert_eq!(evaluate_sheet("lcm(4, 6, 10)").unwrap().last_value, "60");
        assert_eq!(evaluate_sheet("ncr(10, 3)").unwrap().last_value, "120");
        assert_eq!(evaluate_sheet("npr(5, 3)").unwrap().last_value, "60");
        assert_eq!(evaluate_sheet("fib(10)").unwrap().last_value, "55");
        assert_eq!(evaluate_sheet("isprime(97)").unwrap().last_value, "1");
        assert_eq!(evaluate_sheet("isprime(99)").unwrap().last_value, "0");
        assert_eq!(evaluate_sheet("nextprime(100)").unwrap().last_value, "101");
        assert_eq!(evaluate_sheet("dfact(7)").unwrap().last_value, "105");

        // Bitwise & programmer.
        assert_eq!(
            evaluate_sheet("popcount(0b101101)").unwrap().last_value,
            "4"
        );
        assert_eq!(evaluate_sheet("clz32(1)").unwrap().last_value, "31");
        assert_eq!(evaluate_sheet("ctz(8)").unwrap().last_value, "3");
        assert_eq!(evaluate_sheet("bitlen(255)").unwrap().last_value, "8");
        assert_eq!(
            evaluate_sheet("bswap16(0x1234) to hex").unwrap().last_value,
            "0x3412"
        );
        assert_eq!(evaluate_sheet("rol32(1, 4)").unwrap().last_value, "16");
        assert_eq!(evaluate_sheet("ror32(16, 4)").unwrap().last_value, "1");
        assert_eq!(evaluate_sheet("mask(8)").unwrap().last_value, "255");
        assert_eq!(evaluate_sheet("setbit(0, 3)").unwrap().last_value, "8");
        assert_eq!(evaluate_sheet("clearbit(15, 1)").unwrap().last_value, "13");
        assert_eq!(evaluate_sheet("togglebit(8, 3)").unwrap().last_value, "0");
        assert_eq!(evaluate_sheet("getbit(10, 1)").unwrap().last_value, "1");
        assert_eq!(evaluate_sheet("align(13, 8)").unwrap().last_value, "16");
        assert_eq!(evaluate_sheet("ispow2(64)").unwrap().last_value, "1");
        assert_eq!(evaluate_sheet("nextpow2(50)").unwrap().last_value, "64");
        assert_eq!(
            evaluate_sheet("rgb(255, 16, 0)").unwrap().last_value,
            "0xff1000"
        );
        assert_eq!(
            evaluate_sheet("roman(2026)").unwrap().last_value,
            "\"MMXXVI\""
        );
        assert_eq!(
            evaluate_sheet("2026 to roman").unwrap().last_value,
            "\"MMXXVI\""
        );
        assert_eq!(
            evaluate_sheet("base(255, 16)").unwrap().last_value,
            "\"ff\""
        );
        assert_eq!(
            evaluate_sheet(r#"frombase("ff", 16)"#).unwrap().last_value,
            "255"
        );

        // Statistics & sheet block aggregates.
        assert_eq!(
            evaluate_sheet("median(10, 2, 8, 4)").unwrap().last_value,
            "6"
        );
        assert_eq!(evaluate_sheet("prod(2, 3, 4)").unwrap().last_value, "24");
        assert_eq!(evaluate_sheet("geomean(4, 16)").unwrap().last_value, "8");
        assert_eq!(evaluate_sheet("harmmean(4, 12)").unwrap().last_value, "6");
        assert_eq!(
            evaluate_sheet("rms(3, 4)").unwrap().last_value,
            "3.53553391"
        );
        assert_eq!(
            evaluate_sheet("var(2, 4, 4, 4, 5, 5, 7, 9)")
                .unwrap()
                .last_value,
            "4"
        );
        assert_eq!(
            evaluate_sheet("stdev(2, 4, 4, 4, 5, 5, 7, 9)")
                .unwrap()
                .last_value,
            "2"
        );
        assert_eq!(evaluate_sheet("range(3, 9, 1)").unwrap().last_value, "8");
        assert_eq!(
            evaluate_sheet("percentile(50, 10, 20, 30, 40)")
                .unwrap()
                .last_value,
            "25"
        );
        assert_eq!(evaluate_sheet("pct(25, 200)").unwrap().last_value, "12.5%");
        assert_eq!(
            evaluate_sheet("pctchg(100, 125)").unwrap().last_value,
            "25%"
        );
        let nc = evaluate_sheet("normcdf(0)")
            .unwrap()
            .last_value
            .parse::<f64>()
            .unwrap();
        assert!((nc - 0.5).abs() < 1e-6);

        assert_eq!(
            evaluate_sheet("=10\n20\n30\nmedian").unwrap().last_value,
            "20"
        );
        assert_eq!(evaluate_sheet("=10\n20\n30\nmin").unwrap().last_value, "10");
        assert_eq!(evaluate_sheet("=10\n20\n30\nmax").unwrap().last_value, "30");
        assert_eq!(
            evaluate_sheet("=10\n20\n30\nprod").unwrap().last_value,
            "6000"
        );
        assert_eq!(
            evaluate_sheet("=2\n4\n4\n4\n5\n5\n7\n9\nstdev")
                .unwrap()
                .last_value,
            "2"
        );

        // Finance.
        assert_eq!(
            evaluate_sheet("fv(1000, 0.1, 2)").unwrap().last_value,
            "1210"
        );
        assert_eq!(
            evaluate_sheet("pv(1210, 0.1, 2)").unwrap().last_value,
            "1000"
        );
        assert_eq!(
            evaluate_sheet("discount(100, 0.2)").unwrap().last_value,
            "80"
        );
        assert_eq!(
            evaluate_sheet("markup(100, 0.25)").unwrap().last_value,
            "125"
        );
        assert_eq!(evaluate_sheet("margin(75, 100)").unwrap().last_value, "25%");
        assert_eq!(
            evaluate_sheet("tip(100, 0.15, 2)").unwrap().last_value,
            "57.5"
        );
        assert_eq!(evaluate_sheet("rule72(0.08)").unwrap().last_value, "9");
        assert_eq!(
            evaluate_sheet("cagr(100, 121, 2)").unwrap().last_value,
            "10%"
        );
        let pmt = evaluate_sheet("pmt(1000, 0.1, 2)")
            .unwrap()
            .last_value
            .parse::<f64>()
            .unwrap();
        assert!((pmt - 576.19047619).abs() < 1e-4);

        // Dates & calendar (with month-end clamping).
        let now_ms = 1_797_638_400_000; // 2026-12-19 00:00:00 UTC
        assert_eq!(
            evaluate_sheet_at("today()", now_ms).unwrap().last_value,
            "2026-12-19"
        );
        assert_eq!(
            evaluate_sheet("date(2026, 12, 25)").unwrap().last_value,
            "2026-12-25"
        );
        assert_eq!(
            evaluate_sheet(r#"year(@"2026-12-25")"#).unwrap().last_value,
            "2026"
        );
        assert_eq!(
            evaluate_sheet(r#"month(@"2026-12-25")"#)
                .unwrap()
                .last_value,
            "12"
        );
        assert_eq!(
            evaluate_sheet(r#"day(@"2026-12-25")"#).unwrap().last_value,
            "25"
        );
        assert_eq!(
            evaluate_sheet(r#"weekday(@"2026-12-19")"#)
                .unwrap()
                .last_value,
            "6"
        );
        assert_eq!(
            evaluate_sheet(r#"dayofyear(@"2026-01-05")"#)
                .unwrap()
                .last_value,
            "5"
        );
        assert_eq!(evaluate_sheet("isleap(2024)").unwrap().last_value, "1");
        assert_eq!(evaluate_sheet("isleap(2026)").unwrap().last_value, "0");
        assert_eq!(
            evaluate_sheet("daysinmonth(2024, 2)").unwrap().last_value,
            "29"
        );
        assert_eq!(
            evaluate_sheet(r#"datediff(@"2026-12-18", @"2026-12-25")"#)
                .unwrap()
                .last_value,
            "7 d"
        );
        assert_eq!(
            evaluate_sheet(r#"addmonths(@"2026-01-31", 1)"#)
                .unwrap()
                .last_value,
            "2026-02-28"
        );
        assert_eq!(
            evaluate_sheet(r#"unix(fromunix(1700000000))"#)
                .unwrap()
                .last_value,
            "1700000000"
        );
    }

    #[test]
    fn evaluates_expanded_units_and_keeps_guardrails() {
        assert_eq!(
            evaluate_sheet("2.4 GHz to MHz").unwrap().last_value,
            "2400 MHz"
        );
        assert_eq!(
            evaluate_sheet("100 Mbps to kbps").unwrap().last_value,
            "100000 kbps"
        );
        assert_eq!(
            evaluate_sheet("100 MBps to Mbps").unwrap().last_value,
            "800 Mbps"
        );
        assert_eq!(
            evaluate_sheet("180° to rad").unwrap().last_value,
            "3.14159265 rad"
        );
        assert_eq!(
            evaluate_sheet("1 turn to deg").unwrap().last_value,
            "360 deg"
        );
        assert_eq!(
            evaluate_sheet("2 yr to days").unwrap().last_value,
            "730.5 d"
        );
        let nm_ftlb = evaluate_sheet("100 Nm to ftlb").unwrap().last_value;
        assert!(nm_ftlb.starts_with("73.756"), "{nm_ftlb}");
        assert_eq!(evaluate_sheet("1000 nm to um").unwrap().last_value, "1 µm");
        assert_eq!(evaluate_sheet("1000 cc to L").unwrap().last_value, "1 L");

        // Currencies remain deferred and non-calc strings never hijack file search.
        assert!(evaluate_sheet("10 usd in eur").is_none());
        assert!(evaluate_sheet("foo:bar").is_none());
        assert!(evaluate_sheet("readme and license").is_none());
        assert!(evaluate_sheet("true").is_none());
        assert!(evaluate_sheet("false").is_none());
        assert!(evaluate_sheet("median").is_none());
        assert!(evaluate_sheet("2026-12-18").is_none());
        assert!(evaluate_sheet("main.rs").is_none());
        assert!(evaluate_sheet("ext:rs 1+1").is_none());
    }

    #[test]
    fn resolves_and_evaluates_decimal_separator_by_language_and_override() {
        use crate::lang_pref::LangOrder;
        use crate::settings::DecimalPoint;
        use crate::text::Lang;

        let pt_tab = LangOrder::parse("pt-BR,en");
        let en_tab = LangOrder::parse("en,pt-BR");
        let de_tab = LangOrder::parse("de");
        let es_mx_tab = LangOrder::parse("es-MX");
        let auto_tab = LangOrder::auto();

        assert_eq!(
            DecimalSep::resolve(DecimalPoint::Auto, &pt_tab, Lang::English),
            DecimalSep::Comma
        );
        assert_eq!(
            DecimalSep::resolve(DecimalPoint::Auto, &en_tab, Lang::Portuguese),
            DecimalSep::Dot
        );
        assert_eq!(
            DecimalSep::resolve(DecimalPoint::Auto, &de_tab, Lang::English),
            DecimalSep::Comma
        );
        assert_eq!(
            DecimalSep::resolve(DecimalPoint::Auto, &es_mx_tab, Lang::Portuguese),
            DecimalSep::Dot
        );
        assert_eq!(
            DecimalSep::resolve(DecimalPoint::Auto, &auto_tab, Lang::Portuguese),
            DecimalSep::Comma
        );
        assert_eq!(
            DecimalSep::resolve(DecimalPoint::Auto, &auto_tab, Lang::English),
            DecimalSep::Dot
        );
        // Explicit settings override tab & UI languages.
        assert_eq!(
            DecimalSep::resolve(DecimalPoint::Dot, &pt_tab, Lang::Portuguese),
            DecimalSep::Dot
        );
        assert_eq!(
            DecimalSep::resolve(DecimalPoint::Comma, &en_tab, Lang::English),
            DecimalSep::Comma
        );

        // Comma parsing & formatting.
        let c = DecimalSep::Comma;
        assert_eq!(
            evaluate_sheet_with("1,5 + 2,25", 0, c).unwrap().last_value,
            "3,75"
        );
        assert_eq!(
            evaluate_sheet_with("10 / 4", 0, c).unwrap().last_value,
            "2,5"
        );
        assert_eq!(
            evaluate_sheet_with("1.000,50 + 0,5", 0, c)
                .unwrap()
                .last_value,
            "1001"
        );
        assert_eq!(
            evaluate_sheet_with("round(3,14159; 2)", 0, c)
                .unwrap()
                .last_value,
            "3,14"
        );
        assert_eq!(
            evaluate_sheet_with("round(3,14159, 2)", 0, c)
                .unwrap()
                .last_value,
            "3,14"
        );
        assert_eq!(
            evaluate_sheet_with("lerp(10, 20, 0,25)", 0, c)
                .unwrap()
                .last_value,
            "12,5"
        );
        assert_eq!(
            evaluate_sheet_with("max(1,5, 2,75, 0,5)", 0, c)
                .unwrap()
                .last_value,
            "2,75"
        );
        assert_eq!(
            evaluate_sheet_with("pct(25, 200)", 0, c)
                .unwrap()
                .last_value,
            "12,5%"
        );
        assert_eq!(
            evaluate_sheet_with("3.14 * 2", 0, c).unwrap().last_value,
            "6,28"
        );
        assert_eq!(
            evaluate_sheet_with(",5 + 1", 0, c).unwrap().last_value,
            "1,5"
        );
        assert!(
            evaluate_sheet_with("1,5 + 1,5\n2,5", 0, c)
                .unwrap()
                .summary
                .contains("sum 5,5")
        );

        // Dot mode rejects comma decimals while keeping `,` as function argument separator.
        assert!(evaluate_sheet_with("3,14 * 2", 0, DecimalSep::Dot).is_none());
        assert_eq!(
            evaluate_sheet_with("min(1,2)", 0, DecimalSep::Dot)
                .unwrap()
                .last_value,
            "1"
        );
    }

    #[test]
    fn evaluates_multiline_functions_written_math_and_line1_gate() {
        // Zero-arg and keyword-prefixed functions, referencing outer variables defined after header.
        let late_var =
            evaluate_sheet("f(x) = a * x\na = 10\nf(3)").expect("fn sees later outer var");
        assert_eq!(late_var.results_text, "ƒ(x)\n10\n30");
        assert_eq!(late_var.last_value, "30");

        let zero_arg = evaluate_sheet("f() = 2 + 2\nf() * 3").expect("0-arg fn");
        assert_eq!(zero_arg.results_text, "ƒ()\n12");

        let kw_fn = evaluate_sheet("fn area(b, h) = b * h / 2\narea(10, 6)").expect("fn kw");
        assert_eq!(kw_fn.results_text, "ƒ(b, h)\n30");

        // Braced multi-line function with local variables (does not leak outer vars).
        let braced = evaluate_sheet(
            "taxa = 0,15\npreco_final(v) = {\n  desc = v * 0,9\n  desc * (1 + taxa)\n}\npreco_final(200)",
        );
        assert!(
            braced.is_none_or(|s| s.last_value.is_empty()),
            "dot mode does not evaluate comma decimals"
        );
        let braced_pt = evaluate_sheet_with(
            "taxa = 0,15\npreco_final(v) = {\n  desc = v * 0,9\n  desc * (1 + taxa)\n}\npreco_final(200)",
            0,
            DecimalSep::Comma,
        )
        .expect("braced fn in pt mode");
        assert_eq!(braced_pt.last_value, "207");
        assert!(braced_pt.results_text.contains("ƒ(v)"));

        // Braced function with explicit `return`.
        let ret_fn = evaluate_sheet("g(x) = {\n  y = x + 1\n  return y * 2\n  999\n}\ng(4)")
            .expect("explicit return");
        assert_eq!(ret_fn.last_value, "10");

        // Indented (Python-style) multi-line function with local variables.
        let indented =
            evaluate_sheet("h(x) =\n  t = x * 3\n  t + 2\nh(5)").expect("indented multiline fn");
        assert_eq!(indented.results_text, "ƒ(x)\n\n\n17");
        assert_eq!(indented.last_value, "17");

        // Written natural-language operators & functions (explicit `=` or math line 1).
        assert_eq!(evaluate_sheet("= raiz de 9").unwrap().last_value, "3");
        assert_eq!(
            evaluate_sheet("= raiz quadrada de 16").unwrap().last_value,
            "4"
        );
        assert_eq!(evaluate_sheet("= 20% de 500").unwrap().last_value, "100");
        assert_eq!(
            evaluate_sheet("= 10 km em m").unwrap().last_value,
            "10000 m"
        );
        assert_eq!(evaluate_sheet("= 2 elevado a 8").unwrap().last_value, "256");
        assert_eq!(
            evaluate_sheet("a = 10\ndobro de a mais 5")
                .unwrap()
                .last_value,
            "25"
        );
        assert_eq!(
            evaluate_sheet("f(x) = x^2\nraiz de f(4)")
                .unwrap()
                .last_value,
            "4"
        );
        // Notepad-style `label: expr` lines after math line 1.
        let notepad = evaluate_sheet("1 + 1\n\naluguel: 1500\nluz: 250\nsoma")
            .expect("notepad labels after math line 1");
        assert_eq!(notepad.last_value, "1750");

        // Accented identifiers & localized function calls.
        let accented = evaluate_sheet_with("preço = 100\nmédia(preço; 200)", 0, DecimalSep::Comma)
            .expect("accented ident & fn");
        assert_eq!(accented.last_value, "150");

        // Strict line-1 guardrails: written math / notepad labels never hijack file search.
        assert!(evaluate_sheet("raiz de 9").is_none());
        assert!(evaluate_sheet("dobro de 10").is_none());
        assert!(evaluate_sheet("aluguel: 1500").is_none());
        assert!(evaluate_sheet("raiz de 9\ndobro de 10").is_none());
        assert!(evaluate_sheet("fn main()\nlet x = 1").is_none());
        assert!(evaluate_sheet("foo:bar").is_none());
    }

    #[test]
    fn evaluates_lazy_formula_variables_safely() {
        // User's exact example in comma-decimal mode.
        let sheet = evaluate_sheet_with(
            "taxa = 0,15\ndesc = v * 0,9\npreco_final(v) = desc * (1 + taxa)\npreco_final(200)",
            0,
            DecimalSep::Comma,
        )
        .expect("lazy formula inside function");
        assert_eq!(sheet.results_text, "0,15\nƒ\nƒ(v)\n207");
        assert_eq!(sheet.last_value, "207");

        // Chained lazy formulas evaluated in caller's local scope.
        let chained = evaluate_sheet_with(
            "base = v * 0,5\ndesc = base + 10\nf(v) = desc * 2\nf(100)",
            0,
            DecimalSep::Comma,
        )
        .expect("chained lazy formulas");
        assert_eq!(chained.results_text, "ƒ\nƒ\nƒ(v)\n120");
        assert_eq!(chained.last_value, "120");

        // Reactive top-level re-evaluation when a referenced variable changes.
        let reactive = evaluate_sheet_with(
            "desc = v * 0,9\nv = 200\ndesc\nv = 300\ndesc",
            0,
            DecimalSep::Comma,
        )
        .expect("reactive top-level formula");
        assert_eq!(reactive.results_text, "ƒ\n200\n180\n300\n270");
        assert_eq!(reactive.last_value, "270");

        // Overwriting a lazy formula with an eager value replaces it cleanly.
        let overwrite = evaluate_sheet("desc = v * 2\ndesc = 50\ndesc").expect("overwrite");
        assert_eq!(overwrite.results_text, "ƒ\n50\n50");
        assert_eq!(overwrite.last_value, "50");

        // Mutual recursion / cycle safety must terminate cleanly without overflowing.
        let cycle = evaluate_sheet("p1 = q1\nq1 = p1\np1").expect("cycle sheet");
        assert_eq!(cycle.last_value, "");

        // Single-line unprefixed assignments with unbound names still return None.
        assert!(evaluate_sheet("foo = qux").is_none());
        assert!(evaluate_sheet("desc = v * 0.9").is_none());

        // Function composition with comma decimals.
        let composed = evaluate_sheet_with(
            "taxa = 0,15\ndesc(x) = x * 0,9\npreco_final(v) = desc(v) * (1 + taxa)\npreco_final(200)",
            0,
            DecimalSep::Comma,
        )
        .expect("function composition in pt mode");
        assert_eq!(composed.results_text, "0,15\nƒ(x)\nƒ(v)\n207");
        assert_eq!(composed.last_value, "207");
    }

    #[test]
    fn short_circuit_conditionals_and_recursion() {
        // Recursive factorial with if(...)
        let fact = evaluate_sheet("fact(n) = if(n <= 1, 1, n * fact(n - 1))\nfact(6)")
            .expect("recursive factorial");
        assert_eq!(fact.last_value, "720");

        // Recursive fibonacci with ternary short-circuiting
        let fib =
            evaluate_sheet("f(n) = n <= 1 ? n : f(n - 1) + f(n - 2)\nf(8)").expect("recursive fib");
        assert_eq!(fib.last_value, "21");

        // Division by zero guarded by short-circuit se(cond; a; b) in comma-decimal mode
        let guarded = evaluate_sheet_with("x = 0\nse(x == 0; 99,5; 10 / x)", 0, DecimalSep::Comma)
            .expect("short-circuit se");
        assert_eq!(guarded.last_value, "99,5");

        // Natural keyword conditionals: `if ... then ... else ...` and `se ... entao ... senao ...`
        let kw_en = evaluate_sheet("if 10 > 5 then 100 else 200").expect("if-then-else");
        assert_eq!(kw_en.last_value, "100");
        let kw_pt = evaluate_sheet_with("se 3 > 10 então 1,5 senão 2,5", 0, DecimalSep::Comma)
            .expect("se-entao-senao");
        assert_eq!(kw_pt.last_value, "2,5");
    }

    #[test]
    fn portuguese_units_and_conversions() {
        let len = evaluate_sheet("2 quilômetros em metros").expect("km to m");
        assert_eq!(len.last_value, "2000 m");

        let mass = evaluate_sheet("5 quilos para gramas").expect("kg to g");
        assert_eq!(mass.last_value, "5000 g");

        let time = evaluate_sheet("2 horas em minutos").expect("h to min");
        assert_eq!(time.last_value, "120 min");

        let vol = evaluate_sheet("3 litros para mililitros").expect("l to ml");
        assert_eq!(vol.last_value, "3000 mL");

        let ang = evaluate_sheet("180 graus em radianos").expect("deg to rad");
        assert!(ang.last_value.starts_with("3.14159"));
    }

    #[test]
    fn multiline_continuation_inside_functions() {
        let braced = evaluate_sheet(
            "soma_grande(a, b) = {\n  parcial = a +\n    b * 2\n  parcial + 10\n}\nsoma_grande(5, 3)",
        )
        .expect("braced continuation");
        assert_eq!(braced.last_value, "21");

        let indented = evaluate_sheet("f(x) =\n  y = x *\n    3\n  y + 1\nf(4)")
            .expect("indented continuation");
        assert_eq!(indented.last_value, "13");
    }

    #[test]
    fn inline_diagnostics_grouped_summary_and_formatted_pairs() {
        let div0 = evaluate_sheet("=10 / 0").expect("explicit div0");
        assert_eq!(div0.diagnostics[0].as_deref(), Some("div/0"));

        let unclosed = evaluate_sheet("=(2 + 3").expect("explicit unclosed");
        assert_eq!(unclosed.diagnostics[0].as_deref(), Some("unclosed ("));

        let mismatch = evaluate_sheet("=5 km + 3 kg").expect("unit mismatch");
        assert_eq!(mismatch.diagnostics[0].as_deref(), Some("unit mismatch"));

        let unknown = evaluate_sheet("=10 + mystery_var").expect("unknown var");
        assert_eq!(
            unknown.diagnostics[0].as_deref(),
            Some("unknown: mystery_var")
        );

        let big_dot = evaluate_sheet("1234567.89 * 1").expect("big dot");
        assert_eq!(big_dot.last_value, "1234567.89");
        assert!(big_dot.summary.contains("1,234,567.89"));

        let big_comma =
            evaluate_sheet_with("1234567,89 * 1", 0, DecimalSep::Comma).expect("big comma");
        assert_eq!(big_comma.last_value, "1234567,89");
        assert!(big_comma.summary.contains("1.234.567,89"));

        let pairs = evaluate_sheet("x = 10\nx * 2\n100 cm to m").expect("pairs");
        assert_eq!(
            pairs.formatted_pairs(),
            "x = 10  // 10\nx * 2 = 20\n100 cm to m = 1 m"
        );
    }

    #[test]
    fn prelude_library_and_next_line_indent() {
        let prelude = "# Personal helpers\niva = 0.2\ncom_iva(v) = v * (1 + iva)\n";
        let single = evaluate_sheet_with_prelude(prelude, "com_iva(200)", 0, DecimalSep::Dot)
            .expect("prelude single line");
        assert_eq!(single.last_value, "240");
        assert_eq!(single.lines.len(), 1);

        let multi =
            evaluate_sheet_with_prelude(prelude, "100 * iva\ncom_iva(50)", 0, DecimalSep::Dot)
                .expect("prelude multi line");
        assert_eq!(multi.results_text, "20\n60");

        assert_eq!(next_line_indent("f(x) = {", 8), "  ");
        assert_eq!(next_line_indent("f(x) =", 6), "  ");
        assert_eq!(next_line_indent("f(x) =\n  a = x * 2", 18), "  ");
        assert_eq!(next_line_indent("f(x) = {\n  a = 1\n}", 18), "");
        assert_eq!(next_line_indent("f(x) =\n  ", 9), "");
        assert_eq!(next_line_indent("x = 10", 6), "");
    }

    #[test]
    fn sota_multilingual_units_svo_sov_spaceless_and_native_digits() {
        use crate::lang_pref::LangOrder;
        use crate::text::Lang;

        let eval_lang = |expr: &str, lang: Lang| {
            evaluate_sheet_with_context("", expr, 0, DecimalSep::Dot, &LangOrder::default(), lang)
        };

        // Japanese SOV + spaceless segmentation (works automatically via script detection even on English UI!)
        let ja = evaluate_sheet("100キロメートルをマイルに").expect("ja sov spaceless");
        assert!(ja.last_value.starts_with("62.1371"), "{}", ja.last_value);
        let ja_short = evaluate_sheet("2キロをメートルに").expect("ja colloquial kilo");
        assert_eq!(ja_short.last_value, "2000 m");

        // Chinese spaceless + fullwidth arithmetic
        let zh = evaluate_sheet("100公里转英里").expect("zh spaceless");
        assert!(zh.last_value.starts_with("62.1371"), "{}", zh.last_value);
        let zh_fw = evaluate_sheet("１００＋２００").expect("fullwidth arithmetic");
        assert_eq!(zh_fw.last_value, "300");

        // Korean SOV with attached particles
        let ko = evaluate_sheet("100킬로미터를 마일로").expect("ko sov");
        assert!(ko.last_value.starts_with("62.1371"), "{}", ko.last_value);

        // Thai spaceless
        let th = evaluate_sheet("100กิโลเมตรเป็นไมล์").expect("th spaceless");
        assert!(th.last_value.starts_with("62.1371"), "{}", th.last_value);

        // Hindi SOV + native Devanagari digits
        let hi = evaluate_sheet("१०० किलोमीटर को मील में").expect("hi sov + native digits");
        assert!(hi.last_value.starts_with("62.1371"), "{}", hi.last_value);

        // Arabic RTL + Arabic-Indic native digits
        let ar = evaluate_sheet("١٠٠ كيلومتر إلى ميل").expect("ar rtl + native digits");
        assert!(ar.last_value.starts_with("62.1371"), "{}", ar.last_value);
        let ar_math = evaluate_sheet("٥٠ + ٢٥").expect("ar native arithmetic");
        assert_eq!(ar_math.last_value, "75");

        // Russian CLDR plurals/cases & conditional
        let ru = evaluate_sheet("100 километров в мили").expect("ru cldr plural");
        assert!(ru.last_value.starts_with("62.1371"), "{}", ru.last_value);
        let ru_if = evaluate_sheet("если 10 > 5 то 42 иначе 0").expect("ru conditional");
        assert_eq!(ru_if.last_value, "42");

        // German compounds, conditionals & multi-word units (via active tab/UI Lang::German)
        let de = eval_lang("10 Quadratmeter in Quadratfuß", Lang::German).expect("de m2 to ft2");
        assert!(de.last_value.starts_with("107.639"), "{}", de.last_value);
        let de_if = eval_lang("wenn 5 > 3 dann 10 sonst 20", Lang::German).expect("de if");
        assert_eq!(de_if.last_value, "10");

        // Turkish SOV postposition (`olarak`)
        let tr = eval_lang("100 km mil olarak", Lang::Turkish).expect("tr sov");
        assert!(tr.last_value.starts_with("62.1371"), "{}", tr.last_value);

        // Greek (verifies words starting with π/τ/φ are not hijacked as math constants!)
        let el = evaluate_sheet("100 χιλιόμετρα σε μίλια").expect("el km to mi");
        assert!(el.last_value.starts_with("62.1371"), "{}", el.last_value);

        // Portuguese multi-word CLDR units + localized diagnostics
        let pt_spd = eval_lang(
            "100 quilômetros por hora em milhas por hora",
            Lang::Portuguese,
        )
        .expect("pt multiword speed");
        assert!(
            pt_spd.last_value.starts_with("62.1371"),
            "{}",
            pt_spd.last_value
        );
        let pt_diag = eval_lang("=5 km + 3 kg", Lang::Portuguese).expect("pt diag");
        assert_eq!(
            pt_diag.diagnostics[0].as_deref(),
            Some("unidade incompativel")
        );

        // Anti-hijack guardrails: plain non-Latin filenames must still return None!
        assert!(evaluate_sheet("年度财务报表").is_none());
        assert!(evaluate_sheet("привет мир").is_none());
        assert!(evaluate_sheet("مرحبا بالعالم").is_none());
    }

    #[test]
    fn highlight_result_classifies_numbers_commands_operators_variables_and_units() {
        let spans = highlight_result("3*x^2 + sin(x) + 1/2");
        assert!(
            spans
                .iter()
                .any(|(t, k)| t == "3" && *k == CalcSpanKind::Number),
            "{spans:?}"
        );
        assert!(
            spans
                .iter()
                .any(|(t, k)| t == "x" && *k == CalcSpanKind::Variable),
            "{spans:?}"
        );
        assert!(
            spans
                .iter()
                .any(|(t, k)| t == "sin" && *k == CalcSpanKind::Function),
            "{spans:?}"
        );
        assert!(
            spans
                .iter()
                .any(|(t, k)| t == "+" && *k == CalcSpanKind::Operator),
            "{spans:?}"
        );

        let unit_spans = highlight_result("62.1371 mi");
        assert!(
            unit_spans
                .iter()
                .any(|(t, k)| t == "62.1371" && *k == CalcSpanKind::Number),
            "{unit_spans:?}"
        );
        assert!(
            unit_spans
                .iter()
                .any(|(t, k)| t == "mi" && *k == CalcSpanKind::Unit),
            "{unit_spans:?}"
        );

        let fn_spans = highlight_result("ƒ(x) = x^2 + 1");
        assert!(
            fn_spans
                .iter()
                .any(|(t, k)| t == "ƒ" && *k == CalcSpanKind::Function),
            "{fn_spans:?}"
        );
    }

    #[test]
    fn round2_precedence_units_radix_and_decimals_hold() {
        assert_eq!(evaluate_sheet("-2^2").unwrap().last_value, "-4");
        assert_eq!(evaluate_sheet("2^3^2").unwrap().last_value, "512");
        assert_eq!(evaluate_sheet("2 * -3").unwrap().last_value, "-6");
        assert_eq!(evaluate_sheet("(-2)^2").unwrap().last_value, "4");
        assert_eq!(evaluate_sheet("100 + 20% of 50").unwrap().last_value, "110");
        assert_eq!(evaluate_sheet("20% of 100 + 50").unwrap().last_value, "70");
        assert_eq!(
            evaluate_sheet("50 + 20% off 100").unwrap().last_value,
            "130"
        );
        assert_eq!(evaluate_sheet("10% + 10%").unwrap().last_value, "0.2");
        assert_eq!(evaluate_sheet("50% - 20%").unwrap().last_value, "0.3");
        assert_eq!(evaluate_sheet("500 mW to W").unwrap().last_value, "0.5 W");
        assert_eq!(evaluate_sheet("16`1a.8").unwrap().last_value, "26.5");
        assert_eq!(evaluate_sheet("5 < 3 < 1").unwrap().last_value, "0");
        assert_eq!(evaluate_sheet("1 < 3 < 5").unwrap().last_value, "1");
        assert_eq!(evaluate_sheet("datan2(1, 0)").unwrap().last_value, "90");
        assert_eq!(
            evaluate_sheet("round(3,14,2)")
                .map(|s| s.last_value)
                .unwrap_or_default(),
            ""
        );
        let comma_sheet = evaluate_sheet_with_context(
            "",
            "round(3,14,2)",
            0,
            DecimalSep::Comma,
            &crate::lang_pref::LangOrder::default(),
            crate::Lang::Portuguese,
        )
        .unwrap();
        assert_eq!(comma_sheet.last_value, "3,14");
        assert!(
            evaluate_sheet_with_context(
                "",
                "1.000.000 + 5",
                0,
                DecimalSep::Comma,
                &crate::lang_pref::LangOrder::default(),
                crate::Lang::Portuguese,
            )
            .is_none()
        );
        assert!(evaluate_sheet("1.2.3").is_none());
        assert!(evaluate_sheet("=1.2.3").unwrap().last_value.is_empty());
        assert!(
            evaluate_sheet("=steps(integrate(x, x, 1))")
                .unwrap()
                .last_value
                .is_empty()
        );
        assert_eq!(crate::cas_extras::matching_bracket("([)]", 0), None);
        assert_eq!(
            crate::cas_extras::matching_bracket("(a + [b])", 0),
            Some((0, 8))
        );

        let m_spans = highlight_result("12 m");
        assert!(
            m_spans
                .iter()
                .any(|(t, k)| t == "m" && *k == CalcSpanKind::Unit),
            "single-letter SI unit m should highlight as Unit: {m_spans:?}"
        );
        let g_spans = highlight_result("α + 1");
        assert!(
            g_spans
                .iter()
                .any(|(t, k)| t == "α" && *k == CalcSpanKind::Variable),
            "Greek var α should highlight as Variable: {g_spans:?}"
        );
    }

    #[test]
    fn braced_fn_tracks_depth_and_arrow_currency_skips_hex_footer() {
        let open = evaluate_sheet("f(x) = {\n  y = x + 1").expect("sheet with unclosed {");
        assert!(
            open.diagnostics
                .last()
                .and_then(|d| d.as_deref())
                .is_some_and(|d| d.contains("unclosed {")),
            "{:?}",
            open.diagnostics
        );

        let tbl = crate::cas_extras::CurrencyTable::parse_json(
            r#"{ "base": "USD", "updated_unix": 1700000000, "rates": { "BRL": 5.5, "EUR": 0.9 } }"#,
        )
        .unwrap();
        let sheet = evaluate_sheet_with_rates(
            "",
            "100 USD → BRL",
            0,
            DecimalSep::Dot,
            &crate::lang_pref::LangOrder::default(),
            crate::Lang::English,
            Some(&tbl),
        )
        .expect("arrow currency sheet");
        assert_eq!(sheet.last_value, "550 BRL");
        assert!(
            !sheet.summary.contains("0x"),
            "currency footer must not show hex: {:?}",
            sheet.summary
        );
    }
}
