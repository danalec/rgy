// SPDX-License-Identifier: AGPL-3.0-only

//! Exact univariate polynomials over `Q` (`PolyQ`), polynomial GCD/division/factorization,
//! partial fraction decomposition (`apart`), common-denominator combination (`together`),
//! variable collection (`collect`), Durand-Kerner root finding (`polyroots`), and exact
//! number theory for the `#![no_std]` RGXY CAS.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

use super::{C64, Expr, Rat, expand, gcd_i128, isqrt_u128, linalg, simplify};
use crate::calc::math;

/// Exact univariate polynomial over `Q`: `coeffs[k]` is the coefficient of `x^k`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PolyQ {
    pub coeffs: Vec<Rat>,
}

impl PolyQ {
    pub fn zero() -> Self {
        Self { coeffs: Vec::new() }
    }

    pub fn constant(c: Rat) -> Self {
        if c.is_zero() {
            Self::zero()
        } else {
            Self { coeffs: vec![c] }
        }
    }

    pub fn from_coeffs(mut coeffs: Vec<Rat>) -> Self {
        while matches!(coeffs.last(), Some(c) if c.is_zero()) {
            coeffs.pop();
        }
        Self { coeffs }
    }

    #[inline]
    pub fn is_zero(&self) -> bool {
        self.coeffs.is_empty()
    }

    #[inline]
    pub fn degree(&self) -> usize {
        self.coeffs.len().saturating_sub(1)
    }

    #[inline]
    pub fn lc(&self) -> Rat {
        self.coeffs.last().copied().unwrap_or(Rat::ZERO)
    }

    pub fn coeff(&self, k: usize) -> Rat {
        self.coeffs.get(k).copied().unwrap_or(Rat::ZERO)
    }

    pub fn add(&self, other: &Self) -> Option<Self> {
        let len = self.coeffs.len().max(other.coeffs.len());
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            out.push(self.coeff(i).add(other.coeff(i))?);
        }
        Some(Self::from_coeffs(out))
    }

    pub fn scale(&self, s: Rat) -> Option<Self> {
        if s.is_zero() || self.is_zero() {
            return Some(Self::zero());
        }
        let mut out = Vec::with_capacity(self.coeffs.len());
        for &c in &self.coeffs {
            out.push(c.mul(s)?);
        }
        Some(Self::from_coeffs(out))
    }

    pub fn mul(&self, other: &Self) -> Option<Self> {
        if self.is_zero() || other.is_zero() {
            return Some(Self::zero());
        }
        let deg_sum = self.degree() + other.degree();
        if deg_sum > 64 {
            return None;
        }
        let mut out = vec![Rat::ZERO; deg_sum + 1];
        for (i, &a) in self.coeffs.iter().enumerate() {
            if a.is_zero() {
                continue;
            }
            for (j, &b) in other.coeffs.iter().enumerate() {
                if b.is_zero() {
                    continue;
                }
                let prod = a.mul(b)?;
                out[i + j] = out[i + j].add(prod)?;
            }
        }
        Some(Self::from_coeffs(out))
    }

    pub fn pow(&self, exp: u32) -> Option<Self> {
        if exp == 0 {
            return Some(Self::constant(Rat::ONE));
        }
        if exp > 32 {
            return None;
        }
        let mut acc = Self::constant(Rat::ONE);
        let mut base = self.clone();
        let mut p = exp;
        while p > 0 {
            if p & 1 == 1 {
                acc = acc.mul(&base)?;
            }
            p >>= 1;
            if p > 0 {
                base = base.mul(&base)?;
            }
        }
        Some(acc)
    }

    pub fn monic(&self) -> Option<Self> {
        if self.is_zero() {
            return Some(Self::zero());
        }
        let inv = Rat::ONE.div(self.lc())?;
        self.scale(inv)
    }

    /// Euclidean division over `Q`: returns `(quotient, remainder)`.
    pub fn div_rem(&self, divisor: &Self) -> Option<(Self, Self)> {
        if divisor.is_zero() {
            return None;
        }
        let mut rem = self.clone();
        let d_deg = divisor.degree();
        let d_lc = divisor.lc();
        if rem.is_zero() || rem.degree() < d_deg {
            return Some((Self::zero(), rem));
        }
        let mut quo = vec![Rat::ZERO; rem.degree() - d_deg + 1];
        while !rem.is_zero() && rem.degree() >= d_deg {
            let shift = rem.degree() - d_deg;
            let q = rem.lc().div(d_lc)?;
            quo[shift] = q;
            for i in 0..=d_deg {
                let sub = divisor.coeffs[i].mul(q)?;
                rem.coeffs[i + shift] = rem.coeffs[i + shift].sub(sub)?;
            }
            while matches!(rem.coeffs.last(), Some(c) if c.is_zero()) {
                rem.coeffs.pop();
            }
        }
        Some((Self::from_coeffs(quo), rem))
    }

    /// Monic polynomial GCD over `Q`.
    pub fn gcd(&self, other: &Self) -> Self {
        let mut a = self.clone();
        let mut b = other.clone();
        for _ in 0..128 {
            if b.is_zero() {
                return a.monic().unwrap_or(a);
            }
            let Some((_, r)) = a.div_rem(&b) else {
                return Self::constant(Rat::ONE);
            };
            a = b;
            b = r;
        }
        Self::constant(Rat::ONE)
    }

    /// Formal derivative `d/dx P(x)`.
    pub fn deriv(&self) -> Self {
        if self.coeffs.len() <= 1 {
            return Self::zero();
        }
        let mut out = Vec::with_capacity(self.coeffs.len() - 1);
        for (k, &c) in self.coeffs.iter().enumerate().skip(1) {
            out.push(c.mul(Rat::from_int(k as i128)).unwrap_or(Rat::ZERO));
        }
        Self::from_coeffs(out)
    }

    /// Evaluate `P(x)` at rational `x` via Horner's method.
    pub fn eval_rat(&self, x: Rat) -> Option<Rat> {
        let mut acc = Rat::ZERO;
        for &c in self.coeffs.iter().rev() {
            acc = acc.mul(x)?.add(c)?;
        }
        Some(acc)
    }

    /// Evaluate `P(z)` at complex `z` via Horner's method.
    pub fn eval_c64(&self, z: C64) -> C64 {
        let mut acc = C64::ZERO;
        for &c in self.coeffs.iter().rev() {
            acc = acc.mul(z).add(C64::real(c.as_f64()));
        }
        acc
    }

    /// Try converting an `Expr` into a univariate polynomial over `Q` in `var`.
    pub fn from_expr(expr: &Expr, var: &str) -> Option<Self> {
        match expr {
            Expr::Rat(r) => Some(Self::constant(*r)),
            Expr::Sym(s) if s == var => Some(Self::from_coeffs(vec![Rat::ZERO, Rat::ONE])),
            Expr::Add(terms) => {
                let mut acc = Self::zero();
                for t in terms {
                    acc = acc.add(&Self::from_expr(t, var)?)?;
                }
                Some(acc)
            }
            Expr::Mul(factors) => {
                let mut acc = Self::constant(Rat::ONE);
                for f in factors {
                    acc = acc.mul(&Self::from_expr(f, var)?)?;
                }
                Some(acc)
            }
            Expr::Pow(base, exp) => {
                let k = exp.as_int()?;
                if !(0..=32).contains(&k) {
                    return None;
                }
                let p = Self::from_expr(base, var)?;
                p.pow(k as u32)
            }
            _ => None,
        }
    }

    /// Convert back to a simplified `Expr` in `var`.
    pub fn to_expr(&self, var: &str) -> Expr {
        if self.is_zero() {
            return Expr::zero();
        }
        let mut terms = Vec::with_capacity(self.coeffs.len());
        for (k, &c) in self.coeffs.iter().enumerate() {
            if c.is_zero() {
                continue;
            }
            let t = if k == 0 {
                Expr::Rat(c)
            } else {
                let vpow = if k == 1 {
                    Expr::sym(var)
                } else {
                    Expr::Pow(Box::new(Expr::sym(var)), Box::new(Expr::int(k as i128)))
                };
                if c.is_one() {
                    vpow
                } else {
                    Expr::Mul(vec![Expr::Rat(c), vpow])
                }
            };
            terms.push(t);
        }
        simplify(if terms.len() == 1 {
            terms.pop().unwrap_or(Expr::zero())
        } else {
            Expr::Add(terms)
        })
    }

    /// Clear denominators and return `(scale, primitive_int_coeffs)` with positive leading coeff.
    pub fn primitive_int(&self) -> Option<(Rat, Vec<i128>)> {
        if self.is_zero() {
            return Some((Rat::ZERO, Vec::new()));
        }
        let mut lcm_den: i128 = 1;
        for &c in &self.coeffs {
            let g = gcd_i128(lcm_den, c.den).max(1);
            lcm_den = (lcm_den / g).checked_mul(c.den)?;
        }
        let mut ints = Vec::with_capacity(self.coeffs.len());
        let mut content: i128 = 0;
        for &c in &self.coeffs {
            let scaled = c.num.checked_mul(lcm_den / c.den)?;
            content = gcd_i128(content, scaled);
            ints.push(scaled);
        }
        if content == 0 {
            content = 1;
        }
        let sign = if *ints.last()? < 0 { -1i128 } else { 1i128 };
        let div = content.checked_mul(sign)?;
        for v in &mut ints {
            *v /= div;
        }
        let scale = Rat::new(div, lcm_den)?;
        Some((scale, ints))
    }
}

