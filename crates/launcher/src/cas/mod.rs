// SPDX-License-Identifier: AGPL-3.0-only

//! Pure `#![no_std]` + `alloc` Computer Algebra System (CAS) for RGXY.
//!
//! Provides exact rational (`i128/i128`) and complex arithmetic, canonical symbolic
//! simplification, algebraic expansion, polynomial arithmetic/GCD/factorization/partial
//! fractions/root finding, equation & linear-system & ODE solvers, symbolic and numeric
//! calculus (differentiation, gradient/Jacobian/Hessian, symbolic & adaptive numerical
//! integration, limits with L'Hôpital's rule, Taylor/Maclaurin series, finite & closed-form
//! summations/products), exact symbolic linear algebra (determinant, inverse, RREF, rank,
//! nullspace, characteristic polynomial, eigenvalues/eigenvectors, vector operations),
//! number theory, and LaTeX rendering.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;

use crate::calc::{DecimalSep, FnStep, Tok, UserFn, format_number_with, math};

pub(crate) mod calculus;
pub(crate) mod linalg;
pub(crate) mod poly;

pub(crate) const MAX_CAS_DEPTH: usize = 48;
pub(crate) const MAX_CAS_NODES: usize = 4096;

// ---------------------------------------------------------------------------
// Exact Rational (`i128 / i128`)
// ---------------------------------------------------------------------------

/// Exact reduced rational number `num / den` with `den > 0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rat {
    pub num: i128,
    pub den: i128,
}

#[inline]
pub(crate) fn gcd_u128(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

#[inline]
pub(crate) fn gcd_i128(a: i128, b: i128) -> i128 {
    let g = gcd_u128(a.unsigned_abs(), b.unsigned_abs());
    if g > i128::MAX as u128 { 1 } else { g as i128 }
}

#[allow(clippy::should_implement_trait)]
impl Rat {
    pub const ZERO: Self = Self { num: 0, den: 1 };
    pub const ONE: Self = Self { num: 1, den: 1 };
    pub const NEG_ONE: Self = Self { num: -1, den: 1 };

    pub fn new(num: i128, den: i128) -> Option<Self> {
        if den == 0 {
            return None;
        }
        if num == 0 {
            return Some(Self::ZERO);
        }
        let (n, d) = if den < 0 {
            (num.checked_neg()?, den.checked_neg()?)
        } else {
            (num, den)
        };
        let g = gcd_i128(n, d).max(1);
        Some(Self {
            num: n / g,
            den: d / g,
        })
    }

    #[inline]
    pub const fn from_int(n: i128) -> Self {
        Self { num: n, den: 1 }
    }

    #[inline]
    pub const fn is_zero(self) -> bool {
        self.num == 0
    }

    #[inline]
    pub const fn is_one(self) -> bool {
        self.num == 1 && self.den == 1
    }

    #[inline]
    pub const fn is_neg_one(self) -> bool {
        self.num == -1 && self.den == 1
    }

    #[inline]
    pub const fn is_int(self) -> bool {
        self.den == 1
    }

    #[inline]
    pub const fn is_neg(self) -> bool {
        self.num < 0
    }

    #[inline]
    pub fn as_f64(self) -> f64 {
        (self.num as f64) / (self.den as f64)
    }

    #[inline]
    pub fn neg(self) -> Option<Self> {
        Some(Self {
            num: self.num.checked_neg()?,
            den: self.den,
        })
    }

    #[inline]
    pub fn abs(self) -> Option<Self> {
        if self.num < 0 { self.neg() } else { Some(self) }
    }

    pub fn add(self, rhs: Self) -> Option<Self> {
        if self.is_zero() {
            return Some(rhs);
        }
        if rhs.is_zero() {
            return Some(self);
        }
        let g = gcd_i128(self.den, rhs.den).max(1);
        let d1 = self.den / g;
        let d2 = rhs.den / g;
        let num = self
            .num
            .checked_mul(d2)?
            .checked_add(rhs.num.checked_mul(d1)?)?;
        let den = d1.checked_mul(rhs.den)?;
        Self::new(num, den)
    }

    pub fn sub(self, rhs: Self) -> Option<Self> {
        self.add(rhs.neg()?)
    }

    pub fn mul(self, rhs: Self) -> Option<Self> {
        if self.is_zero() || rhs.is_zero() {
            return Some(Self::ZERO);
        }
        let g1 = gcd_i128(self.num, rhs.den).max(1);
        let g2 = gcd_i128(rhs.num, self.den).max(1);
        let num = (self.num / g1).checked_mul(rhs.num / g2)?;
        let den = (self.den / g2).checked_mul(rhs.den / g1)?;
        Self::new(num, den)
    }

    pub fn div(self, rhs: Self) -> Option<Self> {
        if rhs.is_zero() {
            return None;
        }
        self.mul(Self::new(rhs.den, rhs.num)?)
    }

    pub fn pow_i32(self, exp: i32) -> Option<Self> {
        if exp == 0 {
            return Some(Self::ONE);
        }
        let (mut base, mut p) = if exp < 0 {
            if self.is_zero() {
                return None;
            }
            (Self::new(self.den, self.num)?, exp.unsigned_abs())
        } else {
            (self, exp as u32)
        };
        if p > 64 && !base.is_zero() && !base.is_one() && !base.is_neg_one() {
            return None;
        }
        let mut acc = Self::ONE;
        while p > 0 {
            if p & 1 == 1 {
                acc = acc.mul(base)?;
            }
            p >>= 1;
            if p > 0 {
                base = base.mul(base)?;
            }
        }
        Some(acc)
    }

    /// Best rational approximation of `x` with denominator `<= max_den` via continued fractions.
    pub fn from_f64_approx(x: f64, max_den: i128) -> Option<Self> {
        if !x.is_finite() || math::abs(x) > 1e15 {
            return None;
        }
        let neg = x < 0.0;
        let ax = math::abs(x);
        if ax == 0.0 {
            return Some(Self::ZERO);
        }
        let mut p0: i128 = 0;
        let mut q0: i128 = 1;
        let mut p1: i128 = 1;
        let mut q1: i128 = 0;
        let mut rem = ax;
        for _ in 0..40 {
            let a = math::floor(rem) as i128;
            let p2 = a.checked_mul(p1)?.checked_add(p0)?;
            let q2 = a.checked_mul(q1)?.checked_add(q0)?;
            if q2 > max_den {
                let k = (max_den - q0) / q1.max(1);
                if k > 0 {
                    let pk = k.checked_mul(p1)?.checked_add(p0)?;
                    let qk = k.checked_mul(q1)?.checked_add(q0)?;
                    let err_prev = math::abs(ax - (p1 as f64) / (q1 as f64));
                    let err_k = math::abs(ax - (pk as f64) / (qk as f64));
                    if err_k < err_prev {
                        p1 = pk;
                        q1 = qk;
                    }
                }
                break;
            }
            p0 = p1;
            q0 = q1;
            p1 = p2;
            q1 = q2;
            let frac = rem - (a as f64);
            if frac < 1e-12 || math::abs(ax - (p1 as f64) / (q1 as f64)) <= 1e-12 * ax.max(1.0) {
                break;
            }
            rem = 1.0 / frac;
            if rem > 1e15 {
                break;
            }
        }
        let signed = if neg { -p1 } else { p1 };
        Self::new(signed, q1)
    }

    /// Convert a decimal floating-point literal into an exact rational when small and exact.
    ///
    /// A number that is not zero never converts to zero. Both tolerances below are absolute
    /// next to a rounded value of `0`: `1e-10` scaled by ten is `1e-9`, which is within `1e-9`
    /// of nothing, and a conversion that read it as `0/10` turned every number of that size
    /// into zero (`rat(1e-10)` answered `0`, and `plot(x, 0, 9.9e-11)` had an empty range).
    pub fn from_f64_exact(x: f64) -> Option<Self> {
        if !x.is_finite() || math::abs(x) > 1e15 {
            return None;
        }
        if x == 0.0 {
            return Some(Self::ZERO);
        }
        let r = math::round(x);
        if r != 0.0 && math::abs(x - r) <= 1e-12 * math::abs(x).max(1.0) {
            return Some(Self::from_int(r as i128));
        }
        for p in 1..=9u32 {
            let scale = 10i128.pow(p);
            let scaled = x * (scale as f64);
            let rs = math::round(scaled);
            if rs != 0.0
                && math::abs(scaled - rs) <= 1e-9 * math::abs(scaled).max(1.0)
                && math::abs(rs) < 1e15
            {
                return Self::new(rs as i128, scale);
            }
        }
        None
    }
}

impl Ord for Rat {
    fn cmp(&self, other: &Self) -> Ordering {
        // Exact cross-multiplication using f64 fallback only on i128 overflow.
        match (
            self.num.checked_mul(other.den),
            other.num.checked_mul(self.den),
        ) {
            (Some(a), Some(b)) => a.cmp(&b),
            _ => self.as_f64().total_cmp(&other.as_f64()),
        }
    }
}

impl PartialOrd for Rat {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

// ---------------------------------------------------------------------------
// Complex `f64` Arithmetic (`C64`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct C64 {
    pub re: f64,
    pub im: f64,
}

#[allow(clippy::should_implement_trait)]
impl C64 {
    pub const ZERO: Self = Self { re: 0.0, im: 0.0 };
    pub const ONE: Self = Self { re: 1.0, im: 0.0 };
    pub const I: Self = Self { re: 0.0, im: 1.0 };

    #[inline]
    pub const fn new(re: f64, im: f64) -> Self {
        Self { re, im }
    }

    #[inline]
    pub const fn real(re: f64) -> Self {
        Self { re, im: 0.0 }
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.re.is_finite() && self.im.is_finite()
    }

    #[inline]
    pub fn is_real(self) -> bool {
        math::abs(self.im) <= 1e-11 * math::abs(self.re).max(1.0)
    }

    #[inline]
    pub fn abs(self) -> f64 {
        math::hypot_slice(&[self.re, self.im])
    }

    #[inline]
    pub fn arg(self) -> f64 {
        math::atan2(self.im, self.re)
    }

    #[inline]
    pub fn conj(self) -> Self {
        Self::new(self.re, -self.im)
    }

    #[inline]
    pub fn add(self, o: Self) -> Self {
        Self::new(self.re + o.re, self.im + o.im)
    }

    #[inline]
    pub fn sub(self, o: Self) -> Self {
        Self::new(self.re - o.re, self.im - o.im)
    }

    #[inline]
    pub fn neg(self) -> Self {
        Self::new(-self.re, -self.im)
    }

    #[inline]
    pub fn mul(self, o: Self) -> Self {
        Self::new(
            self.re * o.re - self.im * o.im,
            self.re * o.im + self.im * o.re,
        )
    }

    #[inline]
    pub fn div(self, o: Self) -> Option<Self> {
        let denom = o.re * o.re + o.im * o.im;
        if denom == 0.0 || !denom.is_finite() {
            return None;
        }
        Some(Self::new(
            (self.re * o.re + self.im * o.im) / denom,
            (self.im * o.re - self.re * o.im) / denom,
        ))
    }

    pub fn exp(self) -> Self {
        let er = math::exp(self.re);
        Self::new(er * math::cos(self.im), er * math::sin(self.im))
    }

    pub fn ln(self) -> Option<Self> {
        let r = self.abs();
        if r == 0.0 || !r.is_finite() {
            return None;
        }
        Some(Self::new(math::ln(r), self.arg()))
    }

    pub fn sqrt(self) -> Self {
        let r = self.abs();
        if r == 0.0 {
            return Self::ZERO;
        }
        let u = math::sqrt(0.5 * (r + self.re).max(0.0));
        let v = math::sqrt(0.5 * (r - self.re).max(0.0));
        Self::new(u, if self.im < 0.0 { -v } else { v })
    }

    pub fn pow(self, w: Self) -> Option<Self> {
        if self.re == 0.0 && self.im == 0.0 {
            if w.re == 0.0 && w.im == 0.0 {
                return Some(Self::ONE);
            }
            return (w.re > 0.0 && w.im == 0.0).then_some(Self::ZERO);
        }
        if w.is_real()
            && let Some(k) = crate::calc::round_exact_i64(w.re)
            && k.unsigned_abs() <= 256
        {
            return self.pow_i64(k);
        }
        let res = self.ln()?.mul(w).exp();
        res.is_finite().then_some(res)
    }

    pub fn pow_i64(self, exp: i64) -> Option<Self> {
        let (mut base, mut p) = if exp < 0 {
            (Self::ONE.div(self)?, exp.unsigned_abs())
        } else {
            (self, exp as u64)
        };
        let mut acc = Self::ONE;
        while p > 0 {
            if p & 1 == 1 {
                acc = acc.mul(base);
            }
            p >>= 1;
            if p > 0 {
                base = base.mul(base);
            }
        }
        acc.is_finite().then_some(acc)
    }

    pub fn sin(self) -> Self {
        Self::new(
            math::sin(self.re) * math::cosh(self.im),
            math::cos(self.re) * math::sinh(self.im),
        )
    }

    pub fn cos(self) -> Self {
        Self::new(
            math::cos(self.re) * math::cosh(self.im),
            -math::sin(self.re) * math::sinh(self.im),
        )
    }

    pub fn tan(self) -> Option<Self> {
        self.sin().div(self.cos())
    }

    pub fn sinh(self) -> Self {
        Self::new(
            math::sinh(self.re) * math::cos(self.im),
            math::cosh(self.re) * math::sin(self.im),
        )
    }

    pub fn cosh(self) -> Self {
        Self::new(
            math::cosh(self.re) * math::cos(self.im),
            math::sinh(self.re) * math::sin(self.im),
        )
    }

    pub fn tanh(self) -> Option<Self> {
        self.sinh().div(self.cosh())
    }
}

// ---------------------------------------------------------------------------
// Symbolic Expression AST (`Expr`)
// ---------------------------------------------------------------------------

/// Symbolic expression node for the pure `#![no_std]` RGXY CAS.
#[derive(Debug, Clone)]
pub enum Expr {
    /// Exact rational `num / den`.
    Rat(Rat),
    /// Inexact floating-point constant.
    Float(f64),
    /// Named symbol or constant (`"x"`, `"pi"`, `"e"`, `"i"`, `"inf"`, ...).
    Sym(String),
    /// Sum of two or more terms.
    Add(Vec<Expr>),
    /// Product of two or more factors.
    Mul(Vec<Expr>),
    /// Power `base ^ exp`.
    Pow(Box<Expr>, Box<Expr>),
    /// Named mathematical function call (`sin`, `cos`, `ln`, `sqrt`, ...).
    Call(String, Vec<Expr>),
    /// Symbolic equation `lhs = rhs`.
    Eq(Box<Expr>, Box<Expr>),
    /// Symbolic vector or solution list `[e1, e2, ...]`.
    Vec(Vec<Expr>),
    /// Symbolic matrix `[[r0c0, ...], ...]`.
    Mat(Vec<Vec<Expr>>),
    /// Formatted solution set (`x = 2, x = 3`) for clean CAS display.
    Solutions(Vec<Expr>),
}

impl PartialEq for Expr {
    fn eq(&self, other: &Self) -> bool {
        self.cmp_key(other) == Ordering::Equal
    }
}

impl Eq for Expr {}

impl Ord for Expr {
    fn cmp(&self, other: &Self) -> Ordering {
        self.cmp_key(other)
    }
}

impl PartialOrd for Expr {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[allow(clippy::should_implement_trait)]
impl Expr {
    #[inline]
    pub const fn zero() -> Self {
        Self::Rat(Rat::ZERO)
    }

    #[inline]
    pub const fn one() -> Self {
        Self::Rat(Rat::ONE)
    }

    #[inline]
    pub const fn int(n: i128) -> Self {
        Self::Rat(Rat::from_int(n))
    }

    #[inline]
    pub fn rat(num: i128, den: i128) -> Option<Self> {
        Rat::new(num, den).map(Self::Rat)
    }

    #[inline]
    pub fn sym(name: &str) -> Self {
        Self::Sym(name.to_string())
    }

    #[inline]
    pub fn pi() -> Self {
        Self::sym("pi")
    }

    #[inline]
    pub fn euler_e() -> Self {
        Self::sym("e")
    }

    #[inline]
    pub fn imag_i() -> Self {
        Self::sym("i")
    }

    #[inline]
    pub fn inf() -> Self {
        Self::sym("inf")
    }

    #[inline]
    pub fn is_zero(&self) -> bool {
        match self {
            Self::Rat(r) => r.is_zero(),
            Self::Float(f) => *f == 0.0,
            _ => false,
        }
    }

    #[inline]
    pub fn is_one(&self) -> bool {
        match self {
            Self::Rat(r) => r.is_one(),
            Self::Float(f) => *f == 1.0,
            _ => false,
        }
    }

    #[inline]
    pub fn is_neg_one(&self) -> bool {
        match self {
            Self::Rat(r) => r.is_neg_one(),
            Self::Float(f) => *f == -1.0,
            _ => false,
        }
    }

    #[inline]
    pub fn as_rat(&self) -> Option<Rat> {
        match self {
            Self::Rat(r) => Some(*r),
            _ => None,
        }
    }

    #[inline]
    pub fn as_int(&self) -> Option<i128> {
        match self {
            Self::Rat(r) if r.is_int() => Some(r.num),
            _ => None,
        }
    }

    #[inline]
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Rat(r) => Some(r.as_f64()),
            Self::Float(f) => Some(*f),
            _ => None,
        }
    }

    pub fn from_f64(v: f64) -> Self {
        if !v.is_finite() {
            return if v.is_sign_negative() {
                Self::neg(Self::inf())
            } else {
                Self::inf()
            };
        }
        if let Some(r) = Rat::from_f64_exact(v) {
            Self::Rat(r)
        } else {
            Self::Float(v)
        }
    }

    pub fn node_count(&self) -> usize {
        match self {
            Self::Rat(_) | Self::Float(_) | Self::Sym(_) => 1,
            Self::Add(v) | Self::Mul(v) | Self::Vec(v) | Self::Solutions(v) => {
                1 + v.iter().map(Self::node_count).sum::<usize>()
            }
            Self::Pow(a, b) | Self::Eq(a, b) => 1 + a.node_count() + b.node_count(),
            Self::Call(_, args) => 1 + args.iter().map(Self::node_count).sum::<usize>(),
            Self::Mat(rows) => {
                1 + rows
                    .iter()
                    .flat_map(|r| r.iter())
                    .map(Self::node_count)
                    .sum::<usize>()
            }
        }
    }

    pub fn contains_var(&self, var: &str) -> bool {
        match self {
            Self::Rat(_) | Self::Float(_) => false,
            Self::Sym(s) => s == var,
            Self::Add(v) | Self::Mul(v) | Self::Vec(v) | Self::Solutions(v) => {
                v.iter().any(|e| e.contains_var(var))
            }
            Self::Pow(a, b) | Self::Eq(a, b) => a.contains_var(var) || b.contains_var(var),
            Self::Call(_, args) => args.iter().any(|e| e.contains_var(var)),
            Self::Mat(rows) => rows.iter().any(|r| r.iter().any(|e| e.contains_var(var))),
        }
    }

    pub fn free_vars(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        self.collect_free_vars(&mut out);
        out
    }

    fn collect_free_vars(&self, out: &mut BTreeSet<String>) {
        match self {
            Self::Rat(_) | Self::Float(_) => {}
            Self::Sym(s) => {
                if !is_cas_constant(s) {
                    out.insert(s.clone());
                }
            }
            Self::Add(v) | Self::Mul(v) | Self::Vec(v) | Self::Solutions(v) => {
                for e in v {
                    e.collect_free_vars(out);
                }
            }
            Self::Pow(a, b) | Self::Eq(a, b) => {
                a.collect_free_vars(out);
                b.collect_free_vars(out);
            }
            Self::Call(_, args) => {
                for e in args {
                    e.collect_free_vars(out);
                }
            }
            Self::Mat(rows) => {
                for r in rows {
                    for e in r {
                        e.collect_free_vars(out);
                    }
                }
            }
        }
    }

    /// Deterministic structural ordering used to canonicalize `Add` and `Mul`.
    fn rank_kind(&self) -> u8 {
        match self {
            Self::Rat(_) => 0,
            Self::Float(_) => 1,
            Self::Sym(_) => 2,
            Self::Pow(_, _) => 3,
            Self::Call(_, _) => 4,
            Self::Mul(_) => 5,
            Self::Add(_) => 6,
            Self::Vec(_) => 7,
            Self::Mat(_) => 8,
            Self::Eq(_, _) => 9,
            Self::Solutions(_) => 10,
        }
    }

    fn cmp_key(&self, other: &Self) -> Ordering {
        let k = self.rank_kind().cmp(&other.rank_kind());
        if k != Ordering::Equal {
            return k;
        }
        match (self, other) {
            (Self::Rat(a), Self::Rat(b)) => a.cmp(b),
            (Self::Float(a), Self::Float(b)) => a.total_cmp(b),
            (Self::Sym(a), Self::Sym(b)) => a.cmp(b),
            (Self::Pow(a1, b1), Self::Pow(a2, b2)) | (Self::Eq(a1, b1), Self::Eq(a2, b2)) => {
                a1.cmp_key(a2).then_with(|| b1.cmp_key(b2))
            }
            (Self::Call(n1, a1), Self::Call(n2, a2)) => {
                n1.cmp(n2).then_with(|| cmp_expr_slice(a1, a2))
            }
            (Self::Add(a), Self::Add(b))
            | (Self::Mul(a), Self::Mul(b))
            | (Self::Vec(a), Self::Vec(b))
            | (Self::Solutions(a), Self::Solutions(b)) => cmp_expr_slice(a, b),
            (Self::Mat(a), Self::Mat(b)) => {
                let l = a.len().cmp(&b.len());
                if l != Ordering::Equal {
                    return l;
                }
                for (r1, r2) in a.iter().zip(b.iter()) {
                    let c = cmp_expr_slice(r1, r2);
                    if c != Ordering::Equal {
                        return c;
                    }
                }
                Ordering::Equal
            }
            _ => Ordering::Equal,
        }
    }

    pub fn add(a: Expr, b: Expr) -> Expr {
        match (a, b) {
            (Expr::Vec(va), Expr::Vec(vb)) if va.len() == vb.len() => Expr::Vec(
                va.into_iter()
                    .zip(vb)
                    .map(|(x, y)| Expr::add(x, y))
                    .collect(),
            ),
            (Expr::Mat(ma), Expr::Mat(mb))
                if ma.len() == mb.len() && ma.first().map(Vec::len) == mb.first().map(Vec::len) =>
            {
                Expr::Mat(
                    ma.into_iter()
                        .zip(mb)
                        .map(|(ra, rb)| {
                            ra.into_iter()
                                .zip(rb)
                                .map(|(x, y)| Expr::add(x, y))
                                .collect()
                        })
                        .collect(),
                )
            }
            (a, b) => simplify(Expr::Add(vec![a, b])),
        }
    }

    pub fn sub(a: Expr, b: Expr) -> Expr {
        Expr::add(a, Expr::neg(b))
    }

    pub fn neg(a: Expr) -> Expr {
        match a {
            Expr::Rat(r) => r.neg().map(Expr::Rat).unwrap_or(Expr::Float(-r.as_f64())),
            Expr::Float(f) => Expr::Float(-f),
            Expr::Vec(v) => Expr::Vec(v.into_iter().map(Expr::neg).collect()),
            Expr::Mat(m) => Expr::Mat(
                m.into_iter()
                    .map(|r| r.into_iter().map(Expr::neg).collect())
                    .collect(),
            ),
            other => simplify(Expr::Mul(vec![Expr::int(-1), other])),
        }
    }

    pub fn mul(a: Expr, b: Expr) -> Expr {
        match (a, b) {
            (Expr::Mat(ma), Expr::Mat(mb)) => linalg::mat_mul(&ma, &mb)
                .unwrap_or_else(|| Expr::Mul(vec![Expr::Mat(ma), Expr::Mat(mb)])),
            (Expr::Mat(ma), Expr::Vec(vb)) => linalg::mat_vec_mul(&ma, &vb)
                .unwrap_or_else(|| Expr::Mul(vec![Expr::Mat(ma), Expr::Vec(vb)])),
            (s, Expr::Vec(v)) | (Expr::Vec(v), s) => {
                Expr::Vec(v.into_iter().map(|e| Expr::mul(s.clone(), e)).collect())
            }
            (s, Expr::Mat(m)) | (Expr::Mat(m), s) => Expr::Mat(
                m.into_iter()
                    .map(|r| r.into_iter().map(|e| Expr::mul(s.clone(), e)).collect())
                    .collect(),
            ),
            (a, b) => simplify(Expr::Mul(vec![a, b])),
        }
    }

    pub fn div(a: Expr, b: Expr) -> Expr {
        if let (Expr::Rat(ra), Expr::Rat(rb)) = (&a, &b)
            && !rb.is_zero()
            && let Some(q) = ra.div(*rb)
        {
            return Expr::Rat(q);
        }
        Expr::mul(a, Expr::pow(b, Expr::int(-1)))
    }

    pub fn pow(base: Expr, exp: Expr) -> Expr {
        if let Expr::Mat(ref m) = base
            && let Some(k) = exp.as_int()
            && let Ok(k32) = i32::try_from(k)
            && let Some(res) = linalg::mat_pow(m, k32)
        {
            return res;
        }
        simplify(Expr::Pow(Box::new(base), Box::new(exp)))
    }

    pub fn call(name: &str, args: Vec<Expr>) -> Expr {
        simplify(Expr::Call(name.to_string(), args))
    }

    /// Substitute `var -> replacement` throughout `self` and simplify.
    pub fn substitute(&self, var: &str, replacement: &Expr) -> Expr {
        let mut map = BTreeMap::new();
        map.insert(var.to_string(), replacement.clone());
        simplify(self.substitute_map(&map, 0))
    }

    pub fn substitute_map(&self, map: &BTreeMap<String, Expr>, depth: usize) -> Expr {
        if depth >= MAX_CAS_DEPTH {
            return self.clone();
        }
        match self {
            Self::Rat(_) | Self::Float(_) => self.clone(),
            Self::Sym(s) => map.get(s).cloned().unwrap_or_else(|| self.clone()),
            Self::Add(terms) => Expr::Add(
                terms
                    .iter()
                    .map(|t| t.substitute_map(map, depth + 1))
                    .collect(),
            ),
            Self::Mul(factors) => Expr::Mul(
                factors
                    .iter()
                    .map(|f| f.substitute_map(map, depth + 1))
                    .collect(),
            ),
            Self::Pow(b, e) => Expr::Pow(
                Box::new(b.substitute_map(map, depth + 1)),
                Box::new(e.substitute_map(map, depth + 1)),
            ),
            Self::Call(name, args) => Expr::Call(
                name.clone(),
                args.iter()
                    .map(|a| a.substitute_map(map, depth + 1))
                    .collect(),
            ),
            Self::Eq(l, r) => Expr::Eq(
                Box::new(l.substitute_map(map, depth + 1)),
                Box::new(r.substitute_map(map, depth + 1)),
            ),
            Self::Vec(v) => Expr::Vec(v.iter().map(|e| e.substitute_map(map, depth + 1)).collect()),
            Self::Mat(rows) => Expr::Mat(
                rows.iter()
                    .map(|r| r.iter().map(|e| e.substitute_map(map, depth + 1)).collect())
                    .collect(),
            ),
            Self::Solutions(sols) => Expr::Solutions(
                sols.iter()
                    .map(|e| e.substitute_map(map, depth + 1))
                    .collect(),
            ),
        }
    }

    /// Evaluate `self` numerically into a complex `C64` given real/complex bindings.
    pub fn eval_complex(&self, env: &BTreeMap<String, C64>) -> Option<C64> {
        match self {
            Self::Rat(r) => Some(C64::real(r.as_f64())),
            Self::Float(f) => f.is_finite().then_some(C64::real(*f)),
            Self::Sym(s) => {
                if let Some(&v) = env.get(s) {
                    return Some(v);
                }
                match s.as_str() {
                    "pi" => Some(C64::real(math::PI)),
                    "tau" => Some(C64::real(math::TAU)),
                    "e" => Some(C64::real(math::E)),
                    "phi" => Some(C64::real(math::PHI)),
                    "i" => Some(C64::I),
                    _ => None,
                }
            }
            Self::Add(terms) => {
                let mut acc = C64::ZERO;
                for t in terms {
                    acc = acc.add(t.eval_complex(env)?);
                }
                acc.is_finite().then_some(acc)
            }
            Self::Mul(factors) => {
                let mut acc = C64::ONE;
                for f in factors {
                    acc = acc.mul(f.eval_complex(env)?);
                }
                acc.is_finite().then_some(acc)
            }
            Self::Pow(b, e) => {
                let bv = b.eval_complex(env)?;
                let ev = e.eval_complex(env)?;
                bv.pow(ev)
            }
            Self::Call(name, args) => {
                if args.len() != 1 {
                    return None;
                }
                let z = args[0].eval_complex(env)?;
                let out = match name.as_str() {
                    "sin" => z.sin(),
                    "cos" => z.cos(),
                    "tan" => z.tan()?,
                    "csc" => C64::ONE.div(z.sin())?,
                    "sec" => C64::ONE.div(z.cos())?,
                    "cot" => z.cos().div(z.sin())?,
                    "sinh" => z.sinh(),
                    "cosh" => z.cosh(),
                    "tanh" => z.tanh()?,
                    "exp" => z.exp(),
                    "ln" => z.ln()?,
                    "log10" => z.ln()?.div(C64::real(math::LN_10))?,
                    "log2" => z.ln()?.div(C64::real(math::LN_2))?,
                    "sqrt" => z.sqrt(),
                    "cbrt" => {
                        if z.is_real() {
                            C64::real(math::cbrt(z.re))
                        } else {
                            z.pow(C64::real(1.0 / 3.0))?
                        }
                    }
                    "abs" => C64::real(z.abs()),
                    "re" => C64::real(z.re),
                    "im" => C64::real(z.im),
                    "conj" => z.conj(),
                    "arg" => C64::real(z.arg()),
                    "asin" if z.is_real() => C64::real(math::asin(z.re)),
                    "acos" if z.is_real() => C64::real(math::acos(z.re)),
                    "atan" if z.is_real() => C64::real(math::atan(z.re)),
                    "asinh" if z.is_real() => C64::real(math::asinh(z.re)),
                    "acosh" if z.is_real() => C64::real(math::acosh(z.re)),
                    "atanh" if z.is_real() => C64::real(math::atanh(z.re)),
                    "erf" if z.is_real() => C64::real(math::erf(z.re)),
                    "erfc" if z.is_real() => C64::real(math::erfc(z.re)),
                    "gamma" if z.is_real() => C64::real(math::gamma(z.re)),
                    "sign" if z.is_real() => C64::real(if z.re > 0.0 {
                        1.0
                    } else if z.re < 0.0 {
                        -1.0
                    } else {
                        0.0
                    }),
                    "floor" if z.is_real() => C64::real(math::floor(z.re)),
                    "ceil" if z.is_real() => C64::real(math::ceil(z.re)),
                    _ => return None,
                };
                out.is_finite().then_some(out)
            }
            _ => None,
        }
    }

    pub fn eval_real(&self, var: &str, x: f64) -> Option<f64> {
        let mut env = BTreeMap::new();
        env.insert(var.to_string(), C64::real(x));
        let z = self.eval_complex(&env)?;
        if z.is_real() && z.re.is_finite() {
            Some(z.re)
        } else {
            None
        }
    }

    pub fn eval_const_complex(&self) -> Option<C64> {
        self.eval_complex(&BTreeMap::new())
    }

    /// Format `self` in clean, copyable mathematical notation.
    pub fn format_with(&self, decimal: DecimalSep) -> String {
        self.fmt_prec(0, decimal)
    }

    fn fmt_prec(&self, parent_prec: u8, decimal: DecimalSep) -> String {
        match self {
            Self::Rat(r) => {
                if r.is_int() {
                    format!("{}", r.num)
                } else {
                    let s = format!("{}/{}", r.num, r.den);
                    if parent_prec >= 3 {
                        format!("({s})")
                    } else {
                        s
                    }
                }
            }
            Self::Float(f) => format_number_with(*f, decimal),
            Self::Sym(s) => s.clone(),
            Self::Eq(l, r) => format!("{} = {}", l.fmt_prec(0, decimal), r.fmt_prec(0, decimal)),
            Self::Vec(items) => {
                let inner: Vec<String> = items.iter().map(|e| e.fmt_prec(0, decimal)).collect();
                format!("[{}]", inner.join(", "))
            }
            Self::Mat(rows) => {
                let inner: Vec<String> = rows
                    .iter()
                    .map(|r| {
                        let cols: Vec<String> = r.iter().map(|e| e.fmt_prec(0, decimal)).collect();
                        format!("[{}]", cols.join(", "))
                    })
                    .collect();
                format!("[{}]", inner.join(", "))
            }
            Self::Solutions(sols) => {
                if sols.is_empty() {
                    String::from("no solution")
                } else {
                    let parts: Vec<String> = sols.iter().map(|e| e.fmt_prec(0, decimal)).collect();
                    parts.join(", ")
                }
            }
            Self::Call(name, args) => {
                let parts: Vec<String> = args.iter().map(|e| e.fmt_prec(0, decimal)).collect();
                format!("{name}({})", parts.join(", "))
            }
            Self::Pow(base, exp) => {
                if **exp == Expr::Rat(Rat { num: 1, den: 2 }) {
                    return format!("sqrt({})", base.fmt_prec(0, decimal));
                }
                if **exp == Expr::Rat(Rat { num: -1, den: 2 }) {
                    let s = format!("1/sqrt({})", base.fmt_prec(0, decimal));
                    return if parent_prec >= 3 {
                        format!("({s})")
                    } else {
                        s
                    };
                }
                if let Expr::Rat(r) = **exp
                    && r.is_neg()
                {
                    let pos_exp = r.neg().map(Expr::Rat).unwrap_or(Expr::one());
                    let denom = if pos_exp.is_one() {
                        base.fmt_prec(3, decimal)
                    } else {
                        format!(
                            "{}^{}",
                            base.fmt_prec(4, decimal),
                            pos_exp.fmt_prec(4, decimal)
                        )
                    };
                    let s = format!("1/{denom}");
                    return if parent_prec >= 3 {
                        format!("({s})")
                    } else {
                        s
                    };
                }
                let bs = match **base {
                    Self::Rat(r) if r.is_neg() || !r.is_int() => {
                        format!("({})", base.fmt_prec(0, decimal))
                    }
                    Self::Float(f) if f < 0.0 => format!("({})", base.fmt_prec(0, decimal)),
                    _ => base.fmt_prec(4, decimal),
                };
                let es = match **exp {
                    Self::Rat(r) if !r.is_int() || r.is_neg() => {
                        format!("({})", exp.fmt_prec(0, decimal))
                    }
                    Self::Add(_) | Self::Mul(_) | Self::Pow(_, _) => {
                        format!("({})", exp.fmt_prec(0, decimal))
                    }
                    _ => exp.fmt_prec(4, decimal),
                };
                let s = format!("{bs}^{es}");
                if parent_prec >= 4 {
                    format!("({s})")
                } else {
                    s
                }
            }
            Self::Mul(factors) => {
                let s = format_mul(factors, decimal);
                if parent_prec >= 3 {
                    format!("({s})")
                } else {
                    s
                }
            }
            Self::Add(terms) => {
                let mut sorted: Vec<&Expr> = terms.iter().collect();
                // Display highest polynomial degree first, constants last.
                sorted.sort_by(|a, b| display_term_order(a, b));
                let mut out = String::new();
                for (idx, t) in sorted.iter().enumerate() {
                    let (neg, mag) = split_neg(t);
                    let piece = mag.fmt_prec(1, decimal);
                    if idx == 0 {
                        if neg {
                            out.push('-');
                        }
                        out.push_str(&piece);
                    } else if neg {
                        out.push_str(" - ");
                        out.push_str(&piece);
                    } else {
                        out.push_str(" + ");
                        out.push_str(&piece);
                    }
                }
                if parent_prec >= 2 {
                    format!("({out})")
                } else {
                    out
                }
            }
        }
    }

    /// Render `self` as clean LaTeX math notation.
    pub fn to_latex(&self) -> String {
        self.latex_prec(0)
    }

    fn latex_prec(&self, parent_prec: u8) -> String {
        match self {
            Self::Rat(r) => {
                if r.is_int() {
                    format!("{}", r.num)
                } else if r.num < 0 {
                    format!("-\\frac{{{}}}{{{}}}", r.num.unsigned_abs(), r.den)
                } else {
                    format!("\\frac{{{}}}{{{}}}", r.num, r.den)
                }
            }
            Self::Float(f) => format_number_with(*f, DecimalSep::Dot),
            Self::Sym(s) => match s.as_str() {
                "pi" => String::from("\\pi"),
                "tau" => String::from("\\tau"),
                "phi" => String::from("\\phi"),
                "inf" => String::from("\\infty"),
                "theta" => String::from("\\theta"),
                "alpha" => String::from("\\alpha"),
                "beta" => String::from("\\beta"),
                "gamma" => String::from("\\gamma"),
                "lambda" => String::from("\\lambda"),
                "omega" => String::from("\\omega"),
                other => other.to_string(),
            },
            Self::Eq(l, r) => format!("{} = {}", l.latex_prec(0), r.latex_prec(0)),
            Self::Vec(v) => {
                let cols: Vec<String> = v.iter().map(|e| e.latex_prec(0)).collect();
                format!("\\begin{{bmatrix}} {} \\end{{bmatrix}}", cols.join(" & "))
            }
            Self::Mat(rows) => {
                let rs: Vec<String> = rows
                    .iter()
                    .map(|r| {
                        let cols: Vec<String> = r.iter().map(|e| e.latex_prec(0)).collect();
                        cols.join(" & ")
                    })
                    .collect();
                format!("\\begin{{bmatrix}} {} \\end{{bmatrix}}", rs.join(" \\\\ "))
            }
            Self::Solutions(sols) => {
                let parts: Vec<String> = sols.iter().map(|e| e.latex_prec(0)).collect();
                parts.join(",\\; ")
            }
            Self::Call(name, args) => {
                if name == "sqrt" && args.len() == 1 {
                    return format!("\\sqrt{{{}}}", args[0].latex_prec(0));
                }
                if name == "abs" && args.len() == 1 {
                    return format!("\\left| {} \\right|", args[0].latex_prec(0));
                }
                let parts: Vec<String> = args.iter().map(|e| e.latex_prec(0)).collect();
                let fname = match name.as_str() {
                    "sin" | "cos" | "tan" | "csc" | "sec" | "cot" | "sinh" | "cosh" | "tanh"
                    | "ln" | "exp" => format!("\\{name}"),
                    "asin" => String::from("\\arcsin"),
                    "acos" => String::from("\\arccos"),
                    "atan" => String::from("\\arctan"),
                    other => format!("\\operatorname{{{other}}}"),
                };
                format!("{fname}\\left({}\\right)", parts.join(", "))
            }
            Self::Pow(base, exp) => {
                if **exp == Expr::Rat(Rat { num: 1, den: 2 }) {
                    return format!("\\sqrt{{{}}}", base.latex_prec(0));
                }
                if let Expr::Rat(r) = **exp
                    && r.is_neg()
                {
                    let pos = r.neg().map(Expr::Rat).unwrap_or(Expr::one());
                    let denom = if pos.is_one() {
                        base.latex_prec(0)
                    } else {
                        format!("{}^{{{}}}", base.latex_prec(4), pos.latex_prec(0))
                    };
                    return format!("\\frac{{1}}{{{denom}}}");
                }
                let bs = match **base {
                    Self::Add(_) | Self::Mul(_) | Self::Pow(_, _) => {
                        format!("\\left({}\\right)", base.latex_prec(0))
                    }
                    Self::Rat(r) if !r.is_int() || r.is_neg() => {
                        format!("\\left({}\\right)", base.latex_prec(0))
                    }
                    _ => base.latex_prec(4),
                };
                format!("{bs}^{{{}}}", exp.latex_prec(0))
            }
            Self::Mul(factors) => {
                let (num, den, neg) = split_mul_frac(factors);
                let num_s = if num.is_empty() {
                    String::from("1")
                } else {
                    num.iter()
                        .map(|f| f.latex_prec(2))
                        .collect::<Vec<_>>()
                        .join(" \\cdot ")
                };
                let body = if den.is_empty() {
                    num_s
                } else {
                    let den_s = den
                        .iter()
                        .map(|f| f.latex_prec(2))
                        .collect::<Vec<_>>()
                        .join(" \\cdot ");
                    format!("\\frac{{{num_s}}}{{{den_s}}}")
                };
                let full = if neg { format!("-{body}") } else { body };
                if parent_prec >= 3 {
                    format!("\\left({full}\\right)")
                } else {
                    full
                }
            }
            Self::Add(terms) => {
                let mut sorted: Vec<&Expr> = terms.iter().collect();
                sorted.sort_by(|a, b| display_term_order(a, b));
                let mut out = String::new();
                for (idx, t) in sorted.iter().enumerate() {
                    let (neg, mag) = split_neg(t);
                    let piece = mag.latex_prec(1);
                    if idx == 0 {
                        if neg {
                            out.push('-');
                        }
                        out.push_str(&piece);
                    } else if neg {
                        out.push_str(" - ");
                        out.push_str(&piece);
                    } else {
                        out.push_str(" + ");
                        out.push_str(&piece);
                    }
                }
                if parent_prec >= 2 {
                    format!("\\left({out}\\right)")
                } else {
                    out
                }
            }
        }
    }
}

