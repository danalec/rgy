// SPDX-License-Identifier: Apache-2.0

//! Extended CAS utilities (`no_std` + `alloc`, zero external crates):
//! - Offline cached currency exchange conversion (`CurrencyTable`, `100 USD to BRL`)
//! - Physical constants SI catalog (`c_light`, `G_grav`, `h_planck`, `k_B`, `N_A`, ...)
//! - Dimensional SI unit algebra (`dim(5 m/s^2 * 3 s)` -> `15 m·s^-1`)
//! - Inline 2D curve plotting (`plot(sin(x), -pi, pi)` + Unicode Braille TUI renderer)
//! - Step-by-step symbolic derivations (`steps(diff|integrate|solve|factor|rref ...)`)
//! - UX helpers: matching bracket lookup, inline autocomplete, signature hints, and LaTeX export.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::calc::{CalcSheet, DecimalSep, Tok, format_number_with, math};
use crate::cas::{self, CasEnv, Expr, Rat, calculus, evalf_expr, linalg, poly, simplify};

// ---------------------------------------------------------------------------
// 1. Offline Cached Currency Exchange Rates
// ---------------------------------------------------------------------------

/// Offline currency exchange rate table loaded from `currencies.json` (zero network I/O).
///
/// Rates represent `1 base = rate <CODE>` (e.g. `base = "USD"`, `("BRL", 5.80)`).
#[derive(Debug, Clone, PartialEq)]
pub struct CurrencyTable {
    /// Base ISO-4217 currency code (uppercased, e.g. `"USD"`).
    pub base: String,
    /// Optional Unix timestamp when the cache file was updated.
    pub updated_unix: u64,
    /// Exchange rates relative to `base`: `(CODE_UPPER, units_per_base)`.
    pub rates: BTreeMap<String, f64>,
}

impl CurrencyTable {
    /// Build a table with `base` defaulting to rate `1.0`.
    pub fn new(base: &str, updated_unix: u64, entries: &[(&str, f64)]) -> Self {
        let base_up = base.trim().to_ascii_uppercase();
        let mut rates = BTreeMap::new();
        rates.insert(base_up.clone(), 1.0);
        for &(code, rate) in entries {
            if rate.is_finite() && rate > 0.0 {
                rates.insert(code.trim().to_ascii_uppercase(), rate);
            }
        }
        Self {
            base: base_up,
            updated_unix,
            rates,
        }
    }

    /// Parse a compact `currencies.json` document:
    /// `{ "base": "USD", "updated_unix": 1730000000, "rates": { "BRL": 5.80, "EUR": 0.92 } }`.
    pub fn parse_json(raw: &str) -> Option<Self> {
        let s = raw.strip_prefix('\u{feff}').unwrap_or(raw);
        let base = extract_json_string(s, "base")
            .unwrap_or_else(|| String::from("USD"))
            .to_ascii_uppercase();
        let updated_unix = extract_json_number(s, "updated_unix")
            .or_else(|| extract_json_number(s, "timestamp"))
            .map(|n| n.max(0.0) as u64)
            .unwrap_or(0);
        let mut rates = BTreeMap::new();
        rates.insert(base.clone(), 1.0);
        let rates_idx = s.find("\"rates\"")?;
        let brace_open = s[rates_idx..].find('{')? + rates_idx + 1;
        let brace_close = s[brace_open..].find('}')? + brace_open;
        for entry in s[brace_open..brace_close].split(',') {
            let Some((k, v)) = entry.split_once(':') else {
                continue;
            };
            let code = k.trim().trim_matches('"').trim().to_ascii_uppercase();
            if code.len() == 3
                && code.bytes().all(|b| b.is_ascii_alphabetic())
                && let Ok(rate) = v.trim().parse::<f64>()
                && rate.is_finite()
                && rate > 0.0
            {
                rates.insert(code, rate);
            }
        }
        (rates.len() > 1).then_some(Self {
            base,
            updated_unix,
            rates,
        })
    }

    /// Convert `amount` from ISO code `from` to `to`.
    pub fn convert(&self, amount: f64, from: &str, to: &str) -> Option<f64> {
        let f = from.trim().to_ascii_uppercase();
        let t = to.trim().to_ascii_uppercase();
        let rf = *self.rates.get(&f)?;
        let rt = *self.rates.get(&t)?;
        let res = amount * (rt / rf);
        res.is_finite().then_some(res)
    }

    /// Check whether a 3-letter token exists in the rate table.
    pub fn has_code(&self, code: &str) -> bool {
        let c = code.trim().to_ascii_uppercase();
        self.rates.contains_key(&c)
    }
}

fn extract_json_string(s: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let at = s.find(&needle)? + needle.len();
    let colon = s[at..].find(':')? + at + 1;
    let q1 = s[colon..].find('"')? + colon + 1;
    let q2 = s[q1..].find('"')? + q1;
    Some(s[q1..q2].to_string())
}

fn extract_json_number(s: &str, key: &str) -> Option<f64> {
    let needle = format!("\"{key}\"");
    let at = s.find(&needle)? + needle.len();
    let colon = s[at..].find(':')? + at + 1;
    let rest = s[colon..].trim_start();
    let end = rest
        .find(|c: char| {
            !c.is_ascii_digit() && c != '.' && c != '-' && c != '+' && c != 'e' && c != 'E'
        })
        .unwrap_or(rest.len());
    rest[..end].parse::<f64>().ok()
}

/// Try evaluating a direct currency conversion line such as `100 USD to BRL` or `50 eur -> usd`.
pub fn try_eval_currency_line(
    line: &str,
    decimal: DecimalSep,
    rates: &CurrencyTable,
) -> Option<(String, f64)> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parts: Vec<&str> = trimmed
        .split(|c: char| c.is_whitespace() || c == '→')
        .filter(|p| !p.is_empty())
        .collect();
    if !(2..=4).contains(&parts.len()) {
        return None;
    }
    let num_raw = parts[0];
    let normalized = match decimal {
        DecimalSep::Comma => {
            if num_raw.contains('.') && !num_raw.contains(',') {
                return None;
            }
            num_raw.replace('.', "").replace(',', ".")
        }
        DecimalSep::Dot => {
            if num_raw.contains(',') && !num_raw.contains('.') {
                return None;
            }
            num_raw.replace(',', "")
        }
    };
    let amount: f64 = normalized.parse().ok()?;
    let (from, to) = if parts.len() == 4 {
        let kw = parts[2].to_ascii_lowercase();
        if !matches!(
            kw.as_str(),
            "to" | "in" | "em" | "para" | "->" | "en" | "nach" | "vers"
        ) {
            return None;
        }
        (parts[1], parts[3])
    } else if parts.len() == 3 && trimmed.contains('→') {
        (parts[1], parts[2])
    } else if parts.len() == 2 {
        parts[1]
            .split_once("->")
            .or_else(|| parts[1].split_once('='))?
    } else {
        return None;
    };
    if from.len() != 3 || to.len() != 3 {
        return None;
    }
    let out = rates.convert(amount, from, to)?;
    let display_val = if out != 0.0 && math::abs(out) < 0.01 {
        out
    } else {
        math::round(out * 100.0) / 100.0
    };
    let formatted = format!(
        "{} {}",
        format_number_with(display_val, decimal),
        to.to_ascii_uppercase()
    );
    Some((formatted, out))
}