// ---------------------------------------------------------------------------
// Factorization (Integer, Univariate Polynomial over Q, Multivariate Monomial)
// ---------------------------------------------------------------------------

/// Factor an integer, univariate rational polynomial, or pull common monomial factors.
pub(crate) fn factor_expr(expr: Expr) -> Expr {
    let e = simplify(expr);
    if let Expr::Rat(r) = e {
        if r.is_int() {
            return prime_factor_expr(r.num).unwrap_or(Expr::Rat(r));
        }
        let n_f = prime_factor_expr(r.num).unwrap_or(Expr::int(r.num));
        let d_f = prime_factor_expr(r.den).unwrap_or(Expr::int(r.den));
        return Expr::Mul(vec![n_f, Expr::Pow(Box::new(d_f), Box::new(Expr::int(-1)))]);
    }

    let expanded = expand(e.clone());
    let vars = expanded.free_vars();
    if vars.len() == 1
        && let Some(var) = vars.into_iter().next()
        && let Some(p) = PolyQ::from_expr(&expanded, &var)
        && p.degree() >= 1
    {
        return factor_poly_q(&p, &var);
    }

    // Multivariate common factor extraction: `x*y + x*z -> x*(y + z)`
    if let Expr::Add(terms) = expanded {
        return factor_common_monomial(terms);
    }
    e
}

/// Factor a univariate polynomial `P(x)` over `Q` into `(content) * prod_i f_i(x)^{m_i}`.
pub(crate) fn factor_poly_q(poly: &PolyQ, var: &str) -> Expr {
    let Some((mut content, mut ints)) = poly.primitive_int() else {
        return poly.to_expr(var);
    };
    if ints.len() <= 1 {
        return poly.to_expr(var);
    }

    // Factor out powers of `x`.
    let mut x_pow = 0usize;
    while x_pow < ints.len() && ints[x_pow] == 0 {
        x_pow += 1;
    }
    if x_pow > 0 {
        ints.drain(0..x_pow);
    }

    let mut rem = PolyQ::from_coeffs(ints.iter().map(|&c| Rat::from_int(c)).collect());
    // Collect `(primitive_factor, multiplicity)`.
    let mut factors: Vec<(PolyQ, u32)> = Vec::new();

    // 1. Extract all rational roots `p/q` via the Rational Root Theorem.
    loop {
        if rem.degree() <= 1 {
            break;
        }
        let Some(root) = find_rational_root(&rem) else {
            break;
        };
        // Primitive linear factor `(q*x - p)`
        let lin = PolyQ::from_coeffs(vec![Rat::from_int(-root.num), Rat::from_int(root.den)]);
        let mut mult = 0u32;
        while let Some((quo, r)) = rem.div_rem(&lin)
            && r.is_zero()
        {
            rem = quo;
            mult += 1;
        }
        if mult > 0 {
            push_factor(&mut factors, lin, mult);
            // Re-normalize remaining polynomial to primitive integer form.
            if let Some((sc, new_ints)) = rem.primitive_int() {
                content = content.mul(sc).unwrap_or(content);
                rem = PolyQ::from_coeffs(new_ints.into_iter().map(Rat::from_int).collect());
            }
        } else {
            break;
        }
    }

    // 2. Square-free splitting + special quartic/biquadratic/sum-diff patterns on `rem`.
    let mut worklist = vec![(rem, 1u32)];
    while let Some((cur, mult)) = worklist.pop() {
        if cur.degree() == 0 {
            if let Some(&c) = cur.coeffs.first()
                && let Some(p) = c.pow_i32(mult as i32)
            {
                content = content.mul(p).unwrap_or(content);
            }
            continue;
        }
        if cur.degree() == 1 {
            if let Some((sc, ints_c)) = cur.primitive_int() {
                if let Some(p) = sc.pow_i32(mult as i32) {
                    content = content.mul(p).unwrap_or(content);
                }
                let prim = PolyQ::from_coeffs(ints_c.into_iter().map(Rat::from_int).collect());
                push_factor(&mut factors, prim, mult);
            } else {
                push_factor(&mut factors, cur, mult);
            }
            continue;
        }
        // Check repeated factors via `gcd(cur, cur')`.
        let g = cur.gcd(&cur.deriv());
        if g.degree() >= 1
            && g.degree() < cur.degree()
            && let Some((sqf, _)) = cur.div_rem(&g)
        {
            worklist.push((sqf, mult));
            worklist.push((g, mult));
            continue;
        }
        // Try biquadratic `a*x^4 + b*x^2 + c`: substitute `u = x^2`.
        if cur.degree() == 4
            && cur.coeff(1).is_zero()
            && cur.coeff(3).is_zero()
            && let Some((f1, f2)) = factor_biquadratic(&cur)
        {
            worklist.push((f1, mult));
            worklist.push((f2, mult));
            continue;
        }
        // Try Sophie Germain / difference of squares `x^4 + 4*a^4 = (x^2 - 2ax + 2a^2)(x^2 + 2ax + 2a^2)`.
        if cur.degree() == 4
            && cur.coeff(1).is_zero()
            && cur.coeff(2).is_zero()
            && cur.coeff(3).is_zero()
            && cur.coeff(4).is_one()
            && cur.coeff(0).is_int()
            && cur.coeff(0).num > 0
            && (cur.coeff(0).num % 4 == 0)
        {
            let q = (cur.coeff(0).num / 4) as u128;
            let s1 = isqrt_u128(q);
            let s2 = isqrt_u128(s1);
            if s2 * s2 * s2 * s2 == q {
                let a = s2 as i128;
                let f1 = PolyQ::from_coeffs(vec![
                    Rat::from_int(2 * a * a),
                    Rat::from_int(-2 * a),
                    Rat::ONE,
                ]);
                let f2 = PolyQ::from_coeffs(vec![
                    Rat::from_int(2 * a * a),
                    Rat::from_int(2 * a),
                    Rat::ONE,
                ]);
                worklist.push((f1, mult));
                worklist.push((f2, mult));
                continue;
            }
        }
        // Try general quartic factorization into two integer quadratics `(p2*x^2+p1*x+p0)(q2*x^2+q1*x+q0)`.
        if cur.degree() == 4
            && let Some((f1, f2)) = factor_quartic_over_z(&cur)
        {
            worklist.push((f1, mult));
            worklist.push((f2, mult));
            continue;
        }
        // Irreducible over Q (or degree >= 2 with no rational roots).
        if let Some((sc, ints_c)) = cur.primitive_int() {
            if let Some(p) = sc.pow_i32(mult as i32) {
                content = content.mul(p).unwrap_or(content);
            }
            let prim = PolyQ::from_coeffs(ints_c.into_iter().map(Rat::from_int).collect());
            push_factor(&mut factors, prim, mult);
        } else {
            push_factor(&mut factors, cur, mult);
        }
    }

    // Build factored AST without re-expanding.
    let mut out = Vec::new();
    if !content.is_one() {
        out.push(Expr::Rat(content));
    }
    if x_pow == 1 {
        out.push(Expr::sym(var));
    } else if x_pow > 1 {
        out.push(Expr::Pow(
            Box::new(Expr::sym(var)),
            Box::new(Expr::int(x_pow as i128)),
        ));
    }
    factors.sort_by(|(a, _), (b, _)| {
        a.degree()
            .cmp(&b.degree())
            .then_with(|| a.coeffs.cmp(&b.coeffs))
    });
    for (f, mult) in factors {
        let fe = f.to_expr(var);
        if mult == 1 {
            out.push(fe);
        } else {
            out.push(Expr::Pow(Box::new(fe), Box::new(Expr::int(mult as i128))));
        }
    }
    if out.is_empty() {
        Expr::one()
    } else if out.len() == 1 {
        out.pop().unwrap_or(Expr::one())
    } else {
        Expr::Mul(out)
    }
}