fn cmp_expr_slice(a: &[Expr], b: &[Expr]) -> Ordering {
    let l = a.len().cmp(&b.len());
    if l != Ordering::Equal {
        return l;
    }
    for (x, y) in a.iter().zip(b.iter()) {
        let c = x.cmp_key(y);
        if c != Ordering::Equal {
            return c;
        }
    }
    Ordering::Equal
}

pub(crate) fn is_cas_constant(name: &str) -> bool {
    matches!(name, "pi" | "tau" | "e" | "phi" | "i" | "inf")
}

fn term_display_degree(e: &Expr) -> (i32, u8) {
    match e {
        Expr::Rat(_) | Expr::Float(_) => (0, 2),
        Expr::Sym(s) if s == "i" => (0, 1),
        Expr::Sym(_) => (1, 0),
        Expr::Pow(b, p) => {
            if let Some(k) = p.as_int()
                && !matches!(**b, Expr::Rat(_) | Expr::Float(_))
            {
                (k.clamp(i32::MIN as i128, i32::MAX as i128) as i32, 0)
            } else {
                (1, 0)
            }
        }
        Expr::Mul(fs) => {
            let mut deg = 0i32;
            let mut has_non_const = false;
            let mut has_imag = false;
            for f in fs {
                match f {
                    Expr::Rat(_) | Expr::Float(_) => {}
                    Expr::Sym(s) if s == "i" => has_imag = true,
                    Expr::Sym(_) => {
                        has_non_const = true;
                        deg = deg.saturating_add(1);
                    }
                    Expr::Pow(_, p) => {
                        has_non_const = true;
                        if let Some(k) = p.as_int() {
                            deg = deg.saturating_add(k.clamp(-1000, 1000) as i32);
                        } else {
                            deg = deg.saturating_add(1);
                        }
                    }
                    _ => {
                        has_non_const = true;
                        deg = deg.saturating_add(1);
                    }
                }
            }
            if has_non_const {
                (deg, 0)
            } else if has_imag {
                (0, 1)
            } else {
                (0, 2)
            }
        }
        _ => (1, 0),
    }
}

fn display_term_order(a: &Expr, b: &Expr) -> Ordering {
    let (da, ka) = term_display_degree(a);
    let (db, kb) = term_display_degree(b);
    // Non-constants before constants, higher degrees first, real before imaginary.
    match (ka == 0, kb == 0) {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (true, true) => db.cmp(&da).then_with(|| a.cmp_key(b)),
        (false, false) => kb.cmp(&ka).then_with(|| a.cmp_key(b)),
    }
}

fn split_neg(e: &Expr) -> (bool, Expr) {
    match e {
        Expr::Rat(r) if r.is_neg() => (true, Expr::Rat(r.abs().unwrap_or(*r))),
        Expr::Float(f) if *f < 0.0 => (true, Expr::Float(-*f)),
        Expr::Mul(fs) => {
            if let Some(Expr::Rat(r)) = fs.first()
                && r.is_neg()
            {
                let mut rest = fs[1..].to_vec();
                let abs_r = r.abs().unwrap_or(*r);
                if !abs_r.is_one() {
                    rest.insert(0, Expr::Rat(abs_r));
                }
                let mag = if rest.len() == 1 {
                    rest.pop().unwrap_or(Expr::one())
                } else {
                    Expr::Mul(rest)
                };
                return (true, mag);
            }
            if let Some(Expr::Float(f)) = fs.first()
                && *f < 0.0
            {
                let mut rest = fs[1..].to_vec();
                if (-*f - 1.0).abs() > 1e-12 {
                    rest.insert(0, Expr::Float(-*f));
                }
                let mag = if rest.len() == 1 {
                    rest.pop().unwrap_or(Expr::one())
                } else {
                    Expr::Mul(rest)
                };
                return (true, mag);
            }
            (false, e.clone())
        }
        _ => (false, e.clone()),
    }
}

fn split_mul_frac(factors: &[Expr]) -> (Vec<Expr>, Vec<Expr>, bool) {
    let mut neg = false;
    let mut num = Vec::new();
    let mut den = Vec::new();
    for f in factors {
        match f {
            Expr::Rat(r) => {
                if r.is_neg() {
                    neg = !neg;
                }
                let an = r.num.unsigned_abs();
                if an != 1 {
                    num.push(Expr::int(an as i128));
                }
                if r.den != 1 {
                    den.push(Expr::int(r.den));
                }
            }
            Expr::Float(v) => {
                if *v < 0.0 {
                    neg = !neg;
                    let av = -*v;
                    if (av - 1.0).abs() > 1e-12 {
                        num.push(Expr::Float(av));
                    }
                } else {
                    num.push(Expr::Float(*v));
                }
            }
            Expr::Pow(b, e) => {
                if let Expr::Rat(r) = **e
                    && r.is_neg()
                {
                    let pos = r.abs().unwrap_or(r);
                    if pos.is_one() {
                        den.push((**b).clone());
                    } else {
                        den.push(Expr::Pow(b.clone(), Box::new(Expr::Rat(pos))));
                    }
                } else {
                    num.push(f.clone());
                }
            }
            _ => num.push(f.clone()),
        }
    }
    (num, den, neg)
}

fn format_mul(factors: &[Expr], decimal: DecimalSep) -> String {
    let (num, den, neg) = split_mul_frac(factors);
    let num_str = if num.is_empty() {
        String::from("1")
    } else {
        num.iter()
            .map(|f| f.fmt_prec(2, decimal))
            .collect::<Vec<_>>()
            .join("*")
    };
    let body = if den.is_empty() {
        num_str
    } else if den.len() == 1 {
        let ds = match &den[0] {
            Expr::Add(_) | Expr::Mul(_) => format!("({})", den[0].fmt_prec(0, decimal)),
            other => other.fmt_prec(3, decimal),
        };
        format!("{num_str}/{ds}")
    } else {
        let ds = den
            .iter()
            .map(|f| f.fmt_prec(2, decimal))
            .collect::<Vec<_>>()
            .join("*");
        format!("{num_str}/({ds})")
    };
    if neg { format!("-{body}") } else { body }
}

// ---------------------------------------------------------------------------
// Algebraic Simplifier & Expander
// ---------------------------------------------------------------------------

/// Canonically simplify a symbolic expression.
pub fn simplify(expr: Expr) -> Expr {
    simplify_rec(expr, 0)
}

fn simplify_rec(expr: Expr, depth: usize) -> Expr {
    if depth >= MAX_CAS_DEPTH {
        return expr;
    }
    match expr {
        Expr::Rat(_) | Expr::Sym(_) => expr,
        Expr::Float(f) => {
            if f == 0.0 {
                Expr::zero()
            } else {
                Expr::Float(f)
            }
        }
        Expr::Eq(l, r) => Expr::Eq(
            Box::new(simplify_rec(*l, depth + 1)),
            Box::new(simplify_rec(*r, depth + 1)),
        ),
        Expr::Vec(v) => Expr::Vec(v.into_iter().map(|e| simplify_rec(e, depth + 1)).collect()),
        Expr::Mat(rows) => Expr::Mat(
            rows.into_iter()
                .map(|r| r.into_iter().map(|e| simplify_rec(e, depth + 1)).collect())
                .collect(),
        ),
        Expr::Solutions(s) => {
            Expr::Solutions(s.into_iter().map(|e| simplify_rec(e, depth + 1)).collect())
        }
        Expr::Add(terms) => simplify_add(terms, depth),
        Expr::Mul(factors) => simplify_mul(factors, depth),
        Expr::Pow(b, e) => simplify_pow(*b, *e, depth),
        Expr::Call(name, args) => simplify_call(name, args, depth),
    }
}

fn split_coeff(e: Expr) -> (Option<Rat>, Option<f64>, Expr) {
    match e {
        Expr::Rat(r) => (Some(r), None, Expr::one()),
        Expr::Float(f) => (None, Some(f), Expr::one()),
        Expr::Mul(mut fs) => {
            if let Some(&Expr::Rat(r)) = fs.first() {
                fs.remove(0);
                let rest = if fs.is_empty() {
                    Expr::one()
                } else if fs.len() == 1 {
                    fs.pop().unwrap_or(Expr::one())
                } else {
                    Expr::Mul(fs)
                };
                (Some(r), None, rest)
            } else if let Some(&Expr::Float(f)) = fs.first() {
                fs.remove(0);
                let rest = if fs.is_empty() {
                    Expr::one()
                } else if fs.len() == 1 {
                    fs.pop().unwrap_or(Expr::one())
                } else {
                    Expr::Mul(fs)
                };
                (None, Some(f), rest)
            } else {
                (Some(Rat::ONE), None, Expr::Mul(fs))
            }
        }
        other => (Some(Rat::ONE), None, other),
    }
}