// ---------------------------------------------------------------------------
// 2. Offline Physical Constants Catalog (CODATA SI exact/standard values)
// ---------------------------------------------------------------------------

/// Look up an offline SI physical constant by unambiguous scientific name.
///
/// Returns `(value, unit, description)`. Names intentionally avoid single letters
/// so normal file queries and user sheet variables (`c`, `g`, `h`, `r`) stay safe.
pub fn physical_constant(name: &str) -> Option<(f64, &'static str, &'static str)> {
    match name {
        "c_light" | "speed_of_light" => Some((299_792_458.0, "m/s", "speed of light in vacuum")),
        "g_grav" | "big_g" => Some((6.674_30e-11, "m^3/(kg*s^2)", "gravitational constant")),
        "h_planck" | "planck" => Some((6.626_070_15e-34, "J*s", "Planck constant")),
        "hbar" => Some((1.054_571_817e-34, "J*s", "reduced Planck constant")),
        "k_b" | "k_boltz" | "boltzmann" => Some((1.380_649e-23, "J/K", "Boltzmann constant")),
        "n_a" | "avogadro" => Some((6.022_140_76e23, "1/mol", "Avogadro constant")),
        "r_gas" | "gas_const" => Some((8.314_462_618, "J/(mol*K)", "molar gas constant")),
        "e_charge" | "q_e" => Some((1.602_176_634e-19, "C", "elementary charge")),
        "eps0" | "epsilon_0" => Some((8.854_187_812_8e-12, "F/m", "vacuum permittivity")),
        "mu0" | "mu_0" => Some((1.256_637_062_12e-6, "H/m", "vacuum permeability")),
        "sigma_sb" | "stefan_boltzmann" => {
            Some((5.670_374_419e-8, "W/(m^2*K^4)", "Stefan-Boltzmann constant"))
        }
        "g0" | "g_std" | "g_earth" => Some((9.806_65, "m/s^2", "standard gravity")),
        "m_e" => Some((9.109_383_701_5e-31, "kg", "electron rest mass")),
        "m_p" => Some((1.672_621_923_69e-27, "kg", "proton rest mass")),
        "m_n" => Some((1.674_927_498_04e-27, "kg", "neutron rest mass")),
        "atm_pa" => Some((101_325.0, "Pa", "standard atmosphere")),
        "au_dist" => Some((149_597_870_700.0, "m", "astronomical unit")),
        "ev_j" => Some((1.602_176_634e-19, "J", "electronvolt in joules")),
        _ => None,
    }
}

/// Concise catalog summary returned by `constants()`.
pub fn constants_summary() -> String {
    String::from(
        "c_light, g_grav, h_planck, hbar, k_b, n_a, r_gas, e_charge, eps0, mu0, sigma_sb, g0, m_e, m_p, m_n, atm_pa, au_dist, ev_j",
    )
}

// ---------------------------------------------------------------------------
// 3. Dimensional SI Unit Algebra (`dim(...)` / `unit_check(...)`)
// ---------------------------------------------------------------------------

/// SI 7-base dimensional quantity: `value * m^d0 * kg^d1 * s^d2 * A^d3 * K^d4 * mol^d5 * cd^d6`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct DimQty {
    val: f64,
    dims: [i8; 7],
}

impl DimQty {
    const fn dimensionless(val: f64) -> Self {
        Self { val, dims: [0; 7] }
    }

    fn format_with(self, decimal: DecimalSep) -> String {
        let num = format_number_with(self.val, decimal);
        if self.dims == [0; 7] {
            return num;
        }
        // Friendly derived SI names when matched exactly.
        let alias = match self.dims {
            [1, 1, -2, 0, 0, 0, 0] => Some("N"),
            [2, 1, -2, 0, 0, 0, 0] => Some("J"),
            [2, 1, -3, 0, 0, 0, 0] => Some("W"),
            [-1, 1, -2, 0, 0, 0, 0] => Some("Pa"),
            [0, 0, -1, 0, 0, 0, 0] => Some("Hz"),
            [0, 0, 1, 1, 0, 0, 0] => Some("C"),
            [2, 1, -3, -1, 0, 0, 0] => Some("V"),
            [2, 1, -3, -2, 0, 0, 0] => Some("Ω"),
            _ => None,
        };
        const SYMS: [&str; 7] = ["m", "kg", "s", "A", "K", "mol", "cd"];
        let mut parts = Vec::new();
        for (sym, &exp) in SYMS.iter().zip(self.dims.iter()) {
            if exp == 1 {
                parts.push(String::from(*sym));
            } else if exp != 0 {
                parts.push(format!("{sym}^{exp}"));
            }
        }
        let base = parts.join("·");
        match alias {
            Some(a) => format!("{num} {a} ({base})"),
            None => format!("{num} {base}"),
        }
    }
}