fn push_factor(list: &mut Vec<(PolyQ, u32)>, f: PolyQ, mult: u32) {
    for (existing, m) in list.iter_mut() {
        if *existing == f {
            *m += mult;
            return;
        }
    }
    list.push((f, mult));
}

fn factor_biquadratic(p: &PolyQ) -> Option<(PolyQ, PolyQ)> {
    let a = p.coeff(4);
    let b = p.coeff(2);
    let c = p.coeff(0);
    // Discriminant of a*u^2 + b*u + c
    let disc = b.mul(b)?.sub(Rat::from_int(4).mul(a)?.mul(c)?)?;
    if disc.is_neg() {
        return None;
    }
    let sn = isqrt_u128(disc.num as u128);
    let sd = isqrt_u128(disc.den as u128);
    if sn * sn != disc.num as u128 || sd * sd != disc.den as u128 {
        return None;
    }
    let s = Rat::new(sn as i128, sd as i128)?;
    let two_a = Rat::from_int(2).mul(a)?;
    let u1 = b.neg()?.add(s)?.div(two_a)?;
    let u2 = b.neg()?.sub(s)?.div(two_a)?;
    let f1 = PolyQ::from_coeffs(vec![u1.neg()?, Rat::ZERO, Rat::ONE]);
    let f2 = PolyQ::from_coeffs(vec![u2.neg()?, Rat::ZERO, Rat::ONE]);
    let scaled_f1 = f1.scale(a)?;
    Some((scaled_f1, f2))
}

/// Find one rational root of a non-constant polynomial `p` via the Rational Root Theorem.
pub(crate) fn find_rational_root(p: &PolyQ) -> Option<Rat> {
    let (_, ints) = p.primitive_int()?;
    if ints.len() <= 1 {
        return None;
    }
    let a0 = ints[0].unsigned_abs();
    if a0 == 0 {
        return Some(Rat::ZERO);
    }
    let an = ints.last()?.unsigned_abs();
    let p_divs = small_divisors_u128(a0, 512)?;
    let q_divs = small_divisors_u128(an, 256)?;
    for &pd in &p_divs {
        for &qd in &q_divs {
            if super::gcd_u128(pd, qd) != 1 {
                continue;
            }
            let Ok(pi) = i128::try_from(pd) else { continue };
            let Ok(qi) = i128::try_from(qd) else { continue };
            for sign in [1i128, -1i128] {
                if let Some(cand) = Rat::new(sign * pi, qi)
                    && let Some(val) = p.eval_rat(cand)
                    && val.is_zero()
                {
                    return Some(cand);
                }
            }
        }
    }
    None
}

fn small_divisors_u128(n: u128, max_count: usize) -> Option<Vec<u128>> {
    if n == 0 || n > 10_000_000_000 {
        return None;
    }
    let mut small = Vec::new();
    let mut large = Vec::new();
    let mut d = 1u128;
    while d * d <= n && d <= 100_000 {
        if n.is_multiple_of(d) {
            small.push(d);
            if d != n / d {
                large.push(n / d);
            }
            if small.len() + large.len() > max_count {
                return None;
            }
        }
        d += 1;
    }
    large.reverse();
    small.extend(large);
    Some(small)
}

fn factor_common_monomial(terms: Vec<Expr>) -> Expr {
    if terms.len() < 2 {
        return simplify(Expr::Add(terms));
    }
    // Extract factor map `(base -> min_pos_int_exp)` common to every term, plus integer GCD.
    let mut common_int: i128 = 0;
    let mut common_map: Option<BTreeMap<Expr, i128>> = None;

    for t in &terms {
        let mut t_int: Option<i128> = Some(1);
        let mut t_map: BTreeMap<Expr, i128> = BTreeMap::new();
        let factors: Vec<Expr> = match t {
            Expr::Mul(fs) => fs.clone(),
            other => vec![other.clone()],
        };
        for f in factors {
            match f {
                Expr::Rat(r) if r.is_int() => {
                    t_int = t_int.and_then(|a| a.checked_mul(r.num));
                }
                Expr::Rat(_) | Expr::Float(_) => {
                    t_int = None;
                }
                Expr::Pow(b, e) if e.as_int().is_some_and(|k| k > 0) => {
                    let k = e.as_int().unwrap_or(1);
                    *t_map.entry(*b).or_insert(0) += k;
                }
                other => {
                    *t_map.entry(other).or_insert(0) += 1;
                }
            }
        }
        common_int = match t_int {
            Some(v) => gcd_i128(common_int, v),
            None => 1,
        };
        common_map = Some(match common_map {
            None => t_map,
            Some(prev) => {
                let mut next = BTreeMap::new();
                for (k, v) in prev {
                    if let Some(&v2) = t_map.get(&k) {
                        let m = v.min(v2);
                        if m > 0 {
                            next.insert(k, m);
                        }
                    }
                }
                next
            }
        });
    }

    let common_map = common_map.unwrap_or_default();
    if common_int <= 1 && common_map.is_empty() {
        return simplify(Expr::Add(terms));
    }

    let mut common_factors = Vec::new();
    if common_int > 1 {
        common_factors.push(Expr::int(common_int));
    }
    for (b, e) in &common_map {
        if *e == 1 {
            common_factors.push(b.clone());
        } else {
            common_factors.push(Expr::Pow(Box::new(b.clone()), Box::new(Expr::int(*e))));
        }
    }
    let common_expr = if common_factors.len() == 1 {
        common_factors[0].clone()
    } else {
        Expr::Mul(common_factors)
    };
    let reduced_terms: Vec<Expr> = terms
        .into_iter()
        .map(|t| simplify(Expr::div(t, common_expr.clone())))
        .collect();
    let inner = simplify(Expr::Add(reduced_terms));
    Expr::Mul(vec![common_expr, inner])
}

// ---------------------------------------------------------------------------
// `collect`, `together`, `apart`, `polyroots`
// ---------------------------------------------------------------------------

/// Collect terms of `expr` by powers of `var`.
pub(crate) fn collect_expr(expr: Expr, var: &str) -> Expr {
    let expanded = expand(expr);
    let terms = match expanded {
        Expr::Add(ts) => ts,
        other => vec![other],
    };
    let mut by_pow: BTreeMap<i128, Vec<Expr>> = BTreeMap::new();
    let mut other_terms = Vec::new();

    for t in terms {
        if let Some((deg, coeff)) = extract_var_power(&t, var) {
            by_pow.entry(deg).or_default().push(coeff);
        } else {
            other_terms.push(t);
        }
    }

    let mut out = other_terms;
    for (deg, coeffs) in by_pow {
        let c = simplify(if coeffs.len() == 1 {
            coeffs[0].clone()
        } else {
            Expr::Add(coeffs)
        });
        if c.is_zero() {
            continue;
        }
        if deg == 0 {
            out.push(c);
        } else {
            let vpow = if deg == 1 {
                Expr::sym(var)
            } else {
                Expr::Pow(Box::new(Expr::sym(var)), Box::new(Expr::int(deg)))
            };
            if c.is_one() {
                out.push(vpow);
            } else {
                out.push(Expr::Mul(vec![c, vpow]));
            }
        }
    }
    if out.is_empty() {
        Expr::zero()
    } else if out.len() == 1 {
        out.pop().unwrap_or(Expr::zero())
    } else {
        Expr::Add(out)
    }
}