fn simplify_add(terms: Vec<Expr>, depth: usize) -> Expr {
    let mut flat = Vec::with_capacity(terms.len());
    for t in terms {
        let st = simplify_rec(t, depth + 1);
        match st {
            Expr::Add(sub) => flat.extend(sub),
            other => flat.push(other),
        }
    }
    let mut rat_const = Rat::ZERO;
    let mut float_const = 0.0f64;
    let mut has_float = false;
    // Map canonical symbolic base -> (exact_rat, float_acc, uses_float)
    let mut buckets: BTreeMap<Expr, (Rat, f64, bool)> = BTreeMap::new();

    for t in flat {
        match t {
            Expr::Rat(r) => {
                if let Some(sum) = rat_const.add(r) {
                    rat_const = sum;
                } else {
                    float_const += rat_const.as_f64() + r.as_f64();
                    rat_const = Rat::ZERO;
                    has_float = true;
                }
            }
            Expr::Float(f) => {
                float_const += f;
                has_float = true;
            }
            other => {
                let (rc, fc, base) = split_coeff(other);
                let entry = buckets.entry(base).or_insert((Rat::ZERO, 0.0, false));
                if let Some(r) = rc {
                    if !entry.2 {
                        if let Some(sum) = entry.0.add(r) {
                            entry.0 = sum;
                        } else {
                            entry.1 = entry.0.as_f64() + r.as_f64();
                            entry.0 = Rat::ZERO;
                            entry.2 = true;
                        }
                    } else {
                        entry.1 += r.as_f64();
                    }
                } else if let Some(f) = fc {
                    if !entry.2 {
                        entry.1 = entry.0.as_f64();
                        entry.0 = Rat::ZERO;
                        entry.2 = true;
                    }
                    entry.1 += f;
                }
            }
        }
    }

    // Pythagorean identity: a*sin(u)^2 + a*cos(u)^2 -> a
    let keys: Vec<Expr> = buckets.keys().cloned().collect();
    for k in keys {
        if let Expr::Pow(ref b, ref e) = k
            && **e == Expr::int(2)
            && let Expr::Call(ref fname, ref args) = **b
            && fname == "sin"
            && args.len() == 1
        {
            let cos_key = Expr::Pow(
                Box::new(Expr::Call(String::from("cos"), args.clone())),
                Box::new(Expr::int(2)),
            );
            if let (Some(&s_c), Some(&c_c)) = (buckets.get(&k), buckets.get(&cos_key))
                && !s_c.2
                && !c_c.2
                && s_c.0 == c_c.0
                && !s_c.0.is_zero()
            {
                buckets.remove(&k);
                buckets.remove(&cos_key);
                if let Some(sum) = rat_const.add(s_c.0) {
                    rat_const = sum;
                } else {
                    float_const += s_c.0.as_f64();
                    has_float = true;
                }
            }
        }
    }

    let mut out = Vec::new();
    if has_float {
        let total = float_const + rat_const.as_f64();
        if math::abs(total) > 1e-14 {
            out.push(Expr::Float(total));
        }
    } else if !rat_const.is_zero() {
        out.push(Expr::Rat(rat_const));
    }

    for (base, (rc, fc, use_f)) in buckets {
        if use_f {
            if math::abs(fc) <= 1e-14 {
                continue;
            }
            if math::abs(fc - 1.0) <= 1e-14 {
                out.push(base);
            } else {
                out.push(simplify_mul(vec![Expr::Float(fc), base], depth + 1));
            }
        } else {
            if rc.is_zero() {
                continue;
            }
            if rc.is_one() {
                out.push(base);
            } else {
                out.push(simplify_mul(vec![Expr::Rat(rc), base], depth + 1));
            }
        }
    }

    if out.is_empty() {
        Expr::zero()
    } else if out.len() == 1 {
        out.pop().unwrap_or(Expr::zero())
    } else {
        out.sort();
        Expr::Add(out)
    }
}

fn simplify_mul(factors: Vec<Expr>, depth: usize) -> Expr {
    let mut flat = Vec::with_capacity(factors.len());
    for f in factors {
        let sf = simplify_rec(f, depth + 1);
        match sf {
            Expr::Mul(sub) => flat.extend(sub),
            other => flat.push(other),
        }
    }

    let mut rat_coeff = Rat::ONE;
    let mut float_coeff = 1.0f64;
    let mut has_float = false;
    let mut powers: BTreeMap<Expr, Expr> = BTreeMap::new();

    for f in flat {
        match f {
            Expr::Rat(r) => {
                if r.is_zero() {
                    return Expr::zero();
                }
                if let Some(p) = rat_coeff.mul(r) {
                    rat_coeff = p;
                } else {
                    float_coeff *= rat_coeff.as_f64() * r.as_f64();
                    rat_coeff = Rat::ONE;
                    has_float = true;
                }
            }
            Expr::Float(v) => {
                if v == 0.0 {
                    return Expr::zero();
                }
                float_coeff *= v;
                has_float = true;
            }
            Expr::Pow(base, exp) => {
                let entry = powers.entry(*base).or_insert_with(Expr::zero);
                let next_e = simplify_rec(Expr::Add(vec![entry.clone(), *exp]), depth + 1);
                *entry = next_e;
            }
            other => {
                let entry = powers.entry(other).or_insert_with(Expr::zero);
                let next_e = simplify_rec(Expr::Add(vec![entry.clone(), Expr::one()]), depth + 1);
                *entry = next_e;
            }
        }
    }

    // Simplify powers of `i`: i^(4k+r)
    if let Some(i_exp) = powers.get(&Expr::imag_i()).cloned()
        && let Some(k) = i_exp.as_int()
    {
        powers.remove(&Expr::imag_i());
        match k.rem_euclid(4) {
            0 => {}
            1 => {
                powers.insert(Expr::imag_i(), Expr::one());
            }
            2 => {
                rat_coeff = rat_coeff.neg().unwrap_or(Rat::NEG_ONE);
            }
            _ => {
                rat_coeff = rat_coeff.neg().unwrap_or(Rat::NEG_ONE);
                powers.insert(Expr::imag_i(), Expr::one());
            }
        }
    }

    // Combine positive rational square roots: `sqrt(2)*sqrt(3) -> sqrt(6)`, `sqrt(2)*sqrt(8) -> 4`.
    let half = Expr::Rat(Rat { num: 1, den: 2 });
    let mut sqrt_rat_keys: Vec<Expr> = Vec::new();
    let mut sqrt_prod = Rat::ONE;
    let mut sqrt_ok = true;
    for (base, exp) in &powers {
        if *exp == half
            && let Expr::Rat(r) = base
            && !r.is_neg()
            && !r.is_zero()
        {
            if let Some(p) = sqrt_prod.mul(*r) {
                sqrt_prod = p;
                sqrt_rat_keys.push(base.clone());
            } else {
                sqrt_ok = false;
                break;
            }
        }
    }
    let mut out = Vec::new();
    let mut extra_rat = Rat::ONE;
    if sqrt_ok && sqrt_rat_keys.len() >= 2 {
        for k in &sqrt_rat_keys {
            powers.remove(k);
        }
        let combined = simplify_rat_sqrt(sqrt_prod);
        match combined {
            Expr::Rat(r) => {
                if let Some(p) = extra_rat.mul(r) {
                    extra_rat = p;
                } else {
                    float_coeff *= r.as_f64();
                    has_float = true;
                }
            }
            Expr::Mul(sub) => {
                for sf in sub {
                    if let Expr::Rat(r) = sf {
                        if let Some(p) = extra_rat.mul(r) {
                            extra_rat = p;
                        } else {
                            float_coeff *= r.as_f64();
                            has_float = true;
                        }
                    } else {
                        out.push(sf);
                    }
                }
            }
            other => out.push(other),
        }
    }
    for (base, exp) in powers {
        if exp.is_zero() {
            continue;
        }
        let term = if exp.is_one() {
            base
        } else {
            simplify_pow(base, exp, depth + 1)
        };
        match term {
            Expr::Rat(r) => {
                if r.is_zero() {
                    return Expr::zero();
                }
                if let Some(p) = extra_rat.mul(r) {
                    extra_rat = p;
                } else {
                    float_coeff *= r.as_f64();
                    has_float = true;
                }
            }
            Expr::Float(v) => {
                if v == 0.0 {
                    return Expr::zero();
                }
                float_coeff *= v;
                has_float = true;
            }
            Expr::Mul(sub) => {
                for sf in sub {
                    if let Expr::Rat(r) = sf {
                        if let Some(p) = extra_rat.mul(r) {
                            extra_rat = p;
                        } else {
                            float_coeff *= r.as_f64();
                            has_float = true;
                        }
                    } else {
                        out.push(sf);
                    }
                }
            }
            other => out.push(other),
        }
    }

    if let Some(p) = rat_coeff.mul(extra_rat) {
        rat_coeff = p;
    } else {
        float_coeff *= rat_coeff.as_f64() * extra_rat.as_f64();
        rat_coeff = Rat::ONE;
        has_float = true;
    }

    out.sort();

    // Auto-simplify constant complex arithmetic: `(a + b*i)*(c + d*i)` and `1/(a + b*i)`.
    if depth <= 6
        && out.iter().any(|f| f.contains_var("i"))
        && out.iter().all(|f| f.free_vars().is_empty())
    {
        // Complex denominator rationalization: `(a + b*i)^-1 -> (a - b*i)/(a^2 + b^2)`.
        let mut changed = false;
        let mut rewritten = Vec::with_capacity(out.len());
        for f in &out {
            if let Expr::Pow(b, e) = f
                && **e == Expr::int(-1)
                && matches!(**b, Expr::Add(_))
                && b.contains_var("i")
                && let Some((re, im)) = split_add_complex_no_expand(b)
                && !re.contains_var("i")
                && !im.contains_var("i")
                && !im.is_zero()
            {
                let norm2 = simplify_rec(
                    Expr::Add(vec![
                        Expr::Pow(Box::new(re.clone()), Box::new(Expr::int(2))),
                        Expr::Pow(Box::new(im.clone()), Box::new(Expr::int(2))),
                    ]),
                    depth + 1,
                );
                if !norm2.is_zero() && !norm2.contains_var("i") {
                    let conj = simplify_rec(
                        Expr::Add(vec![re, Expr::Mul(vec![Expr::int(-1), im, Expr::imag_i()])]),
                        depth + 1,
                    );
                    rewritten.push(simplify_rec(
                        Expr::Mul(vec![
                            conj,
                            Expr::Pow(Box::new(norm2), Box::new(Expr::int(-1))),
                        ]),
                        depth + 1,
                    ));
                    changed = true;
                    continue;
                }
            }
            rewritten.push(f.clone());
        }
        if changed {
            if !rat_coeff.is_one() {
                rewritten.insert(0, Expr::Rat(rat_coeff));
            }
            if has_float {
                rewritten.insert(0, Expr::Float(float_coeff));
            }
            return simplify_rec(Expr::Mul(rewritten), depth + 1);
        }
        // Distribute constant complex products when at least one factor is a sum containing `i`.
        if out.len() >= 2
            && out.iter().any(|f| matches!(f, Expr::Add(_)))
            && !out
                .iter()
                .any(|f| matches!(f, Expr::Pow(_, e) if e.as_int().is_some_and(|k| k < 0)))
        {
            let mut acc = if has_float {
                Expr::Float(float_coeff * rat_coeff.as_f64())
            } else {
                Expr::Rat(rat_coeff)
            };
            for f in out {
                acc = distribute_mul(acc, f, depth + 1);
            }
            return simplify_rec(acc, depth + 1);
        }
    }

    // Exact univariate rational cancellation: P(x) * Q(x)^-1 via polynomial GCD + content reduction.
    if depth <= 6 && !out.is_empty() {
        let mut num_parts = Vec::new();
        let mut den_parts = Vec::new();
        for f in &out {
            match f {
                Expr::Pow(b, e) if matches!(**e, Expr::Rat(r) if r.is_neg() && r.is_int()) => {
                    let pos = e.as_int().unwrap_or(-1).unsigned_abs();
                    if pos <= 4 {
                        for _ in 0..pos {
                            den_parts.push((**b).clone());
                        }
                    } else {
                        den_parts.clear();
                        break;
                    }
                }
                other => num_parts.push(other.clone()),
            }
        }
        if !den_parts.is_empty() && (!num_parts.is_empty() || !rat_coeff.is_one()) {
            let num_e = if num_parts.is_empty() {
                Expr::Rat(rat_coeff)
            } else if num_parts.len() == 1 {
                if rat_coeff.is_one() {
                    num_parts[0].clone()
                } else {
                    Expr::Mul(vec![Expr::Rat(rat_coeff), num_parts[0].clone()])
                }
            } else {
                let mut ns = num_parts;
                if !rat_coeff.is_one() {
                    ns.insert(0, Expr::Rat(rat_coeff));
                }
                Expr::Mul(ns)
            };
            let den_e = if den_parts.len() == 1 {
                den_parts[0].clone()
            } else {
                Expr::Mul(den_parts)
            };
            let vars = {
                let mut vs = num_e.free_vars();
                vs.extend(den_e.free_vars());
                vs
            };
            if vars.len() == 1
                && let Some(var) = vars.into_iter().next()
                && let (Some(pn), Some(pd)) = (
                    poly::PolyQ::from_expr(&num_e, &var),
                    poly::PolyQ::from_expr(&den_e, &var),
                )
                && !pd.is_zero()
                && pd.degree() >= 1
            {
                let g = pn.gcd(&pd);
                let (mut qn, mut qd) = if g.degree() >= 1
                    && let (Some((a, _)), Some((b, _))) = (pn.div_rem(&g), pd.div_rem(&g))
                {
                    (a, b)
                } else {
                    (pn.clone(), pd.clone())
                };
                // Normalize denominator to primitive integer form so `4/(4*x^2 - 4) -> 1/(x^2 - 1)`.
                let mut reduced_content = false;
                if let Some((d_scale, d_ints)) = qd.primitive_int()
                    && !d_scale.is_one()
                    && let Some(inv_d) = Rat::ONE.div(d_scale)
                    && let Some(scaled_n) = qn.scale(inv_d)
                {
                    qn = scaled_n;
                    qd = poly::PolyQ::from_coeffs(d_ints.into_iter().map(Rat::from_int).collect());
                    reduced_content = true;
                }
                if g.degree() >= 1 || reduced_content {
                    let mut simplified_num = qn.to_expr(&var);
                    if has_float {
                        simplified_num = Expr::mul(Expr::Float(float_coeff), simplified_num);
                    }
                    if qd.degree() == 0 {
                        let c = qd.coeffs.first().copied().unwrap_or(Rat::ONE);
                        return simplify_rec(Expr::div(simplified_num, Expr::Rat(c)), depth + 1);
                    }
                    return simplify_rec(
                        Expr::Mul(vec![
                            simplified_num,
                            Expr::Pow(Box::new(qd.to_expr(&var)), Box::new(Expr::int(-1))),
                        ]),
                        depth + 1,
                    );
                }
            }
        }
    }

    if has_float {
        let total = float_coeff * rat_coeff.as_f64();
        if math::abs(total) <= 1e-15 {
            return Expr::zero();
        }
        if out.is_empty() {
            return Expr::Float(total);
        }
        if math::abs(total - 1.0) > 1e-14 {
            out.insert(0, Expr::Float(total));
        }
    } else {
        if rat_coeff.is_zero() {
            return Expr::zero();
        }
        if out.is_empty() {
            return Expr::Rat(rat_coeff);
        }
        if !rat_coeff.is_one() {
            out.insert(0, Expr::Rat(rat_coeff));
        }
    }

    if out.len() == 1 {
        out.pop().unwrap_or(Expr::one())
    } else {
        Expr::Mul(out)
    }
}

fn simplify_pow(base: Expr, exp: Expr, depth: usize) -> Expr {
    let b = simplify_rec(base, depth + 1);
    let e = simplify_rec(exp, depth + 1);

    if e.is_zero() {
        return Expr::one();
    }
    if e.is_one() {
        return b;
    }
    if b.is_one() {
        return Expr::one();
    }
    if b.is_zero()
        && let Some(v) = e.as_f64()
        && v > 0.0
    {
        return Expr::zero();
    }

    // i^k
    if b == Expr::imag_i()
        && let Some(k) = e.as_int()
    {
        return match k.rem_euclid(4) {
            0 => Expr::one(),
            1 => Expr::imag_i(),
            2 => Expr::int(-1),
            _ => Expr::Mul(vec![Expr::int(-1), Expr::imag_i()]),
        };
    }

    // e^(ln(u)) = u and e^(i*pi) = -1, e^(2*i*pi) = 1
    if b == Expr::euler_e() {
        if let Expr::Call(ref name, ref args) = e
            && name == "ln"
            && args.len() == 1
        {
            return args[0].clone();
        }
        if let Some(k) = extract_i_pi_multiple(&e) {
            if k.is_int() {
                return if k.num.rem_euclid(2) == 0 {
                    Expr::one()
                } else {
                    Expr::int(-1)
                };
            }
            if k == (Rat { num: 1, den: 2 }) {
                return Expr::imag_i();
            }
            if k == (Rat { num: -1, den: 2 }) || k == (Rat { num: 3, den: 2 }) {
                return Expr::neg(Expr::imag_i());
            }
        }
    }

    // Exact rational ^ integer
    if let (Expr::Rat(rb), Some(k)) = (&b, e.as_int())
        && let Ok(k32) = i32::try_from(k)
        && let Some(p) = rb.pow_i32(k32)
    {
        return Expr::Rat(p);
    }

    // Exact rational square root simplification: sqrt(12) = 2*sqrt(3), sqrt(-4) = 2*i
    if let (Expr::Rat(rb), Expr::Rat(re)) = (&b, &e)
        && *re == (Rat { num: 1, den: 2 })
    {
        return simplify_rat_sqrt(*rb);
    }

    // Float ^ Float (real non-negative or integer exp)
    if let (Some(bf), Some(ef)) = (b.as_f64(), e.as_f64())
        && (matches!(b, Expr::Float(_)) || matches!(e, Expr::Float(_)))
        && let Some(val) = math::powf(bf, ef)
    {
        return Expr::Float(val);
    }

    // (a^m)^n = a^(m*n) when n is an integer
    if let Expr::Pow(inner_b, inner_e) = b.clone()
        && e.as_int().is_some()
    {
        let prod = simplify_rec(Expr::Mul(vec![*inner_e, e]), depth + 1);
        return simplify_pow(*inner_b, prod, depth + 1);
    }

    // (a * b)^k = a^k * b^k for integer k (and positive rational k when factors are positive rationals)
    if let Expr::Mul(ref fs) = b
        && e.as_int().is_some()
        && fs.len() <= 16
    {
        let mapped: Vec<Expr> = fs
            .iter()
            .map(|f| simplify_pow(f.clone(), e.clone(), depth + 1))
            .collect();
        return simplify_mul(mapped, depth + 1);
    }

    // Complex binomial integer power: (a + b*i)^k for small |k| <= 12
    if depth <= 6
        && let Some(k) = e.as_int()
        && k.unsigned_abs() <= 12
        && k > 0
        && b.contains_var("i")
        && b.free_vars().is_empty()
    {
        let mut acc = Expr::one();
        for _ in 0..k {
            acc = distribute_mul(acc, b.clone(), depth + 1);
        }
        return simplify_rec(acc, depth + 1);
    }

    Expr::Pow(Box::new(b), Box::new(e))
}

fn extract_i_pi_multiple(e: &Expr) -> Option<Rat> {
    let mut coeff = Rat::ONE;
    let mut has_i = false;
    let mut has_pi = false;
    let factors: &[Expr] = match e {
        Expr::Mul(fs) => fs.as_slice(),
        _ => return None,
    };
    for f in factors {
        match f {
            Expr::Rat(r) => coeff = coeff.mul(*r)?,
            Expr::Sym(s) if s == "i" => {
                if has_i {
                    return None;
                }
                has_i = true;
            }
            Expr::Sym(s) if s == "pi" => {
                if has_pi {
                    return None;
                }
                has_pi = true;
            }
            _ => return None,
        }
    }
    (has_i && has_pi).then_some(coeff)
}

fn simplify_rat_sqrt(r: Rat) -> Expr {
    if r.is_zero() {
        return Expr::zero();
    }
    if r.is_neg() {
        let pos = simplify_rat_sqrt(r.abs().unwrap_or(r));
        return simplify(Expr::Mul(vec![pos, Expr::imag_i()]));
    }
    // Pull out square factors from numerator and denominator.
    let (n_out, n_in) = split_square_u128(r.num as u128);
    let (d_out, d_in) = split_square_u128(r.den as u128);
    // Rationalize denominator: sqrt(n_in / d_in) = sqrt(n_in * d_in) / d_in
    let (rad_out, rad_in) = match n_in.checked_mul(d_in) {
        Some(p) => split_square_u128(p),
        None => {
            return Expr::Pow(
                Box::new(Expr::Rat(r)),
                Box::new(Expr::Rat(Rat { num: 1, den: 2 })),
            );
        }
    };
    let coeff_num = n_out.checked_mul(rad_out);
    let coeff_den = d_out.checked_mul(d_in);
    let (Some(cn), Some(cd)) = (coeff_num, coeff_den) else {
        return Expr::Pow(
            Box::new(Expr::Rat(r)),
            Box::new(Expr::Rat(Rat { num: 1, den: 2 })),
        );
    };
    let (Ok(cn_i), Ok(cd_i)) = (i128::try_from(cn), i128::try_from(cd)) else {
        return Expr::Pow(
            Box::new(Expr::Rat(r)),
            Box::new(Expr::Rat(Rat { num: 1, den: 2 })),
        );
    };
    let coeff = Rat::new(cn_i, cd_i).unwrap_or(Rat::ONE);
    if rad_in == 1 {
        Expr::Rat(coeff)
    } else if let Ok(ri) = i128::try_from(rad_in) {
        let root = Expr::Pow(
            Box::new(Expr::int(ri)),
            Box::new(Expr::Rat(Rat { num: 1, den: 2 })),
        );
        if coeff.is_one() {
            root
        } else {
            Expr::Mul(vec![Expr::Rat(coeff), root])
        }
    } else {
        Expr::Pow(
            Box::new(Expr::Rat(r)),
            Box::new(Expr::Rat(Rat { num: 1, den: 2 })),
        )
    }
}

fn split_square_u128(mut n: u128) -> (u128, u128) {
    if n <= 1 {
        return (1, n);
    }
    // Check perfect square first via integer sqrt.
    let s = isqrt_u128(n);
    if s * s == n {
        return (s, 1);
    }
    let mut out = 1u128;
    let mut d = 2u128;
    while d <= 10_000 && d * d <= n {
        while n.is_multiple_of(d * d) {
            out *= d;
            n /= d * d;
        }
        d += if d == 2 { 1 } else { 2 };
    }
    (out, n)
}

pub(crate) fn isqrt_u128(n: u128) -> u128 {
    if n < 2 {
        return n;
    }
    let mut x = 1u128 << ((128 - n.leading_zeros()).div_ceil(2));
    loop {
        let next = (x + n / x) >> 1;
        if next >= x {
            return x;
        }
        x = next;
    }
}

fn extract_pi_multiple(e: &Expr) -> Option<Rat> {
    match e {
        Expr::Rat(r) if r.is_zero() => Some(Rat::ZERO),
        Expr::Sym(s) if s == "pi" => Some(Rat::ONE),
        Expr::Mul(fs) if fs.len() == 2 => match (&fs[0], &fs[1]) {
            (Expr::Rat(r), Expr::Sym(s)) | (Expr::Sym(s), Expr::Rat(r)) if s == "pi" => Some(*r),
            _ => None,
        },
        _ => None,
    }
}

fn exact_sin_pi_frac(q: Rat) -> Option<Expr> {
    // Reduce q modulo 2 into [0, 2).
    let two = Rat::from_int(2);
    let mut rem = q;
    let turns = rem.num.div_euclid(2 * rem.den);
    rem = rem.sub(two.mul(Rat::from_int(turns))?)?;
    // Normalize to denominator 12 if possible.
    if 12i128 % rem.den != 0 {
        return None;
    }
    let k = (rem.num * (12 / rem.den)).rem_euclid(24);
    let sqrt2 = Expr::Pow(
        Box::new(Expr::int(2)),
        Box::new(Expr::Rat(Rat { num: 1, den: 2 })),
    );
    let sqrt3 = Expr::Pow(
        Box::new(Expr::int(3)),
        Box::new(Expr::Rat(Rat { num: 1, den: 2 })),
    );
    let half = Expr::Rat(Rat { num: 1, den: 2 });
    match k {
        0 | 12 => Some(Expr::zero()),
        2 | 10 => Some(half),
        3 | 9 => Some(Expr::mul(half, sqrt2)),
        4 | 8 => Some(Expr::mul(half, sqrt3)),
        6 => Some(Expr::one()),
        14 | 22 => Some(Expr::neg(half)),
        15 | 21 => Some(Expr::neg(Expr::mul(half, sqrt2))),
        16 | 20 => Some(Expr::neg(Expr::mul(half, sqrt3))),
        18 => Some(Expr::int(-1)),
        _ => None,
    }
}

fn exact_cos_pi_frac(q: Rat) -> Option<Expr> {
    let shifted = q.add(Rat { num: 1, den: 2 })?;
    exact_sin_pi_frac(shifted)
}

