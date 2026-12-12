// SPDX-License-Identifier: Apache-2.0

//! Inline calculator and unit/base converter for `= <expr>` queries.
//!
//! Pure `#![no_std]` + `alloc` evaluator with zero external dependencies.
//! Supports basic arithmetic (`+`, `-`, `*`, `/`, `%`, `^`, unary `-`,
//! parentheses), numeric literals (decimal, `0x` hex, `0b` binary, `0o` octal,
//! `_` digit separators), and `to <unit|base>` conversions across:
//! - bases: `hex`, `bin`, `oct`, `dec`
//! - data sizes (SI & IEC): `b`, `kib`, `mib`, `gib`, `tib`, `kb`, `mb`, `gb`, `tb`
//! - length: `mm`, `cm`, `m`, `km`, `in`, `ft`, `mi`
//! - mass: `g`, `kg`, `lb`
//! - temperature: `c`, `f`, `k`
//! - duration: `ms`, `s`, `min`, `h`, `d`

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Result of evaluating an inline `=` expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalcResult {
    /// Formatted expression label shown on the left of the calc banner.
    pub display: String,
    /// Clean canonical value copied to the clipboard on `Enter`.
    pub copy_value: String,
    /// Secondary detail line (alternate base or unit summary).
    pub detail: String,
}

/// Evaluate `= <expr>` if `input` starts with `=` and parses cleanly.
///
/// Returns `None` for non-`=` queries, incomplete trailing operators, NaN/Inf,
/// or division by zero so partial typing never flashes bogus errors.
pub fn evaluate(input: &str) -> Option<CalcResult> {
    let trimmed = input.trim_start();
    let body = trimmed.strip_prefix('=')?.trim();
    if body.is_empty() {
        return None;
    }

    let (expr_part, target) = split_conversion(body);
    let mut parser = Parser::new(expr_part)?;
    let (val, unit) = parser.parse_expr()?;
    parser.expect_end()?;
    if !val.is_finite() {
        return None;
    }

    if let Some(target_raw) = target {
        return convert_value(expr_part, val, unit, target_raw);
    }

    if let Some(u) = unit {
        let formatted = format_number(val);
        let copy_value = format!("{formatted} {u}");
        let detail = unit_detail(val, u);
        return Some(CalcResult {
            display: format!("= {expr_part}"),
            copy_value,
            detail,
        });
    }

    let copy_value = format_number(val);
    let detail = int_base_detail(val);
    Some(CalcResult {
        display: format!("= {expr_part}"),
        copy_value,
        detail,
    })
}