fn extract_var_power(term: &Expr, var: &str) -> Option<(i128, Expr)> {
    if !term.contains_var(var) {
        return Some((0, term.clone()));
    }
    match term {
        Expr::Sym(s) if s == var => Some((1, Expr::one())),
        Expr::Pow(b, e) if matches!(**b, Expr::Sym(ref s) if s == var) => {
            Some((e.as_int()?, Expr::one()))
        }
        Expr::Mul(fs) => {
            let mut deg = 0i128;
            let mut rest = Vec::new();
            for f in fs {
                if matches!(f, Expr::Sym(s) if s == var) {
                    deg += 1;
                } else if let Expr::Pow(b, e) = f
                    && matches!(**b, Expr::Sym(ref s) if s == var)
                {
                    deg += e.as_int()?;
                } else if f.contains_var(var) {
                    return None;
                } else {
                    rest.push(f.clone());
                }
            }
            let coeff = if rest.is_empty() {
                Expr::one()
            } else if rest.len() == 1 {
                rest.pop().unwrap_or(Expr::one())
            } else {
                Expr::Mul(rest)
            };
            Some((deg, coeff))
        }
        _ => None,
    }
}

/// Split an expression into `(numerator, denominator)`.
pub(crate) fn split_fraction(expr: &Expr) -> (Expr, Expr) {
    match expr {
        Expr::Rat(r) => (Expr::int(r.num), Expr::int(r.den)),
        Expr::Pow(b, e) if matches!(e.as_ref(), Expr::Rat(r) if r.num < 0) => {
            let Expr::Rat(r) = **e else {
                return (expr.clone(), Expr::one());
            };
            let pos = r.neg().unwrap_or(Rat::ONE);
            let den = if pos.is_one() {
                (**b).clone()
            } else {
                Expr::Pow(b.clone(), Box::new(Expr::Rat(pos)))
            };
            (Expr::one(), den)
        }
        Expr::Mul(fs) => {
            let mut num = Vec::new();
            let mut den = Vec::new();
            for f in fs {
                let (fn_, fd_) = split_fraction(f);
                if !fn_.is_one() {
                    num.push(fn_);
                }
                if !fd_.is_one() {
                    den.push(fd_);
                }
            }
            let n = if num.is_empty() {
                Expr::one()
            } else {
                simplify(Expr::Mul(num))
            };
            let d = if den.is_empty() {
                Expr::one()
            } else {
                simplify(Expr::Mul(den))
            };
            (n, d)
        }
        other => (other.clone(), Expr::one()),
    }
}

/// Combine sums of fractions over a single common denominator (`together(1/x + 1/(x+1))`).
pub(crate) fn together_expr(expr: Expr) -> Expr {
    let s = simplify(expr);
    let Expr::Add(terms) = s else {
        return s;
    };
    let mut num = Expr::zero();
    let mut den = Expr::one();
    for t in terms {
        let (tn, td) = split_fraction(&t);
        if td == den {
            num = simplify(Expr::add(num, tn));
        } else {
            num = simplify(Expr::add(
                expand(Expr::mul(num, td.clone())),
                expand(Expr::mul(tn, den.clone())),
            ));
            den = expand(Expr::mul(den, td));
        }
    }
    simplify(Expr::div(num, den))
}

/// Partial fraction decomposition of a rational function `P(x)/Q(x)` in `var`.
pub(crate) fn apart_expr(expr: &Expr, var: &str) -> Option<Expr> {
    let combined = together_expr(expr.clone());
    let (num_e, den_e) = split_fraction(&combined);
    let pn = PolyQ::from_expr(&expand(num_e), var)?;
    let pd = PolyQ::from_expr(&expand(den_e), var)?;
    if pd.is_zero() {
        return None;
    }
    if pd.degree() == 0 {
        return Some(simplify(Expr::div(pn.to_expr(var), pd.to_expr(var))));
    }

    let (quo, mut rem) = pn.div_rem(&pd)?;
    let mut result_terms = Vec::new();
    if !quo.is_zero() {
        result_terms.push(quo.to_expr(var));
    }
    if rem.is_zero() {
        return Some(if result_terms.is_empty() {
            Expr::zero()
        } else {
            simplify(Expr::Add(result_terms))
        });
    }

    // Make denominator monic, scaling `rem` accordingly.
    let d_lc = pd.lc();
    let pd_monic = pd.monic()?;
    rem = rem.scale(Rat::ONE.div(d_lc)?)?;

    // Factor denominator into irreducible `(factor_poly, multiplicity)` pairs.
    let factors = factor_poly_list(&pd_monic);
    if factors.len() <= 1 && factors.first().map(|(_, m)| *m).unwrap_or(1) == 1 {
        // Denominator is a single irreducible factor — already decomposed.
        result_terms.push(simplify(Expr::div(rem.to_expr(var), pd_monic.to_expr(var))));
        return Some(simplify(Expr::Add(result_terms)));
    }

    // Build linear system for undetermined numerator coefficients:
    // Each `(F_i, m_i)` contributes terms `(c_0 + c_1*x + ... + c_{deg-1}*x^{deg-1}) / F_i^k`
    // for `k = 1..=m_i`.
    let deg_d = pd_monic.degree();
    let mut basis_polys: Vec<PolyQ> = Vec::with_capacity(deg_d);
    let mut term_meta: Vec<(PolyQ, u32, usize)> = Vec::with_capacity(deg_d);

    for (f, mult) in &factors {
        let fd = f.degree();
        for k in 1..=*mult {
            let f_pow = f.pow(k)?;
            let (cofactor, r_chk) = pd_monic.div_rem(&f_pow)?;
            if !r_chk.is_zero() {
                return None;
            }
            for p_idx in 0..fd {
                let mut mono = vec![Rat::ZERO; p_idx + 1];
                mono[p_idx] = Rat::ONE;
                let basis = cofactor.mul(&PolyQ::from_coeffs(mono))?;
                basis_polys.push(basis);
                term_meta.push((f.clone(), k, p_idx));
            }
        }
    }

    if basis_polys.len() != deg_d {
        return None;
    }

    // Assemble `deg_d x deg_d` matrix over `Expr` (exact rationals) and solve `A * c = rem`.
    let mut mat = vec![vec![Expr::zero(); deg_d]; deg_d];
    for (col, bp) in basis_polys.iter().enumerate() {
        for (row, r_slot) in mat.iter_mut().enumerate() {
            r_slot[col] = Expr::Rat(bp.coeff(row));
        }
    }
    let rhs: Vec<Expr> = (0..deg_d).map(|row| Expr::Rat(rem.coeff(row))).collect();
    let coeffs = linalg::solve_matrix_vec(&mat, &rhs)?;

    // Group solved coefficients per `(factor, k)`.
    let mut idx = 0usize;
    for (f, mult) in &factors {
        let fd = f.degree();
        for k in 1..=*mult {
            let mut num_terms = Vec::new();
            for p_idx in 0..fd {
                let c = &coeffs[idx];
                idx += 1;
                if c.is_zero() {
                    continue;
                }
                let term = if p_idx == 0 {
                    c.clone()
                } else if p_idx == 1 {
                    Expr::mul(c.clone(), Expr::sym(var))
                } else {
                    Expr::mul(
                        c.clone(),
                        Expr::Pow(Box::new(Expr::sym(var)), Box::new(Expr::int(p_idx as i128))),
                    )
                };
                num_terms.push(term);
            }
            if !num_terms.is_empty() {
                let num = simplify(Expr::Add(num_terms));
                let den_base = f.to_expr(var);
                let den = if k == 1 {
                    den_base
                } else {
                    Expr::Pow(Box::new(den_base), Box::new(Expr::int(k as i128)))
                };
                result_terms.push(simplify(Expr::div(num, den)));
            }
        }
    }

    if result_terms.is_empty() {
        Some(Expr::zero())
    } else {
        Some(simplify(Expr::Add(result_terms)))
    }
}