fn simplify_call(name: String, args: Vec<Expr>, depth: usize) -> Expr {
    let args: Vec<Expr> = args
        .into_iter()
        .map(|a| simplify_rec(a, depth + 1))
        .collect();
    if args.len() != 1 {
        return Expr::Call(name, args);
    }
    let arg = &args[0];
    match name.as_str() {
        "sqrt" => {
            return simplify_pow(arg.clone(), Expr::Rat(Rat { num: 1, den: 2 }), depth + 1);
        }
        "exp" => {
            return simplify_pow(Expr::euler_e(), arg.clone(), depth + 1);
        }
        "ln" => {
            if arg.is_one() {
                return Expr::zero();
            }
            if *arg == Expr::euler_e() {
                return Expr::one();
            }
            if *arg == Expr::int(-1) {
                return simplify_mul(vec![Expr::imag_i(), Expr::pi()], depth + 1);
            }
            if let Expr::Pow(b, p) = arg
                && **b == Expr::euler_e()
            {
                return (**p).clone();
            }
        }
        "sin" => {
            if let Some(q) = extract_pi_multiple(arg)
                && let Some(val) = exact_sin_pi_frac(q)
            {
                return val;
            }
            let (neg, mag) = split_neg(arg);
            if neg {
                return simplify_rec(
                    Expr::neg(Expr::Call(String::from("sin"), vec![mag])),
                    depth + 1,
                );
            }
        }
        "cos" => {
            if let Some(q) = extract_pi_multiple(arg)
                && let Some(val) = exact_cos_pi_frac(q)
            {
                return val;
            }
            let (neg, mag) = split_neg(arg);
            if neg {
                return simplify_rec(Expr::Call(String::from("cos"), vec![mag]), depth + 1);
            }
        }
        "tan" => {
            if let Some(q) = extract_pi_multiple(arg)
                && let (Some(s), Some(c)) = (exact_sin_pi_frac(q), exact_cos_pi_frac(q))
                && !c.is_zero()
            {
                return simplify_rec(Expr::div(s, c), depth + 1);
            }
            let (neg, mag) = split_neg(arg);
            if neg {
                return simplify_rec(
                    Expr::neg(Expr::Call(String::from("tan"), vec![mag])),
                    depth + 1,
                );
            }
        }
        "sinh" | "tanh" if arg.is_zero() => return Expr::zero(),
        "cosh" if arg.is_zero() => return Expr::one(),
        "asin" | "atan" if arg.is_zero() => return Expr::zero(),
        "acos" if arg.is_one() => return Expr::zero(),
        "abs" => {
            if let Expr::Rat(r) = arg
                && let Some(a) = r.abs()
            {
                return Expr::Rat(a);
            }
            if let Expr::Float(f) = arg {
                return Expr::Float(math::abs(*f));
            }
            if arg.free_vars().is_empty()
                && let Some(z) = arg.eval_const_complex()
            {
                let mag = z.abs();
                if let Some(r) = Rat::from_f64_exact(mag) {
                    return Expr::Rat(r);
                }
            }
        }
        _ => {}
    }
    Expr::Call(name, args)
}

/// Expand all products and integer positive powers in `expr`.
pub fn expand(expr: Expr) -> Expr {
    simplify(expand_rec(simplify(expr), 0))
}

fn expand_rec(expr: Expr, depth: usize) -> Expr {
    if depth >= MAX_CAS_DEPTH || expr.node_count() > MAX_CAS_NODES {
        return expr;
    }
    match expr {
        Expr::Add(terms) => Expr::Add(
            terms
                .into_iter()
                .map(|t| expand_rec(t, depth + 1))
                .collect(),
        ),
        Expr::Mul(factors) => {
            let mut acc = Expr::one();
            for f in factors {
                let ef = expand_rec(f, depth + 1);
                acc = distribute_mul(acc, ef, depth + 1);
                if acc.node_count() > MAX_CAS_NODES {
                    return acc;
                }
            }
            acc
        }
        Expr::Pow(base, exp) => {
            let eb = expand_rec(*base, depth + 1);
            let ee = expand_rec(*exp, depth + 1);
            if let Some(k) = ee.as_int()
                && (2..=24).contains(&k)
                && matches!(eb, Expr::Add(_))
            {
                let mut acc = Expr::one();
                for _ in 0..k {
                    acc = distribute_mul(acc, eb.clone(), depth + 1);
                    if acc.node_count() > MAX_CAS_NODES {
                        return Expr::Pow(Box::new(eb), Box::new(ee));
                    }
                }
                return acc;
            }
            Expr::Pow(Box::new(eb), Box::new(ee))
        }
        Expr::Eq(l, r) => Expr::Eq(
            Box::new(expand_rec(*l, depth + 1)),
            Box::new(expand_rec(*r, depth + 1)),
        ),
        Expr::Vec(v) => Expr::Vec(v.into_iter().map(|e| expand_rec(e, depth + 1)).collect()),
        Expr::Mat(m) => Expr::Mat(
            m.into_iter()
                .map(|r| r.into_iter().map(|e| expand_rec(e, depth + 1)).collect())
                .collect(),
        ),
        Expr::Call(n, args) => Expr::Call(
            n,
            args.into_iter().map(|a| expand_rec(a, depth + 1)).collect(),
        ),
        other => other,
    }
}

fn distribute_mul(a: Expr, b: Expr, depth: usize) -> Expr {
    if depth >= MAX_CAS_DEPTH {
        return Expr::Mul(vec![a, b]);
    }
    match (a, b) {
        (Expr::Add(ta), b) => {
            let mut sum = Vec::with_capacity(ta.len());
            for t in ta {
                sum.push(distribute_mul(t, b.clone(), depth + 1));
            }
            simplify_rec(Expr::Add(sum), depth + 1)
        }
        (a, Expr::Add(tb)) => {
            let mut sum = Vec::with_capacity(tb.len());
            for t in tb {
                sum.push(distribute_mul(a.clone(), t, depth + 1));
            }
            simplify_rec(Expr::Add(sum), depth + 1)
        }
        (a, b) => simplify_rec(Expr::Mul(vec![a, b]), depth + 1),
    }
}

/// Apply trigonometric and hyperbolic identities (`sin^2 + cos^2 = 1`, `tan = sin/cos`, etc.).
pub fn trigsimp(expr: Expr) -> Expr {
    let rewritten = rewrite_trig_to_sincos(&expr, 0);
    let expanded = simplify(expand(rewritten));
    // Also apply cosh(u)^2 - sinh(u)^2 = 1 on flattened sums.
    simplify_hyperbolic_pythag(expanded)
}

fn rewrite_trig_to_sincos(e: &Expr, depth: usize) -> Expr {
    if depth >= MAX_CAS_DEPTH {
        return e.clone();
    }
    match e {
        Expr::Call(name, args) if args.len() == 1 => {
            let u = rewrite_trig_to_sincos(&args[0], depth + 1);
            match name.as_str() {
                "tan" => Expr::div(
                    Expr::Call(String::from("sin"), vec![u.clone()]),
                    Expr::Call(String::from("cos"), vec![u]),
                ),
                "cot" => Expr::div(
                    Expr::Call(String::from("cos"), vec![u.clone()]),
                    Expr::Call(String::from("sin"), vec![u]),
                ),
                "sec" => Expr::div(Expr::one(), Expr::Call(String::from("cos"), vec![u])),
                "csc" => Expr::div(Expr::one(), Expr::Call(String::from("sin"), vec![u])),
                "tanh" => Expr::div(
                    Expr::Call(String::from("sinh"), vec![u.clone()]),
                    Expr::Call(String::from("cosh"), vec![u]),
                ),
                _ => Expr::Call(name.clone(), vec![u]),
            }
        }
        Expr::Add(v) => Expr::Add(
            v.iter()
                .map(|x| rewrite_trig_to_sincos(x, depth + 1))
                .collect(),
        ),
        Expr::Mul(v) => Expr::Mul(
            v.iter()
                .map(|x| rewrite_trig_to_sincos(x, depth + 1))
                .collect(),
        ),
        Expr::Pow(b, p) => Expr::Pow(
            Box::new(rewrite_trig_to_sincos(b, depth + 1)),
            Box::new(rewrite_trig_to_sincos(p, depth + 1)),
        ),
        _ => e.clone(),
    }
}

fn simplify_hyperbolic_pythag(expr: Expr) -> Expr {
    let Expr::Add(terms) = expr else {
        return expr;
    };
    let mut buckets: BTreeMap<Expr, Rat> = BTreeMap::new();
    let mut extras = Vec::new();
    for t in terms {
        let (rc, fc, base) = split_coeff(t.clone());
        if fc.is_some() {
            extras.push(t);
        } else if let Some(r) = rc {
            let e = buckets.entry(base).or_insert(Rat::ZERO);
            *e = e.add(r).unwrap_or(*e);
        }
    }
    let keys: Vec<Expr> = buckets.keys().cloned().collect();
    let mut add_const = Rat::ZERO;
    for k in keys {
        if let Expr::Pow(ref b, ref p) = k
            && **p == Expr::int(2)
            && let Expr::Call(ref n, ref args) = **b
            && n == "cosh"
            && args.len() == 1
        {
            let sinh_k = Expr::Pow(
                Box::new(Expr::Call(String::from("sinh"), args.clone())),
                Box::new(Expr::int(2)),
            );
            if let (Some(&cc), Some(&sc)) = (buckets.get(&k), buckets.get(&sinh_k))
                && !cc.is_zero()
                && sc == cc.neg().unwrap_or(Rat::ZERO)
            {
                buckets.remove(&k);
                buckets.remove(&sinh_k);
                add_const = add_const.add(cc).unwrap_or(add_const);
            }
        }
    }
    let mut out = extras;
    if !add_const.is_zero() {
        out.push(Expr::Rat(add_const));
    }
    for (b, c) in buckets {
        if !c.is_zero() {
            out.push(Expr::mul(Expr::Rat(c), b));
        }
    }
    simplify(Expr::Add(out))
}

/// Rational simplification: combine fractions, expand numerator/denominator, cancel GCD & content.
pub fn ratsimp(expr: Expr) -> Expr {
    let combined = poly::together_expr(simplify(expr));
    let (n, d) = poly::split_fraction(&combined);
    let en = expand(n);
    let ed = expand(d);
    if ed.is_one() {
        simplify(en)
    } else {
        simplify(Expr::div(en, ed))
    }
}

/// Rationalize denominators containing square roots (`1/sqrt(2) -> sqrt(2)/2`,
/// `1/(sqrt(2) + 1) -> sqrt(2) - 1`, `1/(sqrt(3) - sqrt(2)) -> sqrt(3) + sqrt(2)`).
pub fn radsimp(expr: Expr) -> Expr {
    let s = simplify(expr);
    let combined = poly::together_expr(s);
    let (num, den) = poly::split_fraction(&combined);
    if den.is_one() {
        return simplify(num);
    }
    // Case 1: single radical factor `c * sqrt(r)` in denominator.
    let half = Expr::Rat(Rat { num: 1, den: 2 });
    if let Expr::Pow(ref b, ref e) = den
        && **e == half
    {
        return simplify(Expr::div(
            expand(Expr::mul(num, den.clone())),
            (**b).clone(),
        ));
    }
    // Case 2: binomial denominator `a + b` where at least one term contains a `sqrt(...)` (`Pow(_, 1/2)`).
    if let Expr::Add(ref terms) = den
        && terms.len() == 2
        && (has_sqrt_term(&terms[0]) || has_sqrt_term(&terms[1]))
    {
        let conj = Expr::sub(terms[0].clone(), terms[1].clone());
        let new_num = expand(Expr::mul(num.clone(), conj.clone()));
        let new_den = expand(Expr::mul(den.clone(), conj));
        if !new_den.is_zero() {
            return simplify(Expr::div(new_num, new_den));
        }
    }
    simplify(Expr::div(num, den))
}

fn has_sqrt_term(e: &Expr) -> bool {
    let half = Expr::Rat(Rat { num: 1, den: 2 });
    match e {
        Expr::Pow(_, p) => **p == half,
        Expr::Mul(fs) => fs.iter().any(has_sqrt_term),
        _ => false,
    }
}

/// Expand trigonometric & hyperbolic angle sums, differences, and integer multiples (`n <= 6`).
pub fn trigexpand(expr: Expr) -> Expr {
    simplify(trigexpand_rec(&simplify(expr), 0))
}

fn trigexpand_rec(e: &Expr, depth: usize) -> Expr {
    if depth >= MAX_CAS_DEPTH || e.node_count() > MAX_CAS_NODES {
        return e.clone();
    }
    match e {
        Expr::Call(name, args) if args.len() == 1 => {
            let arg = trigexpand_rec(&args[0], depth + 1);
            // Angle sum: `f(a + b)`
            if let Expr::Add(ref ts) = arg
                && ts.len() >= 2
            {
                let a = ts[0].clone();
                let b = if ts.len() == 2 {
                    ts[1].clone()
                } else {
                    Expr::Add(ts[1..].to_vec())
                };
                match name.as_str() {
                    "sin" => {
                        let sa = trigexpand_rec(&Expr::call("sin", vec![a.clone()]), depth + 1);
                        let ca = trigexpand_rec(&Expr::call("cos", vec![a]), depth + 1);
                        let sb = trigexpand_rec(&Expr::call("sin", vec![b.clone()]), depth + 1);
                        let cb = trigexpand_rec(&Expr::call("cos", vec![b]), depth + 1);
                        return simplify(Expr::add(Expr::mul(sa, cb), Expr::mul(ca, sb)));
                    }
                    "cos" => {
                        let sa = trigexpand_rec(&Expr::call("sin", vec![a.clone()]), depth + 1);
                        let ca = trigexpand_rec(&Expr::call("cos", vec![a]), depth + 1);
                        let sb = trigexpand_rec(&Expr::call("sin", vec![b.clone()]), depth + 1);
                        let cb = trigexpand_rec(&Expr::call("cos", vec![b]), depth + 1);
                        return simplify(Expr::sub(Expr::mul(ca, cb), Expr::mul(sa, sb)));
                    }
                    "tan" => {
                        let ta = trigexpand_rec(&Expr::call("tan", vec![a]), depth + 1);
                        let tb = trigexpand_rec(&Expr::call("tan", vec![b]), depth + 1);
                        return simplify(Expr::div(
                            Expr::add(ta.clone(), tb.clone()),
                            Expr::sub(Expr::one(), Expr::mul(ta, tb)),
                        ));
                    }
                    "sinh" => {
                        let sa = trigexpand_rec(&Expr::call("sinh", vec![a.clone()]), depth + 1);
                        let ca = trigexpand_rec(&Expr::call("cosh", vec![a]), depth + 1);
                        let sb = trigexpand_rec(&Expr::call("sinh", vec![b.clone()]), depth + 1);
                        let cb = trigexpand_rec(&Expr::call("cosh", vec![b]), depth + 1);
                        return simplify(Expr::add(Expr::mul(sa, cb), Expr::mul(ca, sb)));
                    }
                    "cosh" => {
                        let sa = trigexpand_rec(&Expr::call("sinh", vec![a.clone()]), depth + 1);
                        let ca = trigexpand_rec(&Expr::call("cosh", vec![a]), depth + 1);
                        let sb = trigexpand_rec(&Expr::call("sinh", vec![b.clone()]), depth + 1);
                        let cb = trigexpand_rec(&Expr::call("cosh", vec![b]), depth + 1);
                        return simplify(Expr::add(Expr::mul(ca, cb), Expr::mul(sa, sb)));
                    }
                    _ => {}
                }
            }
            // Integer multiple angle: `sin(n*u)`, `cos(n*u)` for `2 <= n <= 6`
            if let Expr::Mul(ref fs) = arg
                && let Some(Expr::Rat(r)) = fs.first()
                && r.is_int()
                && (2..=6).contains(&r.num.unsigned_abs())
            {
                let n = r.num;
                let rest = if fs.len() == 2 {
                    fs[1].clone()
                } else {
                    Expr::Mul(fs[1..].to_vec())
                };
                if matches!(name.as_str(), "sin" | "cos") {
                    let sign = if n < 0 { -1i128 } else { 1i128 };
                    let k = n.unsigned_abs() as usize;
                    // De Moivre / Chebyshev recurrence for sin(k*u), cos(k*u)
                    let s1 = Expr::call("sin", vec![rest.clone()]);
                    let c1 = Expr::call("cos", vec![rest]);
                    let mut sk = s1.clone();
                    let mut ck = c1.clone();
                    for _ in 1..k {
                        let next_s = simplify(Expr::add(
                            Expr::mul(sk.clone(), c1.clone()),
                            Expr::mul(ck.clone(), s1.clone()),
                        ));
                        let next_c = simplify(Expr::sub(
                            Expr::mul(ck, c1.clone()),
                            Expr::mul(sk, s1.clone()),
                        ));
                        sk = next_s;
                        ck = next_c;
                    }
                    return if name == "sin" {
                        if sign < 0 { Expr::neg(sk) } else { sk }
                    } else {
                        ck
                    };
                }
            }
            Expr::call(name, vec![arg])
        }
        Expr::Add(v) => Expr::Add(v.iter().map(|x| trigexpand_rec(x, depth + 1)).collect()),
        Expr::Mul(v) => Expr::Mul(v.iter().map(|x| trigexpand_rec(x, depth + 1)).collect()),
        Expr::Pow(b, p) => Expr::Pow(
            Box::new(trigexpand_rec(b, depth + 1)),
            Box::new(trigexpand_rec(p, depth + 1)),
        ),
        _ => e.clone(),
    }
}

/// Linearize powers and products of `sin`/`cos` into sums of single-power trig terms
/// (`sin(x)^2 -> (1 - cos(2*x))/2`, `sin(a)*cos(b) -> (sin(a+b) + sin(a-b))/2`, etc.).
pub fn trigreduce(expr: Expr) -> Expr {
    let mut cur = expand(simplify(expr));
    for _ in 0..8 {
        let next = expand(simplify(trigreduce_pass(&cur, 0)));
        if next == cur || next.node_count() > MAX_CAS_NODES {
            return next;
        }
        cur = next;
    }
    cur
}

fn trigreduce_pass(e: &Expr, depth: usize) -> Expr {
    if depth >= MAX_CAS_DEPTH {
        return e.clone();
    }
    match e {
        Expr::Add(ts) => Expr::Add(ts.iter().map(|t| trigreduce_pass(t, depth + 1)).collect()),
        Expr::Pow(b, p) => {
            if let Some(k) = p.as_int()
                && (2..=8).contains(&k)
                && let Expr::Call(ref name, ref args) = **b
                && args.len() == 1
                && matches!(name.as_str(), "sin" | "cos")
            {
                let u = args[0].clone();
                let two_u = simplify(Expr::mul(Expr::int(2), u));
                let sq = if name == "sin" {
                    Expr::div(
                        Expr::sub(Expr::one(), Expr::call("cos", vec![two_u])),
                        Expr::int(2),
                    )
                } else {
                    Expr::div(
                        Expr::add(Expr::one(), Expr::call("cos", vec![two_u])),
                        Expr::int(2),
                    )
                };
                if k == 2 {
                    return sq;
                }
                return Expr::mul(sq, Expr::Pow(b.clone(), Box::new(Expr::int(k - 2))));
            }
            Expr::Pow(
                Box::new(trigreduce_pass(b, depth + 1)),
                Box::new(trigreduce_pass(p, depth + 1)),
            )
        }
        Expr::Mul(fs) => {
            // First reduce any trig powers inside the product.
            let mut reduced: Vec<Expr> = fs.iter().map(|f| trigreduce_pass(f, depth + 1)).collect();
            // Pairwise product-to-sum for any two `sin`/`cos` factors.
            let mut trig_idxs = Vec::new();
            for (idx, f) in reduced.iter().enumerate() {
                if let Expr::Call(n, args) = f
                    && args.len() == 1
                    && matches!(n.as_str(), "sin" | "cos")
                {
                    trig_idxs.push(idx);
                    if trig_idxs.len() == 2 {
                        break;
                    }
                }
            }
            if trig_idxs.len() == 2 {
                let i1 = trig_idxs[0];
                let i2 = trig_idxs[1];
                let f2 = reduced.remove(i2);
                let f1 = reduced.remove(i1);
                if let (Expr::Call(n1, a1), Expr::Call(n2, a2)) = (f1, f2) {
                    let u = a1[0].clone();
                    let v = a2[0].clone();
                    let u_plus_v = simplify(Expr::add(u.clone(), v.clone()));
                    let u_minus_v = simplify(Expr::sub(u, v));
                    let pair = match (n1.as_str(), n2.as_str()) {
                        ("sin", "cos") => Expr::div(
                            Expr::add(
                                Expr::call("sin", vec![u_plus_v]),
                                Expr::call("sin", vec![u_minus_v]),
                            ),
                            Expr::int(2),
                        ),
                        ("cos", "sin") => Expr::div(
                            Expr::sub(
                                Expr::call("sin", vec![u_plus_v]),
                                Expr::call("sin", vec![u_minus_v]),
                            ),
                            Expr::int(2),
                        ),
                        ("cos", "cos") => Expr::div(
                            Expr::add(
                                Expr::call("cos", vec![u_minus_v]),
                                Expr::call("cos", vec![u_plus_v]),
                            ),
                            Expr::int(2),
                        ),
                        ("sin", "sin") => Expr::div(
                            Expr::sub(
                                Expr::call("cos", vec![u_minus_v]),
                                Expr::call("cos", vec![u_plus_v]),
                            ),
                            Expr::int(2),
                        ),
                        _ => unreachable!(),
                    };
                    reduced.push(pair);
                }
            }
            Expr::Mul(reduced)
        }
        _ => e.clone(),
    }
}

/// Expand logarithms: `ln(a*b) -> ln(a) + ln(b)`, `ln(a^b) -> b*ln(a)`.
pub fn logexpand(expr: Expr) -> Expr {
    simplify(logexpand_rec(&simplify(expr), 0))
}

fn logexpand_rec(e: &Expr, depth: usize) -> Expr {
    if depth >= MAX_CAS_DEPTH {
        return e.clone();
    }
    match e {
        Expr::Call(name, args) if name == "ln" && args.len() == 1 => match &args[0] {
            Expr::Pow(b, p) => simplify(Expr::mul(
                logexpand_rec(p, depth + 1),
                logexpand_rec(&Expr::call("ln", vec![(**b).clone()]), depth + 1),
            )),
            Expr::Mul(fs) => {
                let terms: Vec<Expr> = fs
                    .iter()
                    .map(|f| logexpand_rec(&Expr::call("ln", vec![f.clone()]), depth + 1))
                    .collect();
                simplify(Expr::Add(terms))
            }
            Expr::Rat(r) if !r.is_int() && r.num > 0 => simplify(Expr::sub(
                Expr::call("ln", vec![Expr::int(r.num)]),
                Expr::call("ln", vec![Expr::int(r.den)]),
            )),
            _ => e.clone(),
        },
        Expr::Add(v) => Expr::Add(v.iter().map(|x| logexpand_rec(x, depth + 1)).collect()),
        Expr::Mul(v) => Expr::Mul(v.iter().map(|x| logexpand_rec(x, depth + 1)).collect()),
        Expr::Pow(b, p) => Expr::Pow(
            Box::new(logexpand_rec(b, depth + 1)),
            Box::new(logexpand_rec(p, depth + 1)),
        ),
        _ => e.clone(),
    }
}

/// Combine linear combinations of logarithms: `a*ln(x) + b*ln(y) -> ln(x^a * y^b)`.
pub fn logcombine(expr: Expr) -> Expr {
    let s = simplify(expr);
    let Expr::Add(terms) = s else {
        return s;
    };
    let mut log_factors = Vec::new();
    let mut other_terms = Vec::new();
    for t in terms {
        if let Expr::Call(ref name, ref args) = t
            && name == "ln"
            && args.len() == 1
        {
            log_factors.push(args[0].clone());
            continue;
        }
        let (rc, fc, base) = split_coeff(t.clone());
        if fc.is_none()
            && let Some(r) = rc
            && let Expr::Call(ref name, ref args) = base
            && name == "ln"
            && args.len() == 1
        {
            log_factors.push(Expr::pow(args[0].clone(), Expr::Rat(r)));
            continue;
        }
        other_terms.push(t);
    }
    if log_factors.len() < 2 {
        return simplify(Expr::Add(
            other_terms
                .into_iter()
                .chain(log_factors.into_iter().map(|a| Expr::call("ln", vec![a])))
                .collect(),
        ));
    }
    let combined = Expr::call("ln", vec![simplify(Expr::Mul(log_factors))]);
    other_terms.push(combined);
    simplify(Expr::Add(other_terms))
}

/// Algebraic + deterministic multi-point complex equivalence test (`equiv(a, b)`).
pub fn check_equiv(a: &Expr, b: &Expr) -> bool {
    let diff = simplify(Expr::sub(a.clone(), b.clone()));
    if diff.is_zero() {
        return true;
    }
    let exp_diff = simplify(expand(diff.clone()));
    if exp_diff.is_zero() {
        return true;
    }
    if trigsimp(exp_diff.clone()).is_zero() || ratsimp(exp_diff.clone()).is_zero() {
        return true;
    }
    // Deterministic 5-point complex probe across all free variables.
    let vars: Vec<String> = diff.free_vars().into_iter().collect();
    if vars.len() > 8 {
        return false;
    }
    const PROBES: [(f64, f64); 5] = [
        (0.731, 0.219),
        (1.417, -0.313),
        (-0.893, 0.457),
        (2.139, 0.127),
        (0.389, -0.617),
    ];
    let mut evaluated = 0usize;
    for (p_idx, &(re0, im0)) in PROBES.iter().enumerate() {
        let mut env = BTreeMap::new();
        for (v_idx, v) in vars.iter().enumerate() {
            let shift = 0.37 * ((v_idx + 1) as f64) + 0.13 * ((p_idx * v_idx) as f64);
            env.insert(v.clone(), C64::new(re0 + shift, im0 * 0.5));
        }
        if let (Some(va), Some(vb)) = (a.eval_complex(&env), b.eval_complex(&env)) {
            let scale = va.abs().max(vb.abs()).max(1.0);
            if va.sub(vb).abs() > 1e-7 * scale {
                return false;
            }
            evaluated += 1;
        }
    }
    if evaluated >= 3 {
        return true;
    }
    // Deterministic 5-point real probe fallback inside `(-0.9, 0.9)` for real-domain
    // functions (`asin`, `acos`, `atan`, `abs`, `sign`, `gamma`, `erf`).
    const REAL_PROBES: [f64; 5] = [0.371, 0.713, 0.197, 0.583, -0.427];
    let mut real_eval = 0usize;
    for (p_idx, &x0) in REAL_PROBES.iter().enumerate() {
        let mut env = BTreeMap::new();
        for (v_idx, v) in vars.iter().enumerate() {
            let shift = 0.07 * (v_idx as f64) + 0.03 * ((p_idx * v_idx) as f64);
            env.insert(v.clone(), C64::real(x0 + shift));
        }
        if let (Some(va), Some(vb)) = (a.eval_complex(&env), b.eval_complex(&env)) {
            let scale = va.abs().max(vb.abs()).max(1.0);
            if va.sub(vb).abs() > 1e-7 * scale {
                return false;
            }
            real_eval += 1;
        }
    }
    real_eval >= 3
}

