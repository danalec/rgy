// SPDX-License-Identifier: AGPL-3.0-only

//! Extended CAS utilities (`no_std` + `alloc`, zero external crates):

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::calc::{CalcSheet, DecimalSep, Tok, format_number_with, math};
use crate::cas::{self, CasEnv, Expr, Rat, calculus, evalf_expr, linalg, poly, simplify};

/// Offline currency exchange rate table loaded from `currencies.json` (zero network I/O).
#[derive(Debug, Clone, PartialEq)]
pub struct CurrencyTable {
    pub base: String,
    pub updated_unix: u64,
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

/// Look up an offline SI physical constant by unambiguous scientific name.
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

/// Kind of plot carried by [`CalcPlot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CalcPlotKind {
    #[default]
    Cartesian,
    Polar,
    Parametric,
    Surface3D,
}

/// Sampled 3D surface mesh `z = f(x, y)` on a regular `(cols × rows)` grid.
#[derive(Debug, Clone, PartialEq)]
pub struct CalcPlot3D {
    pub x_min: f64,
    pub x_max: f64,
    pub y_min: f64,
    pub y_max: f64,
    pub z_min: f64,
    pub z_max: f64,
    pub cols: usize,
    pub rows: usize,
    pub heights: Vec<Option<f64>>,
    pub label: String,
}

/// Interactive camera / viewport transform for the CAS plot canvas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlotViewState {
    pub pan_x: f64,
    pub pan_y: f64,
    pub zoom: f64,
    pub yaw: f64,
    pub pitch: f64,
    pub cam_dist: f64,
}

impl Default for PlotViewState {
    fn default() -> Self {
        Self {
            pan_x: 0.0,
            pan_y: 0.0,
            zoom: 1.0,
            yaw: 0.72,
            pitch: 0.48,
            cam_dist: 3.1,
        }
    }
}

/// Nearest curve sample snapped by hovering inside a 2D plot.
#[derive(Debug, Clone, PartialEq)]
pub struct PlotSnap {
    pub series_index: usize,
    pub label: String,
    pub x: f64,
    pub y: f64,
    pub slope: Option<f64>,
    pub px: f64,
    pub py: f64,
}

/// One sampled curve series inside a [`CalcPlot`].
#[derive(Debug, Clone, PartialEq)]
pub struct CalcPlotSeries {
    pub label: String,
    pub points: Vec<Option<(f64, f64)>>,
}

/// Sampled 2D/3D plot emitted by `plot(...)`, `polar(...)`, `param(...)`, or `plot3d(...)`.
#[derive(Debug, Clone, PartialEq)]
pub struct CalcPlot {
    pub kind: CalcPlotKind,
    pub var: String,
    pub x_min: f64,
    pub x_max: f64,
    pub y_min: f64,
    pub y_max: f64,
    pub series: Vec<CalcPlotSeries>,
    pub surface: Option<CalcPlot3D>,
    pub prefer_pi_ticks: bool,
}

impl CalcPlot {
    /// Effective 2D viewport bounds after applying interactive pan and zoom.
    pub fn view_bounds(&self, view: PlotViewState) -> (f64, f64, f64, f64) {
        let zoom = view.zoom.clamp(0.05, 50.0);
        // The share of the range that lies outside the viewport, on each side: none at zoom 1.
        let outside = 0.5 - 0.5 / zoom;
        let grow = |lo: f64, hi: f64, pan: f64| {
            let span = hi - lo;
            let left = lo + span * outside + pan;
            (left, left + span / zoom)
        };
        let (x_min, x_max) = grow(self.x_min, self.x_max, view.pan_x);
        let (y_min, y_max) = grow(self.y_min, self.y_max, view.pan_y);
        (x_min, x_max, y_min, y_max)
    }

    /// True if segment `(p0, p1)` jumps across a vertical asymptote and should break.
    pub fn is_asymptote_break(p0: (f64, f64), p1: (f64, f64), y_min: f64, y_max: f64) -> bool {
        let span = (y_max - y_min).abs().max(1e-9);
        let limit = span * 6.0;
        let mid = (y_min + y_max) * 0.5;
        if (p0.1 - mid).abs() > limit || (p1.1 - mid).abs() > limit {
            return true;
        }
        let dy = (p1.1 - p0.1).abs();
        let sign_flip = (p0.1 < 0.0 && p1.1 > 0.0) || (p0.1 > 0.0 && p1.1 < 0.0);
        sign_flip && dy > span * 0.72
    }

    /// Find the closest 2D sample point within `max_dist_px` of `(hx, hy)` inside `w × h`.
    pub fn snap_nearest(
        &self,
        view: PlotViewState,
        hx: f64,
        hy: f64,
        w: f64,
        h: f64,
        max_dist_px: f64,
    ) -> Option<PlotSnap> {
        if self.kind == CalcPlotKind::Surface3D || w <= 2.0 || h <= 2.0 {
            return None;
        }
        let (x_min, x_max, y_min, y_max) = self.view_bounds(view);
        if !(x_min < x_max && y_min < y_max) {
            return None;
        }
        let mut best: Option<(f64, PlotSnap)> = None;
        let max_d2 = max_dist_px * max_dist_px;
        for (si, s) in self.series.iter().enumerate() {
            for (i, pt) in s.points.iter().enumerate() {
                let Some((x, y)) = *pt else { continue };
                if !x.is_finite() || !y.is_finite() {
                    continue;
                }
                let px = ((x - x_min) / (x_max - x_min)) * (w - 1.0);
                let py = ((y_max - y) / (y_max - y_min)) * (h - 1.0);
                if px < -4.0 || px > w + 4.0 || py < -4.0 || py > h + 4.0 {
                    continue;
                }
                let dx = px - hx;
                let dy = py - hy;
                let d2 = dx * dx + dy * dy;
                if d2 > max_d2 {
                    continue;
                }
                if best.as_ref().is_none_or(|(bd2, _)| d2 < *bd2) {
                    let slope = if self.kind == CalcPlotKind::Cartesian {
                        let prev = i
                            .checked_sub(1)
                            .and_then(|k| s.points.get(k).copied().flatten());
                        let next = s.points.get(i + 1).copied().flatten();
                        match (prev, next) {
                            (Some((x0, y0)), Some((x1, y1)))
                                if (x1 - x0).abs() > 1e-12
                                    && !Self::is_asymptote_break(
                                        (x0, y0),
                                        (x1, y1),
                                        y_min,
                                        y_max,
                                    ) =>
                            {
                                Some((y1 - y0) / (x1 - x0))
                            }
                            (Some((x0, y0)), _)
                                if (x - x0).abs() > 1e-12
                                    && !Self::is_asymptote_break(
                                        (x0, y0),
                                        (x, y),
                                        y_min,
                                        y_max,
                                    ) =>
                            {
                                Some((y - y0) / (x - x0))
                            }
                            (_, Some((x1, y1)))
                                if (x1 - x).abs() > 1e-12
                                    && !Self::is_asymptote_break(
                                        (x, y),
                                        (x1, y1),
                                        y_min,
                                        y_max,
                                    ) =>
                            {
                                Some((y1 - y) / (x1 - x))
                            }
                            _ => None,
                        }
                    } else {
                        None
                    };
                    best = Some((
                        d2,
                        PlotSnap {
                            series_index: si,
                            label: s.label.clone(),
                            x,
                            y,
                            slope,
                            px,
                            py,
                        },
                    ));
                }
            }
        }
        best.map(|(_, snap)| snap)
    }
}