fn si_unit_lookup(name: &str) -> Option<DimQty> {
    match name {
        "m" | "meter" | "meters" => Some(DimQty {
            val: 1.0,
            dims: [1, 0, 0, 0, 0, 0, 0],
        }),
        "km" => Some(DimQty {
            val: 1_000.0,
            dims: [1, 0, 0, 0, 0, 0, 0],
        }),
        "cm" => Some(DimQty {
            val: 0.01,
            dims: [1, 0, 0, 0, 0, 0, 0],
        }),
        "mm" => Some(DimQty {
            val: 0.001,
            dims: [1, 0, 0, 0, 0, 0, 0],
        }),
        "mi" => Some(DimQty {
            val: 1_609.344,
            dims: [1, 0, 0, 0, 0, 0, 0],
        }),
        "ft" => Some(DimQty {
            val: 0.3048,
            dims: [1, 0, 0, 0, 0, 0, 0],
        }),
        "in" => Some(DimQty {
            val: 0.0254,
            dims: [1, 0, 0, 0, 0, 0, 0],
        }),
        "kg" => Some(DimQty {
            val: 1.0,
            dims: [0, 1, 0, 0, 0, 0, 0],
        }),
        "g" => Some(DimQty {
            val: 0.001,
            dims: [0, 1, 0, 0, 0, 0, 0],
        }),
        "mg" => Some(DimQty {
            val: 1e-6,
            dims: [0, 1, 0, 0, 0, 0, 0],
        }),
        "lb" => Some(DimQty {
            val: 0.453_592_37,
            dims: [0, 1, 0, 0, 0, 0, 0],
        }),
        "s" | "sec" => Some(DimQty {
            val: 1.0,
            dims: [0, 0, 1, 0, 0, 0, 0],
        }),
        "ms" => Some(DimQty {
            val: 0.001,
            dims: [0, 0, 1, 0, 0, 0, 0],
        }),
        "min" => Some(DimQty {
            val: 60.0,
            dims: [0, 0, 1, 0, 0, 0, 0],
        }),
        "h" | "hr" => Some(DimQty {
            val: 3_600.0,
            dims: [0, 0, 1, 0, 0, 0, 0],
        }),
        "A" | "amp" => Some(DimQty {
            val: 1.0,
            dims: [0, 0, 0, 1, 0, 0, 0],
        }),
        "K" => Some(DimQty {
            val: 1.0,
            dims: [0, 0, 0, 0, 1, 0, 0],
        }),
        "mol" => Some(DimQty {
            val: 1.0,
            dims: [0, 0, 0, 0, 0, 1, 0],
        }),
        "cd" => Some(DimQty {
            val: 1.0,
            dims: [0, 0, 0, 0, 0, 0, 1],
        }),
        "N" => Some(DimQty {
            val: 1.0,
            dims: [1, 1, -2, 0, 0, 0, 0],
        }),
        "kN" => Some(DimQty {
            val: 1_000.0,
            dims: [1, 1, -2, 0, 0, 0, 0],
        }),
        "J" => Some(DimQty {
            val: 1.0,
            dims: [2, 1, -2, 0, 0, 0, 0],
        }),
        "kJ" => Some(DimQty {
            val: 1_000.0,
            dims: [2, 1, -2, 0, 0, 0, 0],
        }),
        "W" => Some(DimQty {
            val: 1.0,
            dims: [2, 1, -3, 0, 0, 0, 0],
        }),
        "kW" => Some(DimQty {
            val: 1_000.0,
            dims: [2, 1, -3, 0, 0, 0, 0],
        }),
        "Pa" => Some(DimQty {
            val: 1.0,
            dims: [-1, 1, -2, 0, 0, 0, 0],
        }),
        "kPa" => Some(DimQty {
            val: 1_000.0,
            dims: [-1, 1, -2, 0, 0, 0, 0],
        }),
        "Hz" => Some(DimQty {
            val: 1.0,
            dims: [0, 0, -1, 0, 0, 0, 0],
        }),
        "C" => Some(DimQty {
            val: 1.0,
            dims: [0, 0, 1, 1, 0, 0, 0],
        }),
        "V" => Some(DimQty {
            val: 1.0,
            dims: [2, 1, -3, -1, 0, 0, 0],
        }),
        "Ohm" | "ohm" | "Ω" => Some(DimQty {
            val: 1.0,
            dims: [2, 1, -3, -2, 0, 0, 0],
        }),
        "F" => Some(DimQty {
            val: 1.0,
            dims: [-2, -1, 4, 2, 0, 0, 0],
        }),
        "H" => Some(DimQty {
            val: 1.0,
            dims: [2, 1, -2, -2, 0, 0, 0],
        }),
        "L" => Some(DimQty {
            val: 0.001,
            dims: [3, 0, 0, 0, 0, 0, 0],
        }),
        _ => None,
    }
}

struct DimParser<'a> {
    toks: &'a [Tok],
    pos: usize,
}

impl<'a> DimParser<'a> {
    fn parse_add(&mut self) -> Result<DimQty, &'static str> {
        let mut lhs = self.parse_mul()?;
        while let Some(tok) = self.toks.get(self.pos) {
            let sign = match tok {
                Tok::Plus => 1.0,
                Tok::Minus => -1.0,
                _ => break,
            };
            self.pos += 1;
            let rhs = self.parse_mul()?;
            if lhs.dims != rhs.dims {
                return Err("incompatible SI dimensions");
            }
            lhs.val += sign * rhs.val;
        }
        Ok(lhs)
    }

    fn parse_mul(&mut self) -> Result<DimQty, &'static str> {
        let mut lhs = self.parse_pow()?;
        loop {
            match self.toks.get(self.pos) {
                Some(Tok::Star) => {
                    self.pos += 1;
                    let rhs = self.parse_pow()?;
                    let mut dims = lhs.dims;
                    for (d, r) in dims.iter_mut().zip(rhs.dims.iter()) {
                        *d = d.checked_add(*r).ok_or("dimension exponent overflow")?;
                    }
                    lhs = DimQty {
                        val: lhs.val * rhs.val,
                        dims,
                    };
                }
                Some(Tok::Slash) => {
                    self.pos += 1;
                    let rhs = self.parse_pow()?;
                    if rhs.val == 0.0 {
                        return Err("division by zero");
                    }
                    let mut dims = lhs.dims;
                    for (d, r) in dims.iter_mut().zip(rhs.dims.iter()) {
                        *d = d.checked_sub(*r).ok_or("dimension exponent overflow")?;
                    }
                    lhs = DimQty {
                        val: lhs.val / rhs.val,
                        dims,
                    };
                }
                // Implicit multiplication between number and unit (`5 m`, `2 kg`).
                Some(Tok::Ident(_)) | Some(Tok::LParen) => {
                    let rhs = self.parse_pow()?;
                    let mut dims = lhs.dims;
                    for (d, r) in dims.iter_mut().zip(rhs.dims.iter()) {
                        *d = d.checked_add(*r).ok_or("dimension exponent overflow")?;
                    }
                    lhs = DimQty {
                        val: lhs.val * rhs.val,
                        dims,
                    };
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_pow(&mut self) -> Result<DimQty, &'static str> {
        let base = self.parse_unary()?;
        if matches!(self.toks.get(self.pos), Some(Tok::Caret)) {
            self.pos += 1;
            let exp = self.parse_unary()?;
            if exp.dims != [0; 7] {
                return Err("dimension exponent must be scalar");
            }
            let e_int = exp.val as i8;
            if (e_int as f64 - exp.val).abs() > 1e-9 {
                return Err("dimension exponent must be an integer");
            }
            let mut dims = base.dims;
            for d in &mut dims {
                *d = d.checked_mul(e_int).ok_or("dimension exponent overflow")?;
            }
            return Ok(DimQty {
                val: math::powf(base.val, exp.val).ok_or("invalid power")?,
                dims,
            });
        }
        Ok(base)
    }

    fn parse_unary(&mut self) -> Result<DimQty, &'static str> {
        match self.toks.get(self.pos) {
            Some(Tok::Plus) => {
                self.pos += 1;
                self.parse_unary()
            }
            Some(Tok::Minus) => {
                self.pos += 1;
                let mut q = self.parse_unary()?;
                q.val = -q.val;
                Ok(q)
            }
            _ => self.parse_atom(),
        }
    }

    fn parse_atom(&mut self) -> Result<DimQty, &'static str> {
        match self.toks.get(self.pos) {
            Some(Tok::Num { val: n, .. }) => {
                self.pos += 1;
                Ok(DimQty::dimensionless(*n))
            }
            Some(Tok::Ident(name)) => {
                self.pos += 1;
                if let Some(q) = si_unit_lookup(name) {
                    return Ok(q);
                }
                if let Some((v, unit_str, _)) = physical_constant(&name.to_ascii_lowercase()) {
                    let vocab = crate::calc_vocab::VocabChain::english();
                    if let Some(utoks) =
                        crate::calc::tokenize_with_vocab(unit_str, DecimalSep::Dot, &vocab)
                    {
                        let mut sub = DimParser {
                            toks: &utoks,
                            pos: 0,
                        };
                        if let Ok(uq) = sub.parse_add()
                            && sub.pos == utoks.len()
                        {
                            return Ok(DimQty {
                                val: v * uq.val,
                                dims: uq.dims,
                            });
                        }
                    }
                    return Ok(DimQty::dimensionless(v));
                }
                Err("unknown SI unit")
            }
            Some(Tok::LParen) => {
                self.pos += 1;
                let inner = self.parse_add()?;
                if !matches!(self.toks.get(self.pos), Some(Tok::RParen)) {
                    return Err("unclosed '('");
                }
                self.pos += 1;
                Ok(inner)
            }
            _ => Err("expected number or SI unit"),
        }
    }
}