// ---------------------------------------------------------------------------
// Symbolic Environment & Parser from `calc::Tok`
// ---------------------------------------------------------------------------

/// Read-only snapshot of sheet variables/functions passed from `calc.rs` into the CAS.
pub(crate) struct CasEnv<'a> {
    pub vars: &'a BTreeMap<String, Expr>,
    pub fns: &'a BTreeMap<String, UserFn>,
    pub ans: Option<&'a Expr>,
    pub line_vals: &'a [Option<Expr>],
    pub decimal: DecimalSep,
    pub vocab: &'a crate::calc_vocab::VocabChain,
}

struct SymParser<'a> {
    tokens: &'a [Tok],
    pos: usize,
    depth: usize,
    env: &'a CasEnv<'a>,
    bound_vars: BTreeSet<String>,
}

impl<'a> SymParser<'a> {
    fn new(tokens: &'a [Tok], env: &'a CasEnv<'a>, bound_vars: BTreeSet<String>) -> Self {
        Self {
            tokens,
            pos: 0,
            depth: 0,
            env,
            bound_vars,
        }
    }

    fn peek(&self) -> Option<&'a Tok> {
        self.tokens.get(self.pos)
    }

    fn parse_top(&mut self) -> Option<Expr> {
        let lhs = self.parse_add()?;
        if matches!(self.peek(), Some(Tok::Eq | Tok::EqEq)) {
            self.pos += 1;
            let rhs = self.parse_add()?;
            if self.pos != self.tokens.len() {
                return None;
            }
            return Some(Expr::Eq(Box::new(lhs), Box::new(rhs)));
        }
        if self.pos != self.tokens.len() {
            return None;
        }
        Some(lhs)
    }

    fn parse_expr(&mut self) -> Option<Expr> {
        let lhs = self.parse_add()?;
        if matches!(self.peek(), Some(Tok::Eq | Tok::EqEq)) {
            self.pos += 1;
            let rhs = self.parse_add()?;
            return Some(Expr::Eq(Box::new(lhs), Box::new(rhs)));
        }
        Some(lhs)
    }

    fn parse_add(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_mul()?;
        while let Some(tok) = self.peek() {
            match tok {
                Tok::Plus => {
                    self.pos += 1;
                    let rhs = self.parse_mul()?;
                    lhs = Expr::add(lhs, rhs);
                }
                Tok::Minus => {
                    self.pos += 1;
                    let rhs = self.parse_mul()?;
                    lhs = Expr::sub(lhs, rhs);
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_mul(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_unary()?;
        loop {
            match self.peek() {
                Some(Tok::Star) => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    lhs = Expr::mul(lhs, rhs);
                }
                Some(Tok::Slash) => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    lhs = Expr::div(lhs, rhs);
                }
                // Implicit multiplication: `2x`, `3(x+1)`, `2sin(x)`, `(x+1)(x-1)`, `x y`
                Some(Tok::LParen | Tok::Sqrt | Tok::Ident(_)) => {
                    let rhs = self.parse_unary()?;
                    lhs = Expr::mul(lhs, rhs);
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_unary(&mut self) -> Option<Expr> {
        match self.peek() {
            Some(Tok::Plus) => {
                self.pos += 1;
                self.parse_unary()
            }
            Some(Tok::Minus) => {
                self.pos += 1;
                Some(Expr::neg(self.parse_unary()?))
            }
            Some(Tok::Sqrt) => {
                self.pos += 1;
                let inner = self.parse_unary()?;
                Some(Expr::pow(inner, Expr::Rat(Rat { num: 1, den: 2 })))
            }
            _ => self.parse_pow(),
        }
    }

    fn parse_pow(&mut self) -> Option<Expr> {
        let base = self.parse_postfix()?;
        if matches!(self.peek(), Some(Tok::Caret)) {
            self.pos += 1;
            let exp = self.parse_unary()?;
            return Some(Expr::pow(base, exp));
        }
        Some(base)
    }

    fn parse_postfix(&mut self) -> Option<Expr> {
        let mut val = self.parse_primary()?;
        loop {
            match self.peek() {
                Some(Tok::Pow2) => {
                    self.pos += 1;
                    val = Expr::pow(val, Expr::int(2));
                }
                Some(Tok::Pow3) => {
                    self.pos += 1;
                    val = Expr::pow(val, Expr::int(3));
                }
                Some(Tok::Bang) => {
                    self.pos += 1;
                    if let Some(k) = val.as_int()
                        && (0..=34).contains(&k)
                    {
                        let mut f = 1i128;
                        for j in 2..=k {
                            f = f.checked_mul(j)?;
                        }
                        val = Expr::int(f);
                    } else {
                        val = Expr::Call(String::from("gamma"), vec![Expr::add(val, Expr::one())]);
                    }
                }
                Some(Tok::Percent) => {
                    self.pos += 1;
                    val = Expr::div(val, Expr::int(100));
                }
                _ => break,
            }
        }
        Some(val)
    }

    fn parse_primary(&mut self) -> Option<Expr> {
        if self.depth >= MAX_CAS_DEPTH {
            return None;
        }
        let tok = self.peek()?;
        self.pos += 1;
        match tok {
            Tok::Num { val, .. } => Some(Expr::from_f64(*val)),
            Tok::LParen => {
                self.depth += 1;
                let inner = self.parse_expr();
                self.depth -= 1;
                let v = inner?;
                if !matches!(self.peek(), Some(Tok::RParen)) {
                    return None;
                }
                self.pos += 1;
                Some(v)
            }
            Tok::LBracket => {
                self.depth += 1;
                let mut items = Vec::new();
                if !matches!(self.peek(), Some(Tok::RBracket)) {
                    loop {
                        items.push(self.parse_expr()?);
                        match self.peek() {
                            Some(Tok::Comma) => self.pos += 1,
                            Some(Tok::RBracket) => break,
                            _ => {
                                self.depth -= 1;
                                return None;
                            }
                        }
                    }
                }
                self.depth -= 1;
                if !matches!(self.peek(), Some(Tok::RBracket)) {
                    return None;
                }
                self.pos += 1;
                // Convert `[[...], [...]]` into `Expr::Mat` when rectangular and non-empty.
                if !items.is_empty() && items.iter().all(|x| matches!(x, Expr::Vec(_))) {
                    let cols = match &items[0] {
                        Expr::Vec(r) => r.len(),
                        _ => 0,
                    };
                    if cols > 0
                        && items
                            .iter()
                            .all(|x| matches!(x, Expr::Vec(r) if r.len() == cols))
                    {
                        let rows: Vec<Vec<Expr>> = items
                            .into_iter()
                            .map(|x| match x {
                                Expr::Vec(r) => r,
                                _ => Vec::new(),
                            })
                            .collect();
                        return Some(Expr::Mat(rows));
                    }
                }
                Some(Expr::Vec(items))
            }
            Tok::Ident(raw) => {
                // Count trailing prime ticks for ODE notation (`y'`, `y''`).
                let mut primes = 0usize;
                while matches!(self.peek(), Some(Tok::Prime)) {
                    self.pos += 1;
                    primes += 1;
                }
                let lower = crate::calc::fold_ident_ascii(raw);
                if primes > 0 {
                    let mut s = lower;
                    for _ in 0..primes {
                        s.push('\'');
                    }
                    return Some(Expr::Sym(s));
                }
                // Function call inside symbolic expression.
                if matches!(self.peek(), Some(Tok::LParen)) {
                    self.pos += 1;
                    let arg_slices = collect_paren_arg_slices(self.tokens, &mut self.pos)?;
                    // Nested CAS command (canonical or any of the 126 localized languages)?
                    if let Some(canon) = resolve_cas_fn_name(&lower, self.env.vocab) {
                        return eval_cas_call_inner(
                            canon,
                            &arg_slices,
                            self.env,
                            &self.bound_vars,
                            self.depth + 1,
                        );
                    }
                    // Parse arguments symbolically.
                    let mut parsed_args = Vec::with_capacity(arg_slices.len());
                    for slice in &arg_slices {
                        let mut sub = SymParser::new(slice, self.env, self.bound_vars.clone());
                        sub.depth = self.depth + 1;
                        parsed_args.push(sub.parse_top()?);
                    }
                    // Expand single-expression user-defined sheet function `f(x)` symbolically!
                    if let Some(ufn) = self.env.fns.get(&lower)
                        && ufn.params.len() == parsed_args.len()
                        && let Some(expanded) =
                            expand_user_fn_symbolic(ufn, &parsed_args, self.env, self.depth + 1)
                    {
                        return Some(expanded);
                    }
                    // Normalize localized/alias math functions.
                    let canonical = normalize_sym_fn_name(&lower);
                    return Some(Expr::call(canonical, parsed_args));
                }
                // Check bound variables BEFORE sheet variables so `diff(x^2, x)` works even if `x = 5` earlier!
                if self.bound_vars.contains(&lower) {
                    return Some(Expr::Sym(lower));
                }
                // Built-in CAS constants (`pi`, `e`, `i`, `inf`, `oo`, `infinity`).
                match lower.as_str() {
                    "pi" => return Some(Expr::pi()),
                    "tau" => return Some(Expr::mul(Expr::int(2), Expr::pi())),
                    "e" => return Some(Expr::euler_e()),
                    "i" => {
                        if let Some(v) = self.env.vars.get("i") {
                            return Some(v.clone());
                        }
                        return Some(Expr::imag_i());
                    }
                    "inf" | "oo" | "infinity" => return Some(Expr::inf()),
                    "ans" | "prev" => {
                        if let Some(a) = self.env.ans {
                            return Some(a.clone());
                        }
                    }
                    _ => {}
                }
                if self.env.vocab.lookup_kw(&lower) == Some(crate::calc_vocab::CalcKw::CasInf) {
                    return Some(Expr::inf());
                }
                if let Some(rest) = lower.strip_prefix("line")
                    && let Ok(idx) = rest.parse::<usize>()
                    && idx >= 1
                    && let Some(Some(v)) = self.env.line_vals.get(idx - 1)
                {
                    return Some(v.clone());
                }
                if let Some(v) = self.env.vars.get(&lower) {
                    return Some(v.clone());
                }
                Some(Expr::Sym(lower))
            }
            _ => None,
        }
    }
}

fn normalize_sym_fn_name(lower: &str) -> &str {
    match lower {
        "sen" | "seno" => "sin",
        "cosseno" => "cos",
        "tangente" => "tan",
        "arcsen" | "arcoseno" | "arcsin" => "asin",
        "arccos" | "arcocosseno" => "acos",
        "arctan" | "arcotangente" => "atan",
        "raiz" => "sqrt",
        "raiz3" | "raizcubica" => "cbrt",
        "log" => "log10",
        _ => lower,
    }
}

fn expand_user_fn_symbolic(
    ufn: &UserFn,
    args: &[Expr],
    env: &CasEnv<'_>,
    depth: usize,
) -> Option<Expr> {
    if depth >= MAX_CAS_DEPTH || ufn.steps.is_empty() {
        return None;
    }
    let mut local_map: BTreeMap<String, Expr> = env.vars.clone();
    let mut bound: BTreeSet<String> = BTreeSet::new();
    for (p, a) in ufn.params.iter().zip(args.iter()) {
        local_map.insert(p.clone(), a.clone());
        bound.remove(p);
    }
    let sub_env = CasEnv {
        vars: &local_map,
        fns: env.fns,
        ans: env.ans,
        line_vals: env.line_vals,
        decimal: env.decimal,
        vocab: env.vocab,
    };
    let mut last: Option<Expr> = None;
    for step in &ufn.steps {
        match step {
            FnStep::Assign { .. } => {
                return expand_user_fn_steps_with_map(&ufn.steps, &ufn.params, args, env, depth);
            }
            FnStep::Expr(expr) | FnStep::Return(expr) => {
                let mut p = SymParser::new(expr, &sub_env, bound.clone());
                p.depth = depth + 1;
                last = Some(p.parse_top()?);
                if matches!(step, FnStep::Return(_)) {
                    break;
                }
            }
            FnStep::CompoundAssign { .. } => return None,
        }
    }
    last.map(simplify)
}

fn expand_user_fn_steps_with_map(
    steps: &[FnStep],
    params: &[String],
    args: &[Expr],
    env: &CasEnv<'_>,
    depth: usize,
) -> Option<Expr> {
    let mut vars = env.vars.clone();
    for (p, a) in params.iter().zip(args.iter()) {
        vars.insert(p.clone(), a.clone());
    }
    let mut last: Option<Expr> = None;
    for step in steps {
        let sub_env = CasEnv {
            vars: &vars,
            fns: env.fns,
            ans: env.ans,
            line_vals: env.line_vals,
            decimal: env.decimal,
            vocab: env.vocab,
        };
        match step {
            FnStep::Assign { name, expr } => {
                let mut p = SymParser::new(expr, &sub_env, BTreeSet::new());
                p.depth = depth + 1;
                let v = p.parse_top()?;
                vars.insert(name.clone(), v.clone());
                last = Some(v);
            }
            FnStep::Expr(expr) | FnStep::Return(expr) => {
                let mut p = SymParser::new(expr, &sub_env, BTreeSet::new());
                p.depth = depth + 1;
                let v = p.parse_top()?;
                last = Some(v);
                if matches!(step, FnStep::Return(_)) {
                    break;
                }
            }
            FnStep::CompoundAssign { .. } => return None,
        }
    }
    last.map(simplify)
}

pub(crate) fn collect_paren_arg_slices<'a>(
    tokens: &'a [Tok],
    pos: &mut usize,
) -> Option<Vec<&'a [Tok]>> {
    let mut args = Vec::new();
    let mut start = *pos;
    let mut paren = 0isize;
    let mut bracket = 0isize;
    let mut brace = 0isize;
    let mut i = *pos;
    while i < tokens.len() {
        match &tokens[i] {
            Tok::LParen => paren += 1,
            Tok::RParen => {
                if paren == 0 && bracket == 0 && brace == 0 {
                    if i > start || !args.is_empty() {
                        args.push(&tokens[start..i]);
                    }
                    *pos = i + 1;
                    return Some(args);
                }
                paren -= 1;
            }
            Tok::LBracket => bracket += 1,
            Tok::RBracket => bracket -= 1,
            Tok::LBrace => brace += 1,
            Tok::RBrace => brace -= 1,
            Tok::Comma if paren == 0 && bracket == 0 && brace == 0 => {
                args.push(&tokens[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

pub(crate) fn parse_sym_expr(
    tokens: &[Tok],
    env: &CasEnv<'_>,
    bound: &BTreeSet<String>,
) -> Option<Expr> {
    if tokens.is_empty() {
        return None;
    }
    let mut p = SymParser::new(tokens, env, bound.clone());
    p.parse_top()
}

fn parse_var_name(tokens: &[Tok]) -> Option<String> {
    if tokens.len() == 1
        && let Tok::Ident(ref s) = tokens[0]
    {
        return Some(crate::calc::fold_ident_ascii(s));
    }
    None
}

fn parse_var_list(tokens: &[Tok]) -> Option<Vec<String>> {
    if let Some(v) = parse_var_name(tokens) {
        return Some(vec![v]);
    }
    if tokens.len() >= 2
        && matches!(tokens.first(), Some(Tok::LBracket))
        && matches!(tokens.last(), Some(Tok::RBracket))
    {
        let inner = &tokens[1..tokens.len() - 1];
        let mut out = Vec::new();
        for chunk in inner.split(|t| matches!(t, Tok::Comma)) {
            out.push(parse_var_name(chunk)?);
        }
        return (!out.is_empty()).then_some(out);
    }
    None
}

// ---------------------------------------------------------------------------
// CAS Function Registry & Dispatcher
// ---------------------------------------------------------------------------

/// Resolve a canonical universal/English CAS function name (all localized aliases live
/// in the 126-language `calc_vocab.rgyi18n` pack, not hardcoded here).
pub(crate) fn canonical_cas_fn(lower: &str) -> Option<&'static str> {
    Some(match lower {
        // Algebra & simplification
        "simplify" => "simplify",
        "expand" => "expand",
        "factor" => "factor",
        "collect" => "collect",
        "together" => "together",
        "apart" => "apart",
        "ratsimp" => "ratsimp",
        "radsimp" => "radsimp",
        "trigsimp" => "trigsimp",
        "trigexpand" => "trigexpand",
        "trigreduce" => "trigreduce",
        "logexpand" => "logexpand",
        "logcombine" => "logcombine",
        "equiv" | "verify" => "equiv",
        "polydiv" => "polydiv",
        "polyquo" => "polyquo",
        "polyrem" => "polyrem",
        "polygcd" => "polygcd",
        "polyegcd" => "polyegcd",
        "resultant" => "resultant",
        "discriminant" | "disc" => "discriminant",
        "pade" => "pade",
        "polyroots" => "polyroots",
        "subs" | "substitute" => "subs",
        "evalf" | "n" | "numeric" => "evalf",
        "exact" | "sym" => "exact",
        "rat" | "rationalize" | "tofrac" => "rat",
        "latex" => "latex",
        // Solvers & ODEs
        "solve" => "solve",
        "linsolve" => "linsolve",
        "solve_linear" => "solve_linear",
        "nsolve" => "nsolve",
        "dsolve" | "ode" => "dsolve",
        // Calculus, integral transforms, vector calculus & optimization
        "diff" | "deriv" | "derivative" | "d" => "diff",
        "grad" | "gradient" => "grad",
        "jacobian" => "jacobian",
        "hessian" => "hessian",
        "divergence" => "divergence",
        "curl" => "curl",
        "laplacian" => "laplacian",
        "wronskian" => "wronskian",
        "tangent" => "tangent",
        "extrema" | "critical" => "extrema",
        "arclength" => "arclength",
        "minimize" => "minimize",
        "maximize" => "maximize",
        "integrate" | "int" | "integral" => "integrate",
        "nint" | "quad" => "nint",
        "limit" | "lim" => "limit",
        "laplace" => "laplace",
        "ilaplace" => "ilaplace",
        "taylor" | "series" => "taylor",
        "maclaurin" => "maclaurin",
        "sigma" | "summation" => "sigma",
        "prodseq" => "prodseq",
        // Linear algebra & vectors
        "matrix" | "mat" => "matrix",
        "vec" | "vector" => "vec",
        "det" | "determinant" => "det",
        "inv" | "inverse" => "inv",
        "adjugate" | "adj" => "adjugate",
        "pinv" | "pseudoinverse" => "pinv",
        "transpose" => "transpose",
        "trace" => "trace",
        "rref" => "rref",
        "rank" => "rank",
        "nullspace" | "kernel" => "nullspace",
        "colspace" => "colspace",
        "rowspace" => "rowspace",
        "lu" => "lu",
        "qr" => "qr",
        "cholesky" | "chol" => "cholesky",
        "gramschmidt" | "orth" => "gramschmidt",
        "orthonormal" => "orthonormal",
        "kron" => "kron",
        "singularvals" | "svdvals" => "singularvals",
        "charpoly" => "charpoly",
        "eigenvals" | "eig" | "eigenvalues" => "eigenvals",
        "eigenvecs" | "eigenvectors" => "eigenvecs",
        "dot" => "dot",
        "cross" => "cross",
        "norm" => "norm",
        "eye" | "identity" => "eye",
        "zeros" => "zeros",
        "diag" => "diag",
        // Complex numbers
        "complex" => "complex",
        "re" => "re",
        "im" => "im",
        "conj" => "conj",
        "arg" => "arg",
        "polar" => "polar",
        // Number theory & combinatorics
        "primefactors" => "primefactors",
        "divisors" => "divisors",
        "totient" | "eulerphi" => "totient",
        "egcd" => "egcd",
        "modinv" => "modinv",
        "modpow" => "modpow",
        "mobius" => "mobius",
        "sigmadiv" | "divisorsum" => "sigmadiv",
        "jacobi" | "legendre" => "jacobi",
        "cfrac" | "contfrac" => "cfrac",
        "bernoulli" => "bernoulli",
        "stirling2" => "stirling2",
        "bell" => "bell",
        "prevprime" => "prevprime",
        "nthprime" => "nthprime",
        "crt" => "crt",
        "catalan" => "catalan",
        _ => return None,
    })
}

/// Resolve a CAS function name either from canonical universal names or from any of the
/// 126 languages active in `vocab` (`calc_vocab.rgyi18n`).
pub(crate) fn resolve_cas_fn_name(
    lower: &str,
    vocab: &crate::calc_vocab::VocabChain,
) -> Option<&'static str> {
    canonical_cas_fn(lower).or_else(|| vocab.lookup_kw(lower).and_then(|kw| kw.cas_canonical()))
}

/// Return `true` when `lower` is a canonical universal CAS command name.
pub(crate) fn is_cas_fn_name(lower: &str) -> bool {
    canonical_cas_fn(lower).is_some()
}

/// The fraction `rat` answers for a real number: the closest one whose denominator is
/// at most a million, and the number itself when that fraction is zero and the number
/// is not. A number smaller than every fraction with that large a denominator is its
/// own best fraction (`rat(1e-10)` used to answer `0`).
fn rat_fraction(re: f64) -> Option<Expr> {
    let r = Rat::from_f64_approx(re, 1_000_000)?;
    Some(if re != 0.0 && r.is_zero() {
        Expr::Float(re)
    } else {
        Expr::Rat(r)
    })
}

/// Evaluate a CAS function call from raw token slices and the active sheet environment.
pub(crate) fn eval_cas_call(
    canonical_name: &str,
    arg_slices: &[&[Tok]],
    env: &CasEnv<'_>,
) -> Option<Expr> {
    eval_cas_call_inner(canonical_name, arg_slices, env, &BTreeSet::new(), 0)
}

fn eval_cas_call_inner(
    name: &str,
    arg_slices: &[&[Tok]],
    env: &CasEnv<'_>,
    parent_bound: &BTreeSet<String>,
    depth: usize,
) -> Option<Expr> {
    if depth >= MAX_CAS_DEPTH {
        return None;
    }
    let parse_arg = |idx: usize, bound: &BTreeSet<String>| -> Option<Expr> {
        let slice = *arg_slices.get(idx)?;
        let mut p = SymParser::new(slice, env, bound.clone());
        p.depth = depth + 1;
        p.parse_top()
    };

    match name {
        // --- Algebraic manipulation ---
        "simplify" => {
            if arg_slices.len() != 1 {
                return None;
            }
            Some(simplify(parse_arg(0, parent_bound)?))
        }
        "exact" | "sym" => {
            if arg_slices.len() != 1 {
                return None;
            }
            Some(simplify(parse_arg(0, parent_bound)?))
        }
        "expand" => {
            if arg_slices.len() != 1 {
                return None;
            }
            Some(expand(parse_arg(0, parent_bound)?))
        }
        "trigsimp" => {
            if arg_slices.len() != 1 {
                return None;
            }
            Some(trigsimp(parse_arg(0, parent_bound)?))
        }
        "ratsimp" => {
            if arg_slices.len() != 1 {
                return None;
            }
            Some(ratsimp(parse_arg(0, parent_bound)?))
        }
        "radsimp" => {
            if arg_slices.len() != 1 {
                return None;
            }
            Some(radsimp(parse_arg(0, parent_bound)?))
        }
        "trigexpand" => {
            if arg_slices.len() != 1 {
                return None;
            }
            Some(trigexpand(parse_arg(0, parent_bound)?))
        }
        "trigreduce" => {
            if arg_slices.len() != 1 {
                return None;
            }
            Some(trigreduce(parse_arg(0, parent_bound)?))
        }
        "logexpand" => {
            if arg_slices.len() != 1 {
                return None;
            }
            Some(logexpand(parse_arg(0, parent_bound)?))
        }
        "logcombine" => {
            if arg_slices.len() != 1 {
                return None;
            }
            Some(logcombine(parse_arg(0, parent_bound)?))
        }
        "equiv" => {
            if arg_slices.len() != 2 {
                return None;
            }
            let a = parse_arg(0, parent_bound)?;
            let b = parse_arg(1, parent_bound)?;
            Some(Expr::Sym(String::from(if check_equiv(&a, &b) {
                "true"
            } else {
                "false"
            })))
        }
        "factor" => {
            if arg_slices.len() != 1 {
                return None;
            }
            Some(poly::factor_expr(parse_arg(0, parent_bound)?))
        }
        "collect" => {
            if arg_slices.len() != 2 {
                return None;
            }
            let var = parse_var_name(arg_slices[1])?;
            let mut b = parent_bound.clone();
            b.insert(var.clone());
            let e = parse_arg(0, &b)?;
            Some(poly::collect_expr(e, &var))
        }
        "together" => {
            if arg_slices.len() != 1 {
                return None;
            }
            Some(poly::together_expr(parse_arg(0, parent_bound)?))
        }
        "apart" => {
            if arg_slices.is_empty() || arg_slices.len() > 2 {
                return None;
            }
            let (var, e) = if arg_slices.len() == 2 {
                let v = parse_var_name(arg_slices[1])?;
                let mut b = parent_bound.clone();
                b.insert(v.clone());
                (v, parse_arg(0, &b)?)
            } else {
                let e = parse_arg(0, parent_bound)?;
                let vars = e.free_vars();
                if vars.len() != 1 {
                    return None;
                }
                (vars.into_iter().next()?, e)
            };
            poly::apart_expr(&e, &var)
        }
        "polydiv" | "polyquo" | "polyrem" | "polygcd" | "polyegcd" | "resultant" => {
            if arg_slices.len() < 2 || arg_slices.len() > 3 {
                return None;
            }
            let (var, p_e, q_e) = if arg_slices.len() == 3 {
                let v = parse_var_name(arg_slices[2])?;
                let mut b = parent_bound.clone();
                b.insert(v.clone());
                (v, parse_arg(0, &b)?, parse_arg(1, &b)?)
            } else {
                let p_e = parse_arg(0, parent_bound)?;
                let q_e = parse_arg(1, parent_bound)?;
                let mut vars = p_e.free_vars();
                vars.extend(q_e.free_vars());
                let v = if vars.is_empty() {
                    String::from("x")
                } else if vars.len() == 1 {
                    vars.into_iter().next()?
                } else {
                    return None;
                };
                (v, p_e, q_e)
            };
            if name == "resultant" {
                return poly::resultant_expr(&p_e, &q_e, &var);
            }
            let p = poly::PolyQ::from_expr(&p_e, &var)?;
            let q = poly::PolyQ::from_expr(&q_e, &var)?;
            match name {
                "polydiv" => {
                    let (quo, rem) = p.div_rem(&q)?;
                    Some(Expr::Vec(vec![quo.to_expr(&var), rem.to_expr(&var)]))
                }
                "polyquo" => Some(p.div_rem(&q)?.0.to_expr(&var)),
                "polyrem" => Some(p.div_rem(&q)?.1.to_expr(&var)),
                "polyegcd" => {
                    let (g, u, v) = poly::poly_egcd(&p, &q)?;
                    Some(Expr::Vec(vec![
                        g.to_expr(&var),
                        u.to_expr(&var),
                        v.to_expr(&var),
                    ]))
                }
                _ => Some(p.gcd(&q).to_expr(&var)),
            }
        }
        "discriminant" => {
            if arg_slices.is_empty() || arg_slices.len() > 2 {
                return None;
            }
            let (var, e) = if arg_slices.len() == 2 {
                let v = parse_var_name(arg_slices[1])?;
                let mut b = parent_bound.clone();
                b.insert(v.clone());
                (v, parse_arg(0, &b)?)
            } else {
                let e = parse_arg(0, parent_bound)?;
                let vars = e.free_vars();
                if vars.len() != 1 {
                    return None;
                }
                (vars.into_iter().next()?, e)
            };
            poly::discriminant_expr(&e, &var)
        }
        "pade" => {
            if arg_slices.len() != 4 {
                return None;
            }
            let v = parse_var_name(arg_slices[1])?;
            let mut b = parent_bound.clone();
            b.insert(v.clone());
            let e = parse_arg(0, &b)?;
            let m = parse_arg(2, parent_bound)?.as_int()?;
            let n = parse_arg(3, parent_bound)?.as_int()?;
            if !(0..=8).contains(&m) || !(0..=8).contains(&n) {
                return None;
            }
            poly::pade_expr(&e, &v, m as usize, n as usize)
        }
        "polyroots" => {
            if arg_slices.is_empty() || arg_slices.len() > 2 {
                return None;
            }
            let (var, e) = if arg_slices.len() == 2 {
                let v = parse_var_name(arg_slices[1])?;
                let mut b = parent_bound.clone();
                b.insert(v.clone());
                (v, parse_arg(0, &b)?)
            } else {
                let e = parse_arg(0, parent_bound)?;
                let vars = e.free_vars();
                if vars.len() != 1 {
                    return None;
                }
                (vars.into_iter().next()?, e)
            };
            let roots = poly::poly_roots_expr(&e, &var)?;
            Some(Expr::Vec(roots))
        }
        "subs" => {
            if arg_slices.len() < 2 {
                return None;
            }
            let mut sub_map = BTreeMap::new();
            let mut bound = parent_bound.clone();
            if arg_slices.len() == 2 {
                // `subs(expr, x = 3)`
                let eq = parse_arg(1, parent_bound)?;
                if let Expr::Eq(l, r) = eq
                    && let Expr::Sym(v) = *l
                {
                    bound.insert(v.clone());
                    sub_map.insert(v, *r);
                } else {
                    return None;
                }
            } else if arg_slices.len() % 2 == 1 {
                // `subs(expr, x, 3, y, 4)`
                let mut idx = 1;
                while idx + 1 < arg_slices.len() {
                    let v = parse_var_name(arg_slices[idx])?;
                    let val = parse_arg(idx + 1, parent_bound)?;
                    bound.insert(v.clone());
                    sub_map.insert(v, val);
                    idx += 2;
                }
            } else {
                return None;
            }
            let expr = parse_arg(0, &bound)?;
            Some(simplify(expr.substitute_map(&sub_map, 0)))
        }
        "evalf" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let e = parse_arg(0, parent_bound)?;
            evalf_expr(&e)
        }
        "rat" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let e = parse_arg(0, parent_bound)?;
            if let Expr::Rat(r) = e {
                return Some(Expr::Rat(r));
            }
            let z = e.eval_const_complex()?;
            if z.is_real() {
                rat_fraction(z.re)
            } else {
                let rr = rat_fraction(z.re)?;
                let ri = rat_fraction(z.im)?;
                Some(Expr::add(rr, Expr::mul(ri, Expr::imag_i())))
            }
        }
        "latex" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let e = simplify(parse_arg(0, parent_bound)?);
            Some(Expr::Sym(e.to_latex()))
        }

        // --- Solvers & ODEs ---
        "solve" => {
            if arg_slices.is_empty() || arg_slices.len() > 2 {
                return None;
            }
            if arg_slices.len() == 2
                && let Some(vars) = parse_var_list(arg_slices[1])
            {
                let mut b = parent_bound.clone();
                for v in &vars {
                    b.insert(v.clone());
                }
                let first = parse_arg(0, &b)?;
                if vars.len() > 1 || matches!(first, Expr::Vec(_)) {
                    let eqs = match first {
                        Expr::Vec(v) => v,
                        other => vec![other],
                    };
                    return calculus::solve_system_eqs(&eqs, &vars);
                }
                return calculus::solve_single(&first, &vars[0]);
            }
            if arg_slices.len() == 1 {
                let eq = parse_arg(0, parent_bound)?;
                let vars = eq.free_vars();
                if vars.len() != 1 {
                    return None;
                }
                let var = vars.into_iter().next()?;
                return calculus::solve_single(&eq, &var);
            }
            None
        }
        "linsolve" => {
            if arg_slices.len() != 2 {
                return None;
            }
            let vars = parse_var_list(arg_slices[1])?;
            let mut b = parent_bound.clone();
            for v in &vars {
                b.insert(v.clone());
            }
            let eqs = match parse_arg(0, &b)? {
                Expr::Vec(v) => v,
                other => vec![other],
            };
            calculus::solve_linear_system_eqs(&eqs, &vars)
        }
        "solve_linear" => {
            if arg_slices.len() != 2 {
                return None;
            }
            let a = parse_arg(0, parent_bound)?;
            let b = parse_arg(1, parent_bound)?;
            match (a, b) {
                (Expr::Mat(m), Expr::Vec(rhs)) => linalg::solve_matrix_vec(&m, &rhs).map(Expr::Vec),
                _ => None,
            }
        }
        "nsolve" => {
            if arg_slices.len() < 2 || arg_slices.len() > 3 {
                return None;
            }
            let var = parse_var_name(arg_slices[1])?;
            let mut b = parent_bound.clone();
            b.insert(var.clone());
            let eq = parse_arg(0, &b)?;
            let x0 = if arg_slices.len() == 3 {
                let z = parse_arg(2, parent_bound)?.eval_const_complex()?;
                if !z.is_real() {
                    return None;
                }
                z.re
            } else {
                1.0
            };
            let root = calculus::nsolve(&eq, &var, x0)?;
            Some(Expr::Eq(
                Box::new(Expr::Sym(var)),
                Box::new(Expr::Float(root)),
            ))
        }
        "dsolve" => {
            if arg_slices.len() != 3 {
                return None;
            }
            let y_var = parse_var_name(arg_slices[1])?;
            let x_var = parse_var_name(arg_slices[2])?;
            let mut b = parent_bound.clone();
            b.insert(y_var.clone());
            b.insert(x_var.clone());
            let eq = parse_arg(0, &b)?;
            calculus::dsolve(&eq, &y_var, &x_var)
        }

        // --- Calculus ---
        "diff" => {
            if arg_slices.is_empty() || arg_slices.len() > 3 {
                return None;
            }
            let (var, order, e) = if arg_slices.len() == 1 {
                let e = parse_arg(0, parent_bound)?;
                let vars = e.free_vars();
                let v = if vars.len() == 1 {
                    vars.into_iter().next()?
                } else {
                    String::from("x")
                };
                (v, 1usize, e)
            } else {
                let v = parse_var_name(arg_slices[1])?;
                let mut b = parent_bound.clone();
                b.insert(v.clone());
                let e = parse_arg(0, &b)?;
                let ord = if arg_slices.len() == 3 {
                    let n = parse_arg(2, parent_bound)?.as_int()?;
                    if !(0..=12).contains(&n) {
                        return None;
                    }
                    n as usize
                } else {
                    1
                };
                (v, ord, e)
            };
            Some(calculus::diff_n(&e, &var, order))
        }
        "grad" => {
            if arg_slices.len() != 2 {
                return None;
            }
            let vars = parse_var_list(arg_slices[1])?;
            let mut b = parent_bound.clone();
            for v in &vars {
                b.insert(v.clone());
            }
            let e = parse_arg(0, &b)?;
            let out: Vec<Expr> = vars.iter().map(|v| calculus::diff(&e, v)).collect();
            Some(Expr::Vec(out))
        }
        "jacobian" => {
            if arg_slices.len() != 2 {
                return None;
            }
            let vars = parse_var_list(arg_slices[1])?;
            let mut b = parent_bound.clone();
            for v in &vars {
                b.insert(v.clone());
            }
            let funcs = match parse_arg(0, &b)? {
                Expr::Vec(v) => v,
                other => vec![other],
            };
            let rows: Vec<Vec<Expr>> = funcs
                .iter()
                .map(|f| vars.iter().map(|v| calculus::diff(f, v)).collect())
                .collect();
            Some(Expr::Mat(rows))
        }
        "hessian" => {
            if arg_slices.len() != 2 {
                return None;
            }
            let vars = parse_var_list(arg_slices[1])?;
            let mut b = parent_bound.clone();
            for v in &vars {
                b.insert(v.clone());
            }
            let e = parse_arg(0, &b)?;
            let rows: Vec<Vec<Expr>> = vars
                .iter()
                .map(|v1| {
                    let df = calculus::diff(&e, v1);
                    vars.iter().map(|v2| calculus::diff(&df, v2)).collect()
                })
                .collect();
            Some(Expr::Mat(rows))
        }
        "integrate" => {
            if arg_slices.is_empty() || arg_slices.len() > 4 || arg_slices.len() == 3 {
                return None;
            }
            if arg_slices.len() == 1 {
                let e = parse_arg(0, parent_bound)?;
                let vars = e.free_vars();
                let v = if vars.len() == 1 {
                    vars.into_iter().next()?
                } else {
                    String::from("x")
                };
                return calculus::integrate(&e, &v);
            }
            let v = parse_var_name(arg_slices[1])?;
            let mut b = parent_bound.clone();
            b.insert(v.clone());
            let e = parse_arg(0, &b)?;
            if arg_slices.len() == 2 {
                calculus::integrate(&e, &v)
            } else {
                let lo = parse_arg(2, parent_bound)?;
                let hi = parse_arg(3, parent_bound)?;
                calculus::integrate_definite(&e, &v, &lo, &hi)
            }
        }
        "nint" => {
            if arg_slices.len() != 4 {
                return None;
            }
            let v = parse_var_name(arg_slices[1])?;
            let mut b = parent_bound.clone();
            b.insert(v.clone());
            let e = parse_arg(0, &b)?;
            let lo = parse_arg(2, parent_bound)?.eval_const_complex()?;
            let hi = parse_arg(3, parent_bound)?.eval_const_complex()?;
            if !lo.is_real() || !hi.is_real() {
                return None;
            }
            let val = calculus::numeric_integrate(&e, &v, lo.re, hi.re)?;
            Some(Expr::Float(val))
        }
        "limit" => {
            if arg_slices.len() < 3 || arg_slices.len() > 4 {
                return None;
            }
            let v = parse_var_name(arg_slices[1])?;
            let mut b = parent_bound.clone();
            b.insert(v.clone());
            let e = parse_arg(0, &b)?;
            let pt = parse_arg(2, parent_bound)?;
            if arg_slices.len() == 3 {
                calculus::limit(&e, &v, &pt)
            } else {
                let dir: i8 = match arg_slices[3] {
                    [Tok::Plus] => 1,
                    [Tok::Minus] => -1,
                    [Tok::Str(s)] | [Tok::Ident(s)] => {
                        let sl = s.trim();
                        if sl == "+"
                            || sl.eq_ignore_ascii_case("right")
                            || sl.eq_ignore_ascii_case("pos")
                            || sl.eq_ignore_ascii_case("plus")
                        {
                            1
                        } else if sl == "-"
                            || sl.eq_ignore_ascii_case("left")
                            || sl.eq_ignore_ascii_case("neg")
                            || sl.eq_ignore_ascii_case("minus")
                        {
                            -1
                        } else {
                            return None;
                        }
                    }
                    _ => {
                        let dv = parse_arg(3, parent_bound)?.eval_const_complex()?;
                        if !dv.is_real() {
                            return None;
                        }
                        if dv.re > 0.0 {
                            1
                        } else if dv.re < 0.0 {
                            -1
                        } else {
                            0
                        }
                    }
                };
                calculus::limit_dir(&e, &v, &pt, dir)
            }
        }
        "laplace" => {
            if arg_slices.len() != 1 && arg_slices.len() != 3 {
                return None;
            }
            let (t_var, s_var, e) = if arg_slices.len() == 3 {
                let tv = parse_var_name(arg_slices[1])?;
                let sv = parse_var_name(arg_slices[2])?;
                let mut b = parent_bound.clone();
                b.insert(tv.clone());
                b.insert(sv.clone());
                (tv, sv, parse_arg(0, &b)?)
            } else {
                let mut b = parent_bound.clone();
                b.insert(String::from("t"));
                b.insert(String::from("s"));
                (String::from("t"), String::from("s"), parse_arg(0, &b)?)
            };
            calculus::laplace(&e, &t_var, &s_var)
        }
        "ilaplace" => {
            if arg_slices.len() != 1 && arg_slices.len() != 3 {
                return None;
            }
            let (s_var, t_var, e) = if arg_slices.len() == 3 {
                let sv = parse_var_name(arg_slices[1])?;
                let tv = parse_var_name(arg_slices[2])?;
                let mut b = parent_bound.clone();
                b.insert(sv.clone());
                b.insert(tv.clone());
                (sv, tv, parse_arg(0, &b)?)
            } else {
                let mut b = parent_bound.clone();
                b.insert(String::from("s"));
                b.insert(String::from("t"));
                (String::from("s"), String::from("t"), parse_arg(0, &b)?)
            };
            calculus::ilaplace(&e, &s_var, &t_var)
        }
        "divergence" => {
            if arg_slices.len() != 2 {
                return None;
            }
            let vars = parse_var_list(arg_slices[1])?;
            let mut b = parent_bound.clone();
            for v in &vars {
                b.insert(v.clone());
            }
            let Expr::Vec(field) = parse_arg(0, &b)? else {
                return None;
            };
            calculus::divergence(&field, &vars)
        }
        "curl" => {
            if arg_slices.len() != 2 {
                return None;
            }
            let vars = parse_var_list(arg_slices[1])?;
            let mut b = parent_bound.clone();
            for v in &vars {
                b.insert(v.clone());
            }
            let Expr::Vec(field) = parse_arg(0, &b)? else {
                return None;
            };
            calculus::curl(&field, &vars).map(Expr::Vec)
        }
        "laplacian" => {
            if arg_slices.len() != 2 {
                return None;
            }
            let vars = parse_var_list(arg_slices[1])?;
            let mut b = parent_bound.clone();
            for v in &vars {
                b.insert(v.clone());
            }
            let e = parse_arg(0, &b)?;
            calculus::laplacian(&e, &vars)
        }
        "wronskian" => {
            if arg_slices.len() != 2 {
                return None;
            }
            let v = parse_var_name(arg_slices[1])?;
            let mut b = parent_bound.clone();
            b.insert(v.clone());
            let Expr::Vec(funcs) = parse_arg(0, &b)? else {
                return None;
            };
            calculus::wronskian(&funcs, &v)
        }
        "tangent" => {
            if arg_slices.len() != 3 {
                return None;
            }
            let v = parse_var_name(arg_slices[1])?;
            let mut b = parent_bound.clone();
            b.insert(v.clone());
            let e = parse_arg(0, &b)?;
            let x0 = parse_arg(2, parent_bound)?;
            calculus::tangent_line(&e, &v, &x0)
        }
        "extrema" => {
            if arg_slices.is_empty() || arg_slices.len() > 2 {
                return None;
            }
            let (v, e) = if arg_slices.len() == 2 {
                let v = parse_var_name(arg_slices[1])?;
                let mut b = parent_bound.clone();
                b.insert(v.clone());
                (v, parse_arg(0, &b)?)
            } else {
                let e = parse_arg(0, parent_bound)?;
                let vars = e.free_vars();
                if vars.len() != 1 {
                    return None;
                }
                (vars.into_iter().next()?, e)
            };
            calculus::extrema(&e, &v)
        }
        "arclength" => {
            if arg_slices.len() != 4 {
                return None;
            }
            let v = parse_var_name(arg_slices[1])?;
            let mut b = parent_bound.clone();
            b.insert(v.clone());
            let e = parse_arg(0, &b)?;
            let lo = parse_arg(2, parent_bound)?;
            let hi = parse_arg(3, parent_bound)?;
            calculus::arc_length(&e, &v, &lo, &hi)
        }
        "minimize" | "maximize" => {
            if arg_slices.len() != 4 {
                return None;
            }
            let v = parse_var_name(arg_slices[1])?;
            let mut b = parent_bound.clone();
            b.insert(v.clone());
            let e = parse_arg(0, &b)?;
            let lo = parse_arg(2, parent_bound)?.eval_const_complex()?;
            let hi = parse_arg(3, parent_bound)?.eval_const_complex()?;
            if !lo.is_real() || !hi.is_real() {
                return None;
            }
            calculus::optimize_1d(&e, &v, lo.re, hi.re, name == "maximize")
        }
        "taylor" => {
            if arg_slices.len() != 4 {
                return None;
            }
            let v = parse_var_name(arg_slices[1])?;
            let mut b = parent_bound.clone();
            b.insert(v.clone());
            let e = parse_arg(0, &b)?;
            let x0 = parse_arg(2, parent_bound)?;
            let ord = parse_arg(3, parent_bound)?.as_int()?;
            if !(0..=12).contains(&ord) {
                return None;
            }
            calculus::taylor(&e, &v, &x0, ord as usize)
        }
        "maclaurin" => {
            if arg_slices.len() != 3 {
                return None;
            }
            let v = parse_var_name(arg_slices[1])?;
            let mut b = parent_bound.clone();
            b.insert(v.clone());
            let e = parse_arg(0, &b)?;
            let ord = parse_arg(2, parent_bound)?.as_int()?;
            if !(0..=12).contains(&ord) {
                return None;
            }
            calculus::taylor(&e, &v, &Expr::zero(), ord as usize)
        }
        "sigma" => {
            if arg_slices.len() != 4 {
                return None;
            }
            let v = parse_var_name(arg_slices[1])?;
            let mut b = parent_bound.clone();
            b.insert(v.clone());
            let e = parse_arg(0, &b)?;
            let lo = parse_arg(2, parent_bound)?;
            let hi = parse_arg(3, parent_bound)?;
            calculus::summation(&e, &v, &lo, &hi)
        }
        "prodseq" => {
            if arg_slices.len() != 4 {
                return None;
            }
            let v = parse_var_name(arg_slices[1])?;
            let mut b = parent_bound.clone();
            b.insert(v.clone());
            let e = parse_arg(0, &b)?;
            let lo = parse_arg(2, parent_bound)?;
            let hi = parse_arg(3, parent_bound)?;
            calculus::product_seq(&e, &v, &lo, &hi)
        }

        // --- Linear algebra & vectors ---
        "matrix" | "mat" => {
            if arg_slices.len() == 1 {
                let m = parse_arg(0, parent_bound)?;
                return matches!(m, Expr::Mat(_)).then_some(m);
            }
            let mut rows = Vec::with_capacity(arg_slices.len());
            for idx in 0..arg_slices.len() {
                match parse_arg(idx, parent_bound)? {
                    Expr::Vec(r) => rows.push(r),
                    _ => return None,
                }
            }
            let cols = rows.first()?.len();
            if cols == 0 || rows.iter().any(|r| r.len() != cols) {
                return None;
            }
            Some(Expr::Mat(rows))
        }
        "vec" | "vector" => {
            if arg_slices.len() == 1
                && let Ok(v) = parse_arg(0, parent_bound).ok_or(())
            {
                if matches!(v, Expr::Vec(_)) {
                    return Some(v);
                }
                return Some(Expr::Vec(vec![v]));
            }
            let mut items = Vec::with_capacity(arg_slices.len());
            for idx in 0..arg_slices.len() {
                items.push(parse_arg(idx, parent_bound)?);
            }
            Some(Expr::Vec(items))
        }
        "det" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let Expr::Mat(m) = parse_arg(0, parent_bound)? else {
                return None;
            };
            linalg::det(&m)
        }
        "inv" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let Expr::Mat(m) = parse_arg(0, parent_bound)? else {
                return None;
            };
            linalg::inv(&m).map(Expr::Mat)
        }
        "adjugate" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let Expr::Mat(m) = parse_arg(0, parent_bound)? else {
                return None;
            };
            linalg::adjugate(&m).map(Expr::Mat)
        }
        "pinv" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let Expr::Mat(m) = parse_arg(0, parent_bound)? else {
                return None;
            };
            linalg::pinv(&m).map(Expr::Mat)
        }
        "lu" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let Expr::Mat(m) = parse_arg(0, parent_bound)? else {
                return None;
            };
            linalg::lu_decomp(&m)
        }
        "qr" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let Expr::Mat(m) = parse_arg(0, parent_bound)? else {
                return None;
            };
            linalg::qr_decomp(&m)
        }
        "cholesky" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let Expr::Mat(m) = parse_arg(0, parent_bound)? else {
                return None;
            };
            linalg::cholesky(&m).map(Expr::Mat)
        }
        "gramschmidt" | "orthonormal" => {
            if arg_slices.is_empty() || arg_slices.len() > 2 {
                return None;
            }
            let vecs = match parse_arg(0, parent_bound)? {
                Expr::Mat(rows) => rows,
                Expr::Vec(items) => {
                    let mut out = Vec::with_capacity(items.len());
                    for it in items {
                        let Expr::Vec(v) = it else {
                            return None;
                        };
                        out.push(v);
                    }
                    out
                }
                _ => return None,
            };
            let normalize = if name == "orthonormal" {
                true
            } else if arg_slices.len() == 2 {
                match arg_slices[1] {
                    [Tok::Ident(s)] if s.eq_ignore_ascii_case("true") => true,
                    [Tok::Ident(s)] if s.eq_ignore_ascii_case("false") => false,
                    _ => parse_arg(1, parent_bound)?.as_int().unwrap_or(0) != 0,
                }
            } else {
                false
            };
            linalg::gram_schmidt(&vecs, normalize)
                .map(|basis| Expr::Vec(basis.into_iter().map(Expr::Vec).collect()))
        }
        "colspace" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let Expr::Mat(m) = parse_arg(0, parent_bound)? else {
                return None;
            };
            linalg::colspace(&m).map(|basis| Expr::Vec(basis.into_iter().map(Expr::Vec).collect()))
        }
        "rowspace" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let Expr::Mat(m) = parse_arg(0, parent_bound)? else {
                return None;
            };
            linalg::rowspace(&m).map(|basis| Expr::Vec(basis.into_iter().map(Expr::Vec).collect()))
        }
        "kron" => {
            if arg_slices.len() != 2 {
                return None;
            }
            let (Expr::Mat(a), Expr::Mat(b)) =
                (parse_arg(0, parent_bound)?, parse_arg(1, parent_bound)?)
            else {
                return None;
            };
            linalg::kron(&a, &b).map(Expr::Mat)
        }
        "singularvals" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let Expr::Mat(m) = parse_arg(0, parent_bound)? else {
                return None;
            };
            linalg::singular_values(&m).map(Expr::Vec)
        }
        "transpose" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let Expr::Mat(m) = parse_arg(0, parent_bound)? else {
                return None;
            };
            linalg::transpose(&m).map(Expr::Mat)
        }
        "trace" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let Expr::Mat(m) = parse_arg(0, parent_bound)? else {
                return None;
            };
            linalg::trace(&m)
        }
        "rref" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let Expr::Mat(m) = parse_arg(0, parent_bound)? else {
                return None;
            };
            linalg::rref(&m).map(Expr::Mat)
        }
        "rank" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let Expr::Mat(m) = parse_arg(0, parent_bound)? else {
                return None;
            };
            linalg::rank(&m).map(|r| Expr::int(r as i128))
        }
        "nullspace" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let Expr::Mat(m) = parse_arg(0, parent_bound)? else {
                return None;
            };
            linalg::nullspace(&m).map(|basis| Expr::Vec(basis.into_iter().map(Expr::Vec).collect()))
        }
        "charpoly" => {
            if arg_slices.is_empty() || arg_slices.len() > 2 {
                return None;
            }
            let Expr::Mat(m) = parse_arg(0, parent_bound)? else {
                return None;
            };
            let var = if arg_slices.len() == 2 {
                parse_var_name(arg_slices[1])?
            } else {
                String::from("x")
            };
            linalg::charpoly(&m, &var)
        }
        "eigenvals" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let Expr::Mat(m) = parse_arg(0, parent_bound)? else {
                return None;
            };
            linalg::eigenvals(&m).map(Expr::Vec)
        }
        "eigenvecs" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let Expr::Mat(m) = parse_arg(0, parent_bound)? else {
                return None;
            };
            linalg::eigenvecs(&m)
        }
        "dot" => {
            if arg_slices.len() != 2 {
                return None;
            }
            match (parse_arg(0, parent_bound)?, parse_arg(1, parent_bound)?) {
                (Expr::Vec(a), Expr::Vec(b)) => linalg::dot(&a, &b),
                _ => None,
            }
        }
        "cross" => {
            if arg_slices.len() != 2 {
                return None;
            }
            match (parse_arg(0, parent_bound)?, parse_arg(1, parent_bound)?) {
                (Expr::Vec(a), Expr::Vec(b)) => linalg::cross(&a, &b).map(Expr::Vec),
                _ => None,
            }
        }
        "norm" => {
            if arg_slices.len() != 1 {
                return None;
            }
            match parse_arg(0, parent_bound)? {
                Expr::Vec(a) => linalg::vec_norm(&a),
                other => Some(Expr::call("abs", vec![other])),
            }
        }
        "eye" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let n = parse_arg(0, parent_bound)?.as_int()?;
            if !(1..=16).contains(&n) {
                return None;
            }
            Some(Expr::Mat(linalg::eye(n as usize)))
        }
        "zeros" => {
            if arg_slices.is_empty() || arg_slices.len() > 2 {
                return None;
            }
            let r = parse_arg(0, parent_bound)?.as_int()?;
            let c = if arg_slices.len() == 2 {
                parse_arg(1, parent_bound)?.as_int()?
            } else {
                r
            };
            if !(1..=16).contains(&r) || !(1..=16).contains(&c) {
                return None;
            }
            Some(Expr::Mat(vec![vec![Expr::zero(); c as usize]; r as usize]))
        }
        "diag" => {
            if arg_slices.is_empty() {
                return None;
            }
            let entries = if arg_slices.len() == 1 {
                match parse_arg(0, parent_bound)? {
                    Expr::Vec(v) => v,
                    other => vec![other],
                }
            } else {
                let mut v = Vec::with_capacity(arg_slices.len());
                for idx in 0..arg_slices.len() {
                    v.push(parse_arg(idx, parent_bound)?);
                }
                v
            };
            let n = entries.len();
            if n == 0 || n > 16 {
                return None;
            }
            let mut m = vec![vec![Expr::zero(); n]; n];
            for (i, val) in entries.into_iter().enumerate() {
                m[i][i] = val;
            }
            Some(Expr::Mat(m))
        }

        // --- Complex numbers ---
        "complex" => {
            if arg_slices.len() != 2 {
                return None;
            }
            let re = parse_arg(0, parent_bound)?;
            let im = parse_arg(1, parent_bound)?;
            Some(Expr::add(re, Expr::mul(im, Expr::imag_i())))
        }
        "re" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let e = expand(parse_arg(0, parent_bound)?);
            let (re, _) = split_complex_expr(&e)?;
            Some(re)
        }
        "im" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let e = expand(parse_arg(0, parent_bound)?);
            let (_, im) = split_complex_expr(&e)?;
            Some(im)
        }
        "conj" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let e = expand(parse_arg(0, parent_bound)?);
            Some(e.substitute("i", &Expr::neg(Expr::imag_i())))
        }
        "arg" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let z = parse_arg(0, parent_bound)?.eval_const_complex()?;
            Some(Expr::Float(z.arg()))
        }
        "polar" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let z = parse_arg(0, parent_bound)?.eval_const_complex()?;
            Some(Expr::Vec(vec![Expr::Float(z.abs()), Expr::Float(z.arg())]))
        }

        // --- Number theory ---
        "primefactors" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let n = parse_arg(0, parent_bound)?.as_int()?;
            poly::prime_factor_expr(n)
        }
        "divisors" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let n = parse_arg(0, parent_bound)?.as_int()?;
            poly::divisors_expr(n)
        }
        "totient" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let n = parse_arg(0, parent_bound)?.as_int()?;
            poly::euler_totient(n).map(Expr::int)
        }
        "egcd" => {
            if arg_slices.len() != 2 {
                return None;
            }
            let a = parse_arg(0, parent_bound)?.as_int()?;
            let b = parse_arg(1, parent_bound)?.as_int()?;
            let (g, x, y) = poly::egcd(a, b);
            Some(Expr::Vec(vec![Expr::int(g), Expr::int(x), Expr::int(y)]))
        }
        "modinv" => {
            if arg_slices.len() != 2 {
                return None;
            }
            let a = parse_arg(0, parent_bound)?.as_int()?;
            let m = parse_arg(1, parent_bound)?.as_int()?;
            poly::mod_inv(a, m).map(Expr::int)
        }
        "modpow" => {
            if arg_slices.len() != 3 {
                return None;
            }
            let base = parse_arg(0, parent_bound)?.as_int()?;
            let exp = parse_arg(1, parent_bound)?.as_int()?;
            let m = parse_arg(2, parent_bound)?.as_int()?;
            poly::mod_pow_i128(base, exp, m).map(Expr::int)
        }
        "mobius" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let n = parse_arg(0, parent_bound)?.as_int()?;
            poly::mobius(n).map(Expr::int)
        }
        "sigmadiv" => {
            if arg_slices.is_empty() || arg_slices.len() > 2 {
                return None;
            }
            let n = parse_arg(0, parent_bound)?.as_int()?;
            let k = if arg_slices.len() == 2 {
                parse_arg(1, parent_bound)?.as_int()?
            } else {
                1
            };
            poly::divisor_sigma(n, k).map(Expr::int)
        }
        "jacobi" => {
            if arg_slices.len() != 2 {
                return None;
            }
            let a = parse_arg(0, parent_bound)?.as_int()?;
            let n = parse_arg(1, parent_bound)?.as_int()?;
            poly::jacobi_symbol(a, n).map(Expr::int)
        }
        "cfrac" => {
            if arg_slices.is_empty() || arg_slices.len() > 2 {
                return None;
            }
            let e = simplify(parse_arg(0, parent_bound)?);
            let terms = if arg_slices.len() == 2 {
                let t = parse_arg(1, parent_bound)?.as_int()?;
                if !(1..=32).contains(&t) {
                    return None;
                }
                t as usize
            } else {
                12
            };
            poly::continued_fraction(&e, terms)
        }
        "bernoulli" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let n = parse_arg(0, parent_bound)?.as_int()?;
            poly::bernoulli(n).map(Expr::Rat)
        }
        "stirling2" => {
            if arg_slices.len() != 2 {
                return None;
            }
            let n = parse_arg(0, parent_bound)?.as_int()?;
            let k = parse_arg(1, parent_bound)?.as_int()?;
            poly::stirling2(n, k).map(Expr::int)
        }
        "bell" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let n = parse_arg(0, parent_bound)?.as_int()?;
            poly::bell(n).map(Expr::int)
        }
        "prevprime" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let n = parse_arg(0, parent_bound)?.as_int()?;
            poly::prev_prime(n).map(Expr::int)
        }
        "nthprime" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let k = parse_arg(0, parent_bound)?.as_int()?;
            poly::nth_prime(k).map(Expr::int)
        }
        "crt" => {
            if arg_slices.len() != 2 {
                return None;
            }
            let (Expr::Vec(rems), Expr::Vec(mods)) =
                (parse_arg(0, parent_bound)?, parse_arg(1, parent_bound)?)
            else {
                return None;
            };
            poly::chinese_remainder(&rems, &mods)
        }
        "catalan" => {
            if arg_slices.len() != 1 {
                return None;
            }
            let n = parse_arg(0, parent_bound)?.as_int()?;
            poly::catalan(n).map(Expr::int)
        }
        _ => None,
    }
}