/// Factor a univariate polynomial over `Q` into a list of `(monic_factor, multiplicity)`.
pub(crate) fn factor_poly_list(poly: &PolyQ) -> Vec<(PolyQ, u32)> {
    let mut rem = poly.monic().unwrap_or_else(|| poly.clone());
    let mut factors: Vec<(PolyQ, u32)> = Vec::new();

    // Extract rational roots.
    while rem.degree() >= 1 {
        let Some(root) = find_rational_root(&rem) else {
            break;
        };
        let lin = PolyQ::from_coeffs(vec![root.neg().unwrap_or(Rat::ZERO), Rat::ONE]);
        let mut mult = 0u32;
        while let Some((q, r)) = rem.div_rem(&lin)
            && r.is_zero()
        {
            rem = q;
            mult += 1;
        }
        if mult > 0 {
            push_factor(&mut factors, lin, mult);
        } else {
            break;
        }
    }

    let mut worklist = vec![(rem, 1u32)];
    while let Some((cur, mult)) = worklist.pop() {
        if cur.degree() == 0 {
            continue;
        }
        let g = cur.gcd(&cur.deriv());
        if g.degree() >= 1
            && g.degree() < cur.degree()
            && let Some((sqf, _)) = cur.div_rem(&g)
        {
            worklist.push((sqf.monic().unwrap_or(sqf), mult));
            worklist.push((g.monic().unwrap_or(g), mult));
            continue;
        }
        if cur.degree() == 4
            && cur.coeff(1).is_zero()
            && cur.coeff(3).is_zero()
            && let Some((f1, f2)) = factor_biquadratic(&cur)
        {
            worklist.push((f1.monic().unwrap_or(f1), mult));
            worklist.push((f2.monic().unwrap_or(f2), mult));
            continue;
        }
        if cur.degree() == 4
            && let Some((f1, f2)) = factor_quartic_over_z(&cur)
        {
            worklist.push((f1.monic().unwrap_or(f1), mult));
            worklist.push((f2.monic().unwrap_or(f2), mult));
            continue;
        }
        push_factor(&mut factors, cur.monic().unwrap_or(cur), mult);
    }
    factors
}

/// Find all exact and/or numeric (real + complex) roots of a univariate polynomial `P(x)`.
pub(crate) fn poly_roots_expr(expr: &Expr, var: &str) -> Option<Vec<Expr>> {
    let p = PolyQ::from_expr(&expand(expr.clone()), var)?;
    if p.degree() == 0 {
        return Some(Vec::new());
    }
    poly_roots_q(&p)
}

pub(crate) fn poly_roots_q(p: &PolyQ) -> Option<Vec<Expr>> {
    let mut rem = p.monic()?;
    let mut roots = Vec::new();

    // 1. Extract all exact rational roots first (including multiplicity).
    while rem.degree() >= 1 {
        let Some(r) = find_rational_root(&rem) else {
            break;
        };
        let lin = PolyQ::from_coeffs(vec![r.neg()?, Rat::ONE]);
        while let Some((q, rmd)) = rem.div_rem(&lin)
            && rmd.is_zero()
        {
            rem = q;
            roots.push(Expr::Rat(r));
        }
    }

    // 2. Exact quadratic formula if degree 2 remains.
    if rem.degree() == 1 {
        let r = rem.coeff(0).neg()?.div(rem.coeff(1))?;
        roots.push(Expr::Rat(r));
        return Some(roots);
    }
    if rem.degree() == 2 {
        let a = rem.coeff(2);
        let b = rem.coeff(1);
        let c = rem.coeff(0);
        let disc = b.mul(b)?.sub(Rat::from_int(4).mul(a)?.mul(c)?)?;
        let sqrt_d = simplify(Expr::Pow(
            Box::new(Expr::Rat(disc)),
            Box::new(Expr::Rat(Rat { num: 1, den: 2 })),
        ));
        let two_a = Expr::Rat(Rat::from_int(2).mul(a)?);
        let neg_b = Expr::Rat(b.neg()?);
        let r1 = simplify(Expr::div(
            Expr::sub(neg_b.clone(), sqrt_d.clone()),
            two_a.clone(),
        ));
        let r2 = simplify(Expr::div(Expr::add(neg_b, sqrt_d), two_a));
        roots.push(r1);
        roots.push(r2);
        return Some(roots);
    }

    // 3. Degree >= 3 irreducible: Durand-Kerner complex root finder.
    if rem.degree() >= 3 {
        let numeric = durand_kerner(&rem);
        for z in numeric {
            if z.is_real() {
                roots.push(Expr::Float(z.re));
            } else {
                roots.push(simplify(Expr::add(
                    Expr::Float(z.re),
                    Expr::mul(Expr::Float(z.im), Expr::imag_i()),
                )));
            }
        }
    }
    Some(roots)
}

/// Durand-Kerner simultaneous complex polynomial root finder for monic polynomials.
fn durand_kerner(p: &PolyQ) -> Vec<C64> {
    let n = p.degree();
    if n == 0 {
        return Vec::new();
    }
    // Cauchy root bound: R = 1 + max(|a_i| / |a_n|)
    let lc = math::abs(p.lc().as_f64()).max(1e-15);
    let mut radius = 1.0f64;
    for &c in &p.coeffs[..n] {
        radius = radius.max(1.0 + math::abs(c.as_f64()) / lc);
    }
    let seed = C64::new(0.4, 0.9);
    let mut roots: Vec<C64> = (0..n)
        .map(|k| {
            let angle = (k as f64) * math::TAU / (n as f64) + 0.17;
            let base = C64::new(radius * math::cos(angle), radius * math::sin(angle));
            if k == 0 {
                base
            } else {
                base.add(seed.mul(C64::real(0.01 * (k as f64))))
            }
        })
        .collect();

    for _ in 0..200 {
        let mut max_step = 0.0f64;
        for i in 0..n {
            let zi = roots[i];
            let pval = p.eval_c64(zi);
            let mut denom = C64::ONE;
            for (j, &zj) in roots.iter().enumerate() {
                if i != j {
                    denom = denom.mul(zi.sub(zj));
                }
            }
            if let Some(delta) = pval.div(denom) {
                roots[i] = zi.sub(delta);
                max_step = max_step.max(delta.abs());
            }
        }
        if max_step < 1e-13 {
            break;
        }
    }
    // Clean near-zero imaginary parts and sort deterministically.
    for z in &mut roots {
        if math::abs(z.im) < 1e-9 {
            z.im = 0.0;
        }
        if math::abs(z.re) < 1e-12 {
            z.re = 0.0;
        }
    }
    roots.sort_by(|a, b| a.re.total_cmp(&b.re).then_with(|| a.im.total_cmp(&b.im)));
    roots
}

// ---------------------------------------------------------------------------
// Number Theory
// ---------------------------------------------------------------------------

/// Trial-division + Miller-Rabin prime factorization of an integer `n` (`|n| <= 10^15`).
pub(crate) fn prime_factorize(n: u128) -> Option<Vec<(u128, u32)>> {
    if !(2..=1_000_000_000_000_000).contains(&n) {
        return None;
    }
    let mut rem = n;
    let mut factors = Vec::new();
    let mut count = 0u32;
    while rem.is_multiple_of(2) {
        rem /= 2;
        count += 1;
    }
    if count > 0 {
        factors.push((2, count));
    }
    let mut d = 3u128;
    while d * d <= rem && d <= 32_000_000 {
        if rem.is_multiple_of(d) {
            let mut c = 0u32;
            while rem.is_multiple_of(d) {
                rem /= d;
                c += 1;
            }
            factors.push((d, c));
        }
        d += 2;
    }
    if rem > 1 {
        factors.push((rem, 1));
    }
    Some(factors)
}