fn split_conversion(body: &str) -> (&str, Option<&str>) {
    // Find last case-insensitive " to " separator outside parentheses.
    let bytes = body.as_bytes();
    let mut depth = 0i32;
    let mut split_at = None;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b' ' | b'\t'
                if depth == 0
                    && i + 4 <= bytes.len()
                    && bytes[i + 1..i + 4].eq_ignore_ascii_case(b"to ")
                    && matches!(bytes[i + 3], b' ' | b'\t') =>
            {
                let rest = body[i + 4..].trim();
                if !rest.is_empty() && !rest.contains(char::is_whitespace) {
                    split_at = Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    match split_at {
        Some(pos) => (body[..pos].trim(), Some(body[pos + 4..].trim())),
        None => (body, None),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    // Data (bytes multiplier)
    Bytes,
    KiB,
    MiB,
    GiB,
    TiB,
    KB,
    MB,
    GB,
    TB,
    // Length (meters)
    Mm,
    Cm,
    M,
    Km,
    In,
    Ft,
    Mi,
    // Mass (grams)
    G,
    Kg,
    Lb,
    // Temperature
    C,
    F,
    K,
    // Duration (seconds)
    Ms,
    S,
    Min,
    H,
    D,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dim {
    Data,
    Length,
    Mass,
    Temp,
    Duration,
}

impl Unit {
    fn parse(raw: &str) -> Option<Unit> {
        match raw.to_ascii_lowercase().as_str() {
            "b" | "byte" | "bytes" => Some(Unit::Bytes),
            "kib" => Some(Unit::KiB),
            "mib" => Some(Unit::MiB),
            "gib" => Some(Unit::GiB),
            "tib" => Some(Unit::TiB),
            "kb" => Some(Unit::KB),
            "mb" => Some(Unit::MB),
            "gb" => Some(Unit::GB),
            "tb" => Some(Unit::TB),
            "mm" => Some(Unit::Mm),
            "cm" => Some(Unit::Cm),
            "m" => Some(Unit::M),
            "km" => Some(Unit::Km),
            "in" | "inch" | "inches" => Some(Unit::In),
            "ft" | "foot" | "feet" => Some(Unit::Ft),
            "mi" | "mile" | "miles" => Some(Unit::Mi),
            "g" => Some(Unit::G),
            "kg" => Some(Unit::Kg),
            "lb" | "lbs" => Some(Unit::Lb),
            "c" | "degc" | "celsius" => Some(Unit::C),
            "f" | "degf" | "fahrenheit" => Some(Unit::F),
            "k" | "kelvin" => Some(Unit::K),
            "ms" => Some(Unit::Ms),
            "s" | "sec" | "secs" => Some(Unit::S),
            "min" | "mins" => Some(Unit::Min),
            "h" | "hr" | "hrs" => Some(Unit::H),
            "d" | "day" | "days" => Some(Unit::D),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Unit::Bytes => "B",
            Unit::KiB => "KiB",
            Unit::MiB => "MiB",
            Unit::GiB => "GiB",
            Unit::TiB => "TiB",
            Unit::KB => "KB",
            Unit::MB => "MB",
            Unit::GB => "GB",
            Unit::TB => "TB",
            Unit::Mm => "mm",
            Unit::Cm => "cm",
            Unit::M => "m",
            Unit::Km => "km",
            Unit::In => "in",
            Unit::Ft => "ft",
            Unit::Mi => "mi",
            Unit::G => "g",
            Unit::Kg => "kg",
            Unit::Lb => "lb",
            Unit::C => "°C",
            Unit::F => "°F",
            Unit::K => "K",
            Unit::Ms => "ms",
            Unit::S => "s",
            Unit::Min => "min",
            Unit::H => "h",
            Unit::D => "d",
        }
    }

    fn dim(self) -> Dim {
        match self {
            Unit::Bytes
            | Unit::KiB
            | Unit::MiB
            | Unit::GiB
            | Unit::TiB
            | Unit::KB
            | Unit::MB
            | Unit::GB
            | Unit::TB => Dim::Data,
            Unit::Mm | Unit::Cm | Unit::M | Unit::Km | Unit::In | Unit::Ft | Unit::Mi => {
                Dim::Length
            }
            Unit::G | Unit::Kg | Unit::Lb => Dim::Mass,
            Unit::C | Unit::F | Unit::K => Dim::Temp,
            Unit::Ms | Unit::S | Unit::Min | Unit::H | Unit::D => Dim::Duration,
        }
    }

    fn linear_factor(self) -> f64 {
        match self {
            Unit::Bytes => 1.0,
            Unit::KiB => 1024.0,
            Unit::MiB => 1024.0 * 1024.0,
            Unit::GiB => 1024.0 * 1024.0 * 1024.0,
            Unit::TiB => 1024.0 * 1024.0 * 1024.0 * 1024.0,
            Unit::KB => 1000.0,
            Unit::MB => 1_000_000.0,
            Unit::GB => 1_000_000_000.0,
            Unit::TB => 1_000_000_000_000.0,
            Unit::Mm => 0.001,
            Unit::Cm => 0.01,
            Unit::M => 1.0,
            Unit::Km => 1000.0,
            Unit::In => 0.0254,
            Unit::Ft => 0.3048,
            Unit::Mi => 1609.344,
            Unit::G => 1.0,
            Unit::Kg => 1000.0,
            Unit::Lb => 453.592_37,
            Unit::Ms => 0.001,
            Unit::S => 1.0,
            Unit::Min => 60.0,
            Unit::H => 3600.0,
            Unit::D => 86_400.0,
            Unit::C | Unit::F | Unit::K => 1.0,
        }
    }
}

impl core::fmt::Display for Unit {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.label())
    }
}

fn convert_value(
    expr_part: &str,
    val: f64,
    src_unit: Option<Unit>,
    target_raw: &str,
) -> Option<CalcResult> {
    let target_lower = target_raw.to_ascii_lowercase();
    if matches!(target_lower.as_str(), "hex" | "bin" | "oct" | "dec") {
        if src_unit.is_some() {
            return None;
        }
        let rounded = round_exact_i64(val)?;
        let copy_value = match target_lower.as_str() {
            "hex" => {
                if rounded < 0 {
                    format!("-0x{:x}", rounded.unsigned_abs())
                } else {
                    format!("0x{:x}", rounded)
                }
            }
            "bin" => {
                if rounded < 0 {
                    format!("-0b{:b}", rounded.unsigned_abs())
                } else {
                    format!("0b{:b}", rounded)
                }
            }
            "oct" => {
                if rounded < 0 {
                    format!("-0o{:o}", rounded.unsigned_abs())
                } else {
                    format!("0o{:o}", rounded)
                }
            }
            _ => rounded.to_string(),
        };
        return Some(CalcResult {
            display: format!("= {expr_part} to {target_raw}"),
            copy_value,
            detail: format!("dec {rounded}"),
        });
    }

    let src = src_unit?;
    let dst = Unit::parse(target_raw)?;
    if src.dim() != dst.dim() {
        return None;
    }
    let converted = if src.dim() == Dim::Temp {
        let celsius = match src {
            Unit::C => val,
            Unit::F => (val - 32.0) * (5.0 / 9.0),
            Unit::K => val - 273.15,
            _ => return None,
        };
        match dst {
            Unit::C => celsius,
            Unit::F => celsius * (9.0 / 5.0) + 32.0,
            Unit::K => celsius + 273.15,
            _ => return None,
        }
    } else {
        val * src.linear_factor() / dst.linear_factor()
    };
    if !converted.is_finite() {
        return None;
    }
    let formatted = format_number(converted);
    Some(CalcResult {
        display: format!("= {expr_part} to {}", dst.label()),
        copy_value: format!("{formatted} {}", dst.label()),
        detail: format!("{} {}", format_number(val), src.label()),
    })
}

fn round_exact_i64(val: f64) -> Option<i64> {
    const TWO_POW_63: f64 = 9_223_372_036_854_775_808.0;
    if !val.is_finite() || !(-TWO_POW_63..TWO_POW_63).contains(&val) {
        return None;
    }
    let nearest = if val.abs() <= 9_007_199_254_740_992.0 {
        if val >= 0.0 {
            (val + 0.5) as i64
        } else {
            (val - 0.5) as i64
        }
    } else {
        val as i64
    };
    if (val - (nearest as f64)).abs() < 1e-9 {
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

fn format_number(val: f64) -> String {
    if let Some(int) = round_exact_i64(val) {
        return int.to_string();
    }
    let s = format!("{val:.6}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed == "-0" {
        String::from("0")
    } else {
        trimmed.to_string()
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Num(f64, Option<Unit>),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Caret,
    LParen,
    RParen,
}

const MAX_DEPTH: usize = 64;

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    depth: usize,
}

impl Parser {
    fn new(input: &str) -> Option<Parser> {
        let tokens = tokenize(input)?;
        if tokens.is_empty() {
            return None;
        }
        Some(Parser {
            tokens,
            pos: 0,
            depth: 0,
        })
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn expect_end(&self) -> Option<()> {
        if self.pos == self.tokens.len() {
            Some(())
        } else {
            None
        }
    }

    fn parse_expr(&mut self) -> Option<(f64, Option<Unit>)> {
        let (mut lhs, mut unit) = self.parse_term()?;
        while let Some(op) = self.peek().cloned() {
            match op {
                Token::Plus => {
                    self.pos += 1;
                    let (rhs, ru) = self.parse_term()?;
                    let (a, b, out_unit) = reconcile_add(lhs, unit, rhs, ru)?;
                    lhs = a + b;
                    unit = out_unit;
                }
                Token::Minus => {
                    self.pos += 1;
                    let (rhs, ru) = self.parse_term()?;
                    let (a, b, out_unit) = reconcile_add(lhs, unit, rhs, ru)?;
                    lhs = a - b;
                    unit = out_unit;
                }
                _ => break,
            }
        }
        Some((lhs, unit))
    }

    fn parse_term(&mut self) -> Option<(f64, Option<Unit>)> {
        let (mut lhs, mut unit) = self.parse_power()?;
        while let Some(op) = self.peek().cloned() {
            match op {
                Token::Star => {
                    self.pos += 1;
                    let (rhs, ru) = self.parse_power()?;
                    match (unit, ru) {
                        (None, None) => lhs *= rhs,
                        (Some(u), None) => {
                            lhs *= rhs;
                            unit = Some(u);
                        }
                        (None, Some(u)) => {
                            lhs *= rhs;
                            unit = Some(u);
                        }
                        (Some(_), Some(_)) => return None,
                    }
                }
                Token::Slash => {
                    self.pos += 1;
                    let (rhs, ru) = self.parse_power()?;
                    if rhs == 0.0 || ru.is_some() {
                        return None;
                    }
                    lhs /= rhs;
                }
                Token::Percent => {
                    self.pos += 1;
                    let (rhs, ru) = self.parse_power()?;
                    if rhs == 0.0 || ru.is_some() {
                        return None;
                    }
                    lhs %= rhs;
                }
                _ => break,
            }
        }
        Some((lhs, unit))
    }

    fn parse_power(&mut self) -> Option<(f64, Option<Unit>)> {
        let (base, unit) = self.parse_unary()?;
        if matches!(self.peek(), Some(Token::Caret)) {
            if self.depth >= MAX_DEPTH {
                return None;
            }
            self.depth += 1;
            self.pos += 1;
            let rhs = self.parse_power();
            self.depth -= 1;
            let (exp, eu) = rhs?;
            if unit.is_some() || eu.is_some() {
                return None;
            }
            let out = pow_f64(base, exp)?;
            return Some((out, None));
        }
        Some((base, unit))
    }

    fn parse_unary(&mut self) -> Option<(f64, Option<Unit>)> {
        if matches!(self.peek(), Some(Token::Minus | Token::Plus)) {
            if self.depth >= MAX_DEPTH {
                return None;
            }
            let neg = matches!(self.peek(), Some(Token::Minus));
            self.depth += 1;
            self.pos += 1;
            let inner = self.parse_unary();
            self.depth -= 1;
            let (v, u) = inner?;
            return Some((if neg { -v } else { v }, u));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Option<(f64, Option<Unit>)> {
        let tok = self.peek()?.clone();
        self.pos += 1;
        match tok {
            Token::Num(v, u) => Some((v, u)),
            Token::LParen => {
                if self.depth >= MAX_DEPTH {
                    return None;
                }
                self.depth += 1;
                let inner = self.parse_expr();
                self.depth -= 1;
                let inner = inner?;
                if !matches!(self.peek(), Some(Token::RParen)) {
                    return None;
                }
                self.pos += 1;
                Some(inner)
            }
            _ => None,
        }
    }
}

fn reconcile_add(
    lhs: f64,
    lu: Option<Unit>,
    rhs: f64,
    ru: Option<Unit>,
) -> Option<(f64, f64, Option<Unit>)> {
    match (lu, ru) {
        (None, None) => Some((lhs, rhs, None)),
        (Some(a), Some(b)) if a.dim() == b.dim() && a.dim() != Dim::Temp => {
            let scaled_rhs = rhs * b.linear_factor() / a.linear_factor();
            Some((lhs, scaled_rhs, Some(a)))
        }
        _ => None,
    }
}

fn pow_f64(base: f64, exp: f64) -> Option<f64> {
    let e = round_exact_i64(exp)?;
    let abs = e.unsigned_abs();
    if abs > 1024 {
        return None;
    }
    let mut res = 1.0f64;
    let mut b = base;
    let mut p = abs;
    while p > 0 {
        if p & 1 == 1 {
            res *= b;
        }
        p >>= 1;
        if p > 0 {
            b *= b;
        }
    }
    if e < 0 {
        if res == 0.0 {
            return None;
        }
        Some(1.0 / res)
    } else {
        Some(res)
    }
}

fn tokenize(input: &str) -> Option<Vec<Token>> {
    let bytes = input.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match b {
            b'+' => {
                out.push(Token::Plus);
                i += 1;
            }
            b'-' => {
                out.push(Token::Minus);
                i += 1;
            }
            b'*' => {
                out.push(Token::Star);
                i += 1;
            }
            b'/' => {
                out.push(Token::Slash);
                i += 1;
            }
            b'%' => {
                out.push(Token::Percent);
                i += 1;
            }
            b'^' => {
                out.push(Token::Caret);
                i += 1;
            }
            b'(' => {
                out.push(Token::LParen);
                i += 1;
            }
            b')' => {
                out.push(Token::RParen);
                i += 1;
            }
            b'0'..=b'9' | b'.' => {
                let (val, next) = parse_number_token(input, i)?;
                i = next;
                // Consume optional unit immediately or after horizontal spaces.
                let mut u_start = i;
                while u_start < bytes.len() && bytes[u_start].is_ascii_whitespace() {
                    u_start += 1;
                }
                let mut u_end = u_start;
                while u_end < bytes.len() && bytes[u_end].is_ascii_alphabetic() {
                    u_end += 1;
                }
                let unit = if u_end > u_start {
                    let u = Unit::parse(&input[u_start..u_end])?;
                    i = u_end;
                    Some(u)
                } else {
                    None
                };
                out.push(Token::Num(val, unit));
            }
            _ => return None,
        }
    }
    Some(out)
}

fn parse_number_token(input: &str, start: usize) -> Option<(f64, usize)> {
    let rest = &input[start..];
    if rest.starts_with("0x") || rest.starts_with("0X") {
        let mut end = 2usize;
        let bytes = rest.as_bytes();
        while end < bytes.len() && (bytes[end].is_ascii_hexdigit() || bytes[end] == b'_') {
            end += 1;
        }
        let cleaned: String = rest[2..end].chars().filter(|c| *c != '_').collect();
        if cleaned.is_empty() {
            return None;
        }
        let val = u64::from_str_radix(&cleaned, 16).ok()? as f64;
        return Some((val, start + end));
    }
    if rest.starts_with("0b") || rest.starts_with("0B") {
        let mut end = 2usize;
        let bytes = rest.as_bytes();
        while end < bytes.len() && (matches!(bytes[end], b'0' | b'1' | b'_')) {
            end += 1;
        }
        let cleaned: String = rest[2..end].chars().filter(|c| *c != '_').collect();
        if cleaned.is_empty() {
            return None;
        }
        let val = u64::from_str_radix(&cleaned, 2).ok()? as f64;
        return Some((val, start + end));
    }
    if rest.starts_with("0o") || rest.starts_with("0O") {
        let mut end = 2usize;
        let bytes = rest.as_bytes();
        while end < bytes.len() && (matches!(bytes[end], b'0'..=b'7' | b'_')) {
            end += 1;
        }
        let cleaned: String = rest[2..end].chars().filter(|c| *c != '_').collect();
        if cleaned.is_empty() {
            return None;
        }
        let val = u64::from_str_radix(&cleaned, 8).ok()? as f64;
        return Some((val, start + end));
    }
    let bytes = rest.as_bytes();
    let mut end = 0usize;
    let mut dots = 0usize;
    let mut digits = 0usize;
    while end < bytes.len() {
        let b = bytes[end];
        if b.is_ascii_digit() {
            digits += 1;
            end += 1;
        } else if b == b'.' && dots == 0 {
            dots += 1;
            end += 1;
        } else if b == b'_' {
            end += 1;
        } else {
            break;
        }
    }
    if digits == 0 {
        return None;
    }
    let cleaned: String = rest[..end].chars().filter(|c| *c != '_').collect();
    let val: f64 = cleaned.parse().ok()?;
    Some((val, start + end))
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
    }

    #[test]
    fn evaluates_arithmetic_and_precedence() {
        let r = evaluate("= 1450 * 0.15 + (10 - 2) * 3").expect("evaluates");
        assert_eq!(r.copy_value, "241.5");
        let p = evaluate("= 2^10 - 24").expect("power");
        assert_eq!(p.copy_value, "1000");
        let u = evaluate("= -5 + 12").expect("unary");
        assert_eq!(u.copy_value, "7");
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

        let data = evaluate("= 512 MiB to GiB").expect("data");
        assert_eq!(data.copy_value, "0.5 GiB");

        let sum_data = evaluate("= 1 GiB + 512 MiB to MiB").expect("sum data");
        assert_eq!(sum_data.copy_value, "1536 MiB");

        let temp = evaluate("= 100 C to F").expect("temp");
        assert_eq!(temp.copy_value, "212 °F");

        let dist = evaluate("= 5 km to m").expect("dist");
        assert_eq!(dist.copy_value, "5000 m");

        // Mismatched dimensions fail cleanly.
        assert!(evaluate("= 5 km to GiB").is_none());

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
}