/// Numerically evaluate a symbolic expression (recursing into vectors, matrices, equations, solutions).
pub(crate) fn evalf_expr(e: &Expr) -> Option<Expr> {
    match e {
        Expr::Vec(v) => Some(Expr::Vec(
            v.iter()
                .map(|x| evalf_expr(x).unwrap_or_else(|| x.clone()))
                .collect(),
        )),
        Expr::Mat(m) => Some(Expr::Mat(
            m.iter()
                .map(|r| {
                    r.iter()
                        .map(|x| evalf_expr(x).unwrap_or_else(|| x.clone()))
                        .collect()
                })
                .collect(),
        )),
        Expr::Eq(l, r) => Some(Expr::Eq(
            Box::new(l.as_ref().clone()),
            Box::new(evalf_expr(r).unwrap_or_else(|| (**r).clone())),
        )),
        Expr::Solutions(s) => Some(Expr::Solutions(
            s.iter()
                .map(|x| evalf_expr(x).unwrap_or_else(|| x.clone()))
                .collect(),
        )),
        _ => {
            let z = e.eval_const_complex()?;
            if z.is_real() {
                Some(Expr::Float(z.re))
            } else {
                Some(Expr::add(
                    Expr::Float(z.re),
                    Expr::mul(Expr::Float(z.im), Expr::imag_i()),
                ))
            }
        }
    }
}