pub(crate) fn prime_factor_expr(n: i128) -> Option<Expr> {
    if n == 0 || n == 1 || n == -1 {
        return Some(Expr::int(n));
    }
    let neg = n < 0;
    let facs = prime_factorize(n.unsigned_abs())?;
    let mut out = Vec::with_capacity(facs.len() + 1);
    if neg {
        out.push(Expr::int(-1));
    }
    for (p, e) in facs {
        let pi = i128::try_from(p).ok()?;
        if e == 1 {
            out.push(Expr::int(pi));
        } else {
            out.push(Expr::Pow(
                Box::new(Expr::int(pi)),
                Box::new(Expr::int(e as i128)),
            ));
        }
    }
    if out.len() == 1 {
        out.pop()
    } else {
        Some(Expr::Mul(out))
    }
}

pub(crate) fn divisors_expr(n: i128) -> Option<Expr> {
    let an = n.unsigned_abs();
    if an == 0 || an > 10_000_000_000 {
        return None;
    }
    let divs = small_divisors_u128(an, 2048)?;
    let mut out = Vec::with_capacity(divs.len());
    for d in divs {
        out.push(Expr::int(i128::try_from(d).ok()?));
    }
    Some(Expr::Vec(out))
}

pub(crate) fn euler_totient(n: i128) -> Option<i128> {
    if n <= 0 {
        return None;
    }
    if n == 1 {
        return Some(1);
    }
    let facs = prime_factorize(n as u128)?;
    let mut res = n as u128;
    for (p, _) in facs {
        res = (res / p) * (p - 1);
    }
    i128::try_from(res).ok()
}

/// Extended Euclidean algorithm: returns `(g, x, y)` with `g >= 0` and `a*x + b*y = g`.
pub(crate) fn egcd(a: i128, b: i128) -> (i128, i128, i128) {
    let mut old_r = a;
    let mut r = b;
    let mut old_s = 1i128;
    let mut s = 0i128;
    let mut old_t = 0i128;
    let mut t = 1i128;
    while r != 0 {
        let q = old_r / r;
        let nr = old_r - q * r;
        old_r = r;
        r = nr;
        let ns = old_s - q * s;
        old_s = s;
        s = ns;
        let nt = old_t - q * t;
        old_t = t;
        t = nt;
    }
    if old_r < 0 {
        (-old_r, -old_s, -old_t)
    } else {
        (old_r, old_s, old_t)
    }
}

pub(crate) fn mod_inv(a: i128, m: i128) -> Option<i128> {
    if m <= 1 {
        return None;
    }
    let (g, x, _) = egcd(a.rem_euclid(m), m);
    if g != 1 {
        return None;
    }
    Some(x.rem_euclid(m))
}

pub(crate) fn chinese_remainder(rems: &[Expr], mods: &[Expr]) -> Option<Expr> {
    if rems.is_empty() || rems.len() != mods.len() {
        return None;
    }
    let mut r_acc = rems[0].as_int()?;
    let mut m_acc = mods[0].as_int()?;
    if m_acc <= 0 {
        return None;
    }
    r_acc = r_acc.rem_euclid(m_acc);
    for (re, me) in rems.iter().zip(mods.iter()).skip(1) {
        let r2 = re.as_int()?;
        let m2 = me.as_int()?;
        if m2 <= 0 {
            return None;
        }
        let (g, s, _) = egcd(m_acc, m2);
        let diff = r2.checked_sub(r_acc)?;
        if diff % g != 0 {
            return None;
        }
        let lcm = (m_acc / g).checked_mul(m2)?;
        let step = ((diff / g).checked_mul(s)?).rem_euclid(m2 / g);
        r_acc = (r_acc.checked_add(m_acc.checked_mul(step)?)?).rem_euclid(lcm);
        m_acc = lcm;
    }
    Some(Expr::Vec(vec![Expr::int(r_acc), Expr::int(m_acc)]))
}

pub(crate) fn catalan(n: i128) -> Option<i128> {
    if !(0..=30).contains(&n) {
        return None;
    }
    let mut c = 1i128;
    for k in 0..n {
        c = c.checked_mul(2 * (2 * k + 1))? / (k + 2);
    }
    Some(c)
}