/// Generate clean axis ticks `(value, label)` using π fractions or `1/2/5 × 10ⁿ` steps.
pub fn nice_ticks(min: f64, max: f64, max_ticks: usize, pi_mode: bool) -> Vec<(f64, String)> {
    if !(min.is_finite() && max.is_finite() && max > min) || max_ticks < 2 {
        return Vec::new();
    }
    let span = max - min;
    if !span.is_finite() {
        return Vec::new();
    }
    if pi_mode {
        let half_pi = math::PI * 0.5;
        let units = span / half_pi;
        let step_mul = if units <= 5.5 {
            1.0
        } else if units <= 11.0 {
            2.0
        } else if units <= 22.0 {
            4.0
        } else {
            0.0
        };
        if step_mul > 0.0 {
            let step = half_pi * step_mul;
            let k_start = math::ceil(min / step) as i64;
            let k_end = math::floor(max / step) as i64;
            let mut out = Vec::new();
            for k in k_start..=k_end {
                let val = (k as f64) * step;
                let lbl = format_pi_multiple(k, step_mul as i64);
                out.push((val, lbl));
            }
            if out.len() >= 2 && out.len() <= max_ticks + 2 {
                return out;
            }
        }
    }
    let raw_step = span / (max_ticks.saturating_sub(1).max(1) as f64);
    let exp = math::floor(math::log10(raw_step));
    if !exp.is_finite() {
        return Vec::new();
    }
    let Some(mag) = pow10(exp as i32) else {
        return Vec::new();
    };
    let norm = raw_step / mag;
    let nice = if norm <= 1.2 {
        1.0
    } else if norm <= 2.5 {
        2.0
    } else if norm <= 6.0 {
        5.0
    } else {
        10.0
    };
    let step = nice * mag;
    if !(step.is_finite() && step > 0.0) {
        return Vec::new();
    }
    let k_start = math::ceil((min - step * 1e-6) / step) as i64;
    let k_end = math::floor((max + step * 1e-6) / step) as i64;
    let mut out = Vec::new();
    let count = k_end.saturating_sub(k_start).saturating_add(1).clamp(0, 32);
    for i in 0..count {
        let k = k_start.saturating_add(i);
        let val = if k == 0 { 0.0 } else { (k as f64) * step };
        out.push((val, format_tick_num(val, step)));
    }
    out
}

/// The label of a tick a `step` from its neighbours: a short decimal while that stays short (`0.25`, `1500`), and the exponential form when it would not
fn format_tick_num(val: f64, step: f64) -> String {
    if val.abs() < step * 1e-6 {
        return String::from("0");
    }
    // Digits after the point the step is worth: `5e-6` is worth 6, `2e307` is worth -307.
    let places = -math::floor(math::log10(step));
    // Digits before the point the value has.
    let size = math::floor(math::log10(val.abs()));
    if places.is_finite() && size.is_finite() && places <= 6.0 && size < 7.0 {
        let decimals = places.max(0.0) as usize;
        let s = format!("{val:.decimals$}");
        if decimals > 0 {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s
        }
    } else {
        // One digit for the size of the value, and one more for each place the step is worth below that size.
        let digits = (1.0 + (places + size).max(0.0)).clamp(1.0, 17.0) as usize;
        let s = format!("{val:.*e}", digits - 1);
        // `1.0e-8` says what `1e-8` says.
        match s.find(".0e") {
            Some(at) => format!("{}{}", &s[..at], &s[at + 2..]),
            None => s,
        }
    }
}

/// `10` to an integer power, as far as the number line holds it (`10^-323` to `10^308`).
fn pow10(exp: i32) -> Option<f64> {
    if !(-323..=308).contains(&exp) {
        return None;
    }
    let top = exp.max(-308);
    let whole = math::powf(10.0, top as f64)?;
    if top == exp {
        return (whole.is_finite() && whole > 0.0).then_some(whole);
    }
    let rest = math::powf(10.0, (exp - top) as f64)?;
    let value = whole * rest;
    (value.is_finite() && value > 0.0).then_some(value)
}

fn format_pi_multiple(k: i64, step_mul: i64) -> String {
    if k == 0 {
        return String::from("0");
    }
    let num = k.saturating_mul(step_mul);
    let sign = if num < 0 { "-" } else { "" };
    let abs_num = num.unsigned_abs();
    if abs_num.is_multiple_of(2) {
        let whole = abs_num / 2;
        if whole == 1 {
            format!("{sign}π")
        } else {
            format!("{sign}{whole}π")
        }
    } else if abs_num == 1 {
        format!("{sign}π/2")
    } else {
        format!("{sign}{abs_num}π/2")
    }
}

const PLOT_SAMPLES: usize = 320;
const PARAM_SAMPLES: usize = 360;
const SURF_GRID: usize = 32;