/// Split an already-expanded `Expr` into `(re, im)` without calling `expand`/`simplify`.
fn split_add_complex_no_expand(e: &Expr) -> Option<(Expr, Expr)> {
    let terms: &[Expr] = match e {
        Expr::Add(ts) => ts.as_slice(),
        other => core::slice::from_ref(other),
    };
    let mut re_terms = Vec::new();
    let mut im_terms = Vec::new();
    for t in terms {
        if !t.contains_var("i") {
            re_terms.push(t.clone());
        } else if *t == Expr::imag_i() {
            im_terms.push(Expr::one());
        } else if let Expr::Mul(fs) = t {
            let mut rest = Vec::new();
            let mut i_count = 0usize;
            for f in fs {
                if *f == Expr::imag_i() {
                    i_count += 1;
                } else {
                    rest.push(f.clone());
                }
            }
            if i_count == 1 && !rest.iter().any(|x| x.contains_var("i")) {
                let coeff = if rest.is_empty() {
                    Expr::one()
                } else if rest.len() == 1 {
                    rest.pop().unwrap_or(Expr::one())
                } else {
                    Expr::Mul(rest)
                };
                im_terms.push(coeff);
            } else {
                return None;
            }
        } else {
            return None;
        }
    }
    let re = if re_terms.is_empty() {
        Expr::zero()
    } else if re_terms.len() == 1 {
        re_terms.pop().unwrap_or(Expr::zero())
    } else {
        Expr::Add(re_terms)
    };
    let im = if im_terms.is_empty() {
        Expr::zero()
    } else if im_terms.len() == 1 {
        im_terms.pop().unwrap_or(Expr::zero())
    } else {
        Expr::Add(im_terms)
    };
    Some((re, im))
}

/// Split an expanded complex expression `a + b*i` into `(a, b)`.
pub(crate) fn split_complex_expr(e: &Expr) -> Option<(Expr, Expr)> {
    let expanded = expand(e.clone());
    if let Some(z) = expanded.eval_const_complex()
        && !expanded.contains_var("pi")
        && !expanded.contains_var("e")
        && !matches!(expanded, Expr::Rat(_) | Expr::Add(_) | Expr::Mul(_))
    {
        return Some((Expr::Float(z.re), Expr::Float(z.im)));
    }
    let terms = match expanded {
        Expr::Add(ts) => ts,
        other => vec![other],
    };
    let mut re_terms = Vec::new();
    let mut im_terms = Vec::new();
    for t in terms {
        if !t.contains_var("i") {
            re_terms.push(t);
        } else if t == Expr::imag_i() {
            im_terms.push(Expr::one());
        } else if let Expr::Mul(fs) = t {
            let mut rest = Vec::new();
            let mut i_count = 0usize;
            for f in fs {
                if f == Expr::imag_i() {
                    i_count += 1;
                } else {
                    rest.push(f);
                }
            }
            if i_count == 1 && !rest.iter().any(|x| x.contains_var("i")) {
                let coeff = if rest.is_empty() {
                    Expr::one()
                } else if rest.len() == 1 {
                    rest.pop().unwrap_or(Expr::one())
                } else {
                    Expr::Mul(rest)
                };
                im_terms.push(coeff);
            } else {
                return None;
            }
        } else {
            return None;
        }
    }
    let re = if re_terms.is_empty() {
        Expr::zero()
    } else {
        simplify(Expr::Add(re_terms))
    };
    let im = if im_terms.is_empty() {
        Expr::zero()
    } else {
        simplify(Expr::Add(im_terms))
    };
    Some((re, im))
}

#[cfg(test)]
mod tests {
    use crate::calc::math;
    use crate::calc::{DecimalSep, evaluate_sheet};
    use alloc::string::String;

    fn eval(s: &str) -> String {
        evaluate_sheet(s)
            .unwrap_or_else(|| panic!("expected Some for `{s}`"))
            .last_value
    }

    fn eval_f64(s: &str) -> f64 {
        eval(s)
            .parse::<f64>()
            .unwrap_or_else(|_| panic!("expected numeric output for `{s}`, got `{}`", eval(s)))
    }

    #[test]
    fn a_number_that_is_not_zero_is_never_an_exact_zero() {
        use super::Rat;
        assert_eq!(Rat::from_f64_exact(0.0), Some(Rat::ZERO));
        assert_eq!(Rat::from_f64_exact(4.0), Some(Rat::from_int(4)));
        assert_eq!(Rat::from_f64_exact(2.5), Rat::new(5, 2));
        assert_eq!(Rat::from_f64_exact(0.000001), Rat::new(1, 1_000_000_i128));
        // Too small to be an exact decimal of at most nine places: a float, and not zero.
        assert_eq!(Rat::from_f64_exact(1e-10), None);
        assert_eq!(Rat::from_f64_exact(-1e-13), None);
        assert_eq!(Rat::from_f64_exact(9.9e-11), None);

        assert!(
            (eval_f64("rat(1e-10)") - 1e-10).abs() < 1e-20,
            "{}",
            eval("rat(1e-10)")
        );
        assert!((eval_f64("rat(1e-10) * 1e10") - 1.0).abs() < 1e-9);
        assert!((eval_f64("exact(abs(1e-10))") - 1e-10).abs() < 1e-20);
    }

    #[test]
    fn exact_rationals_radicals_and_complex_numbers() {
        assert_eq!(eval("exact(1/3 + 1/6)"), "1/2");
        assert_eq!(eval("rat(0.75)"), "3/4");
        assert_eq!(eval("rat(0.142857142857)"), "1/7");
        assert_eq!(eval("simplify(sqrt(12))"), "2*sqrt(3)");
        assert_eq!(eval("simplify(sqrt(9/16))"), "3/4");
        assert_eq!(eval("simplify(sqrt(-4))"), "2*i");

        assert_eq!(eval("complex(3, 4) + complex(1, -2)"), "4 + 2*i");
        assert_eq!(eval("(1 + 2i) * (3 - 4i)"), "11 + 2*i");
        assert_eq!(eval("1 / (1 + i)"), "(1 - i)/2");
        assert_eq!(eval("(1 + i)^4"), "-4");
        assert_eq!(eval("simplify(e^(i*pi))"), "-1");
        assert_eq!(eval("simplify(ln(-1))"), "i*pi");
        assert_eq!(eval("re(3 + 4i)"), "3");
        assert_eq!(eval("im(3 + 4i)"), "4");
        assert_eq!(eval("conj(3 + 4i)"), "3 - 4*i");
        assert_eq!(eval("exact(abs(3 + 4*i))"), "5");
        assert_eq!(eval("norm(3 + 4i)"), "5");

        // Footer detail shows decimal approximation for exact constant and modulus for complex.
        let sheet_frac = evaluate_sheet("rat(3/4)").unwrap();
        assert!(
            sheet_frac.summary.contains("0.75"),
            "summary={}",
            sheet_frac.summary
        );
        let sheet_cplx = evaluate_sheet("3 + 4i").unwrap();
        assert!(
            sheet_cplx.summary.contains("|z| = 5"),
            "summary={}",
            sheet_cplx.summary
        );
    }

    #[test]
    fn simplify_expand_trigsimp_factor_collect_together_apart_and_polys() {
        assert_eq!(eval("simplify(2*x + 3*x - x)"), "4*x");
        assert_eq!(eval("simplify((x^2 - 1)/(x - 1))"), "x + 1");
        assert_eq!(eval("simplify(sin(x)^2 + cos(x)^2)"), "1");
        assert_eq!(eval("simplify(sin(pi/6))"), "1/2");
        assert_eq!(eval("simplify(cos(pi/3))"), "1/2");
        assert_eq!(eval("simplify(tan(pi/4))"), "1");
        assert_eq!(eval("simplify(ln(e^x))"), "x");
        assert_eq!(eval("simplify(e^ln(x))"), "x");

        assert_eq!(eval("expand((x + 1)^3)"), "x^3 + 3*x^2 + 3*x + 1");
        assert_eq!(eval("trigsimp(tan(x)*cos(x))"), "sin(x)");
        assert_eq!(eval("trigsimp(cosh(x)^2 - sinh(x)^2)"), "1");

        assert_eq!(eval("factor(360)"), "2^3*3^2*5");
        assert_eq!(eval("expand(factor(x^2 - 5*x + 6))"), "x^2 - 5*x + 6");
        assert!(eval("factor(x^2 - 5*x + 6)").contains("(x - 3)"));
        assert!(eval("factor(x^2 - 5*x + 6)").contains("(x - 2)"));
        assert!(eval("factor(x^2 - 1)").contains("(x - 1)"));
        assert!(eval("factor(x^2 - 1)").contains("(x + 1)"));
        assert_eq!(eval("expand(factor(x^3 - 1))"), "x^3 - 1");
        assert_eq!(eval("expand(factor(2*x^2 + 5*x + 2))"), "2*x^2 + 5*x + 2");
        assert_eq!(eval("expand(factor(x^4 - 1))"), "x^4 - 1");
        assert_eq!(eval("expand(factor(x*y + x*z))"), "x*y + x*z");
        assert!(eval("factor(x*y + x*z)").contains("x*("));

        assert_eq!(eval("collect(a*x + b*x + c, x)"), "(a + b)*x + c");
        assert_eq!(eval("together(1/x + 1/(x + 1))"), "(2*x + 1)/(x^2 + x)");

        // Partial fractions round-trip back to original rational expression.
        let pf1 = eval("apart(1/(x^2 - 1), x)");
        assert!(pf1.contains("x - 1") && pf1.contains("x + 1"), "pf1={pf1}");
        assert_eq!(eval("together(apart(1/(x^2 - 1), x))"), "1/(x^2 - 1)");
        assert_eq!(
            eval("together(apart((2*x + 3)/((x + 1)*(x + 2)), x))"),
            "(2*x + 3)/(x^2 + 3*x + 2)"
        );

        assert_eq!(eval("polydiv(x^3 - 1, x - 1, x)"), "[x^2 + x + 1, 0]");
        assert_eq!(eval("polyquo(x^3 - 1, x - 1, x)"), "x^2 + x + 1");
        assert_eq!(eval("polyrem(x^3 + 2, x - 1, x)"), "3");
        assert_eq!(eval("polygcd(x^2 - 1, x^2 - 2*x + 1, x)"), "x - 1");
        let roots = eval("polyroots(x^3 - 6*x^2 + 11*x - 6, x)");
        assert!(
            roots.contains('1') && roots.contains('2') && roots.contains('3'),
            "roots={roots}"
        );
    }

    #[test]
    fn equation_system_numeric_and_ode_solvers() {
        assert_eq!(eval("solve(2*x + 6 = 0, x)"), "x = -3");
        assert_eq!(eval("solve(2*x + 6 = 0)"), "x = -3");
        let sym_lin = eval("solve(a*x + b = c, x)");
        assert_eq!(
            eval(&alloc::format!(
                "subs(({}), a, 2, b, 3, c, 11)",
                sym_lin.trim_start_matches("x = ")
            )),
            "4"
        );

        let q = eval("solve(x^2 - 5*x + 6 = 0, x)");
        assert!(q.contains("x = 2") && q.contains("x = 3"), "q={q}");
        let qc = eval("solve(x^2 + 1 = 0, x)");
        assert!(qc.contains("x = -i") && qc.contains("x = i"), "qc={qc}");
        let qr = eval("solve(x^2 - 2 = 0, x)");
        assert!(qr.contains("sqrt(2)"), "qr={qr}");

        let cub = eval("solve(x^3 - 6*x^2 + 11*x - 6 = 0, x)");
        assert!(
            cub.contains("x = 1") && cub.contains("x = 2") && cub.contains("x = 3"),
            "cub={cub}"
        );

        assert_eq!(eval("solve(e^x = 5, x)"), "x = ln(5)");
        assert_eq!(eval("solve(ln(x) = 3, x)"), "x = e^3");
        assert_eq!(eval("solve(sin(x) = 1/2, x)"), "x = pi/6");
        assert_eq!(eval("solve(sqrt(x + 1) = 3, x)"), "x = 8");

        assert_eq!(
            eval("solve([2*x + y = 5, x - y = 1], [x, y])"),
            "x = 2, y = 1"
        );
        assert_eq!(
            eval("linsolve([x + y + z = 6, 2*x - y + z = 3, x + 2*y - z = 2], [x, y, z])"),
            "x = 1, y = 2, z = 3"
        );

        let ns = eval("nsolve(cos(x) = x, x, 0.5)");
        let x_val: f64 = ns.trim_start_matches("x = ").parse().expect("float root");
        assert!(
            math::abs(x_val - 0.739_085_133_215_160_7) < 1e-7,
            "x_val={x_val}"
        );

        // ODEs
        assert_eq!(eval("dsolve(y' - 2*y = 0, y, x)"), "y = C1*e^(2*x)");
        let osc = eval("dsolve(y'' + y = 0, y, x)");
        assert!(
            osc.contains("cos(x)") && osc.contains("sin(x)"),
            "osc={osc}"
        );
        let distinct = eval("dsolve(y'' - 3*y' + 2*y = 0, y, x)");
        assert!(
            distinct.contains("e^(2*x)") && distinct.contains("e^x"),
            "distinct={distinct}"
        );
        let rep = eval("dsolve(y'' - 2*y' + y = 0, y, x)");
        assert!(rep.contains("e^x") && rep.contains("C2*x"), "rep={rep}");
    }

    #[test]
    fn symbolic_and_numeric_calculus() {
        assert_eq!(eval("diff(x^3 + 2*x^2 - 5*x + 7, x)"), "3*x^2 + 4*x - 5");
        assert_eq!(eval("diff(sin(x^2), x)"), "2*x*cos(x^2)");
        assert_eq!(eval("diff(x^4, x, 2)"), "12*x^2");
        assert_eq!(eval("diff(ln(x), x)"), "1/x");
        assert_eq!(eval("diff(e^(3*x), x)"), "3*e^(3*x)");
        assert_eq!(eval("diff(atan(x), x)"), "1/(x^2 + 1)");

        assert_eq!(eval("grad(x^2*y + y^3, [x, y])"), "[2*x*y, x^2 + 3*y^2]");
        assert_eq!(
            eval("jacobian([x*y, x^2 + y], [x, y])"),
            "[[y, x], [2*x, 1]]"
        );
        assert_eq!(
            eval("hessian(x^3 + x*y + y^2, [x, y])"),
            "[[6*x, 1], [1, 2]]"
        );

        assert_eq!(eval("integrate(3*x^2 + 2*x, x)"), "x^3 + x^2");
        assert_eq!(eval("integrate(1/x, x)"), "ln(abs(x))");
        assert_eq!(eval("integrate(sin(2*x), x)"), "-cos(2*x)/2");
        assert_eq!(eval("integrate(1/(x^2 + 1), x)"), "atan(x)");
        assert_eq!(eval("diff(integrate(x*e^x, x), x)"), "x*e^x");
        assert_eq!(eval("simplify(diff(integrate(x*ln(x), x), x))"), "x*ln(x)");
        assert_eq!(eval("diff(integrate(2*x*cos(x^2), x), x)"), "2*x*cos(x^2)");
        assert_eq!(eval("integrate(x^2, x, 0, 3)"), "9");

        // Non-elementary definite integral via adaptive Simpson fallback.
        let erf_int = eval_f64("integrate(e^(-x^2), x, 0, 1)");
        assert!(
            math::abs(erf_int - 0.746_824_132_812_427) < 1e-7,
            "erf_int={erf_int}"
        );

        // Limits
        assert_eq!(eval("limit(sin(x)/x, x, 0)"), "1");
        assert_eq!(eval("limit((x^2 - 1)/(x - 1), x, 1)"), "2");
        assert_eq!(eval("limit((3*x^2 + 1)/(2*x^2 - 5), x, inf)"), "3/2");
        assert_eq!(eval("limit((1 + 1/x)^x, x, inf)"), "e");

        // Taylor / Maclaurin
        assert_eq!(eval("taylor(sin(x), x, 0, 5)"), "x^5/120 - x^3/6 + x");
        assert_eq!(
            eval("maclaurin(e^x, x, 4)"),
            "x^4/24 + x^3/6 + x^2/2 + x + 1"
        );

        // Summations & products (finite + closed-form symbolic Faulhaber)
        assert_eq!(eval("sigma(k^2, k, 1, 10)"), "385");
        assert_eq!(eval("sigma(1/k, k, 1, 4)"), "25/12");
        assert_eq!(eval("subs(sigma(k^2, k, 1, n), n, 10)"), "385");
        assert_eq!(eval("prodseq(k, k, 1, 6)"), "720");
    }