/// Factor a primitive quartic `a4*x^4 + a3*x^3 + a2*x^2 + a1*x + a0` into two integer
/// quadratics `(p2*x^2 + p1*x + p0) * (q2*x^2 + q1*x + q0)` when reducible over `Q`.
///
/// Solves `p2*q2 = a4`, `p0*q0 = a0`, and the linear/quadratic system for `(p1, q1)`:
/// `p2*q1 + q2*p1 = a3` and `p0*q1 + q0*p1 = a1`, verifying `p2*q0 + q2*p0 + p1*q1 = a2`.
fn factor_quartic_over_z(p: &PolyQ) -> Option<(PolyQ, PolyQ)> {
    let (_, ints) = p.primitive_int()?;
    if ints.len() != 5 {
        return None;
    }
    let (a0, a1, a2, a3, a4) = (ints[0], ints[1], ints[2], ints[3], ints[4]);
    if a0 == 0 || a4 == 0 {
        return None;
    }
    let d4 = small_divisors_u128(a4.unsigned_abs(), 64)?;
    let d0 = small_divisors_u128(a0.unsigned_abs(), 64)?;
    for &p2u in &d4 {
        let Ok(p2) = i128::try_from(p2u) else {
            continue;
        };
        let q2 = a4 / p2;
        if p2 > q2 {
            continue;
        }
        for &p0u in &d0 {
            let Ok(p0_abs) = i128::try_from(p0u) else {
                continue;
            };
            for sign in [1i128, -1i128] {
                let p0 = sign * p0_abs;
                let q0 = a0 / p0;
                // Determinant of `[[q2, p2], [q0, p0]]` for `[p1, q1]`:
                let det = q2.checked_mul(p0)?.checked_sub(p2.checked_mul(q0)?)?;
                if det != 0 {
                    let num_p1 = a3.checked_mul(p0)?.checked_sub(p2.checked_mul(a1)?)?;
                    let num_q1 = q2.checked_mul(a1)?.checked_sub(a3.checked_mul(q0)?)?;
                    if num_p1 % det == 0 && num_q1 % det == 0 {
                        let p1 = num_p1 / det;
                        let q1 = num_q1 / det;
                        let chk_a2 = p2
                            .checked_mul(q0)?
                            .checked_add(q2.checked_mul(p0)?)?
                            .checked_add(p1.checked_mul(q1)?)?;
                        if chk_a2 == a2 {
                            return Some((
                                PolyQ::from_coeffs(vec![
                                    Rat::from_int(p0),
                                    Rat::from_int(p1),
                                    Rat::from_int(p2),
                                ]),
                                PolyQ::from_coeffs(vec![
                                    Rat::from_int(q0),
                                    Rat::from_int(q1),
                                    Rat::from_int(q2),
                                ]),
                            ));
                        }
                    }
                } else if p2 == q2 && p0 == q0 {
                    // Symmetric case: `p1 + q1 = a3 / p2` and `p1*q1 = a2 - 2*p2*p0`
                    if a3 % p2 != 0 {
                        continue;
                    }
                    let sum = a3 / p2;
                    let prod = a2.checked_sub(2i128.checked_mul(p2)?.checked_mul(p0)?)?;
                    let disc = sum
                        .checked_mul(sum)?
                        .checked_sub(4i128.checked_mul(prod)?)?;
                    if disc >= 0 {
                        let s = isqrt_u128(disc as u128) as i128;
                        if s * s == disc && (sum + s) % 2 == 0 {
                            let p1 = (sum + s) / 2;
                            let q1 = sum - p1;
                            if p0.checked_mul(q1)?.checked_add(q0.checked_mul(p1)?)? == a1 {
                                return Some((
                                    PolyQ::from_coeffs(vec![
                                        Rat::from_int(p0),
                                        Rat::from_int(p1),
                                        Rat::from_int(p2),
                                    ]),
                                    PolyQ::from_coeffs(vec![
                                        Rat::from_int(q0),
                                        Rat::from_int(q1),
                                        Rat::from_int(q2),
                                    ]),
                                ));
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

/// Extended polynomial Euclidean algorithm over `Q`: returns `(g, u, v)` with monic `g = u*a + v*b`.
pub(crate) fn poly_egcd(a: &PolyQ, b: &PolyQ) -> Option<(PolyQ, PolyQ, PolyQ)> {
    let mut old_r = a.clone();
    let mut r = b.clone();
    let mut old_s = PolyQ::constant(Rat::ONE);
    let mut s = PolyQ::zero();
    let mut old_t = PolyQ::zero();
    let mut t = PolyQ::constant(Rat::ONE);

    for _ in 0..128 {
        if r.is_zero() {
            if old_r.is_zero() {
                return Some((PolyQ::zero(), PolyQ::zero(), PolyQ::zero()));
            }
            let inv_lc = Rat::ONE.div(old_r.lc())?;
            return Some((
                old_r.scale(inv_lc)?,
                old_s.scale(inv_lc)?,
                old_t.scale(inv_lc)?,
            ));
        }
        let (q, rem) = old_r.div_rem(&r)?;
        let ns = sub_poly(&old_s, &q.mul(&s)?)?;
        let nt = sub_poly(&old_t, &q.mul(&t)?)?;
        old_r = r;
        r = rem;
        old_s = s;
        s = ns;
        old_t = t;
        t = nt;
    }
    None
}

fn sub_poly(a: &PolyQ, b: &PolyQ) -> Option<PolyQ> {
    let len = a.coeffs.len().max(b.coeffs.len());
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        out.push(a.coeff(i).sub(b.coeff(i))?);
    }
    Some(PolyQ::from_coeffs(out))
}

/// Extract symbolic polynomial coefficients `c_0, c_1, ..., c_d` in `var` (degree <= 8).
pub(crate) fn extract_sym_poly_coeffs(expr: &Expr, var: &str) -> Option<Vec<Expr>> {
    let expanded = expand(expr.clone());
    let terms = match expanded {
        Expr::Add(ts) => ts,
        other => vec![other],
    };
    let mut map: BTreeMap<usize, Vec<Expr>> = BTreeMap::new();
    let mut max_deg = 0usize;
    for t in terms {
        let (deg_i, coeff) = extract_var_power(&t, var)?;
        if !(0..=8).contains(&deg_i) {
            return None;
        }
        let d = deg_i as usize;
        max_deg = max_deg.max(d);
        map.entry(d).or_default().push(coeff);
    }
    let mut out = vec![Expr::zero(); max_deg + 1];
    for (d, cs) in map {
        out[d] = simplify(Expr::Add(cs));
    }
    while matches!(out.last(), Some(c) if c.is_zero()) {
        out.pop();
    }
    Some(out)
}

/// Exact symbolic or rational Sylvester resultant `Res_var(p, q)`.
pub(crate) fn resultant_expr(p: &Expr, q: &Expr, var: &str) -> Option<Expr> {
    let pc = extract_sym_poly_coeffs(p, var)?;
    let qc = extract_sym_poly_coeffs(q, var)?;
    if pc.is_empty() || qc.is_empty() {
        return Some(Expr::zero());
    }
    let m = pc.len() - 1;
    let n = qc.len() - 1;
    if m == 0 && n == 0 {
        return Some(Expr::one());
    }
    if m == 0 {
        return Some(simplify(Expr::pow(pc[0].clone(), Expr::int(n as i128))));
    }
    if n == 0 {
        return Some(simplify(Expr::pow(qc[0].clone(), Expr::int(m as i128))));
    }
    let dim = m + n;
    if dim > 10 {
        return None;
    }
    let mut syl = vec![vec![Expr::zero(); dim]; dim];
    // Top `n` rows: coefficients of `p` from leading to constant.
    for row in 0..n {
        for j in 0..=m {
            syl[row][row + j] = pc[m - j].clone();
        }
    }
    // Bottom `m` rows: coefficients of `q` from leading to constant.
    for row in 0..m {
        for j in 0..=n {
            syl[n + row][row + j] = qc[n - j].clone();
        }
    }
    linalg::det(&syl)
}

/// Exact polynomial discriminant `Disc_var(p) = (-1)^(n(n-1)/2) / a_n * Res(p, p')`.
pub(crate) fn discriminant_expr(p: &Expr, var: &str) -> Option<Expr> {
    let pc = extract_sym_poly_coeffs(p, var)?;
    if pc.len() < 2 {
        return None;
    }
    let n = pc.len() - 1;
    if n == 1 {
        return Some(Expr::one());
    }
    if n == 2 {
        // Direct `b^2 - 4*a*c`
        return Some(simplify(expand(Expr::sub(
            Expr::pow(pc[1].clone(), Expr::int(2)),
            Expr::mul(Expr::int(4), Expr::mul(pc[2].clone(), pc[0].clone())),
        ))));
    }
    let dp = super::calculus::diff(p, var);
    let res = resultant_expr(p, &dp, var)?;
    let sign = if ((n * (n - 1)) / 2) % 2 == 0 { 1 } else { -1 };
    let an = pc[n].clone();
    Some(simplify(expand(Expr::div(
        Expr::mul(Expr::int(sign), res),
        an,
    ))))
}

/// Exact `[m / n]` Padé rational approximant of `expr` around `var = 0`.
pub(crate) fn pade_expr(expr: &Expr, var: &str, m: usize, n: usize) -> Option<Expr> {
    if m > 8 || n > 8 || m + n > 12 {
        return None;
    }
    let total = m + n;
    // Compute exact Taylor coefficients `c[0..=m+n]` around 0.
    let mut c = Vec::with_capacity(total + 1);
    let mut deriv = simplify(expr.clone());
    let mut fact = 1i128;
    for k in 0..=total {
        if k > 0 {
            fact = fact.checked_mul(k as i128)?;
        }
        let val = deriv.substitute(var, &Expr::zero());
        c.push(simplify(Expr::div(val, Expr::int(fact))));
        if k < total {
            deriv = super::calculus::diff(&deriv, var);
        }
    }
    if n == 0 {
        let mut terms = Vec::new();
        for (k, ck) in c.into_iter().enumerate().take(m + 1) {
            if !ck.is_zero() {
                terms.push(if k == 0 {
                    ck
                } else {
                    Expr::mul(ck, Expr::pow(Expr::sym(var), Expr::int(k as i128)))
                });
            }
        }
        return Some(simplify(Expr::Add(terms)));
    }
    // Solve `n x n` Toeplitz system for denominator coefficients `q[1..=n]`:
    // `sum_{j=1}^n c[m + i - j] * q[j] = -c[m + i]` for `i = 1..=n`.
    let mut mat = vec![vec![Expr::zero(); n]; n];
    let mut rhs = vec![Expr::zero(); n];
    for i in 0..n {
        let row_idx = m + i + 1;
        rhs[i] = simplify(Expr::neg(c[row_idx].clone()));
        for (j, slot) in mat[i].iter_mut().enumerate() {
            let col_shift = j + 1;
            *slot = if row_idx >= col_shift {
                c[row_idx - col_shift].clone()
            } else {
                Expr::zero()
            };
        }
    }
    let q_tail = linalg::solve_matrix_vec(&mat, &rhs)?;
    let mut q = Vec::with_capacity(n + 1);
    q.push(Expr::one());
    q.extend(q_tail);

    // Compute numerator coefficients `p[k] = sum_{j=0..=min(k, n)} c[k - j] * q[j]`.
    let mut num_terms = Vec::new();
    for k in 0..=m {
        let mut pk = Expr::zero();
        for j in 0..=k.min(n) {
            pk = Expr::add(pk, Expr::mul(c[k - j].clone(), q[j].clone()));
        }
        let pk = simplify(pk);
        if !pk.is_zero() {
            num_terms.push(if k == 0 {
                pk
            } else {
                Expr::mul(pk, Expr::pow(Expr::sym(var), Expr::int(k as i128)))
            });
        }
    }
    let mut den_terms = Vec::new();
    for (k, qk) in q.into_iter().enumerate() {
        if !qk.is_zero() {
            den_terms.push(if k == 0 {
                qk
            } else {
                Expr::mul(qk, Expr::pow(Expr::sym(var), Expr::int(k as i128)))
            });
        }
    }
    let num = if num_terms.is_empty() {
        Expr::zero()
    } else {
        simplify(Expr::Add(num_terms))
    };
    let den = if den_terms.is_empty() {
        Expr::one()
    } else {
        simplify(Expr::Add(den_terms))
    };
    Some(simplify(Expr::div(num, den)))
}

// ---------------------------------------------------------------------------
// Extended Exact Number Theory
// ---------------------------------------------------------------------------

/// Overflow-safe modular exponentiation `base^exp mod m` (`m > 0`).
pub(crate) fn mod_pow_i128(base: i128, exp: i128, m: i128) -> Option<i128> {
    if m <= 0 {
        return None;
    }
    if m == 1 {
        return Some(0);
    }
    let (mut b, mut e) = if exp < 0 {
        let inv = mod_inv(base, m)?;
        (inv as u128, exp.unsigned_abs())
    } else {
        (base.rem_euclid(m) as u128, exp as u128)
    };
    let mu = m as u128;
    let mut acc = 1u128;
    while e > 0 {
        if e & 1 == 1 {
            acc = mod_mul_u128(acc, b, mu);
        }
        e >>= 1;
        if e > 0 {
            b = mod_mul_u128(b, b, mu);
        }
    }
    i128::try_from(acc).ok()
}

fn mod_mul_u128(mut a: u128, mut b: u128, m: u128) -> u128 {
    a %= m;
    b %= m;
    if let Some(p) = a.checked_mul(b) {
        return p % m;
    }
    // Russian peasant modular multiplication (overflow-free for full u128).
    let mut res = 0u128;
    while b > 0 {
        if b & 1 == 1 {
            res = add_mod_u128(res, a, m);
        }
        a = add_mod_u128(a, a, m);
        b >>= 1;
    }
    res
}

fn add_mod_u128(a: u128, b: u128, m: u128) -> u128 {
    let diff = m - a;
    if b >= diff { b - diff } else { a + b }
}

/// Möbius function `mu(n)` in `{-1, 0, 1}`.
pub(crate) fn mobius(n: i128) -> Option<i128> {
    if n <= 0 {
        return None;
    }
    if n == 1 {
        return Some(1);
    }
    let facs = prime_factorize(n as u128)?;
    for &(_, e) in &facs {
        if e > 1 {
            return Some(0);
        }
    }
    Some(if facs.len() % 2 == 0 { 1 } else { -1 })
}

/// Divisor sum function `sigma_k(n) = sum_{d | n} d^k`.
pub(crate) fn divisor_sigma(n: i128, k: i128) -> Option<i128> {
    if n <= 0 || !(0..=12).contains(&k) {
        return None;
    }
    if n == 1 {
        return Some(1);
    }
    let divs = small_divisors_u128(n as u128, 4096)?;
    let ku = k as u32;
    let mut sum = 0i128;
    for d in divs {
        let di = i128::try_from(d).ok()?;
        let p = di.checked_pow(ku)?;
        sum = sum.checked_add(p)?;
    }
    Some(sum)
}

/// Jacobi / Legendre symbol `(a / n)` for odd positive `n` via quadratic reciprocity.
pub(crate) fn jacobi_symbol(mut a: i128, mut n: i128) -> Option<i128> {
    if n <= 0 || n % 2 == 0 {
        return None;
    }
    a = a.rem_euclid(n);
    let mut t = 1i128;
    while a != 0 {
        while a % 2 == 0 {
            a /= 2;
            let r = n % 8;
            if r == 3 || r == 5 {
                t = -t;
            }
        }
        core::mem::swap(&mut a, &mut n);
        if a % 4 == 3 && n % 4 == 3 {
            t = -t;
        }
        a %= n;
    }
    Some(if n == 1 { t } else { 0 })
}

/// Continued fraction expansion `[a_0, a_1, ..., a_k]` for exact rationals or real constants.
pub(crate) fn continued_fraction(expr: &Expr, max_terms: usize) -> Option<Expr> {
    let cap = max_terms.clamp(1, 32);
    if let Expr::Rat(r) = expr {
        let mut p = r.num;
        let mut q = r.den;
        let mut out = Vec::new();
        while q != 0 && out.len() < cap {
            let a = p.div_euclid(q);
            let rem = p.rem_euclid(q);
            out.push(Expr::int(a));
            p = q;
            q = rem;
        }
        return Some(Expr::Vec(out));
    }
    let z = expr.eval_const_complex()?;
    if !z.is_real() {
        return None;
    }
    let mut x = z.re;
    let mut out = Vec::new();
    for _ in 0..cap {
        let a = math::floor(x);
        if math::abs(a) > 1e15 {
            break;
        }
        out.push(Expr::int(a as i128));
        let frac = x - a;
        if frac < 1e-11 {
            break;
        }
        x = 1.0 / frac;
    }
    Some(Expr::Vec(out))
}

/// Exact rational Bernoulli number `B_n` (`B_1 = -1/2`) via Akiyama-Tanigawa (`0 <= n <= 20`).
pub(crate) fn bernoulli(n: i128) -> Option<Rat> {
    if !(0..=20).contains(&n) {
        return None;
    }
    let nu = n as usize;
    if nu > 1 && nu % 2 == 1 {
        return Some(Rat::ZERO);
    }
    if nu == 1 {
        return Rat::new(-1, 2);
    }
    let mut a = Vec::with_capacity(nu + 1);
    for m in 0..=nu {
        a.push(Rat::new(1, (m + 1) as i128)?);
        for j in (1..=m).rev() {
            let diff = a[j - 1].sub(a[j])?;
            a[j - 1] = Rat::from_int(j as i128).mul(diff)?;
        }
    }
    Some(a[0])
}

/// Stirling number of the second kind `S(n, k)` (`0 <= n <= 25`).
pub(crate) fn stirling2(n: i128, k: i128) -> Option<i128> {
    if !(0..=25).contains(&n) || k < 0 || k > n {
        return None;
    }
    let (nu, ku) = (n as usize, k as usize);
    if nu == 0 && ku == 0 {
        return Some(1);
    }
    if ku == 0 {
        return Some(0);
    }
    let mut dp = vec![vec![0i128; ku + 1]; nu + 1];
    dp[0][0] = 1;
    for i in 1..=nu {
        for j in 1..=i.min(ku) {
            dp[i][j] = (j as i128)
                .checked_mul(dp[i - 1][j])?
                .checked_add(dp[i - 1][j - 1])?;
        }
    }
    Some(dp[nu][ku])
}

/// Bell number `B_n = sum_{k=0}^n S(n, k)` (`0 <= n <= 25`).
pub(crate) fn bell(n: i128) -> Option<i128> {
    if !(0..=25).contains(&n) {
        return None;
    }
    let nu = n as usize;
    let mut prev = vec![1i128];
    for _ in 1..=nu {
        let mut next = Vec::with_capacity(prev.len() + 1);
        next.push(*prev.last()?);
        for (i, &p) in prev.iter().enumerate() {
            next.push(next[i].checked_add(p)?);
        }
        prev = next;
    }
    Some(prev[0])
}

pub(crate) fn prev_prime(n: i128) -> Option<i128> {
    if n <= 2 || n > u64::MAX as i128 {
        return None;
    }
    let mut cand = (n - 1) as u64;
    if cand == 2 {
        return Some(2);
    }
    if cand.is_multiple_of(2) {
        cand -= 1;
    }
    while cand >= 3 {
        if math::is_prime(cand) {
            return Some(cand as i128);
        }
        cand -= 2;
    }
    Some(2)
}

pub(crate) fn nth_prime(k: i128) -> Option<i128> {
    if !(1..=10_000).contains(&k) {
        return None;
    }
    let mut count = 0i128;
    let mut cand = 1u64;
    while count < k {
        cand = math::next_prime(cand)?;
        count += 1;
    }
    Some(cand as i128)
}