fn has_trig_label(label: &str) -> bool {
    let low = label.to_ascii_lowercase();
    low.contains("sin")
        || low.contains("cos")
        || low.contains("tan")
        || low.contains("sec")
        || low.contains("csc")
        || low.contains("cot")
}

fn is_pi_like_span(x_min: f64, x_max: f64) -> bool {
    let half_pi = math::PI * 0.5;
    let lo_r = x_min / half_pi;
    let hi_r = x_max / half_pi;
    let span_r = (x_max - x_min) / half_pi;
    (1.5..=20.0).contains(&span_r)
        && (lo_r - math::round(lo_r)).abs() < 0.08
        && (hi_r - math::round(hi_r)).abs() < 0.08
}

fn pad_range(all_v: &mut [f64], clamp_quantiles: bool) -> (f64, f64) {
    all_v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(core::cmp::Ordering::Equal));
    let lo_i = if clamp_quantiles && all_v.len() >= 20 {
        all_v.len() / 50
    } else {
        0
    };
    let hi_i = if clamp_quantiles && all_v.len() >= 20 {
        all_v.len() - 1 - all_v.len() / 50
    } else {
        all_v.len() - 1
    };
    let mut lo = all_v[lo_i];
    let mut hi = all_v[hi_i];
    // A span that is rounding noise next to the values gets a unit of room on each side.
    let noise = 1e-12 * lo.abs().max(hi.abs()).min(1.0);
    if hi - lo <= noise {
        lo -= 1.0;
        hi += 1.0;
    } else {
        let pad = (hi - lo) * 0.08;
        lo -= pad;
        hi += pad;
    }
    (lo, hi)
}

/// Why a plot call that is well formed cannot be drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlotRefusal {
    /// The arguments do not fit the plot's signature: a `param` whose expressions are not pairs, or a `plot3d` with a number of arguments it does not take.
    Arguments,
    Reversed,
    /// The range is too narrow to be sampled at that size: the samples would not be distinct numbers (`plot(x, 2e17, 2e17 + 30)`).
    TooNarrow,
    TooWide,
    /// No sample of the curve is a value the picture holds: the function has no value in the range, or its values are past the plot's `1e9`.
    NothingToDraw,
}

/// What trying a plot call came to.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PlotCall {
    /// Not a plot call these extras can answer, because it is not one or because one of its expressions is not an expression.
    NotPlotted,
    Refused(PlotRefusal),
    /// The plot, and the badge that names it. The pair is boxed: the other two variants carry nothing, and a plot is two hundred bytes.
    Plotted(Box<(CalcPlot, String)>),
}

/// The space a non-negative number keeps to the next number of its size.
fn space_at(magnitude: f64) -> f64 {
    let next = magnitude.next_up();
    if next.is_finite() {
        next - magnitude
    } else {
        magnitude - magnitude.next_down()
    }
}

/// Check that a sampler of `samples` points can walk from `lo` to `hi`.
fn walkable_range(lo: f64, hi: f64, samples: usize) -> Result<(), PlotRefusal> {
    if hi <= lo {
        return Err(PlotRefusal::Reversed);
    }
    let span = hi - lo;
    if !span.is_finite() {
        return Err(PlotRefusal::TooWide);
    }
    let step = span / (samples.max(2) - 1) as f64;
    if step < 2.0 * space_at(lo.abs().max(hi.abs())) {
        return Err(PlotRefusal::TooNarrow);
    }
    Ok(())
}

/// Try evaluating `plot(...)`, `polar(...)`, `param(...)`, or `plot3d(...)` into a [`CalcPlot`].
pub(crate) fn try_eval_plot_call(
    tokens: &[Tok],
    env: &CasEnv<'_>,
    decimal: DecimalSep,
) -> PlotCall {
    if tokens.len() < 3 {
        return PlotCall::NotPlotted;
    }
    let Tok::Ident(ref name) = tokens[0] else {
        return PlotCall::NotPlotted;
    };
    let lower = name.to_ascii_lowercase();
    if !matches!(lower.as_str(), "plot" | "polar" | "param" | "plot3d") {
        return PlotCall::NotPlotted;
    }
    if !matches!(tokens.get(1), Some(Tok::LParen)) {
        return PlotCall::NotPlotted;
    }
    let mut arg_pos = 2;
    let Some(args) = cas::collect_paren_arg_slices(tokens, &mut arg_pos) else {
        return PlotCall::NotPlotted;
    };
    if arg_pos != tokens.len() || args.is_empty() {
        return PlotCall::NotPlotted;
    }
    match lower.as_str() {
        "polar" => eval_polar_plot(&args, env, decimal),
        "param" => eval_param_plot(&args, env, decimal),
        "plot3d" => eval_plot3d(&args, env, decimal),
        _ => eval_cartesian_plot(&args, env, decimal),
    }
}

/// The plot of a line a test says is plotted, in English and with a point for the decimal.
#[cfg(test)]
pub(crate) fn plotted_call(line: &str, env: &CasEnv<'_>) -> (CalcPlot, String) {
    let vocab = crate::calc_vocab::VocabChain::english();
    let toks = crate::calc::tokenize_with_vocab(line, DecimalSep::Dot, &vocab)
        .unwrap_or_else(|| panic!("`{line}` does not tokenize"));
    match try_eval_plot_call(&toks, env, DecimalSep::Dot) {
        PlotCall::Plotted(plot) => *plot,
        other => panic!("`{line}` was not plotted: {other:?}"),
    }
}

/// What a test's plot line came to, in English and with a point for the decimal.
#[cfg(test)]
pub(crate) fn plot_call_of(line: &str, env: &CasEnv<'_>) -> PlotCall {
    let vocab = crate::calc_vocab::VocabChain::english();
    let toks = crate::calc::tokenize_with_vocab(line, DecimalSep::Dot, &vocab)
        .unwrap_or_else(|| panic!("`{line}` does not tokenize"));
    try_eval_plot_call(&toks, env, DecimalSep::Dot)
}

fn eval_const_num(slice: &[Tok], env: &CasEnv<'_>, empty: &BTreeSet<String>) -> Option<f64> {
    cas::parse_sym_expr(slice, env, empty)
        .and_then(|e| evalf_expr(&e))
        .and_then(|e| e.as_f64())
        .filter(|v| v.is_finite())
}