    #[test]
    fn symbolic_linear_algebra_and_number_theory() {
        assert_eq!(eval("det([[1, 2], [3, 4]])"), "-2");
        assert_eq!(eval("det([[a, b], [c, d]])"), "a*d - b*c");
        assert_eq!(eval("inv([[1, 2], [3, 4]])"), "[[-2, 1], [3/2, -1/2]]");
        assert_eq!(
            eval("[[1, 2], [3, 4]] * [[2, 0], [1, 2]]"),
            "[[4, 4], [10, 8]]"
        );
        assert_eq!(eval("[[1, 1], [0, 1]]^5"), "[[1, 5], [0, 1]]");
        assert_eq!(eval("[[1, 2], [3, 4]]^-1"), "[[-2, 1], [3/2, -1/2]]");
        assert_eq!(
            eval("transpose([[1, 2, 3], [4, 5, 6]])"),
            "[[1, 4], [2, 5], [3, 6]]"
        );
        assert_eq!(eval("trace([[1, 2], [3, 4]])"), "5");
        assert_eq!(
            eval("rref([[1, 2, 1], [2, 4, 2]])"),
            "[[1, 2, 1], [0, 0, 0]]"
        );
        assert_eq!(eval("rank([[1, 2, 1], [2, 4, 2]])"), "1");
        assert_eq!(eval("nullspace([[1, 2], [2, 4]])"), "[[-2, 1]]");
        assert_eq!(eval("charpoly([[2, 1], [1, 2]], x)"), "x^2 - 4*x + 3");
        let eigs = eval("eigenvals([[2, 1], [1, 2]])");
        assert!(eigs.contains('1') && eigs.contains('3'), "eigs={eigs}");
        let evecs = eval("eigenvecs([[2, 1], [1, 2]])");
        assert!(
            evecs.contains("1 =") && evecs.contains("3 ="),
            "evecs={evecs}"
        );

        assert_eq!(eval("dot([1, 2, 3], [4, 5, 6])"), "32");
        assert_eq!(eval("cross([1, 0, 0], [0, 1, 0])"), "[0, 0, 1]");
        assert_eq!(eval("norm([3, 4])"), "5");
        assert_eq!(eval("eye(2)"), "[[1, 0], [0, 1]]");
        assert_eq!(eval("zeros(2, 2)"), "[[0, 0], [0, 0]]");
        assert_eq!(eval("diag(2, 3)"), "[[2, 0], [0, 3]]");
        assert_eq!(eval("solve_linear([[2, 1], [1, -1]], [5, 1])"), "[2, 1]");

        // Number theory & LaTeX
        assert_eq!(eval("primefactors(360)"), "2^3*3^2*5");
        assert_eq!(eval("divisors(12)"), "[1, 2, 3, 4, 6, 12]");
        assert_eq!(eval("totient(36)"), "12");
        assert_eq!(eval("egcd(30, 18)"), "[6, -1, 2]");
        assert_eq!(eval("modinv(3, 11)"), "4");
        assert_eq!(eval("crt([2, 3, 2], [3, 5, 7])"), "[23, 105]");
        assert_eq!(eval("catalan(5)"), "42");
        assert_eq!(eval("latex(1/2 + sqrt(3))"), "\\sqrt{3} + \\frac{1}{2}");
    }

    #[test]
    fn multiline_chaining_user_fns_i18n_and_search_guardrails() {
        let sheet =
            evaluate_sheet("p = expand((x + 1)^3)\ndp = diff(p, x)\nfactor(dp)\nsubs(dp, x, 2)")
                .expect("multiline CAS sheet");
        assert_eq!(sheet.lines[0].result, "x^3 + 3*x^2 + 3*x + 1");
        assert_eq!(sheet.lines[1].result, "3*x^2 + 6*x + 3");
        assert_eq!(sheet.lines[2].result, "3*(x + 1)^2");
        assert_eq!(sheet.lines[3].result, "27");

        // Symbolic expansion of user-defined functions across lines.
        let fn_sheet = evaluate_sheet("f(x) = x^3 - 3*x\ndiff(f(x), x)\nsolve(ans = 0, x)")
            .expect("user fn CAS");
        assert_eq!(fn_sheet.lines[1].result, "3*x^2 - 3");
        assert!(
            fn_sheet.lines[2].result.contains("x = -1")
                && fn_sheet.lines[2].result.contains("x = 1"),
            "res={}",
            fn_sheet.lines[2].result
        );

        // Matrix variable chaining: A * inv(A) = I
        let mat_sheet = evaluate_sheet("A = [[1, 2], [3, 4]]\nB = inv(A)\nA * B").unwrap();
        assert_eq!(mat_sheet.lines[2].result, "[[1, 0], [0, 1]]");

        // Multilingual CAS powered by the 126-language `calc_vocab.rgyi18n` engine
        // (zero hardcoded per-language aliases in `cas/mod.rs`).
        let eval_lang = |input: &str, dec: DecimalSep, lang: crate::text::Lang| -> String {
            crate::calc::evaluate_sheet_with_context(
                "",
                input,
                0,
                dec,
                &crate::lang_pref::LangOrder::default(),
                lang,
            )
            .unwrap_or_else(|| panic!("expected Some for `{input}` in {lang:?}"))
            .last_value
        };
        // Latin-script languages via active UI/tab language chain:
        assert_eq!(
            eval_lang(
                "derivar(x^3, x)",
                DecimalSep::Comma,
                crate::text::Lang::Portuguese
            ),
            "3*x^2"
        );
        assert_eq!(
            eval_lang(
                "integrar(2*x, x)",
                DecimalSep::Comma,
                crate::text::Lang::Portuguese
            ),
            "x^2"
        );
        assert_eq!(
            eval_lang(
                "determinante([[1, 2], [3, 4]])",
                DecimalSep::Comma,
                crate::text::Lang::Portuguese
            ),
            "-2"
        );
        assert_eq!(
            eval_lang(
                "fracao(0,75)",
                DecimalSep::Comma,
                crate::text::Lang::Portuguese
            ),
            "3/4"
        );
        assert_eq!(
            eval_lang(
                "limite((3*x^2 + 1)/(2*x^2 - 5), x, infinito)",
                DecimalSep::Comma,
                crate::text::Lang::Portuguese
            ),
            "3/2"
        );
        assert_eq!(
            eval_lang(
                "factorizar(x^2 - 1)",
                DecimalSep::Comma,
                crate::text::Lang::Spanish
            ),
            "(x - 1)*(x + 1)"
        );
        assert_eq!(
            eval_lang(
                "deriver(x^3, x)",
                DecimalSep::Comma,
                crate::text::Lang::French
            ),
            "3*x^2"
        );
        assert_eq!(
            eval_lang(
                "ableiten(x^3, x)",
                DecimalSep::Comma,
                crate::text::Lang::German
            ),
            "3*x^2"
        );
        assert_eq!(
            eval_lang(
                "grenzwert(sin(x)/x, x, 0)",
                DecimalSep::Comma,
                crate::text::Lang::German
            ),
            "1"
        );
        assert_eq!(
            eval_lang(
                "fattorizzare(360)",
                DecimalSep::Comma,
                crate::text::Lang::Italian
            ),
            "2^3*3^2*5"
        );
        assert_eq!(
            eval_lang(
                "turev(x^3, x)",
                DecimalSep::Comma,
                crate::text::Lang::Turkish
            ),
            "3*x^2"
        );
        assert_eq!(
            eval_lang(
                "pochodna(x^3, x)",
                DecimalSep::Comma,
                crate::text::Lang::Polish
            ),
            "3*x^2"
        );

        // Non-Latin scripts auto-detected automatically even inside an English tab/UI:
        assert_eq!(eval("微分(x^3, x)"), "3*x^2");
        assert_eq!(eval("求导(x^3, x)"), "3*x^2");
        assert_eq!(eval("因数分解(360)"), "2^3*3^2*5");
        assert_eq!(eval("行列式([[1, 2], [3, 4]])"), "-2");
        assert_eq!(eval("미분(x^3, x)"), "3*x^2");
        assert_eq!(eval("적분(2*x, x)"), "x^2");
        assert_eq!(eval("производная(x^3, x)"), "3*x^2");
        assert_eq!(eval("определитель([[1, 2], [3, 4]])"), "-2");
        assert_eq!(eval("اشتقاق(x^3, x)"), "3*x^2");
        assert_eq!(eval("अवकलन(x^3, x)"), "3*x^2");
        assert_eq!(eval("παραγωγος(x^3, x)"), "3*x^2");
        assert_eq!(eval("נגזרת(x^3, x)"), "3*x^2");
        assert_eq!(eval("อนุพันธ์(x^3, x)"), "3*x^2");
        assert_eq!(eval("limit((3*x^2 + 1)/(2*x^2 - 5), x, ∞)"), "3/2");

        // Bracket grouping compatibility + file-search guardrails stay unbroken!
        assert_eq!(eval("[2 + 3] * 4"), "20");
        assert!(evaluate_sheet("[draft]").is_none());
        assert!(evaluate_sheet("foo-bar").is_none());
        assert!(evaluate_sheet("README.md").is_none());
        assert!(evaluate_sheet("src/cas.rs").is_none());
        assert!(evaluate_sheet("2026-12-19").is_none());
    }

    #[test]
    fn sota_algebra_radicals_trig_log_equiv() {
        // Exact square-root multiplication & radical rationalization (`radsimp`)
        assert_eq!(eval("simplify(sqrt(2)*sqrt(3))"), "sqrt(6)");
        assert_eq!(eval("simplify(sqrt(2)*sqrt(8))"), "4");
        assert_eq!(eval("radsimp(1/sqrt(2))"), "sqrt(2)/2");
        assert_eq!(eval("equiv(radsimp(1/(sqrt(2) + 1)), sqrt(2) - 1)"), "true");
        assert_eq!(
            eval("equiv(radsimp(1/(sqrt(3) - sqrt(2))), sqrt(3) + sqrt(2))"),
            "true"
        );

        // Rational simplification (`ratsimp`)
        assert_eq!(
            eval("equiv(ratsimp(1/x + 1/(x + 1)), (2*x + 1)/(x^2 + x))"),
            "true"
        );

        // Trig expansion & power/product reduction (`trigexpand`, `trigreduce`)
        assert_eq!(
            eval("equiv(trigexpand(sin(a + b)), sin(a)*cos(b) + cos(a)*sin(b))"),
            "true"
        );
        assert_eq!(
            eval("equiv(trigexpand(cos(2*x)), cos(x)^2 - sin(x)^2)"),
            "true"
        );
        assert_eq!(
            eval("equiv(trigexpand(sin(3*x)), 3*sin(x)*cos(x)^2 - sin(x)^3)"),
            "true"
        );
        assert_eq!(
            eval("equiv(trigreduce(sin(x)^2), (1 - cos(2*x))/2)"),
            "true"
        );
        assert_eq!(
            eval("equiv(trigreduce(sin(x)*cos(y)), (sin(x + y) + sin(x - y))/2)"),
            "true"
        );

        // Logarithm expansion & combination (`logexpand`, `logcombine`)
        assert_eq!(eval("equiv(logexpand(ln(x^3*y)), 3*ln(x) + ln(y))"), "true");
        assert_eq!(
            eval("equiv(logcombine(2*ln(x) + ln(y)), ln(x^2*y))"),
            "true"
        );

        // Equivalence verification (`equiv` / `verify`)
        assert_eq!(eval("equiv(sin(x)^2 + cos(x)^2, 1)"), "true");
        assert_eq!(eval("equiv((x + 1)^3, x^3 + 3*x^2 + 3*x + 1)"), "true");
        assert_eq!(eval("equiv((x + 1)^2, x^2 + 1)"), "false");
    }

    #[test]
    fn sota_poly_quartic_resultant_disc_pade_number_theory() {
        // Reducible quartic factorization over Z (`x^4 + x^2 + 1 = (x^2 - x + 1)(x^2 + x + 1)`)
        let qf = eval("factor(x^4 + x^2 + 1)");
        assert!(
            qf.contains("x^2 - x + 1") && qf.contains("x^2 + x + 1"),
            "qf={qf}"
        );
        assert_eq!(eval("equiv(factor(x^4 + x^2 + 1), x^4 + x^2 + 1)"), "true");
        assert_eq!(
            eval("equiv(factor(x^4 + 4), (x^2 - 2*x + 2)*(x^2 + 2*x + 2))"),
            "true"
        );

        // Extended polynomial GCD (`polyegcd`): g = u*p + v*q
        let eg = eval("polyegcd(x^2 - 1, x - 1, x)");
        assert!(eg.starts_with("[x - 1,"), "polyegcd={eg}");

        // Resultant & Discriminant
        assert_eq!(eval("resultant(x^2 - 1, x - 1, x)"), "0");
        assert_eq!(eval("resultant(x^2 - 1, x - 2, x)"), "3");
        assert_eq!(
            eval("equiv(discriminant(a*x^2 + b*x + c, x), b^2 - 4*a*c)"),
            "true"
        );
        assert_eq!(eval("discriminant(x^3 - 3*x + 2, x)"), "0");

        // Exact Padé rational approximant: `[1/1]` of `e^x` is `(2 + x) / (2 - x)`
        assert_eq!(eval("equiv(pade(e^x, x, 1, 1), (2 + x)/(2 - x))"), "true");
        assert_eq!(
            eval("equiv(pade(e^x, x, 2, 1), (1 + 2/3*x + 1/6*x^2)/(1 - 1/3*x))"),
            "true"
        );

        // Extended exact number theory
        assert_eq!(eval("modpow(2, 100, 97)"), "16");
        assert_eq!(eval("modpow(3, -1, 11)"), "4");
        assert_eq!(eval("mobius(1)"), "1");
        assert_eq!(eval("mobius(30)"), "-1");
        assert_eq!(eval("mobius(12)"), "0");
        assert_eq!(eval("sigmadiv(12, 1)"), "28");
        assert_eq!(eval("sigmadiv(12, 0)"), "6");
        assert_eq!(eval("jacobi(2, 7)"), "1");
        assert_eq!(eval("jacobi(3, 7)"), "-1");
        assert_eq!(eval("cfrac(415/93, 10)"), "[4, 2, 6, 7]");
        assert_eq!(eval("bernoulli(0)"), "1");
        assert_eq!(eval("bernoulli(1)"), "-1/2");
        assert_eq!(eval("bernoulli(2)"), "1/6");
        assert_eq!(eval("bernoulli(6)"), "1/42");
        assert_eq!(eval("stirling2(5, 3)"), "25");
        assert_eq!(eval("bell(5)"), "52");
        assert_eq!(eval("prevprime(20)"), "19");
        assert_eq!(eval("nthprime(25)"), "97");
    }

    #[test]
    fn sota_calculus_integrals_improper_limits_ode_nonlinear_systems() {
        // SOTA symbolic antiderivatives verified by differentiating back!
        assert_eq!(
            eval("equiv(diff(integrate(sin(x)^2, x), x), sin(x)^2)"),
            "true"
        );
        assert_eq!(
            eval("equiv(diff(integrate(cos(x)^3, x), x), cos(x)^3)"),
            "true"
        );
        assert_eq!(
            eval("equiv(diff(integrate(e^x*sin(x), x), x), e^x*sin(x))"),
            "true"
        );
        assert_eq!(
            eval("equiv(diff(integrate(e^(2*x)*cos(3*x), x), x), e^(2*x)*cos(3*x))"),
            "true"
        );
        assert_eq!(
            eval("equiv(diff(integrate((2*x + 3)/(x^2 + 1), x), x), (2*x + 3)/(x^2 + 1))"),
            "true"
        );
        assert_eq!(
            eval("equiv(diff(integrate(atan(x), x), x), atan(x))"),
            "true"
        );
        assert_eq!(
            eval("equiv(diff(integrate(asin(x), x), x), asin(x))"),
            "true"
        );
        assert_eq!(eval("equiv(diff(integrate(sec(x), x), x), sec(x))"), "true");
        assert_eq!(
            eval("equiv(diff(integrate(tan(x)^2, x), x), tan(x)^2)"),
            "true"
        );
        assert_eq!(
            eval("equiv(diff(integrate(sqrt(4 - x^2), x), x), sqrt(4 - x^2))"),
            "true"
        );

        // Improper definite integrals (`±inf` bounds + exact Gaussian)
        assert_eq!(eval("integrate(e^(-x), x, 0, inf)"), "1");
        assert_eq!(eval("integrate(1/(x^2 + 1), x, 0, inf)"), "pi/2");
        assert_eq!(eval("integrate(1/(x^2 + 1), x, -inf, inf)"), "pi");
        assert_eq!(eval("integrate(e^(-x^2), x, -inf, inf)"), "sqrt(pi)");
        assert_eq!(eval("integrate(e^(-x^2), x, 0, inf)"), "sqrt(pi)/2");

        // Extended & one-sided directional limits
        assert_eq!(eval("limit(x*ln(x), x, 0)"), "0");
        assert_eq!(eval("limit(atan(x), x, inf)"), "pi/2");
        assert_eq!(eval("limit(atan(x), x, -inf)"), "-pi/2");
        assert_eq!(eval("limit(e^(-x), x, inf)"), "0");
        assert_eq!(eval("limit(x^2*e^(-x), x, inf)"), "0");
        assert_eq!(eval("limit(1/x, x, 0, 1)"), "inf");
        assert_eq!(eval("limit(1/x, x, 0, -1)"), "-inf");
        assert_eq!(eval("limit(1/x, x, 0, +)"), "inf");
        assert_eq!(eval("limit(1/x, x, 0, -)"), "-inf");
        assert_eq!(eval("limit(abs(x)/x, x, 0, -1)"), "-1");
        assert_eq!(eval("limit(abs(x)/x, x, 0, 1)"), "1");

        // Nonlinear 2-variable system solver (`solve([x^2 + y = 5, x + y = 3], [x, y])`)
        let nls = eval("solve([x^2 + y = 5, x + y = 3], [x, y])");
        assert!(
            nls.contains("[-1, 4]") && nls.contains("[2, 1]"),
            "nonlinear solve={nls}"
        );

        // Non-homogeneous 2nd-order ODE via Variation of Parameters: `y'' - y = e^(2*x)`
        // Particular solution is `e^(2*x)/3` (since `(e^(2x)/3)'' - e^(2x)/3 = e^(2x)`).
        let ode = eval("dsolve(y'' - y = e^(2*x), y, x)");
        assert!(
            ode.starts_with("y =") && ode.contains("C1") && ode.contains("C2"),
            "ode={ode}"
        );
        // Verify with C1 = 0, C2 = 0 that the particular solution satisfies `y'' - y = e^(2*x)`.
        let verify_ode = evaluate_sheet(
            "sol = dsolve(y'' - y = e^(2*x), y, x)\nyp = subs(e^(2*x)/3, x, x)\nequiv(diff(yp, x, 2) - yp, e^(2*x))",
        )
        .unwrap();
        assert_eq!(verify_ode.lines[2].result, "true");
    }

    #[test]
    fn sota_laplace_vector_calculus_curve_analysis_and_optimization() {
        // Symbolic Laplace & Inverse Laplace transforms
        assert_eq!(eval("laplace(t^3, t, s)"), "6/s^4");
        assert_eq!(
            eval("equiv(laplace(e^(2*t)*sin(3*t), t, s), 3/((s - 2)^2 + 9))"),
            "true"
        );
        assert_eq!(eval("equiv(laplace(t*e^(-t), t, s), 1/(s + 1)^2)"), "true");
        assert_eq!(
            eval("equiv(ilaplace(1/(s*(s + 1)), s, t), 1 - e^(-t))"),
            "true"
        );
        assert_eq!(eval("equiv(ilaplace(s/(s^2 + 4), s, t), cos(2*t))"), "true");
        assert_eq!(
            eval("equiv(ilaplace(1/(s^2 + 2*s + 5), s, t), e^(-t)*sin(2*t)/2)"),
            "true"
        );

        // Vector calculus & Wronskian
        assert_eq!(
            eval("divergence([x^2, y^2, z^2], [x, y, z])"),
            "2*x + 2*y + 2*z"
        );
        assert_eq!(eval("curl([y, -x, 0], [x, y, z])"), "[0, 0, -2]");
        assert_eq!(eval("laplacian(x^3 + y^2, [x, y])"), "6*x + 2");
        assert_eq!(eval("trigsimp(wronskian([sin(x), cos(x)], x))"), "-1");

        // Curve analysis & 1D numerical optimization
        assert_eq!(eval("tangent(x^2, x, 3)"), "6*x - 9");
        let ext = eval("extrema(x^3 - 3*x, x)");
        assert!(
            ext.contains("[-1, 2]") && ext.contains("[1, -2]"),
            "ext={ext}"
        );
        assert_eq!(eval("arclength(2*x, x, 0, 1)"), "sqrt(5)");
        let min_res = eval("minimize(x^2 - 4*x + 5, x, 0, 5)");
        assert!(
            min_res.starts_with("[2, 1]") || min_res.contains("2,"),
            "min={min_res}"
        );
        let max_res = eval("maximize(-x^2 + 6*x, x, 0, 6)");
        assert!(
            max_res.starts_with("[3, 9]") || max_res.contains("3,"),
            "max={max_res}"
        );
    }

    #[test]
    fn sota_linear_algebra_decompositions_and_multilingual_commands() {
        // Adjugate: `M * adjugate(M) = det(M) * I`
        assert_eq!(eval("adjugate([[1, 2], [3, 4]])"), "[[4, -2], [-3, 1]]");

        // LU decomposition: `L * U = M`
        let lu_s = eval("lu([[2, 1], [4, 3]])");
        assert!(lu_s == "[[[1, 0], [2, 1]], [[2, 1], [0, 1]]]", "lu={lu_s}");

        // Cholesky: `L * L^T = M` for `[[4, 2], [2, 5]] -> [[2, 0], [1, 2]]`
        assert_eq!(eval("cholesky([[4, 2], [2, 5]])"), "[[2, 0], [1, 2]]");

        // Gram-Schmidt & QR
        assert_eq!(eval("gramschmidt([[1, 0], [1, 1]])"), "[[1, 0], [0, 1]]");
        let qr_s = eval("qr([[1, 0], [0, 1]])");
        assert_eq!(qr_s, "[[[1, 0], [0, 1]], [[1, 0], [0, 1]]]");

        // Column space, row space, pseudoinverse, Kronecker product, singular values
        assert_eq!(eval("colspace([[1, 2], [2, 4]])"), "[[1, 2]]");
        assert_eq!(eval("rowspace([[1, 2], [2, 4]])"), "[[1, 2]]");
        assert_eq!(
            eval("pinv([[1, 0], [0, 1], [0, 0]])"),
            "[[1, 0, 0], [0, 1, 0]]"
        );
        assert_eq!(
            eval("kron([[1, 2], [3, 4]], [[0, 5], [6, 7]])"),
            "[[0, 5, 0, 10], [6, 7, 12, 14], [0, 15, 0, 20], [18, 21, 24, 28]]"
        );
        assert_eq!(eval("singularvals([[3, 0], [0, 4]])"), "[4, 3]");

        // New SOTA CAS commands localized through `calc_vocab.rgyi18n` across languages!
        let eval_lang = |input: &str, dec: DecimalSep, lang: crate::text::Lang| -> String {
            crate::calc::evaluate_sheet_with_context(
                "",
                input,
                0,
                dec,
                &crate::lang_pref::LangOrder::default(),
                lang,
            )
            .unwrap_or_else(|| panic!("expected Some for `{input}` in {lang:?}"))
            .last_value
        };
        assert_eq!(
            eval_lang(
                "rotacional([y, -x, 0], [x, y, z])",
                DecimalSep::Comma,
                crate::text::Lang::Portuguese
            ),
            "[0, 0, -2]"
        );
        assert_eq!(
            eval_lang(
                "discriminante(x^2 - 5*x + 6, x)",
                DecimalSep::Comma,
                crate::text::Lang::Portuguese
            ),
            "1"
        );
        assert_eq!(
            eval_lang(
                "kettenbruch(415/93, 10)",
                DecimalSep::Comma,
                crate::text::Lang::German
            ),
            "[4, 2, 6, 7]"
        );
        assert_eq!(eval("判别式(x^2 - 5*x + 6, x)"), "1");
        assert_eq!(eval("連分数(415/93, 10)"), "[4, 2, 6, 7]");
        assert_eq!(eval("дискриминант(x^2 - 5*x + 6, x)"), "1");
        assert_eq!(eval("تباعد([x^2, y^2, z^2], [x, y, z])"), "2*x + 2*y + 2*z");
    }
}