/// Evaluate `dim(...)` / `unit_check(...)` over token slice `tokens`.
pub(crate) fn try_eval_dim_call(
    tokens: &[Tok],
    decimal: DecimalSep,
) -> Option<Result<String, &'static str>> {
    if tokens.len() < 3 {
        return None;
    }
    let Tok::Ident(ref name) = tokens[0] else {
        return None;
    };
    let lower = name.to_ascii_lowercase();
    if !matches!(lower.as_str(), "dim" | "unit_check" | "units") {
        return None;
    }
    if !matches!(tokens.get(1), Some(Tok::LParen)) {
        return None;
    }
    let mut check_pos = 2;
    let _ = cas::collect_paren_arg_slices(tokens, &mut check_pos)?;
    if check_pos != tokens.len() {
        return None;
    }
    let inner = &tokens[2..tokens.len() - 1];
    let mut parser = DimParser {
        toks: inner,
        pos: 0,
    };
    match parser.parse_add() {
        Ok(q) if parser.pos == inner.len() => Some(Ok(q.format_with(decimal))),
        Ok(_) => Some(Err("unexpected trailing tokens in dim()")),
        Err(e) => Some(Err(e)),
    }
}

// ---------------------------------------------------------------------------
// 4. Inline 2D Curve Plotting (`plot(expr, [xmin, xmax])`)
// ---------------------------------------------------------------------------

/// One sampled curve series inside a [`CalcPlot`].
#[derive(Debug, Clone, PartialEq)]
pub struct CalcPlotSeries {
    /// Human-readable label (e.g. `"sin(x)"`).
    pub label: String,
    /// `(x, y)` sample points across `[x_min, x_max]`. Non-finite values are `None` (breaks line).
    pub points: Vec<Option<(f64, f64)>>,
}

/// Sampled 2D function plot emitted by `plot(...)` and rendered in GUI/X11/TUI.
#[derive(Debug, Clone, PartialEq)]
pub struct CalcPlot {
    /// Horizontal variable name (usually `"x"`).
    pub var: String,
    /// Domain bounds `[x_min, x_max]`.
    pub x_min: f64,
    pub x_max: f64,
    /// Auto-scaled codomain bounds `[y_min, y_max]`.
    pub y_min: f64,
    pub y_max: f64,
    /// One or more plotted curve series.
    pub series: Vec<CalcPlotSeries>,
}

const PLOT_SAMPLES: usize = 160;