fn eval_cartesian_plot(args: &[&[Tok]], env: &CasEnv<'_>, decimal: DecimalSep) -> PlotCall {
    let empty = BTreeSet::new();
    let mut x_min = -10.0;
    let mut x_max = 10.0;
    let mut expr_count = args.len();
    if args.len() >= 3
        && let (Some(lo), Some(hi)) = (
            eval_const_num(args[args.len() - 2], env, &empty),
            eval_const_num(args[args.len() - 1], env, &empty),
        )
    {
        if let Err(why) = walkable_range(lo, hi, PLOT_SAMPLES) {
            return PlotCall::Refused(why);
        }
        x_min = lo;
        x_max = hi;
        expr_count = args.len() - 2;
    }
    if expr_count == 0 {
        return PlotCall::NotPlotted;
    }
    let var = String::from("x");
    let mut bound = BTreeSet::new();
    bound.insert(var.clone());

    let mut series = Vec::new();
    let mut all_y = Vec::new();
    let mut any_trig = false;
    for slice in args.iter().take(expr_count) {
        let Some(expr) = cas::parse_sym_expr(slice, env, &bound) else {
            return PlotCall::NotPlotted;
        };
        let label = expr.format_with(decimal);
        any_trig |= has_trig_label(&label);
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
        return PlotCall::Refused(PlotRefusal::NothingToDraw);
    }
    let (y_min, y_max) = pad_range(&mut all_y, true);
    let prefer_pi_ticks = any_trig || is_pi_like_span(x_min, x_max);
    let plot = CalcPlot {
        kind: CalcPlotKind::Cartesian,
        var,
        x_min,
        x_max,
        y_min,
        y_max,
        series,
        surface: None,
        prefer_pi_ticks,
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
    PlotCall::Plotted(Box::new((plot, badge)))
}

fn eval_polar_plot(args: &[&[Tok]], env: &CasEnv<'_>, decimal: DecimalSep) -> PlotCall {
    let empty = BTreeSet::new();
    let mut t_min = 0.0;
    let mut t_max = 2.0 * math::PI;
    let mut expr_count = args.len();
    if args.len() >= 3
        && let (Some(lo), Some(hi)) = (
            eval_const_num(args[args.len() - 2], env, &empty),
            eval_const_num(args[args.len() - 1], env, &empty),
        )
    {
        if let Err(why) = walkable_range(lo, hi, PARAM_SAMPLES) {
            return PlotCall::Refused(why);
        }
        t_min = lo;
        t_max = hi;
        expr_count = args.len() - 2;
    }
    if expr_count == 0 {
        return PlotCall::NotPlotted;
    }
    let var = String::from("t");
    let mut bound = BTreeSet::new();
    bound.insert(var.clone());
    bound.insert(String::from("theta"));
    let mut series = Vec::new();
    let mut all_x = Vec::new();
    let mut all_y = Vec::new();
    for slice in args.iter().take(expr_count) {
        let Some(expr) = cas::parse_sym_expr(slice, env, &bound) else {
            return PlotCall::NotPlotted;
        };
        let label = format!("r={}", expr.format_with(decimal));
        let mut pts = Vec::with_capacity(PARAM_SAMPLES);
        for i in 0..PARAM_SAMPLES {
            let f = i as f64 / (PARAM_SAMPLES - 1) as f64;
            let th = t_min + (t_max - t_min) * f;
            let sub = expr
                .substitute("t", &Expr::Float(th))
                .substitute("theta", &Expr::Float(th));
            let r = evalf_expr(&sub)
                .and_then(|v| v.as_f64())
                .filter(|r| r.is_finite() && r.abs() < 1e6);
            if let Some(rv) = r {
                let px = rv * math::cos(th);
                let py = rv * math::sin(th);
                all_x.push(px);
                all_y.push(py);
                pts.push(Some((px, py)));
            } else {
                pts.push(None);
            }
        }
        series.push(CalcPlotSeries { label, points: pts });
    }
    if all_x.is_empty() || all_y.is_empty() {
        return PlotCall::Refused(PlotRefusal::NothingToDraw);
    }
    let (mut x_min, mut x_max) = pad_range(&mut all_x, false);
    let (mut y_min, mut y_max) = pad_range(&mut all_y, false);
    let span = (x_max - x_min).max(y_max - y_min);
    let cx = x_min + (x_max - x_min) * 0.5;
    let cy = y_min + (y_max - y_min) * 0.5;
    x_min = cx - span * 0.5;
    x_max = cx + span * 0.5;
    y_min = cy - span * 0.5;
    y_max = cy + span * 0.5;
    let plot = CalcPlot {
        kind: CalcPlotKind::Polar,
        var,
        x_min,
        x_max,
        y_min,
        y_max,
        series,
        surface: None,
        prefer_pi_ticks: false,
    };
    let names = plot
        .series
        .iter()
        .map(|s| s.label.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let badge = format!(
        "polar({names}) [{}, {}]",
        format_number_with(t_min, decimal),
        format_number_with(t_max, decimal)
    );
    PlotCall::Plotted(Box::new((plot, badge)))
}

fn eval_param_plot(args: &[&[Tok]], env: &CasEnv<'_>, decimal: DecimalSep) -> PlotCall {
    if args.len() < 2 {
        return PlotCall::NotPlotted;
    }
    let empty = BTreeSet::new();
    let mut t_min = 0.0;
    let mut t_max = 2.0 * math::PI;
    let mut expr_count = args.len();
    if args.len() >= 4
        && let (Some(lo), Some(hi)) = (
            eval_const_num(args[args.len() - 2], env, &empty),
            eval_const_num(args[args.len() - 1], env, &empty),
        )
    {
        if let Err(why) = walkable_range(lo, hi, PARAM_SAMPLES) {
            return PlotCall::Refused(why);
        }
        t_min = lo;
        t_max = hi;
        expr_count = args.len() - 2;
    }
    if expr_count < 2 || !expr_count.is_multiple_of(2) {
        return PlotCall::Refused(PlotRefusal::Arguments);
    }
    let var = String::from("t");
    let mut bound = BTreeSet::new();
    bound.insert(var.clone());
    let mut series = Vec::new();
    let mut all_x = Vec::new();
    let mut all_y = Vec::new();
    let mut p = 0;
    while p < expr_count {
        let (Some(ex), Some(ey)) = (
            cas::parse_sym_expr(args[p], env, &bound),
            cas::parse_sym_expr(args[p + 1], env, &bound),
        ) else {
            return PlotCall::NotPlotted;
        };
        let label = format!("({}, {})", ex.format_with(decimal), ey.format_with(decimal));
        let mut pts = Vec::with_capacity(PARAM_SAMPLES);
        for i in 0..PARAM_SAMPLES {
            let f = i as f64 / (PARAM_SAMPLES - 1) as f64;
            let tv = t_min + (t_max - t_min) * f;
            let vx = evalf_expr(&ex.substitute(&var, &Expr::Float(tv)))
                .and_then(|v| v.as_f64())
                .filter(|v| v.is_finite() && v.abs() < 1e6);
            let vy = evalf_expr(&ey.substitute(&var, &Expr::Float(tv)))
                .and_then(|v| v.as_f64())
                .filter(|v| v.is_finite() && v.abs() < 1e6);
            if let (Some(px), Some(py)) = (vx, vy) {
                all_x.push(px);
                all_y.push(py);
                pts.push(Some((px, py)));
            } else {
                pts.push(None);
            }
        }
        series.push(CalcPlotSeries { label, points: pts });
        p += 2;
    }
    if all_x.is_empty() || all_y.is_empty() {
        return PlotCall::Refused(PlotRefusal::NothingToDraw);
    }
    let (x_min, x_max) = pad_range(&mut all_x, false);
    let (y_min, y_max) = pad_range(&mut all_y, false);
    let plot = CalcPlot {
        kind: CalcPlotKind::Parametric,
        var,
        x_min,
        x_max,
        y_min,
        y_max,
        series,
        surface: None,
        prefer_pi_ticks: false,
    };
    let names = plot
        .series
        .iter()
        .map(|s| s.label.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let badge = format!(
        "param({names}) [{}, {}]",
        format_number_with(t_min, decimal),
        format_number_with(t_max, decimal)
    );
    PlotCall::Plotted(Box::new((plot, badge)))
}

fn eval_plot3d(args: &[&[Tok]], env: &CasEnv<'_>, decimal: DecimalSep) -> PlotCall {
    let empty = BTreeSet::new();
    // The two ranges of the surface: one range given twice over, or one for each axis.
    let ranges = if args.len() == 1 {
        [(-3.0, 3.0), (-3.0, 3.0)]
    } else if args.len() == 3 {
        let (Some(lo), Some(hi)) = (
            eval_const_num(args[1], env, &empty),
            eval_const_num(args[2], env, &empty),
        ) else {
            return PlotCall::NotPlotted;
        };
        if let Err(why) = walkable_range(lo, hi, SURF_GRID) {
            return PlotCall::Refused(why);
        }
        [(lo, hi), (lo, hi)]
    } else if args.len() == 5 {
        let (Some(x0), Some(x1), Some(y0), Some(y1)) = (
            eval_const_num(args[1], env, &empty),
            eval_const_num(args[2], env, &empty),
            eval_const_num(args[3], env, &empty),
            eval_const_num(args[4], env, &empty),
        ) else {
            return PlotCall::NotPlotted;
        };
        for (lo, hi) in [(x0, x1), (y0, y1)] {
            if let Err(why) = walkable_range(lo, hi, SURF_GRID) {
                return PlotCall::Refused(why);
            }
        }
        [(x0, x1), (y0, y1)]
    } else {
        return PlotCall::Refused(PlotRefusal::Arguments);
    };
    let (x_min, x_max) = ranges[0];
    let (y_min, y_max) = ranges[1];
    let mut bound = BTreeSet::new();
    bound.insert(String::from("x"));
    bound.insert(String::from("y"));
    let Some(expr) = cas::parse_sym_expr(args[0], env, &bound) else {
        return PlotCall::NotPlotted;
    };
    let label = expr.format_with(decimal);
    let cols = SURF_GRID;
    let rows = SURF_GRID;
    let mut heights = Vec::with_capacity(cols * rows);
    let mut all_z = Vec::new();
    for r in 0..rows {
        let fy = r as f64 / (rows - 1) as f64;
        let yv = y_min + (y_max - y_min) * fy;
        let sub_y = expr.substitute("y", &Expr::Float(yv));
        for c in 0..cols {
            let fx = c as f64 / (cols - 1) as f64;
            let xv = x_min + (x_max - x_min) * fx;
            let z = evalf_expr(&sub_y.substitute("x", &Expr::Float(xv)))
                .and_then(|v| v.as_f64())
                .filter(|v| v.is_finite() && v.abs() < 1e6);
            if let Some(zv) = z {
                all_z.push(zv);
            }
            heights.push(z);
        }
    }
    if all_z.is_empty() {
        return PlotCall::Refused(PlotRefusal::NothingToDraw);
    }
    let (z_min, z_max) = pad_range(&mut all_z, true);
    let surface = CalcPlot3D {
        x_min,
        x_max,
        y_min,
        y_max,
        z_min,
        z_max,
        cols,
        rows,
        heights,
        label: label.clone(),
    };
    let plot = CalcPlot {
        kind: CalcPlotKind::Surface3D,
        var: String::from("x,y"),
        x_min,
        x_max,
        y_min,
        y_max,
        series: Vec::new(),
        surface: Some(surface),
        prefer_pi_ticks: false,
    };
    let badge = format!(
        "plot3d({label}) [{}, {}]×[{}, {}]",
        format_number_with(x_min, decimal),
        format_number_with(x_max, decimal),
        format_number_with(y_min, decimal),
        format_number_with(y_max, decimal)
    );
    PlotCall::Plotted(Box::new((plot, badge)))
}

/// Render a [`CalcPlot`] into compact Unicode Braille (`U+2800..U+28FF`) rows for TUI display.
pub fn render_plot_braille(plot: &CalcPlot, cols: usize, rows: usize) -> Vec<String> {
    if plot.kind == CalcPlotKind::Surface3D
        && let Some(surf) = &plot.surface
    {
        return render_surface_ascii(surf, cols.max(12), rows.max(4));
    }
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

    // Plot curve points connected with Bresenham segments, breaking vertical asymptotes.
    for s in &plot.series {
        let mut prev: Option<((f64, f64), isize, isize)> = None;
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
            if let Some((lp, lx, ly)) = prev {
                if !CalcPlot::is_asymptote_break(lp, (x, y), plot.y_min, plot.y_max) {
                    let steps = (gx - lx).abs().max((gy - ly).abs()).max(1);
                    for st in 0..=steps {
                        let ix = lx + ((gx - lx) * st) / steps;
                        let iy = ly + ((gy - ly) * st) / steps;
                        if ix >= 0 && iy >= 0 && (ix as usize) < w_dots && (iy as usize) < h_dots {
                            set_dot(&mut grid, ix as usize, iy as usize);
                        }
                    }
                }
            } else if gx >= 0 && gy >= 0 && (gx as usize) < w_dots && (gy as usize) < h_dots {
                set_dot(&mut grid, gx as usize, gy as usize);
            }
            prev = Some(((x, y), gx, gy));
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

fn render_surface_ascii(surf: &CalcPlot3D, cols: usize, rows: usize) -> Vec<String> {
    const SHADES: [char; 6] = [' ', '·', '░', '▒', '▓', '█'];
    let span = (surf.z_max - surf.z_min).max(1e-9);
    let mut out = Vec::with_capacity(rows);
    for r in 0..rows {
        let sr = (r * (surf.rows.saturating_sub(1))) / (rows.saturating_sub(1).max(1));
        let mut line = String::with_capacity(cols * 3);
        for c in 0..cols {
            let sc = (c * (surf.cols.saturating_sub(1))) / (cols.saturating_sub(1).max(1));
            let ch = match surf.heights.get(sr * surf.cols + sc).copied().flatten() {
                Some(z) => {
                    let t = ((z - surf.z_min) / span).clamp(0.0, 1.0);
                    let idx = (math::round(t * 5.0) as usize).min(5);
                    SHADES[idx]
                }
                None => ' ',
            };
            line.push(ch);
        }
        out.push(line);
    }
    out
}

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

/// Return `(open_char_idx, close_char_idx)` when the caret sits on or immediately after a matching `(`, `)`, `[`, `]`, `{`, or `}`.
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
    ("polar", "polar(r1[, r2, ...], t_min, t_max)"),
    ("param", "param(x(t), y(t)[, t_min, t_max])"),
    ("plot3d", "plot3d(expr[, x_min, x_max, y_min, y_max])"),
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
        // A range that ends before it starts is a plot's refusal, and says so.
        assert_eq!(
            try_eval_plot_call(&rev_plot, &env, DecimalSep::Dot),
            PlotCall::Refused(PlotRefusal::Reversed)
        );

        assert_eq!(expr_str_to_latex("api + pi"), "api + \\pi");
        assert_eq!(expr_str_to_latex("pixel * 2"), "2 \\cdot pixel");
        assert_eq!(expr_str_to_latex("api = pixel * 2"), "api = 2 \\cdot pixel");
        assert_eq!(expr_str_to_latex("api + pi *"), "api + \\pi  \\cdot ");

        let zero_span = CalcPlot {
            kind: CalcPlotKind::Cartesian,
            var: String::from("x"),
            x_min: 1.0,
            x_max: 1.0,
            y_min: 0.0,
            y_max: 0.0,
            series: Vec::new(),
            surface: None,
            prefer_pi_ticks: false,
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
        let (plot, badge) = plotted_call("plot(sin(x), -3.14, 3.14)", &env);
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

    #[test]
    fn polar_param_plot3d_ticks_asymptotes_and_snap_work() {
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
        let (polar, pb) = plotted_call("polar(1 + cos(t))", &env);
        assert_eq!(polar.kind, CalcPlotKind::Polar);
        assert!(pb.starts_with("polar("));

        let (param, mb) = plotted_call("param(cos(t), sin(t), 0, 2*pi)", &env);
        assert_eq!(param.kind, CalcPlotKind::Parametric);
        assert!(mb.starts_with("param("));

        let (surf, sb) = plotted_call("plot3d(sin(x) * cos(y), -2, 2, -2, 2)", &env);
        assert_eq!(surf.kind, CalcPlotKind::Surface3D);
        assert!(surf.surface.is_some());
        assert!(sb.starts_with("plot3d("));
        let ascii = render_plot_braille(&surf, 20, 6);
        assert_eq!(ascii.len(), 6);

        let pi_ticks = nice_ticks(-math::PI, math::PI, 6, true);
        assert!(pi_ticks.iter().any(|(_, l)| l == "π"));
        assert!(pi_ticks.iter().any(|(_, l)| l == "-π"));
        assert!(pi_ticks.iter().any(|(_, l)| l == "0"));

        assert!(CalcPlot::is_asymptote_break(
            (1.56, 20.0),
            (1.58, -20.0),
            -6.0,
            6.0
        ));
        assert!(!CalcPlot::is_asymptote_break(
            (0.0, 0.0),
            (0.1, 0.1),
            -6.0,
            6.0
        ));

        let (sin_p, _) = plotted_call("plot(sin(x), -pi, pi)", &env);
        assert!(sin_p.prefer_pi_ticks);
        let snap = sin_p
            .snap_nearest(PlotViewState::default(), 150.0, 50.0, 300.0, 100.0, 30.0)
            .expect("snap near (0, 0)");
        assert!(snap.slope.is_some_and(|m| m > 0.7 && m < 1.3));
    }
    /// Bind `$env` to a CAS environment with no variables, no functions and the English names; the maps and the vocabulary it borrows are bound beside it.
    macro_rules! empty_cas_env {
        ($env:ident) => {
            let vocab = crate::calc_vocab::VocabChain::english();
            let vars = BTreeMap::new();
            let fns = BTreeMap::new();
            $env = CasEnv {
                vars: &vars,
                fns: &fns,
                ans: None,
                line_vals: &[],
                decimal: DecimalSep::Dot,
                vocab: &vocab,
            };
        };
    }

    #[test]
    fn a_range_a_sampler_cannot_walk_is_refused_and_says_why() {
        let env;
        empty_cas_env!(env);
        let refused = |line: &str| match plot_call_of(line, &env) {
            PlotCall::Refused(why) => why,
            other => panic!("`{line}` was not refused: {other:?}"),
        };
        // The end of a range has to come after its start.
        for line in [
            "plot(x, 2, 1)",
            "plot(x, 1, 1)",
            "plot3d(x + y, 5, 1)",
            "plot3d(x + y, 0, 1, 5, 1)",
            "polar(1, 5, 1)",
            "param(cos(t), sin(t), 5, 1)",
        ] {
            assert_eq!(refused(line), PlotRefusal::Reversed, "{line}");
        }
        // Two neighbouring samples have to be two numbers.
        for line in [
            "plot(sin(x), 2e17, 2e17 + 30)",
            "plot(sin(x), 1e308, 1e308 + 1e293)",
            "polar(1, 2e17, 2e17 + 30)",
            "param(cos(t), sin(t), 2e17, 2e17 + 30)",
            "plot3d(x + y, 2e17, 2e17 + 30)",
        ] {
            assert_eq!(refused(line), PlotRefusal::TooNarrow, "{line}");
        }
        // The width of the range has to be a number.
        for line in [
            "plot(sin(x), -1e308, 1e308)",
            "plot3d(x + y, -1e308, 1e308)",
        ] {
            assert_eq!(refused(line), PlotRefusal::TooWide, "{line}");
        }
        // A curve with no value the picture holds.
        for line in [
            "plot(sqrt(x), -5, -1)",
            "plot(1/0, 0, 1)",
            "plot(x, 1e10, 2e10)",
            "plot3d(sqrt(-1 - x^2 - y^2), -1, 1)",
        ] {
            assert_eq!(refused(line), PlotRefusal::NothingToDraw, "{line}");
        }
        for line in ["param(cos(t), 5, 1)", "plot3d(x + y, 1, 2, 3, 4, 5)"] {
            assert_eq!(refused(line), PlotRefusal::Arguments, "{line}");
        }

        // The other side of each rule is plotted: a range that walks, however wide, however high on the number line, however tiny.
        for line in [
            "plot(x, 1, 2)",
            "plot(sin(x), 2e17, 2e17 + 1e5)",
            "plot(sin(x), 1e308, 1.7e308)",
            "plot(x, -1e-310, 1e-310)",
            "plot(x, 0, 1e-10)",
            "plot3d(sin(x) * cos(y), 1e308, 1.7e308)",
        ] {
            assert!(
                matches!(plot_call_of(line, &env), PlotCall::Plotted(..)),
                "{line}"
            );
        }
        // And the samples of a plotted range are all their own number.
        for line in ["plot(x, -1e-310, 1e-310)", "plot(x, 0, 1e-10)"] {
            let PlotCall::Plotted(plot) = plot_call_of(line, &env) else {
                panic!("{line}")
            };
            let (plot, _) = *plot;
            for series in &plot.series {
                for pair in series.points.windows(2) {
                    let (Some((before, _)), Some((after, _))) = (pair[0], pair[1]) else {
                        continue;
                    };
                    assert!(after > before, "{line}: {before:e} then {after:e}");
                }
            }
        }
        // An expression that is not one is the parser's to say.
        for line in ["plot(x +, 0, 1)", "plot(, 0, 1)", "plot3d(x + y, a, 3)"] {
            assert_eq!(plot_call_of(line, &env), PlotCall::NotPlotted, "{line}");
        }
    }

    #[test]
    fn a_wide_range_at_the_top_of_the_number_line_still_has_a_viewport() {
        use crate::plot_render::{PlotPalette, render_plot_canvas};
        let env;
        empty_cas_env!(env);
        let (plot, _) = plotted_call("plot(sin(x), 1e308, 1.7e308)", &env);
        // Both ends are numbers, in order: the middle of `1e308..1.7e308` is not one (`(1e308 + 1.7e308) / 2` is `inf`), and the viewport used to be `inf..inf`.
        let (x0, x1, y0, y1) = plot.view_bounds(PlotViewState::default());
        assert!(
            x0.is_finite() && x1.is_finite() && x0 < x1,
            "viewport {x0:e}..{x1:e}"
        );
        assert!(
            (x0 - 1e308).abs() < 1e295 && (x1 - 1.7e308).abs() < 1e295,
            "viewport {x0:e}..{x1:e}"
        );
        assert!(
            y0.is_finite() && y1.is_finite() && y0 < y1,
            "viewport {y0:e}..{y1:e}"
        );
        // So the curve is drawn.
        let palette = PlotPalette::default();
        let canvas = render_plot_canvas(
            &plot,
            PlotViewState::default(),
            palette,
            240,
            120,
            1.0,
            None,
        );
        assert!(
            canvas.pixels.contains(&(0xFF00_0000 | palette.series[0])),
            "the curve was not drawn"
        );
        // Twice in, the viewport is the middle half of the range.
        let (z0, z1, _, _) = plot.view_bounds(PlotViewState {
            zoom: 2.0,
            ..PlotViewState::default()
        });
        assert!(z0 > x0 && z1 < x1, "{z0:e}..{z1:e}");
    }

    #[test]
    fn the_viewport_of_an_ordinary_range_is_the_middle_and_the_half_width() {
        let env;
        empty_cas_env!(env);
        let (plot, _) = plotted_call("plot(sin(x), -pi, pi)", &env);
        for zoom in [0.5, 1.0, 2.0, 4.0] {
            for pan in [0.0, 0.75] {
                let view = PlotViewState {
                    zoom,
                    pan_x: pan,
                    pan_y: -pan,
                    ..PlotViewState::default()
                };
                let (x0, x1, y0, y1) = plot.view_bounds(view);
                let half = (plot.x_max - plot.x_min) * 0.5 / zoom;
                let middle = (plot.x_min + plot.x_max) * 0.5 + pan;
                assert!(
                    (x0 - (middle - half)).abs() < 1e-12 && (x1 - (middle + half)).abs() < 1e-12,
                    "zoom {zoom}, pan {pan}: {x0}..{x1}"
                );
                let half = (plot.y_max - plot.y_min) * 0.5 / zoom;
                let middle = (plot.y_min + plot.y_max) * 0.5 - pan;
                assert!(
                    (y0 - (middle - half)).abs() < 1e-12 && (y1 - (middle + half)).abs() < 1e-12,
                    "zoom {zoom}, pan {pan}: {y0}..{y1}"
                );
            }
        }
        // At rest the viewport is the range itself, to the number.
        let (x0, x1, _, _) = plot.view_bounds(PlotViewState::default());
        assert_eq!((x0, x1), (plot.x_min, plot.x_max));
    }

    #[test]
    fn ticks_count_any_range_and_say_which_tick_each_one_is() {
        let labels = |min: f64, max: f64, pi_mode: bool| {
            nice_ticks(min, max, 6, pi_mode)
                .into_iter()
                .map(|(_, label)| label)
                .collect::<Vec<_>>()
        };
        // A range wider than the number line has no ticks, and counting them does not overflow (it used to, in a debug build).
        assert!(nice_ticks(-1e308, 1.5e308, 8, false).is_empty());
        assert!(nice_ticks(-1e308, 1.5e308, 8, true).is_empty());
        // At the two ends of the number line the labels keep their digits.
        assert_eq!(
            labels(1e308, 1.7e308, false),
            ["1e308", "1.2e308", "1.4e308", "1.6e308"]
        );
        assert_eq!(
            labels(0.0, 1e-8, false),
            ["0", "2e-9", "4e-9", "6e-9", "8e-9", "1e-8"]
        );
        assert_eq!(
            labels(0.0, 1e-300, false),
            ["0", "2e-301", "4e-301", "6e-301", "8e-301", "1e-300"]
        );
        assert_eq!(
            labels(0.0, 5e7, false),
            ["0", "1e7", "2e7", "3e7", "4e7", "5e7"]
        );
        // A step below a thousandth gets the places it needs: every tick of `0..0.0035` used to read `0`.
        assert_eq!(labels(0.0, 0.0035, false), ["0", "0.001", "0.002", "0.003"]);
        // An ordinary range reads as it always did.
        assert_eq!(labels(-1.0, 1.0, false), ["-1", "-0.5", "0", "0.5", "1"]);
        assert_eq!(labels(0.0, 1500.0, false), ["0", "500", "1000", "1500"]);
        assert_eq!(
            labels(-math::PI, math::PI, true),
            ["-π", "-π/2", "0", "π/2", "π"]
        );
        // Every tick is a number inside its range.
        for (min, max) in [
            (1e308, 1.7e308),
            (0.0, 1e-300),
            (1e-320, 2e-320),
            (-1e17, 1e17),
        ] {
            let ticks = nice_ticks(min, max, 6, false);
            assert!(!ticks.is_empty(), "{min:e}..{max:e}");
            for (val, label) in ticks {
                assert!(
                    val.is_finite() && val >= min && val <= max,
                    "{min:e}..{max:e}: {val:e} ({label})"
                );
            }
        }
    }

    #[test]
    fn a_tiny_curve_keeps_its_own_scale_and_noise_gets_room() {
        // Around `1e-13` the span is the whole curve; an absolute `1e-12` called it noise.
        let mut tiny = vec![-1e-13, 1e-13, 0.0, 5e-14];
        let (lo, hi) = pad_range(&mut tiny, false);
        assert!(
            lo < -1e-13 && hi > 1e-13 && hi - lo < 1e-12,
            "{lo:e}..{hi:e}"
        );
        let mut noise = vec![1.0, 1.0 + 1e-15, 1.0 - 1e-15];
        let (lo, hi) = pad_range(&mut noise, false);
        assert!(
            lo.abs() < 1e-14 && (hi - 2.0).abs() < 1e-14,
            "{lo:e}..{hi:e}"
        );
        let mut flat = vec![0.0, 0.0];
        assert_eq!(pad_range(&mut flat, false), (-1.0, 1.0));

        // The sheet draws the tiny curve at its own scale, and the flat one with room.
        let env;
        empty_cas_env!(env);
        let (tiny, _) = plotted_call("plot(1e-13 * sin(x))", &env);
        assert!(
            tiny.y_min < -1e-14 && tiny.y_max > 1e-14 && tiny.y_max < 1e-12,
            "y = {}..{}",
            tiny.y_min,
            tiny.y_max
        );
        let (flat, _) = plotted_call("plot(0 * x)", &env);
        assert_eq!((flat.y_min, flat.y_max), (-1.0, 1.0));
    }

    #[test]
    fn a_refused_plot_says_why_on_its_line() {
        use crate::text::Lang;
        for why in [
            PlotRefusal::Arguments,
            PlotRefusal::Reversed,
            PlotRefusal::TooNarrow,
            PlotRefusal::TooWide,
            PlotRefusal::NothingToDraw,
        ] {
            let english = crate::text::plot_refusal(why, Lang::English);
            let portuguese = crate::text::plot_refusal(why, Lang::Portuguese);
            assert!(!english.is_empty() && portuguese != english, "{why:?}");
        }
        // An explicit line carries the reason where `unknown: plot` used to be.
        let sheet = crate::calc::evaluate_sheet("=plot(x, 2, 1)").unwrap();
        assert_eq!(sheet.lines[0].result, "");
        assert_eq!(
            sheet.diagnostics[0].as_deref(),
            Some(crate::text::plot_refusal(
                PlotRefusal::Reversed,
                Lang::English
            ))
        );
        let narrow = crate::calc::evaluate_sheet_with_context(
            "",
            "=plot(sin(x), 2e17, 2e17 + 30)",
            0,
            DecimalSep::Dot,
            &Default::default(),
            Lang::Portuguese,
        )
        .unwrap();
        assert_eq!(
            narrow.diagnostics[0].as_deref(),
            Some(crate::text::plot_refusal(
                PlotRefusal::TooNarrow,
                Lang::Portuguese
            ))
        );
        assert!(narrow.plot.is_none());
        // A line that is plotted carries its plot and no diagnostic: `1e-10` is a range.
        let plotted = crate::calc::evaluate_sheet("=plot(x, 0, 1e-10)").unwrap();
        assert_eq!(plotted.diagnostics[0], None);
        assert!(plotted.plot.is_some());
    }
}