/// Try evaluating `plot(f1, [f2, ...], [x_min, x_max])` into a [`CalcPlot`].
pub(crate) fn try_eval_plot_call(
    tokens: &[Tok],
    env: &CasEnv<'_>,
    decimal: DecimalSep,
) -> Option<(CalcPlot, String)> {
    if tokens.len() < 3 {
        return None;
    }
    let Tok::Ident(ref name) = tokens[0] else {
        return None;
    };
    if !name.eq_ignore_ascii_case("plot") {
        return None;
    }
    if !matches!(tokens.get(1), Some(Tok::LParen)) {
        return None;
    }
    let mut arg_pos = 2;
    let args = cas::collect_paren_arg_slices(tokens, &mut arg_pos)?;
    if arg_pos != tokens.len() || args.is_empty() {
        return None;
    }
    let empty = BTreeSet::new();
    // Optional trailing numeric bounds `x_min, x_max`.
    let mut x_min = -10.0;
    let mut x_max = 10.0;
    let mut expr_count = args.len();
    if args.len() >= 3 {
        let a = cas::parse_sym_expr(args[args.len() - 2], env, &empty)
            .and_then(|e| evalf_expr(&e))
            .and_then(|e| e.as_f64());
        let b = cas::parse_sym_expr(args[args.len() - 1], env, &empty)
            .and_then(|e| evalf_expr(&e))
            .and_then(|e| e.as_f64());
        if let (Some(lo), Some(hi)) = (a, b)
            && lo.is_finite()
            && hi.is_finite()
        {
            if hi <= lo {
                return None;
            }
            x_min = lo;
            x_max = hi;
            expr_count = args.len() - 2;
        }
    }
    if expr_count == 0 {
        return None;
    }

    let var = String::from("x");
    let mut bound = BTreeSet::new();
    bound.insert(var.clone());

    let mut series = Vec::new();
    let mut all_y = Vec::new();
    for slice in args.iter().take(expr_count) {
        let expr = cas::parse_sym_expr(slice, env, &bound)?;
        let label = expr.format_with(decimal);
        let mut pts = Vec::with_capacity(PLOT_SAMPLES);
        for i in 0..PLOT_SAMPLES {
            let t = i as f64 / (PLOT_SAMPLES - 1) as f64;
            let x = x_min + (x_max - x_min) * t;
            let sub = expr.substitute(&var, &Expr::Float(x));
            let y = evalf_expr(&sub)
                .and_then(|v| v.as_f64())
                .filter(|y| y.is_finite() && y.abs() < 1e9);
            if let Some(yv) = y {
                all_y.push(yv);
                pts.push(Some((x, yv)));
            } else {
                pts.push(None);
            }
        }
        series.push(CalcPlotSeries { label, points: pts });
    }
    if all_y.is_empty() {
        return None;
    }
    all_y.sort_by(|a, b| a.partial_cmp(b).unwrap_or(core::cmp::Ordering::Equal));
    // Clamp extreme asymptote spikes using 2%..98% quantiles when enough points exist.
    let lo_i = if all_y.len() >= 20 {
        all_y.len() / 50
    } else {
        0
    };
    let hi_i = if all_y.len() >= 20 {
        all_y.len() - 1 - all_y.len() / 50
    } else {
        all_y.len() - 1
    };
    let mut y_min = all_y[lo_i];
    let mut y_max = all_y[hi_i];
    if (y_max - y_min).abs() < 1e-12 {
        y_min -= 1.0;
        y_max += 1.0;
    } else {
        let pad = (y_max - y_min) * 0.08;
        y_min -= pad;
        y_max += pad;
    }

    let plot = CalcPlot {
        var,
        x_min,
        x_max,
        y_min,
        y_max,
        series,
    };
    let names = plot
        .series
        .iter()
        .map(|s| s.label.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let badge = format!(
        "plot({names}) [{}, {}]",
        format_number_with(x_min, decimal),
        format_number_with(x_max, decimal)
    );
    Some((plot, badge))
}

/// Render a [`CalcPlot`] into compact Unicode Braille (`U+2800..U+28FF`) rows for TUI display.
pub fn render_plot_braille(plot: &CalcPlot, cols: usize, rows: usize) -> Vec<String> {
    let w_dots = cols.max(12) * 2;
    let h_dots = rows.max(4) * 4;
    let mut grid = vec![0u8; cols.max(12) * rows.max(4)];
    let cw = cols.max(12);
    let ch = rows.max(4);
    let set_dot = |grid: &mut [u8], gx: usize, gy: usize| {
        if gx >= w_dots || gy >= h_dots {
            return;
        }
        let cx = gx / 2;
        let cy = gy / 4;
        let bit = match (gx % 2, gy % 4) {
            (0, 0) => 0x01,
            (0, 1) => 0x02,
            (0, 2) => 0x04,
            (1, 0) => 0x08,
            (1, 1) => 0x10,
            (1, 2) => 0x20,
            (0, 3) => 0x40,
            _ => 0x80,
        };
        grid[cy * cw + cx] |= bit;
    };

    if !(plot.x_min < plot.x_max && plot.y_min < plot.y_max) {
        return Vec::new();
    }
    // Draw x = 0 and y = 0 axes if inside the range.
    if plot.y_min <= 0.0 && plot.y_max >= 0.0 {
        let frac = (plot.y_max - 0.0) / (plot.y_max - plot.y_min);
        let gy = (math::round(frac * (h_dots - 1) as f64) as usize).min(h_dots - 1);
        for gx in (0..w_dots).step_by(2) {
            set_dot(&mut grid, gx, gy);
        }
    }
    if plot.x_min <= 0.0 && plot.x_max >= 0.0 {
        let frac = (0.0 - plot.x_min) / (plot.x_max - plot.x_min);
        let gx = (math::round(frac * (w_dots - 1) as f64) as usize).min(w_dots - 1);
        for gy in (0..h_dots).step_by(2) {
            set_dot(&mut grid, gx, gy);
        }
    }

    // Plot curve points connected with Bresenham segments for continuous steep slopes.
    for s in &plot.series {
        let mut prev: Option<(isize, isize)> = None;
        for pt in &s.points {
            let Some((x, y)) = *pt else {
                prev = None;
                continue;
            };
            if !x.is_finite() || !y.is_finite() || y < plot.y_min || y > plot.y_max {
                prev = None;
                continue;
            }
            let fx = (x - plot.x_min) / (plot.x_max - plot.x_min);
            let fy = (plot.y_max - y) / (plot.y_max - plot.y_min);
            let gx = math::round(fx * (w_dots - 1) as f64) as isize;
            let gy = math::round(fy * (h_dots - 1) as f64) as isize;
            if let Some((lx, ly)) = prev {
                let steps = (gx - lx).abs().max((gy - ly).abs()).max(1);
                for st in 0..=steps {
                    let ix = lx + ((gx - lx) * st) / steps;
                    let iy = ly + ((gy - ly) * st) / steps;
                    if ix >= 0 && iy >= 0 && (ix as usize) < w_dots && (iy as usize) < h_dots {
                        set_dot(&mut grid, ix as usize, iy as usize);
                    }
                }
            } else if gx >= 0 && gy >= 0 && (gx as usize) < w_dots && (gy as usize) < h_dots {
                set_dot(&mut grid, gx as usize, gy as usize);
            }
            prev = Some((gx, gy));
        }
    }

    let mut out = Vec::with_capacity(ch);
    for r in 0..ch {
        let mut line = String::with_capacity(cw * 3);
        for c in 0..cw {
            let bits = grid[r * cw + c];
            if let Some(ch_b) = char::from_u32(0x2800 + bits as u32) {
                line.push(ch_b);
            }
        }
        out.push(line);
    }
    out
}

// ---------------------------------------------------------------------------
// 5. Step-by-Step Symbolic Derivations (`steps(...)`)
// ---------------------------------------------------------------------------

/// Try evaluating `steps(diff|integrate|solve|factor|rref ...)`.
pub(crate) fn try_eval_steps_call(
    tokens: &[Tok],
    env: &CasEnv<'_>,
    decimal: DecimalSep,
) -> Option<String> {
    if tokens.len() < 4 {
        return None;
    }
    let Tok::Ident(ref outer) = tokens[0] else {
        return None;
    };
    if !outer.eq_ignore_ascii_case("steps") {
        return None;
    }
    if !matches!(tokens.get(1), Some(Tok::LParen)) {
        return None;
    }
    let mut outer_pos = 2;
    let _ = cas::collect_paren_arg_slices(tokens, &mut outer_pos)?;
    if outer_pos != tokens.len() {
        return None;
    }
    let inner = &tokens[2..tokens.len() - 1];
    let Tok::Ident(inner_fn) = inner.first()? else {
        return None;
    };
    if !matches!(inner.get(1), Some(Tok::LParen)) {
        return None;
    }
    let lower = inner_fn.to_ascii_lowercase();
    let canon = cas::canonical_cas_fn(&lower)?;
    let mut arg_pos = 2;
    let args = cas::collect_paren_arg_slices(inner, &mut arg_pos)?;
    if arg_pos != inner.len() {
        return None;
    }
    let empty = BTreeSet::new();

    match canon {
        "diff" => {
            if args.is_empty() || args.len() > 2 {
                return None;
            }
            let var = if args.len() == 2 {
                match args[1] {
                    [Tok::Ident(v)] => v.to_ascii_lowercase(),
                    _ => return None,
                }
            } else {
                String::from("x")
            };
            let mut b = BTreeSet::new();
            b.insert(var.clone());
            let expr = cas::parse_sym_expr(args[0], env, &b)?;
            let mut notes = Vec::new();
            explain_diff(&expr, &var, decimal, &mut notes, 0);
            let final_res = simplify(calculus::diff(&expr, &var));
            notes.push(format!("⇒ {}", final_res.format_with(decimal)));
            Some(notes.join(" | "))
        }
        "integrate" => {
            if args.is_empty() || args.len() > 4 || args.len() == 3 {
                return None;
            }
            let var = if args.len() >= 2 {
                match args[1] {
                    [Tok::Ident(v)] => v.to_ascii_lowercase(),
                    _ => return None,
                }
            } else {
                String::from("x")
            };
            let mut b = BTreeSet::new();
            b.insert(var.clone());
            let expr = cas::parse_sym_expr(args[0], env, &b)?;
            let anti = simplify(calculus::integrate(&expr, &var)?);
            if args.len() == 4 {
                let lo = cas::parse_sym_expr(args[2], env, &empty)?;
                let hi = cas::parse_sym_expr(args[3], env, &empty)?;
                let def = simplify(Expr::Add(vec![
                    anti.substitute(&var, &hi),
                    Expr::Mul(vec![Expr::Rat(Rat::NEG_ONE), anti.substitute(&var, &lo)]),
                ]));
                Some(format!(
                    "1) F({var}) = {} | 2) F({}) − F({}) | ⇒ {}",
                    anti.format_with(decimal),
                    hi.format_with(decimal),
                    lo.format_with(decimal),
                    def.format_with(decimal)
                ))
            } else {
                Some(format!(
                    "1) antiderivative of {} wrt {var} | ⇒ {} + C",
                    expr.format_with(decimal),
                    anti.format_with(decimal)
                ))
            }
        }
        "factor" => {
            let expr = cas::parse_sym_expr(args.first()?, env, &empty)?;
            let factored = poly::factor_expr(expr.clone());
            Some(format!(
                "1) {} | 2) factor over ℤ/ℚ | ⇒ {}",
                expr.format_with(decimal),
                factored.format_with(decimal)
            ))
        }
        "solve" => {
            if args.is_empty() || args.len() > 2 {
                return None;
            }
            let var = if args.len() == 2 {
                match args[1] {
                    [Tok::Ident(v)] => v.to_ascii_lowercase(),
                    _ => return None,
                }
            } else {
                String::from("x")
            };
            let mut b = BTreeSet::new();
            b.insert(var.clone());
            let expr = cas::parse_sym_expr(args[0], env, &b)?;
            let sols = calculus::solve_single(&expr, &var)?;
            Some(format!(
                "1) rewrite {} = 0 | 2) isolate {var} | ⇒ {}",
                expr.format_with(decimal),
                sols.format_with(decimal)
            ))
        }
        "rref" => {
            let mat = cas::parse_sym_expr(args.first()?, env, &empty)?;
            let Expr::Mat(ref rows) = mat else {
                return None;
            };
            let reduced = Expr::Mat(linalg::rref(rows)?);
            Some(format!(
                "1) Gaussian elimination (pivot & clear) | ⇒ {}",
                reduced.format_with(decimal)
            ))
        }
        _ => None,
    }
}

fn explain_diff(expr: &Expr, var: &str, decimal: DecimalSep, out: &mut Vec<String>, depth: usize) {
    if depth >= 3 || out.len() >= 4 {
        return;
    }
    match expr {
        Expr::Add(terms) => {
            out.push(format!("sum rule ({} terms)", terms.len()));
            if let Some(first) = terms.first() {
                explain_diff(first, var, decimal, out, depth + 1);
            }
        }
        Expr::Mul(factors) if factors.len() >= 2 => {
            out.push(String::from("product rule: (u·v)' = u'v + uv'"));
        }
        Expr::Pow(base, exp) => {
            if matches!(exp.as_ref(), Expr::Rat(_)) {
                out.push(format!(
                    "power rule: d/d{var}({}) = {}·{}^({})",
                    expr.format_with(decimal),
                    exp.format_with(decimal),
                    base.format_with(decimal),
                    simplify(Expr::Add(vec![(**exp).clone(), Expr::Rat(Rat::NEG_ONE)]))
                        .format_with(decimal)
                ));
            } else {
                out.push(String::from("generalized power rule"));
            }
        }
        Expr::Call(fname, _) => {
            out.push(format!("chain rule on {fname}(·)"));
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// 6. UX Helpers: Matching Brackets, Autocomplete, Signature Hints, LaTeX
// ---------------------------------------------------------------------------

/// Return `(open_char_idx, close_char_idx)` when the caret sits on or immediately after
/// a matching `(`, `)`, `[`, `]`, `{`, or `}`.
pub fn matching_bracket(text: &str, caret_chars: usize) -> Option<(usize, usize)> {
    let chars: Vec<char> = text.chars().collect();
    // Matching nested brackets properly: `([)]` must not match.
    let probe = |idx: usize| -> Option<(usize, usize)> {
        let ch = *chars.get(idx)?;
        match ch {
            '(' | '[' | '{' => {
                let mut stack = alloc::vec![ch];
                for (i, &c) in chars.iter().enumerate().skip(idx + 1) {
                    match c {
                        '(' | '[' | '{' => stack.push(c),
                        ')' | ']' | '}' => {
                            let expected = match stack.pop()? {
                                '(' => ')',
                                '[' => ']',
                                _ => '}',
                            };
                            if c != expected {
                                return None;
                            }
                            if stack.is_empty() {
                                return Some((idx, i));
                            }
                        }
                        _ => {}
                    }
                }
                None
            }
            ')' | ']' | '}' => {
                let mut stack = alloc::vec![ch];
                for i in (0..idx).rev() {
                    let c = chars[i];
                    match c {
                        ')' | ']' | '}' => stack.push(c),
                        '(' | '[' | '{' => {
                            let expected = match stack.pop()? {
                                ')' => '(',
                                ']' => '[',
                                _ => '{',
                            };
                            if c != expected {
                                return None;
                            }
                            if stack.is_empty() {
                                return Some((i, idx));
                            }
                        }
                        _ => {}
                    }
                }
                None
            }
            _ => None,
        }
    };
    if caret_chars > 0
        && let Some(pair) = probe(caret_chars - 1)
    {
        return Some(pair);
    }
    probe(caret_chars)
}

/// Signature hints for popular CAS commands displayed in the CAS footer while typing.
const CAS_SIGNATURES: &[(&str, &str)] = &[
    ("diff", "diff(expr, x[, n])"),
    ("integrate", "integrate(expr, x[, a, b])"),
    ("limit", "limit(expr, x, target[, '+'|'-'])"),
    ("taylor", "taylor(expr, x, x0, order)"),
    ("solve", "solve(expr, x) or solve([eq1, eq2], [x, y])"),
    ("nsolve", "nsolve(expr, x, guess)"),
    ("dsolve", "dsolve(ode, y, x)"),
    ("factor", "factor(expr)"),
    ("expand", "expand(expr)"),
    ("simplify", "simplify(expr)"),
    ("ratsimp", "ratsimp(expr)"),
    ("radsimp", "radsimp(expr)"),
    ("apart", "apart(expr, x)"),
    ("together", "together(expr)"),
    ("equiv", "equiv(expr1, expr2)"),
    ("laplace", "laplace(expr, t, s)"),
    ("ilaplace", "ilaplace(expr, s, t)"),
    ("plot", "plot(expr1[, expr2, ...], x_min, x_max)"),
    ("steps", "steps(diff|integrate|solve|factor|rref ...)"),
    ("dim", "dim(expr with SI units)"),
    ("det", "det([[a, b], [c, d]])"),
    ("inv", "inv(matrix)"),
    ("rref", "rref(matrix)"),
    ("eigenvals", "eigenvals(matrix)"),
    ("eigenvecs", "eigenvecs(matrix)"),
    ("lu", "lu(matrix)"),
    ("qr", "qr(matrix)"),
    ("cholesky", "cholesky(matrix)"),
    ("gramschmidt", "gramschmidt(matrix)"),
    ("minimize", "minimize(expr, x, a, b)"),
    ("maximize", "maximize(expr, x, a, b)"),
    ("tangent", "tangent(expr, x, x0)"),
    ("extrema", "extrema(expr, x)"),
    ("arclength", "arclength(expr, x, a, b)"),
    ("wronskian", "wronskian([f1, f2], x)"),
    ("divergence", "divergence([Fx, Fy, Fz], [x, y, z])"),
    ("curl", "curl([Fx, Fy, Fz], [x, y, z])"),
    ("laplacian", "laplacian(expr, [x, y, z])"),
    ("pade", "pade(expr, x, m, n)"),
    ("modpow", "modpow(base, exp, mod)"),
    ("polyegcd", "polyegcd(p, q, x)"),
    ("resultant", "resultant(p, q, x)"),
    ("discriminant", "discriminant(p, x)"),
    ("constants", "constants()"),
    ("c_light", "299792458 m/s"),
    ("g_grav", "6.67430e-11 m^3/(kg*s^2)"),
    ("h_planck", "6.62607015e-34 J*s"),
    ("hbar", "1.054571817e-34 J*s"),
    ("k_b", "1.380649e-23 J/K"),
    ("n_a", "6.02214076e23 1/mol"),
    ("r_gas", "8.314462618 J/(mol*K)"),
    ("e_charge", "1.602176634e-19 C"),
    ("g0", "9.80665 m/s^2"),
];

/// Return the enclosing CAS function's signature hint at `caret_chars`, if any.
pub fn cas_signature_hint(text: &str, caret_chars: usize) -> Option<&'static str> {
    let chars: Vec<char> = text.chars().collect();
    let end = caret_chars.min(chars.len());
    let mut depth = 0i32;
    let mut open_pos = None;
    for i in (0..end).rev() {
        match chars[i] {
            ')' => depth += 1,
            '(' => {
                if depth == 0 {
                    open_pos = Some(i);
                    break;
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    let idx = open_pos?;
    let mut start = idx;
    while start > 0 && (chars[start - 1].is_ascii_alphanumeric() || chars[start - 1] == '_') {
        start -= 1;
    }
    let ident: String = chars[start..idx].iter().collect();
    let lower = ident.to_ascii_lowercase();
    let canon = cas::canonical_cas_fn(&lower).unwrap_or(lower.as_str());
    CAS_SIGNATURES
        .iter()
        .find(|(name, _)| *name == canon)
        .map(|(_, sig)| *sig)
}

/// Return matching CAS commands, constants, and sheet-defined identifiers for `prefix`.
pub fn cas_autocomplete_candidates(prefix: &str, sheet_text: &str) -> Vec<(String, &'static str)> {
    let lower = prefix.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();

    // User-defined vars/functions declared on earlier lines in the sheet.
    for line in sheet_text.lines() {
        let code = line.split("//").next().unwrap_or(line);
        if let Some((lhs, rhs)) = code.split_once('=')
            && !rhs.starts_with('=')
            && !lhs.ends_with(['!', '<', '>', '+', '-', '*', '/', '^'])
        {
            let name = lhs.split('(').next().unwrap_or("").trim();
            let name = name.strip_prefix("fn ").map(str::trim).unwrap_or(name);
            if !name.is_empty()
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                && name.to_ascii_lowercase().starts_with(&lower)
                && seen.insert(name.to_ascii_lowercase())
            {
                let tag = if lhs.contains('(') { "fn" } else { "var" };
                out.push((name.to_string(), tag));
            }
        }
    }

    for &(name, sig) in CAS_SIGNATURES {
        if name.starts_with(&lower) && seen.insert(name.to_string()) {
            out.push((name.to_string(), sig));
        }
    }
    out.truncate(12);
    out
}

/// Export an evaluated [`CalcSheet`] as LaTeX (`$...$` for single line, `aligned` block for multi-line).
pub fn sheet_to_latex(sheet: &CalcSheet) -> String {
    let mut rows = Vec::new();
    for line in &sheet.lines {
        let expr = line.expr.split("//").next().unwrap_or(&line.expr).trim();
        let expr = expr.split('#').next().unwrap_or(expr).trim();
        if expr.is_empty() || line.result.is_empty() {
            continue;
        }
        let expr_tex = expr_str_to_latex(expr);
        let res_tex = expr_str_to_latex(&line.result);
        let is_assign = expr.split_once('=').is_some_and(|(lhs, rhs)| {
            !rhs.starts_with('=') && !lhs.ends_with(['!', '<', '>', '=', '+', '-', '*', '/', '^'])
        });
        if is_assign {
            rows.push(format!("{expr_tex} \\quad ({res_tex})"));
        } else {
            rows.push(format!("{expr_tex} &= {res_tex}"));
        }
    }
    if rows.is_empty() {
        if sheet.last_value.is_empty() {
            String::new()
        } else {
            format!("${}$", expr_str_to_latex(&sheet.last_value))
        }
    } else if rows.len() == 1 {
        let one = rows[0].replace(" &= ", " = ");
        format!("${one}$")
    } else {
        format!(
            "$$\n\\begin{{aligned}}\n{}\n\\end{{aligned}}\n$$",
            rows.join(" \\\\\n")
        )
    }
}

fn expr_str_to_latex(raw: &str) -> String {
    let vocab = crate::calc_vocab::VocabChain::english();
    let vars = BTreeMap::new();
    let fns = BTreeMap::new();
    let env = CasEnv {
        vars: &vars,
        fns: &fns,
        ans: None,
        line_vals: &[],
        decimal: DecimalSep::Dot,
        vocab: &vocab,
    };
    if let Some(tokens) = crate::calc::tokenize_with_vocab(raw, DecimalSep::Dot, &vocab) {
        let empty = BTreeSet::new();
        if let Some(expr) = cas::parse_sym_expr(&tokens, &env, &empty) {
            return expr.to_latex();
        }
    }
    // Fallback: replace only whole-word identifiers so `api` never becomes `a\pi`.
    let mut out = String::with_capacity(raw.len());
    let mut word = String::new();
    let flush_word = |w: &mut String, dst: &mut String| {
        match w.as_str() {
            "pi" => dst.push_str("\\pi"),
            "sqrt" => dst.push_str("\\sqrt"),
            other => dst.push_str(other),
        }
        w.clear();
    };
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            word.push(ch);
        } else {
            if !word.is_empty() {
                flush_word(&mut word, &mut out);
            }
            if ch == '*' {
                out.push_str(" \\cdot ");
            } else {
                out.push(ch);
            }
        }
    }
    if !word.is_empty() {
        flush_word(&mut word, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn currency_table_parses_and_converts() {
        let json =
            r#"{ "base": "USD", "updated_unix": 1700000000, "rates": { "BRL": 5.5, "EUR": 0.9 } }"#;
        let tbl = CurrencyTable::parse_json(json).expect("parse currencies");
        assert_eq!(tbl.base, "USD");
        assert_eq!(tbl.updated_unix, 1_700_000_000);
        let (out, raw) =
            try_eval_currency_line("100 USD to BRL", DecimalSep::Dot, &tbl).expect("usd->brl");
        assert!((raw - 550.0).abs() < 1e-6);
        assert_eq!(out, "550 BRL");
        let (eur_brl, _) =
            try_eval_currency_line("90 EUR em BRL", DecimalSep::Comma, &tbl).expect("eur->brl");
        assert_eq!(eur_brl, "550 BRL");
        assert!(try_eval_currency_line("1.5 USD to BRL", DecimalSep::Comma, &tbl).is_none());
        assert!(try_eval_currency_line("1,5 USD to BRL", DecimalSep::Dot, &tbl).is_none());
    }

    #[test]
    fn dim_preserves_constant_units_and_latex_keeps_whole_words() {
        let vocab = crate::calc_vocab::VocabChain::english();
        let toks =
            crate::calc::tokenize_with_vocab("dim(c_light)", DecimalSep::Dot, &vocab).unwrap();
        let res = try_eval_dim_call(&toks, DecimalSep::Dot).unwrap().unwrap();
        assert!(res.contains("m·s^-1"), "expected velocity units, got {res}");

        let rev_plot =
            crate::calc::tokenize_with_vocab("plot(sin(x), 2, 1)", DecimalSep::Dot, &vocab)
                .unwrap();
        let env = CasEnv {
            vars: &BTreeMap::new(),
            fns: &BTreeMap::new(),
            ans: None,
            line_vals: &[],
            decimal: DecimalSep::Dot,
            vocab: &vocab,
        };
        assert!(try_eval_plot_call(&rev_plot, &env, DecimalSep::Dot).is_none());

        assert_eq!(expr_str_to_latex("api + pi"), "api + \\pi");
        assert_eq!(expr_str_to_latex("pixel * 2"), "2 \\cdot pixel");
        assert_eq!(expr_str_to_latex("api = pixel * 2"), "api = 2 \\cdot pixel");
        assert_eq!(expr_str_to_latex("api + pi *"), "api + \\pi  \\cdot ");

        let zero_span = CalcPlot {
            var: String::from("x"),
            x_min: 1.0,
            x_max: 1.0,
            y_min: 0.0,
            y_max: 0.0,
            series: Vec::new(),
        };
        assert!(render_plot_braille(&zero_span, 20, 6).is_empty());
    }

    #[test]
    fn physical_constants_and_dim_algebra_work() {
        let (c, unit, _) = physical_constant("c_light").expect("c_light");
        assert_eq!(c, 299_792_458.0);
        assert_eq!(unit, "m/s");

        let toks = crate::calc::tokenize_with_vocab(
            "dim(5 kg * 2 m / s^2)",
            DecimalSep::Dot,
            &crate::calc_vocab::VocabChain::english(),
        )
        .unwrap();
        let res = try_eval_dim_call(&toks, DecimalSep::Dot)
            .expect("dim call")
            .expect("ok");
        assert!(res.starts_with("10 N"), "{res}");
    }

    #[test]
    fn plot_and_braille_renderer_and_steps_work() {
        let vocab = crate::calc_vocab::VocabChain::english();
        let vars = BTreeMap::new();
        let fns = BTreeMap::new();
        let env = CasEnv {
            vars: &vars,
            fns: &fns,
            ans: None,
            line_vals: &[],
            decimal: DecimalSep::Dot,
            vocab: &vocab,
        };
        let toks =
            crate::calc::tokenize_with_vocab("plot(sin(x), -3.14, 3.14)", DecimalSep::Dot, &vocab)
                .unwrap();
        let (plot, badge) = try_eval_plot_call(&toks, &env, DecimalSep::Dot).expect("plot call");
        assert_eq!(plot.series.len(), 1);
        assert!(badge.contains("sin"), "{badge}");
        let braille = render_plot_braille(&plot, 24, 6);
        assert_eq!(braille.len(), 6);
        assert!(braille.iter().any(|l| l.chars().any(|c| c != '\u{2800}')));

        let step_toks =
            crate::calc::tokenize_with_vocab("steps(diff(x^3, x))", DecimalSep::Dot, &vocab)
                .unwrap();
        let steps = try_eval_steps_call(&step_toks, &env, DecimalSep::Dot).expect("steps call");
        assert!(steps.contains("power rule"), "{steps}");
        assert!(steps.contains("3*x^2") || steps.contains("3x^2"), "{steps}");
    }

    #[test]
    fn matching_bracket_autocomplete_and_signature_hints_work() {
        assert_eq!(matching_bracket("sin(x + (1))", 4), Some((3, 11)));
        assert_eq!(matching_bracket("sin(x + (1))", 12), Some((3, 11)));
        assert_eq!(matching_bracket("[[1, 2]]", 1), Some((0, 7)));

        assert_eq!(
            cas_signature_hint("integrate(x^2, ", 15),
            Some("integrate(expr, x[, a, b])")
        );
        let cands = cas_autocomplete_candidates("pre", "preco_final(v) = v * 2\npre");
        assert!(
            cands
                .iter()
                .any(|(n, tag)| n == "preco_final" && *tag == "fn")
        );
    }
}
