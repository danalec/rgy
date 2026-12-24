// SPDX-License-Identifier: AGPL-3.0-only

//! Symbolic and numeric calculus (`diff`, `integrate`, `nint`, `limit`, `taylor`,
//! `summation`, `product_seq`), equation & linear-system solvers (`solve`, `nsolve`),
//! and ordinary differential equation solver (`dsolve`) for the `#![no_std]` RGXY CAS.

use alloc::boxed::Box;
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::{C64, Expr, MAX_CAS_DEPTH, MAX_CAS_NODES, Rat, expand, linalg, poly, simplify};
use crate::calc::math;

// ---------------------------------------------------------------------------
// Symbolic Differentiation
// ---------------------------------------------------------------------------

/// Compute the `order`-th symbolic derivative of `expr` with respect to `var`.
pub(crate) fn diff_n(expr: &Expr, var: &str, order: usize) -> Expr {
    let mut cur = simplify(expr.clone());
    for _ in 0..order {
        cur = diff(&cur, var);
        if cur.is_zero() || cur.node_count() > MAX_CAS_NODES {
            break;
        }
    }
    cur
}

/// Compute the first symbolic derivative `d/d(var) expr`.
pub(crate) fn diff(expr: &Expr, var: &str) -> Expr {
    simplify(diff_rec(expr, var, 0))
}

fn diff_rec(expr: &Expr, var: &str, depth: usize) -> Expr {
    if depth >= MAX_CAS_DEPTH || !expr.contains_var(var) {
        return Expr::zero();
    }
    match expr {
        Expr::Rat(_) | Expr::Float(_) => Expr::zero(),
        Expr::Sym(s) => {
            if s == var {
                Expr::one()
            } else {
                Expr::zero()
            }
        }
        Expr::Add(terms) => Expr::Add(terms.iter().map(|t| diff_rec(t, var, depth + 1)).collect()),
        Expr::Mul(factors) => {
            // Product rule: sum_i (f_i' * prod_{j != i} f_j)
            let mut sum = Vec::with_capacity(factors.len());
            for i in 0..factors.len() {
                if !factors[i].contains_var(var) {
                    continue;
                }
                let df = diff_rec(&factors[i], var, depth + 1);
                if df.is_zero() {
                    continue;
                }
                let mut prod = Vec::with_capacity(factors.len());
                for (j, f) in factors.iter().enumerate() {
                    if i == j {
                        prod.push(df.clone());
                    } else {
                        prod.push(f.clone());
                    }
                }
                sum.push(Expr::Mul(prod));
            }
            if sum.is_empty() {
                Expr::zero()
            } else {
                Expr::Add(sum)
            }
        }
        Expr::Pow(base, exp) => {
            let b_has = base.contains_var(var);
            let e_has = exp.contains_var(var);
            match (b_has, e_has) {
                (false, false) => Expr::zero(),
                (true, false) => {
                    // Power rule: e * b^(e - 1) * b'
                    let db = diff_rec(base, var, depth + 1);
                    let e_minus_1 = Expr::sub((**exp).clone(), Expr::one());
                    Expr::Mul(vec![
                        (**exp).clone(),
                        Expr::Pow(base.clone(), Box::new(e_minus_1)),
                        db,
                    ])
                }
                (false, true) => {
                    // Exponential rule: b^e * ln(b) * e'
                    let de = diff_rec(exp, var, depth + 1);
                    if **base == Expr::euler_e() {
                        Expr::Mul(vec![expr.clone(), de])
                    } else {
                        Expr::Mul(vec![
                            expr.clone(),
                            Expr::call("ln", vec![(**base).clone()]),
                            de,
                        ])
                    }
                }
                (true, true) => {
                    // Generalized power: (u^v)' = u^v * (v' * ln(u) + v * u' / u)
                    let du = diff_rec(base, var, depth + 1);
                    let dv = diff_rec(exp, var, depth + 1);
                    let term1 = Expr::mul(dv, Expr::call("ln", vec![(**base).clone()]));
                    let term2 = Expr::div(Expr::mul((**exp).clone(), du), (**base).clone());
                    Expr::mul(expr.clone(), Expr::add(term1, term2))
                }
            }
        }
        Expr::Call(name, args) if args.len() == 1 => {
            let u = &args[0];
            // Exact real calculus rule: `d/dx ln(abs(v)) = v' / v`.
            if name == "ln"
                && let Expr::Call(inner_name, inner_args) = u
                && inner_name == "abs"
                && inner_args.len() == 1
            {
                let v = &inner_args[0];
                let dv = diff_rec(v, var, depth + 1);
                return if dv.is_zero() {
                    Expr::zero()
                } else {
                    Expr::div(dv, v.clone())
                };
            }
            let du = diff_rec(u, var, depth + 1);
            if du.is_zero() {
                return Expr::zero();
            }
            let outer = match name.as_str() {
                "sin" => Expr::call("cos", vec![u.clone()]),
                "cos" => Expr::neg(Expr::call("sin", vec![u.clone()])),
                "tan" => Expr::pow(Expr::call("cos", vec![u.clone()]), Expr::int(-2)),
                "cot" => Expr::neg(Expr::pow(Expr::call("sin", vec![u.clone()]), Expr::int(-2))),
                "sec" => Expr::mul(
                    Expr::call("sec", vec![u.clone()]),
                    Expr::call("tan", vec![u.clone()]),
                ),
                "csc" => Expr::neg(Expr::mul(
                    Expr::call("csc", vec![u.clone()]),
                    Expr::call("cot", vec![u.clone()]),
                )),
                "asin" => Expr::pow(
                    Expr::sub(Expr::one(), Expr::pow(u.clone(), Expr::int(2))),
                    Expr::Rat(Rat { num: -1, den: 2 }),
                ),
                "acos" => Expr::neg(Expr::pow(
                    Expr::sub(Expr::one(), Expr::pow(u.clone(), Expr::int(2))),
                    Expr::Rat(Rat { num: -1, den: 2 }),
                )),
                "atan" => Expr::pow(
                    Expr::add(Expr::one(), Expr::pow(u.clone(), Expr::int(2))),
                    Expr::int(-1),
                ),
                "sinh" => Expr::call("cosh", vec![u.clone()]),
                "cosh" => Expr::call("sinh", vec![u.clone()]),
                "tanh" => Expr::pow(Expr::call("cosh", vec![u.clone()]), Expr::int(-2)),
                "asinh" => Expr::pow(
                    Expr::add(Expr::pow(u.clone(), Expr::int(2)), Expr::one()),
                    Expr::Rat(Rat { num: -1, den: 2 }),
                ),
                "acosh" => Expr::pow(
                    Expr::sub(Expr::pow(u.clone(), Expr::int(2)), Expr::one()),
                    Expr::Rat(Rat { num: -1, den: 2 }),
                ),
                "atanh" => Expr::pow(
                    Expr::sub(Expr::one(), Expr::pow(u.clone(), Expr::int(2))),
                    Expr::int(-1),
                ),
                "exp" => Expr::pow(Expr::euler_e(), u.clone()),
                "ln" => Expr::pow(u.clone(), Expr::int(-1)),
                "log10" => Expr::div(
                    Expr::one(),
                    Expr::mul(u.clone(), Expr::call("ln", vec![Expr::int(10)])),
                ),
                "log2" => Expr::div(
                    Expr::one(),
                    Expr::mul(u.clone(), Expr::call("ln", vec![Expr::int(2)])),
                ),
                "sqrt" => Expr::div(
                    Expr::one(),
                    Expr::mul(
                        Expr::int(2),
                        Expr::pow(u.clone(), Expr::Rat(Rat { num: 1, den: 2 })),
                    ),
                ),
                "cbrt" => Expr::div(
                    Expr::one(),
                    Expr::mul(
                        Expr::int(3),
                        Expr::pow(u.clone(), Expr::Rat(Rat { num: 2, den: 3 })),
                    ),
                ),
                "abs" => Expr::div(u.clone(), Expr::call("abs", vec![u.clone()])),
                "erf" => Expr::mul(
                    Expr::div(
                        Expr::int(2),
                        Expr::pow(Expr::pi(), Expr::Rat(Rat { num: 1, den: 2 })),
                    ),
                    Expr::pow(
                        Expr::euler_e(),
                        Expr::neg(Expr::pow(u.clone(), Expr::int(2))),
                    ),
                ),
                _ => return Expr::zero(),
            };
            Expr::mul(outer, du)
        }
        Expr::Vec(v) => Expr::Vec(v.iter().map(|e| diff_rec(e, var, depth + 1)).collect()),
        Expr::Mat(m) => Expr::Mat(
            m.iter()
                .map(|r| r.iter().map(|e| diff_rec(e, var, depth + 1)).collect())
                .collect(),
        ),
        _ => Expr::zero(),
    }
}

// ---------------------------------------------------------------------------
// Symbolic & Numeric Integration
// ---------------------------------------------------------------------------

/// Compute an indefinite symbolic antiderivative `∫ expr d(var)` (omitting `+ C`).
pub(crate) fn integrate(expr: &Expr, var: &str) -> Option<Expr> {
    let s = simplify(expr.clone());
    if let Some(res) = integrate_rec(&s, var, 0) {
        return Some(simplify(res));
    }
    let exp_e = expand(s);
    integrate_rec(&exp_e, var, 0).map(simplify)
}

fn integrate_rec(expr: &Expr, var: &str, depth: usize) -> Option<Expr> {
    if depth >= 10 {
        return None;
    }
    if !expr.contains_var(var) {
        return Some(Expr::mul(expr.clone(), Expr::sym(var)));
    }
    // 1. Linearity over sums.
    if let Expr::Add(terms) = expr {
        let mut out = Vec::with_capacity(terms.len());
        for t in terms {
            out.push(integrate_rec(t, var, depth + 1)?);
        }
        return Some(simplify(Expr::Add(out)));
    }

    // 2. Pull out constant factors from products.
    if let Expr::Mul(factors) = expr {
        let mut consts = Vec::new();
        let mut vars = Vec::new();
        for f in factors {
            if f.contains_var(var) {
                vars.push(f.clone());
            } else {
                consts.push(f.clone());
            }
        }
        if !consts.is_empty() && !vars.is_empty() {
            let c_expr = simplify(Expr::Mul(consts));
            let v_expr = if vars.len() == 1 {
                vars.pop().unwrap_or(Expr::one())
            } else {
                Expr::Mul(vars)
            };
            let iv = integrate_rec(&v_expr, var, depth + 1)?;
            return Some(simplify(Expr::mul(c_expr, iv)));
        }
    }

    // 3. Bare variable `x -> x^2 / 2`.
    if matches!(expr, Expr::Sym(s) if s == var) {
        return Some(Expr::div(
            Expr::pow(Expr::sym(var), Expr::int(2)),
            Expr::int(2),
        ));
    }

    // 4. Power forms `u^n` or `b^u` where `u = a*x + b` is linear in `var`.
    if let Expr::Pow(base, exp) = expr {
        if !exp.contains_var(var) {
            if let Some((a, _)) = extract_linear(base, var)
                && !a.is_zero()
            {
                if **exp == Expr::int(-1) {
                    return Some(Expr::div(
                        Expr::call("ln", vec![Expr::call("abs", vec![(**base).clone()])]),
                        a,
                    ));
                }
                let np1 = simplify(Expr::add((**exp).clone(), Expr::one()));
                if !np1.is_zero() {
                    return Some(Expr::div(
                        Expr::pow((**base).clone(), np1.clone()),
                        Expr::mul(a, np1),
                    ));
                }
            }
            // `1 / (x^2 + a^2)` or `1 / (a^2 - x^2)` or `1 / sqrt(a^2 - x^2)` or `sqrt(a^2 - x^2)`
            if **exp == Expr::int(-1)
                && let Some(res) = integrate_inv_quad(base, var)
            {
                return Some(res);
            }
            if **exp == Expr::Rat(Rat { num: -1, den: 2 })
                && let Some(res) = integrate_inv_sqrt_quad(base, var)
            {
                return Some(res);
            }
            if **exp == Expr::Rat(Rat { num: 1, den: 2 })
                && let Some(res) = integrate_sqrt_quad(base, var)
            {
                return Some(res);
            }
            // `tan(a*x+b)^2 -> (tan(u) - u)/a`, `cot(a*x+b)^2 -> (-cot(u) - u)/a`
            if **exp == Expr::int(2)
                && let Expr::Call(ref fn_name, ref args) = **base
                && args.len() == 1
                && let Some((a, _)) = extract_linear(&args[0], var)
                && !a.is_zero()
            {
                let u = args[0].clone();
                if fn_name == "tan" {
                    return Some(Expr::div(
                        Expr::sub(Expr::call("tan", vec![u.clone()]), u),
                        a,
                    ));
                }
                if fn_name == "cot" {
                    return Some(Expr::div(
                        Expr::sub(Expr::neg(Expr::call("cot", vec![u.clone()])), u),
                        a,
                    ));
                }
            }
            // `1 / cos(a*x+b)^2 = sec^2 -> tan / a`, `1 / sin(a*x+b)^2 = csc^2 -> -cot / a`
            if **exp == Expr::int(-2)
                && let Expr::Call(ref fn_name, ref args) = **base
                && args.len() == 1
                && let Some((a, _)) = extract_linear(&args[0], var)
                && !a.is_zero()
            {
                if fn_name == "cos" {
                    return Some(Expr::div(Expr::call("tan", args.clone()), a));
                }
                if fn_name == "sin" {
                    return Some(Expr::div(Expr::neg(Expr::call("cot", args.clone())), a));
                }
                if fn_name == "cosh" {
                    return Some(Expr::div(Expr::call("tanh", args.clone()), a));
                }
            }
        }
        // Exponential `c^(a*x + b)`
        if !base.contains_var(var)
            && let Some((a, _)) = extract_linear(exp, var)
            && !a.is_zero()
        {
            if **base == Expr::euler_e() {
                return Some(Expr::div(expr.clone(), a));
            }
            return Some(Expr::div(
                expr.clone(),
                Expr::mul(a, Expr::call("ln", vec![(**base).clone()])),
            ));
        }
    }

    // 5. Elementary function of linear argument `f(a*x + b)`.
    if let Expr::Call(name, args) = expr
        && args.len() == 1
        && let Some((a, _)) = extract_linear(&args[0], var)
        && !a.is_zero()
    {
        let u = args[0].clone();
        let prim = match name.as_str() {
            "sin" => Some(Expr::neg(Expr::call("cos", vec![u]))),
            "cos" => Some(Expr::call("sin", vec![u])),
            "tan" => Some(Expr::neg(Expr::call(
                "ln",
                vec![Expr::call("abs", vec![Expr::call("cos", vec![u])])],
            ))),
            "cot" => Some(Expr::call(
                "ln",
                vec![Expr::call("abs", vec![Expr::call("sin", vec![u])])],
            )),
            "sec" => Some(Expr::call(
                "ln",
                vec![Expr::call(
                    "abs",
                    vec![Expr::add(
                        Expr::call("sec", vec![u.clone()]),
                        Expr::call("tan", vec![u]),
                    )],
                )],
            )),
            "csc" => Some(Expr::neg(Expr::call(
                "ln",
                vec![Expr::call(
                    "abs",
                    vec![Expr::add(
                        Expr::call("csc", vec![u.clone()]),
                        Expr::call("cot", vec![u]),
                    )],
                )],
            ))),
            "asin" => Some(Expr::add(
                Expr::mul(u.clone(), Expr::call("asin", vec![u.clone()])),
                Expr::pow(
                    Expr::sub(Expr::one(), Expr::pow(u, Expr::int(2))),
                    Expr::Rat(Rat { num: 1, den: 2 }),
                ),
            )),
            "acos" => Some(Expr::sub(
                Expr::mul(u.clone(), Expr::call("acos", vec![u.clone()])),
                Expr::pow(
                    Expr::sub(Expr::one(), Expr::pow(u, Expr::int(2))),
                    Expr::Rat(Rat { num: 1, den: 2 }),
                ),
            )),
            "atan" => Some(Expr::sub(
                Expr::mul(u.clone(), Expr::call("atan", vec![u.clone()])),
                Expr::div(
                    Expr::call(
                        "ln",
                        vec![Expr::add(Expr::pow(u, Expr::int(2)), Expr::one())],
                    ),
                    Expr::int(2),
                ),
            )),
            "sinh" => Some(Expr::call("cosh", vec![u])),
            "cosh" => Some(Expr::call("sinh", vec![u])),
            "tanh" => Some(Expr::call("ln", vec![Expr::call("cosh", vec![u])])),
            "exp" => Some(Expr::pow(Expr::euler_e(), u)),
            "ln" => Some(Expr::sub(
                Expr::mul(u.clone(), Expr::call("ln", vec![u.clone()])),
                u,
            )),
            _ => None,
        };
        if let Some(p) = prim {
            return Some(Expr::div(p, a));
        }
    }

    // 6. Rational function `P(x)/Q(x)`: linear-over-quadratic split + partial fractions (`apart`).
    if let Some(res) = integrate_linear_over_quad(expr, var, depth) {
        return Some(res);
    }
    if depth <= 4
        && let Some(decomposed) = poly::apart_expr(expr, var)
        && decomposed != *expr
        && let Some(res) = integrate_rec(&decomposed, var, depth + 1)
    {
        return Some(res);
    }

    // 7. Integration by parts (`x^n * e/sin/cos/ln`) and cyclic IBP (`e^(ax)*sin/cos(bx)`).
    if let Some(res) = integrate_by_parts_patterns(expr, var, depth) {
        return Some(res);
    }
    if let Some(res) = integrate_exp_trig(expr, var) {
        return Some(res);
    }

    // 7b. Trigonometric power/product reduction (`sin^2`, `cos^3`, `sin(ax)*cos(bx)`, ...).
    if depth <= 3 {
        let reduced = super::trigreduce(expr.clone());
        if reduced != *expr
            && reduced.node_count() <= MAX_CAS_NODES / 2
            && let Some(res) = integrate_rec(&reduced, var, depth + 1)
        {
            return Some(res);
        }
    }

    // 8. Heuristic u-substitution: try substituting candidate non-trivial subexpressions `u(x)`.
    if depth <= 3 {
        let mut cands = Vec::new();
        collect_usub_candidates(expr, var, &mut cands);
        for u in cands {
            let du = diff(&u, var);
            if du.is_zero() {
                continue;
            }
            let ratio = simplify(Expr::div(expr.clone(), du));
            // Replace `u` with a fresh dummy symbol `_u`.
            let dummy = String::from("__cas_u");
            let rewritten = replace_subexpr(&ratio, &u, &Expr::Sym(dummy.clone()));
            if !rewritten.contains_var(var)
                && let Some(iu) = integrate_rec(&rewritten, &dummy, depth + 2)
            {
                return Some(iu.substitute(&dummy, &u));
            }
        }
    }

    None
}

/// Extract `(a, b)` when `expr = a*var + b` with `a, b` independent of `var`.
pub(crate) fn extract_linear(expr: &Expr, var: &str) -> Option<(Expr, Expr)> {
    let e = expand(expr.clone());
    let terms = match e {
        Expr::Add(ts) => ts,
        other => vec![other],
    };
    let mut a_terms = Vec::new();
    let mut b_terms = Vec::new();
    for t in terms {
        if !t.contains_var(var) {
            b_terms.push(t);
        } else if matches!(&t, Expr::Sym(s) if s == var) {
            a_terms.push(Expr::one());
        } else if let Expr::Mul(fs) = t {
            let mut v_cnt = 0usize;
            let mut rest = Vec::new();
            for f in fs {
                if matches!(&f, Expr::Sym(s) if s == var) {
                    v_cnt += 1;
                } else if f.contains_var(var) {
                    return None;
                } else {
                    rest.push(f);
                }
            }
            if v_cnt != 1 {
                return None;
            }
            a_terms.push(if rest.is_empty() {
                Expr::one()
            } else {
                simplify(Expr::Mul(rest))
            });
        } else {
            return None;
        }
    }
    let a = if a_terms.is_empty() {
        Expr::zero()
    } else {
        simplify(Expr::Add(a_terms))
    };
    let b = if b_terms.is_empty() {
        Expr::zero()
    } else {
        simplify(Expr::Add(b_terms))
    };
    Some((a, b))
}

/// Extract `(a, b, c)` when `expr = a*var^2 + b*var + c` with `a, b, c` independent of `var`.
pub(crate) fn extract_quadratic(expr: &Expr, var: &str) -> Option<(Expr, Expr, Expr)> {
    let e = expand(expr.clone());
    let terms = match e {
        Expr::Add(ts) => ts,
        other => vec![other],
    };
    let mut a_t = Vec::new();
    let mut b_t = Vec::new();
    let mut c_t = Vec::new();
    for t in terms {
        if !t.contains_var(var) {
            c_t.push(t);
        } else if matches!(&t, Expr::Sym(s) if s == var) {
            b_t.push(Expr::one());
        } else if let Expr::Pow(b, p) = &t
            && matches!(**b, Expr::Sym(ref s) if s == var)
            && **p == Expr::int(2)
        {
            a_t.push(Expr::one());
        } else if let Expr::Mul(fs) = t {
            let mut deg = 0usize;
            let mut rest = Vec::new();
            for f in fs {
                if matches!(&f, Expr::Sym(s) if s == var) {
                    deg += 1;
                } else if let Expr::Pow(b, p) = &f
                    && matches!(**b, Expr::Sym(ref s) if s == var)
                    && **p == Expr::int(2)
                {
                    deg += 2;
                } else if f.contains_var(var) {
                    return None;
                } else {
                    rest.push(f);
                }
            }
            let coeff = if rest.is_empty() {
                Expr::one()
            } else {
                simplify(Expr::Mul(rest))
            };
            match deg {
                0 => c_t.push(coeff),
                1 => b_t.push(coeff),
                2 => a_t.push(coeff),
                _ => return None,
            }
        } else {
            return None;
        }
    }
    let sum_or_zero = |v: Vec<Expr>| {
        if v.is_empty() {
            Expr::zero()
        } else {
            simplify(Expr::Add(v))
        }
    };
    Some((sum_or_zero(a_t), sum_or_zero(b_t), sum_or_zero(c_t)))
}

/// Integrate `1 / (a*x^2 + b*x + c)` by completing the square.
fn integrate_inv_quad(denom: &Expr, var: &str) -> Option<Expr> {
    let (a, b, c) = extract_quadratic(denom, var)?;
    if a.is_zero() {
        return None;
    }
    // Complete the square: a*((x + b/(2a))^2 + (4ac - b^2)/(4a^2))
    let shift = simplify(Expr::add(
        Expr::sym(var),
        Expr::div(b.clone(), Expr::mul(Expr::int(2), a.clone())),
    ));
    let k2 = simplify(Expr::div(
        Expr::sub(
            Expr::mul(Expr::int(4), Expr::mul(a.clone(), c)),
            Expr::pow(b, Expr::int(2)),
        ),
        Expr::mul(Expr::int(4), Expr::pow(a.clone(), Expr::int(2))),
    ));
    if k2.is_zero() {
        return Some(Expr::div(Expr::int(-1), Expr::mul(a, shift)));
    }
    // Check sign when numeric/constant.
    if let Some(z) = k2.eval_const_complex()
        && z.is_real()
    {
        if z.re > 0.0 {
            let k = simplify(Expr::pow(k2, Expr::Rat(Rat { num: 1, den: 2 })));
            return Some(Expr::div(
                Expr::call("atan", vec![Expr::div(shift, k.clone())]),
                Expr::mul(a, k),
            ));
        } else {
            let k = simplify(Expr::pow(Expr::neg(k2), Expr::Rat(Rat { num: 1, den: 2 })));
            let num = Expr::sub(shift.clone(), k.clone());
            let den = Expr::add(shift, k.clone());
            return Some(Expr::div(
                Expr::call("ln", vec![Expr::call("abs", vec![Expr::div(num, den)])]),
                Expr::mul(Expr::int(2), Expr::mul(a, k)),
            ));
        }
    }
    None
}

/// Integrate `1 / sqrt(a*x^2 + c)` for `a = -1, c > 0` (`asin`) or `a = 1, c > 0` (`asinh`).
fn integrate_inv_sqrt_quad(radicand: &Expr, var: &str) -> Option<Expr> {
    let (a, b, c) = extract_quadratic(radicand, var)?;
    if !b.is_zero() || a.is_zero() || c.is_zero() {
        return None;
    }
    let av = a.eval_const_complex()?;
    let cv = c.eval_const_complex()?;
    if !av.is_real() || !cv.is_real() {
        return None;
    }
    if av.re < 0.0 && cv.re > 0.0 {
        let neg_a = simplify(Expr::neg(a));
        let sqrt_na = simplify(Expr::pow(neg_a.clone(), Expr::Rat(Rat { num: 1, den: 2 })));
        let r = simplify(Expr::pow(
            Expr::div(c, neg_a),
            Expr::Rat(Rat { num: 1, den: 2 }),
        ));
        return Some(Expr::div(
            Expr::call("asin", vec![Expr::div(Expr::sym(var), r)]),
            sqrt_na,
        ));
    }
    if av.re > 0.0 && cv.re > 0.0 {
        let sqrt_a = simplify(Expr::pow(a.clone(), Expr::Rat(Rat { num: 1, den: 2 })));
        let r = simplify(Expr::pow(
            Expr::div(c, a),
            Expr::Rat(Rat { num: 1, den: 2 }),
        ));
        return Some(Expr::div(
            Expr::call("asinh", vec![Expr::div(Expr::sym(var), r)]),
            sqrt_a,
        ));
    }
    // `1 / sqrt(a*x^2 - c)` (`a > 0, c < 0`) -> `ln(abs(x + sqrt(x^2 - c/a))) / sqrt(a)`
    if av.re > 0.0 && cv.re < 0.0 {
        let sqrt_a = simplify(Expr::pow(a.clone(), Expr::Rat(Rat { num: 1, den: 2 })));
        let inner = simplify(Expr::add(
            Expr::pow(Expr::sym(var), Expr::int(2)),
            Expr::div(c, a),
        ));
        return Some(Expr::div(
            Expr::call(
                "ln",
                vec![Expr::call(
                    "abs",
                    vec![Expr::add(
                        Expr::sym(var),
                        Expr::pow(inner, Expr::Rat(Rat { num: 1, den: 2 })),
                    )],
                )],
            ),
            sqrt_a,
        ));
    }
    None
}

/// Integrate `sqrt(c - a*x^2)` for `a > 0, c > 0`: `(x*sqrt(c - a*x^2) + c/sqrt(a)*asin(sqrt(a/c)*x))/2`.
fn integrate_sqrt_quad(radicand: &Expr, var: &str) -> Option<Expr> {
    let (a, b, c) = extract_quadratic(radicand, var)?;
    if !b.is_zero() || a.is_zero() || c.is_zero() {
        return None;
    }
    let av = a.eval_const_complex()?;
    let cv = c.eval_const_complex()?;
    if av.is_real() && cv.is_real() && av.re < 0.0 && cv.re > 0.0 {
        let pos_a = simplify(Expr::neg(a));
        let sqrt_a = simplify(Expr::pow(pos_a.clone(), Expr::Rat(Rat { num: 1, den: 2 })));
        let r = simplify(Expr::pow(
            Expr::div(c.clone(), pos_a),
            Expr::Rat(Rat { num: 1, den: 2 }),
        ));
        let half = Expr::Rat(Rat { num: 1, den: 2 });
        return Some(simplify(Expr::div(
            Expr::add(
                Expr::mul(Expr::sym(var), Expr::pow(radicand.clone(), half)),
                Expr::mul(
                    Expr::div(c, sqrt_a),
                    Expr::call("asin", vec![Expr::div(Expr::sym(var), r)]),
                ),
            ),
            Expr::int(2),
        )));
    }
    None
}

/// Integrate `(A*x + B) / (a*x^2 + b*x + c)` by splitting into `k*(2ax + b)/Q + m/Q`.
fn integrate_linear_over_quad(expr: &Expr, var: &str, depth: usize) -> Option<Expr> {
    if depth > 4 {
        return None;
    }
    let (num, den) = poly::split_fraction(expr);
    if den.is_one() || !num.contains_var(var) || !den.contains_var(var) {
        return None;
    }
    let (big_a, big_b) = extract_linear(&num, var)?;
    if big_a.is_zero() {
        return None;
    }
    let (a, b, _c) = extract_quadratic(&den, var)?;
    if a.is_zero() {
        return None;
    }
    let k = simplify(Expr::div(big_a, Expr::mul(Expr::int(2), a)));
    let m = simplify(Expr::sub(big_b, Expr::mul(k.clone(), b)));
    let log_part = Expr::mul(
        k,
        Expr::call("ln", vec![Expr::call("abs", vec![den.clone()])]),
    );
    if m.is_zero() {
        return Some(simplify(log_part));
    }
    let inv_part = integrate_inv_quad(&den, var)?;
    Some(simplify(Expr::add(log_part, Expr::mul(m, inv_part))))
}

/// Cyclic integration by parts for `e^(a*x + c) * sin(b*x + d)` and `e^(a*x + c) * cos(b*x + d)`.
fn integrate_exp_trig(expr: &Expr, var: &str) -> Option<Expr> {
    let Expr::Mul(fs) = expr else {
        return None;
    };
    if fs.len() != 2 {
        return None;
    }
    for (exp_part, trig_part) in [(&fs[0], &fs[1]), (&fs[1], &fs[0])] {
        let exp_arg = match exp_part {
            Expr::Pow(b, e) if **b == Expr::euler_e() => (**e).clone(),
            Expr::Call(n, args) if n == "exp" && args.len() == 1 => args[0].clone(),
            _ => continue,
        };
        let Expr::Call(tname, targs) = trig_part else {
            continue;
        };
        if targs.len() != 1 || !matches!(tname.as_str(), "sin" | "cos") {
            continue;
        }
        let (a, _) = extract_linear(&exp_arg, var)?;
        let (b, _) = extract_linear(&targs[0], var)?;
        if a.is_zero() || b.is_zero() {
            continue;
        }
        let denom = simplify(Expr::add(
            Expr::pow(a.clone(), Expr::int(2)),
            Expr::pow(b.clone(), Expr::int(2)),
        ));
        if denom.is_zero() {
            continue;
        }
        let u = targs[0].clone();
        let sin_u = Expr::call("sin", vec![u.clone()]);
        let cos_u = Expr::call("cos", vec![u]);
        let combo = if tname == "sin" {
            Expr::sub(Expr::mul(a, sin_u), Expr::mul(b, cos_u))
        } else {
            Expr::add(Expr::mul(a, cos_u), Expr::mul(b, sin_u))
        };
        return Some(simplify(Expr::div(
            Expr::mul(exp_part.clone(), combo),
            denom,
        )));
    }
    None
}

fn integrate_by_parts_patterns(expr: &Expr, var: &str, depth: usize) -> Option<Expr> {
    let Expr::Mul(factors) = expr else {
        return None;
    };
    if factors.len() != 2 {
        return None;
    }
    // Check both orderings `(poly_part, trans_part)`.
    for (p_cand, t_cand) in [(&factors[0], &factors[1]), (&factors[1], &factors[0])] {
        // `x^n * ln(x)` -> `x^(n+1)/(n+1) * (ln(x) - 1/(n+1))`
        if let Expr::Call(name, args) = t_cand
            && name == "ln"
            && args.len() == 1
            && matches!(&args[0], Expr::Sym(s) if s == var)
            && let Some(n) = extract_var_nonneg_int_power(p_cand, var)
        {
            let np1 = Expr::int(n + 1);
            let x_np1 = Expr::pow(Expr::sym(var), np1.clone());
            return Some(Expr::sub(
                Expr::div(
                    Expr::mul(x_np1.clone(), Expr::call("ln", vec![Expr::sym(var)])),
                    np1.clone(),
                ),
                Expr::div(x_np1, Expr::pow(np1, Expr::int(2))),
            ));
        }
        // Tabular integration by parts for `x^n * e^(a*x+b)`, `x^n * sin(a*x+b)`, `x^n * cos(a*x+b)` (`n <= 6`)
        if let Some(n) = extract_var_nonneg_int_power(p_cand, var)
            && (1..=6).contains(&n)
            && is_elementary_ibp_target(t_cand, var)
        {
            let mut u = p_cand.clone();
            let mut v = t_cand.clone();
            let mut acc = Expr::zero();
            let mut sign = 1i128;
            for _ in 0..=n {
                v = integrate_rec(&v, var, depth + 2)?;
                let term = Expr::mul(Expr::int(sign), Expr::mul(u.clone(), v.clone()));
                acc = Expr::add(acc, term);
                u = diff(&u, var);
                sign = -sign;
                if u.is_zero() {
                    break;
                }
            }
            return Some(simplify(acc));
        }
    }
    None
}

fn extract_var_nonneg_int_power(e: &Expr, var: &str) -> Option<i128> {
    if matches!(e, Expr::Sym(s) if s == var) {
        return Some(1);
    }
    if let Expr::Pow(b, p) = e
        && matches!(**b, Expr::Sym(ref s) if s == var)
        && let Some(k) = p.as_int()
        && k >= 0
    {
        return Some(k);
    }
    None
}

fn is_elementary_ibp_target(e: &Expr, var: &str) -> bool {
    match e {
        Expr::Pow(b, exp) if **b == Expr::euler_e() => {
            extract_linear(exp, var).is_some_and(|(a, _)| !a.is_zero())
        }
        Expr::Call(name, args) if args.len() == 1 => {
            matches!(name.as_str(), "sin" | "cos" | "sinh" | "cosh" | "exp")
                && extract_linear(&args[0], var).is_some_and(|(a, _)| !a.is_zero())
        }
        _ => false,
    }
}

fn collect_usub_candidates(e: &Expr, var: &str, out: &mut Vec<Expr>) {
    if out.len() >= 12 || !e.contains_var(var) {
        return;
    }
    match e {
        Expr::Call(_, args) => {
            for a in args {
                if a.contains_var(var) && !matches!(a, Expr::Sym(_)) && !out.contains(a) {
                    out.push(a.clone());
                }
                collect_usub_candidates(a, var, out);
            }
            if !out.contains(e) {
                out.push(e.clone());
            }
        }
        Expr::Pow(b, p) => {
            if b.contains_var(var) && !matches!(**b, Expr::Sym(_)) && !out.contains(b) {
                out.push((**b).clone());
            }
            if p.contains_var(var) && !matches!(**p, Expr::Sym(_)) && !out.contains(p) {
                out.push((**p).clone());
            }
            collect_usub_candidates(b, var, out);
            collect_usub_candidates(p, var, out);
        }
        Expr::Add(v) | Expr::Mul(v) => {
            for item in v {
                collect_usub_candidates(item, var, out);
            }
        }
        _ => {}
    }
}

fn replace_subexpr(e: &Expr, target: &Expr, replacement: &Expr) -> Expr {
    if e == target {
        return replacement.clone();
    }
    match e {
        Expr::Add(v) => Expr::Add(
            v.iter()
                .map(|x| replace_subexpr(x, target, replacement))
                .collect(),
        ),
        Expr::Mul(v) => Expr::Mul(
            v.iter()
                .map(|x| replace_subexpr(x, target, replacement))
                .collect(),
        ),
        Expr::Pow(b, p) => Expr::Pow(
            Box::new(replace_subexpr(b, target, replacement)),
            Box::new(replace_subexpr(p, target, replacement)),
        ),
        Expr::Call(n, args) => Expr::Call(
            n.clone(),
            args.iter()
                .map(|a| replace_subexpr(a, target, replacement))
                .collect(),
        ),
        _ => e.clone(),
    }
}

/// Definite integral `∫_lo^hi expr d(var)`: exact FTC (with limits for `±inf`), Gaussian
/// improper integral pattern, and adaptive Simpson numerical fallback.
pub(crate) fn integrate_definite(expr: &Expr, var: &str, lo: &Expr, hi: &Expr) -> Option<Expr> {
    let lo_inf = *lo == Expr::inf() || *lo == Expr::neg(Expr::inf());
    let hi_inf = *hi == Expr::inf() || *hi == Expr::neg(Expr::inf());

    // Exact Gaussian improper integral `∫ e^(-a*x^2) dx`: `(-inf..inf) -> sqrt(pi/a)`, `(0..inf) -> sqrt(pi/a)/2`.
    if (lo_inf || hi_inf)
        && let Some(gauss) = integrate_gaussian_improper(expr, var, lo, hi)
    {
        return Some(gauss);
    }

    if let Some(anti) = integrate(expr, var) {
        let f_hi = if hi_inf {
            limit(&anti, var, hi)?
        } else {
            try_safe_subst(&anti, var, hi).or_else(|| limit(&anti, var, hi))?
        };
        let f_lo = if lo_inf {
            limit(&anti, var, lo)?
        } else {
            try_safe_subst(&anti, var, lo).or_else(|| limit(&anti, var, lo))?
        };
        if !f_hi.contains_var("inf") && !f_lo.contains_var("inf") {
            let diff_res = simplify(Expr::sub(f_hi, f_lo));
            if !diff_res.free_vars().is_empty()
                || diff_res.eval_const_complex().is_some_and(C64::is_finite)
            {
                return Some(diff_res);
            }
        }
    }
    if lo_inf || hi_inf {
        return None;
    }
    // Numeric fallback when bounds are real constants.
    let a = lo.eval_const_complex()?;
    let b = hi.eval_const_complex()?;
    if a.is_real() && b.is_real() {
        return numeric_integrate(expr, var, a.re, b.re).map(Expr::Float);
    }
    None
}

fn integrate_gaussian_improper(expr: &Expr, var: &str, lo: &Expr, hi: &Expr) -> Option<Expr> {
    let (scale, exp_arg) = match expr {
        Expr::Pow(b, e) if **b == Expr::euler_e() => (Expr::one(), (**e).clone()),
        Expr::Mul(fs) if fs.len() == 2 => match (&fs[0], &fs[1]) {
            (c, Expr::Pow(b, e)) | (Expr::Pow(b, e), c)
                if **b == Expr::euler_e() && !c.contains_var(var) =>
            {
                (c.clone(), (**e).clone())
            }
            _ => return None,
        },
        _ => return None,
    };
    let (a, b, c) = extract_quadratic(&exp_arg, var)?;
    if !b.is_zero() || !c.is_zero() || a.is_zero() {
        return None;
    }
    let av = a.eval_const_complex()?;
    if !av.is_real() || av.re >= 0.0 {
        return None;
    }
    let pos_a = simplify(Expr::neg(a));
    let full = simplify(Expr::mul(
        scale,
        Expr::pow(
            Expr::div(Expr::pi(), pos_a),
            Expr::Rat(Rat { num: 1, den: 2 }),
        ),
    ));
    if *lo == Expr::neg(Expr::inf()) && *hi == Expr::inf() {
        return Some(full);
    }
    if (lo.is_zero() && *hi == Expr::inf()) || (*lo == Expr::neg(Expr::inf()) && hi.is_zero()) {
        return Some(simplify(Expr::div(full, Expr::int(2))));
    }
    None
}

/// Adaptive Simpson numerical quadrature over `[a, b]`.
pub(crate) fn numeric_integrate(expr: &Expr, var: &str, a: f64, b: f64) -> Option<f64> {
    if !a.is_finite() || !b.is_finite() {
        return None;
    }
    if a == b {
        return Some(0.0);
    }
    let sign = if b < a { -1.0 } else { 1.0 };
    let (lo, hi) = if b < a { (b, a) } else { (a, b) };
    // Split into 8 initial subintervals to avoid missing oscillatory features.
    let n_init = 8usize;
    let h = (hi - lo) / (n_init as f64);
    let mut total = 0.0f64;
    for i in 0..n_init {
        let x0 = lo + (i as f64) * h;
        let x1 = if i + 1 == n_init {
            hi
        } else {
            lo + ((i + 1) as f64) * h
        };
        let mid = 0.5 * (x0 + x1);
        let fa = expr.eval_real(var, x0)?;
        let fm = expr.eval_real(var, mid)?;
        let fb = expr.eval_real(var, x1)?;
        let s = (x1 - x0) * (fa + 4.0 * fm + fb) / 6.0;
        total += adaptive_simpson(
            expr,
            var,
            x0,
            x1,
            fa,
            fm,
            fb,
            s,
            1e-10 / (n_init as f64),
            12,
        )?;
    }
    let res = sign * total;
    res.is_finite().then_some(res)
}

#[allow(clippy::too_many_arguments)]
fn adaptive_simpson(
    expr: &Expr,
    var: &str,
    a: f64,
    b: f64,
    fa: f64,
    fm: f64,
    fb: f64,
    whole: f64,
    tol: f64,
    depth: usize,
) -> Option<f64> {
    let m = 0.5 * (a + b);
    let lm = 0.5 * (a + m);
    let rm = 0.5 * (m + b);
    let flm = expr.eval_real(var, lm)?;
    let frm = expr.eval_real(var, rm)?;
    let left = (m - a) * (fa + 4.0 * flm + fm) / 6.0;
    let right = (b - m) * (fm + 4.0 * frm + fb) / 6.0;
    let delta = left + right - whole;
    if depth == 0 || math::abs(delta) <= 15.0 * tol {
        return Some(left + right + delta / 15.0);
    }
    let l_val = adaptive_simpson(expr, var, a, m, fa, flm, fm, left, 0.5 * tol, depth - 1)?;
    let r_val = adaptive_simpson(expr, var, m, b, fm, frm, fb, right, 0.5 * tol, depth - 1)?;
    Some(l_val + r_val)
}

// ---------------------------------------------------------------------------
// Limits (Direct, Cancellation, L'Hôpital, `1^inf`, `±inf`)
// ---------------------------------------------------------------------------

pub(crate) fn limit(expr: &Expr, var: &str, point: &Expr) -> Option<Expr> {
    limit_dir(expr, var, point, 0)
}

/// Directional limit (`dir > 0`: right `x -> pt+`, `dir < 0`: left `x -> pt-`, `dir == 0`: two-sided).
pub(crate) fn limit_dir(expr: &Expr, var: &str, point: &Expr, dir: i8) -> Option<Expr> {
    let s = simplify(expr.clone());
    if !s.contains_var(var) {
        return Some(s);
    }

    // Limit at `+inf` or `-inf`.
    let is_pos_inf = *point == Expr::inf();
    let is_neg_inf = *point == Expr::neg(Expr::inf());
    if is_pos_inf || is_neg_inf {
        return limit_at_inf(&s, var, is_neg_inf);
    }

    limit_finite(&s, var, point, dir, 0)
}

fn limit_finite(expr: &Expr, var: &str, point: &Expr, dir: i8, depth: usize) -> Option<Expr> {
    if depth > 6 {
        return None;
    }
    let s = simplify(expr.clone());
    // 1. Check direct substitution when denominator doesn't vanish.
    if let Some(val) = try_safe_subst(&s, var, point) {
        return Some(val);
    }

    // 1b. Directional one-sided `c / (x - x0)^k` or `abs(x - x0) / (x - x0)` handling.
    if dir != 0
        && let Some(pz) = point.eval_const_complex()
        && pz.is_real()
    {
        let x0 = pz.re;
        let eps = if dir > 0 { 1e-6 } else { -1e-6 };
        let eps2 = if dir > 0 { 1e-8 } else { -1e-8 };
        if let (Some(v1), Some(v2)) = (
            expr.eval_real(var, x0 + eps),
            expr.eval_real(var, x0 + eps2),
        ) {
            if math::abs(v2) > 1e6 && math::abs(v2) > 10.0 * math::abs(v1) {
                return Some(if v2 > 0.0 {
                    Expr::inf()
                } else {
                    Expr::neg(Expr::inf())
                });
            }
            if math::abs(v1 - v2) < 1e-4 * math::abs(v2).max(1.0) {
                if let Some(r) = Rat::from_f64_approx(v2, 1000)
                    && math::abs(v2 - r.as_f64()) < 1e-6
                {
                    return Some(Expr::Rat(r));
                }
                return Some(Expr::Float(v2));
            }
        }
    }

    // 2. Indeterminate power `f^g` (e.g. `1^inf`, `0^0`): `exp(limit(g * ln(f)))`
    if let Expr::Pow(base, exp) = &s {
        let log_form = Expr::mul((**exp).clone(), Expr::call("ln", vec![(**base).clone()]));
        if let Some(l) = limit_finite(&log_form, var, point, dir, depth + 1) {
            return Some(simplify(Expr::pow(Expr::euler_e(), l)));
        }
    }

    // 2b. Indeterminate `0 * inf` (e.g. `x * ln(x)` at `0`): rewrite `f * ln(g)` as `ln(g) / (1/f)`.
    if let Expr::Mul(ref fs) = s
        && fs.len() == 2
        && depth <= 3
    {
        for (log_f, other_f) in [(&fs[0], &fs[1]), (&fs[1], &fs[0])] {
            if matches!(log_f, Expr::Call(n, _) if n == "ln")
                && try_safe_subst(other_f, var, point).is_some_and(|v| v.is_zero())
            {
                let num = log_f.clone();
                let den = Expr::pow(other_f.clone(), Expr::int(-1));
                let dn = diff(&num, var);
                let dd = diff(&den, var);
                if !dd.is_zero()
                    && let Some(res) = limit_finite(&Expr::div(dn, dd), var, point, dir, depth + 1)
                {
                    return Some(res);
                }
            }
        }
    }

    // 3. Fraction `num / den` -> L'Hôpital's rule on `0/0`.
    let combined = poly::together_expr(s);
    let (num, den) = poly::split_fraction(&combined);
    if !den.is_one() {
        let n_at = try_safe_subst(&num, var, point);
        let d_at = try_safe_subst(&den, var, point);
        if let (Some(nv), Some(dv)) = (n_at, d_at) {
            if !dv.is_zero() {
                return Some(simplify(Expr::div(nv, dv)));
            }
            if nv.is_zero() && dv.is_zero() {
                let dn = diff(&num, var);
                let dd = diff(&den, var);
                if !dd.is_zero() {
                    return limit_finite(&Expr::div(dn, dd), var, point, dir, depth + 1);
                }
            }
        }
    }

    // 4. Numeric two-sided probe fallback when point is a real constant.
    if dir == 0
        && let Some(pz) = point.eval_const_complex()
        && pz.is_real()
    {
        let x0 = pz.re;
        let eps = 1e-6;
        let l_val = expr.eval_real(var, x0 - eps)?;
        let r_val = expr.eval_real(var, x0 + eps)?;
        let l_val2 = expr.eval_real(var, x0 - 1e-7)?;
        let r_val2 = expr.eval_real(var, x0 + 1e-7)?;
        if math::abs(l_val2 - r_val2) < 1e-4 * math::abs(l_val2).max(1.0)
            && math::abs(l_val - l_val2) < 1e-2 * math::abs(l_val2).max(1.0)
            && math::abs(r_val - r_val2) < 1e-2 * math::abs(r_val2).max(1.0)
        {
            let avg = 0.5 * (l_val2 + r_val2);
            if let Some(r) = Rat::from_f64_approx(avg, 1000)
                && math::abs(avg - r.as_f64()) < 1e-6
            {
                return Some(Expr::Rat(r));
            }
            return Some(Expr::Float(avg));
        }
    }
    None
}

fn limit_at_inf(expr: &Expr, var: &str, neg_inf: bool) -> Option<Expr> {
    let e = if neg_inf {
        expr.substitute(var, &Expr::neg(Expr::sym(var)))
    } else {
        expr.clone()
    };

    // Linearity over sums when every term has a finite limit at `+inf`.
    if let Expr::Add(ref terms) = e {
        let mut sum = Vec::with_capacity(terms.len());
        let mut all_ok = true;
        for t in terms {
            if let Some(lt) = limit_at_inf(t, var, false)
                && !lt.contains_var("inf")
            {
                sum.push(lt);
            } else {
                all_ok = false;
                break;
            }
        }
        if all_ok {
            return Some(simplify(Expr::Add(sum)));
        }
    }

    // Constant factor pull-out.
    if let Expr::Mul(ref fs) = e {
        let mut consts = Vec::new();
        let mut vars = Vec::new();
        for f in fs {
            if f.contains_var(var) {
                vars.push(f.clone());
            } else {
                consts.push(f.clone());
            }
        }
        if !consts.is_empty() && !vars.is_empty() {
            let inner = if vars.len() == 1 {
                vars.pop().unwrap_or(Expr::one())
            } else {
                Expr::Mul(vars)
            };
            if let Some(lv) = limit_at_inf(&inner, var, false) {
                if lv.is_zero() {
                    return Some(Expr::zero());
                }
                if !lv.contains_var("inf") {
                    return Some(simplify(Expr::mul(simplify(Expr::Mul(consts)), lv)));
                }
            }
        }
    }

    // Elementary calls at `+inf`: `atan(u)`, `exp(u)`, `ln(u)`.
    if let Expr::Call(ref name, ref args) = e
        && args.len() == 1
    {
        if name == "atan"
            && let Some(lu) = limit_at_inf(&args[0], var, false)
        {
            if lu == Expr::inf() {
                return Some(Expr::div(Expr::pi(), Expr::int(2)));
            }
            if lu == Expr::neg(Expr::inf()) {
                return Some(Expr::neg(Expr::div(Expr::pi(), Expr::int(2))));
            }
            return Some(Expr::call("atan", vec![lu]));
        }
        if name == "ln"
            && let Some(lu) = limit_at_inf(&args[0], var, false)
            && !lu.contains_var("inf")
            && !lu.is_zero()
        {
            return Some(Expr::call("ln", vec![lu]));
        }
    }

    // Exponential decay/growth `e^(a*x + b)` or `e^(-a*x^2)`:
    if let Expr::Pow(ref base, ref exp) = e
        && **base == Expr::euler_e()
        && let Some(le) = limit_at_inf(exp, var, false)
    {
        if le == Expr::neg(Expr::inf()) {
            return Some(Expr::zero());
        }
        if le == Expr::inf() {
            return Some(Expr::inf());
        }
        return Some(simplify(Expr::pow(Expr::euler_e(), le)));
    }

    // Dominance: `P(x) * e^(-a*x)` (`a > 0`) -> `0` at `+inf`.
    if let Expr::Mul(ref fs) = e
        && fs.iter().any(|f| {
            matches!(f, Expr::Pow(b, ex) if **b == Expr::euler_e()
                && limit_at_inf(ex, var, false) == Some(Expr::neg(Expr::inf())))
        })
        && fs.iter().all(|f| {
            matches!(f, Expr::Pow(b, _) if **b == Expr::euler_e())
                || poly::PolyQ::from_expr(&expand(f.clone()), var).is_some()
        })
    {
        return Some(Expr::zero());
    }

    // Classic `(1 + a/x)^(b*x) -> e^(a*b)` via `x -> 1/t` as `t -> 0+`.
    if let Expr::Pow(base, exp) = &e
        && base.contains_var(var)
        && exp.contains_var(var)
    {
        let t = String::from("__lim_t");
        let inv_t = Expr::pow(Expr::Sym(t.clone()), Expr::int(-1));
        let log_form = simplify(Expr::mul(
            exp.substitute(var, &inv_t),
            Expr::call("ln", vec![base.substitute(var, &inv_t)]),
        ));
        if let Some(l) = limit_finite(&log_form, &t, &Expr::zero(), 0, 0) {
            return Some(simplify(Expr::pow(Expr::euler_e(), l)));
        }
    }

    // Rational function `P(x) / Q(x)` at `+inf`: compare degrees and leading coefficients.
    let combined = poly::together_expr(e.clone());
    let (num, den) = poly::split_fraction(&combined);
    if let (Some(pn), Some(pd)) = (
        poly::PolyQ::from_expr(&expand(num), var),
        poly::PolyQ::from_expr(&expand(den), var),
    ) && !pd.is_zero()
    {
        if pn.is_zero() || pn.degree() < pd.degree() {
            return Some(Expr::zero());
        }
        if pn.degree() == pd.degree() {
            return pn.lc().div(pd.lc()).map(Expr::Rat);
        }
        let ratio = pn.lc().div(pd.lc())?;
        return Some(if ratio.is_neg() {
            Expr::neg(Expr::inf())
        } else {
            Expr::inf()
        });
    }

    // General substitution `x = 1/t` as `t -> 0+`.
    let t = String::from("__lim_t");
    let sub = e.substitute(var, &Expr::pow(Expr::Sym(t.clone()), Expr::int(-1)));
    limit_finite(&sub, &t, &Expr::zero(), 1, 0)
}

/// Evaluate `expr` at `var = point` ONLY if no subexpression divides by zero or evaluates `ln(0)`.
fn try_safe_subst(expr: &Expr, var: &str, point: &Expr) -> Option<Expr> {
    if !is_safe_at(expr, var, point) {
        return None;
    }
    Some(expr.substitute(var, point))
}

fn is_safe_at(expr: &Expr, var: &str, point: &Expr) -> bool {
    match expr {
        Expr::Rat(_) | Expr::Float(_) | Expr::Sym(_) => true,
        Expr::Add(v) | Expr::Mul(v) => v.iter().all(|x| is_safe_at(x, var, point)),
        Expr::Pow(b, e) => {
            if !is_safe_at(b, var, point) || !is_safe_at(e, var, point) {
                return false;
            }
            let bv = b.substitute(var, point);
            let ev = e.substitute(var, point);
            if bv.is_zero() {
                if let Some(v) = ev.as_f64() {
                    return v > 0.0;
                }
                return false;
            }
            true
        }
        Expr::Call(name, args) => {
            if !args.iter().all(|a| is_safe_at(a, var, point)) {
                return false;
            }
            if name == "ln" || name == "log10" || name == "log2" {
                let v = args[0].substitute(var, point);
                if v.is_zero() {
                    return false;
                }
            }
            true
        }
        _ => true,
    }
}

// ---------------------------------------------------------------------------
// Taylor / Maclaurin Series
// ---------------------------------------------------------------------------

pub(crate) fn taylor(expr: &Expr, var: &str, x0: &Expr, order: usize) -> Option<Expr> {
    let mut deriv = simplify(expr.clone());
    let mut terms = Vec::with_capacity(order + 1);
    let mut fact = 1i128;
    let dx = if x0.is_zero() {
        Expr::sym(var)
    } else {
        Expr::sub(Expr::sym(var), x0.clone())
    };
    for k in 0..=order {
        if k > 0 {
            fact = fact.checked_mul(k as i128)?;
        }
        let coeff = try_safe_subst(&deriv, var, x0)?;
        if !coeff.is_zero() {
            let scaled = simplify(Expr::div(coeff, Expr::int(fact)));
            let term = if k == 0 {
                scaled
            } else if k == 1 {
                Expr::mul(scaled, dx.clone())
            } else {
                Expr::mul(scaled, Expr::pow(dx.clone(), Expr::int(k as i128)))
            };
            terms.push(term);
        }
        if k < order {
            deriv = diff(&deriv, var);
        }
    }
    if terms.is_empty() {
        Some(Expr::zero())
    } else {
        Some(simplify(Expr::Add(terms)))
    }
}

// ---------------------------------------------------------------------------
// Finite & Symbolic Summations / Products (`sigma`, `prodseq`)
// ---------------------------------------------------------------------------

pub(crate) fn summation(expr: &Expr, var: &str, lo: &Expr, hi: &Expr) -> Option<Expr> {
    if let (Some(a), Some(b)) = (lo.as_int(), hi.as_int()) {
        if b < a {
            return Some(Expr::zero());
        }
        if b - a > 10_000 {
            return None;
        }
        let mut acc = Expr::zero();
        for k in a..=b {
            let term = expr.substitute(var, &Expr::int(k));
            acc = Expr::add(acc, term);
            if acc.node_count() > MAX_CAS_NODES {
                return None;
            }
        }
        return Some(simplify(acc));
    }
    // Closed-form Faulhaber sum for polynomials in `var` starting at 0 or 1 with symbolic `hi`.
    if let Some(a) = lo.as_int()
        && (a == 0 || a == 1)
        && let Some(p) = poly::PolyQ::from_expr(&expand(expr.clone()), var)
        && p.degree() <= 4
    {
        let n = hi.clone();
        let mut total = Expr::zero();
        for (deg, &c) in p.coeffs.iter().enumerate() {
            if c.is_zero() {
                continue;
            }
            let power_sum = match deg {
                0 => {
                    if a == 0 {
                        Expr::add(n.clone(), Expr::one())
                    } else {
                        n.clone()
                    }
                }
                1 => Expr::div(
                    Expr::mul(n.clone(), Expr::add(n.clone(), Expr::one())),
                    Expr::int(2),
                ),
                2 => Expr::div(
                    Expr::mul(
                        n.clone(),
                        Expr::mul(
                            Expr::add(n.clone(), Expr::one()),
                            Expr::add(Expr::mul(Expr::int(2), n.clone()), Expr::one()),
                        ),
                    ),
                    Expr::int(6),
                ),
                3 => Expr::div(
                    Expr::mul(
                        Expr::pow(n.clone(), Expr::int(2)),
                        Expr::pow(Expr::add(n.clone(), Expr::one()), Expr::int(2)),
                    ),
                    Expr::int(4),
                ),
                4 => Expr::div(
                    Expr::mul(
                        n.clone(),
                        Expr::mul(
                            Expr::add(n.clone(), Expr::one()),
                            Expr::mul(
                                Expr::add(Expr::mul(Expr::int(2), n.clone()), Expr::one()),
                                Expr::sub(
                                    Expr::add(
                                        Expr::mul(Expr::int(3), Expr::pow(n.clone(), Expr::int(2))),
                                        Expr::mul(Expr::int(3), n.clone()),
                                    ),
                                    Expr::one(),
                                ),
                            ),
                        ),
                    ),
                    Expr::int(30),
                ),
                _ => return None,
            };
            total = Expr::add(total, Expr::mul(Expr::Rat(c), power_sum));
        }
        return Some(simplify(total));
    }
    None
}

pub(crate) fn product_seq(expr: &Expr, var: &str, lo: &Expr, hi: &Expr) -> Option<Expr> {
    let (a, b) = (lo.as_int()?, hi.as_int()?);
    if b < a {
        return Some(Expr::one());
    }
    if b - a > 1_000 {
        return None;
    }
    let mut acc = Expr::one();
    for k in a..=b {
        let term = expr.substitute(var, &Expr::int(k));
        acc = Expr::mul(acc, term);
        if acc.node_count() > MAX_CAS_NODES {
            return None;
        }
    }
    Some(simplify(acc))
}

// ---------------------------------------------------------------------------
// Equation, System, Numeric & ODE Solvers
// ---------------------------------------------------------------------------

fn eq_to_zero_expr(eq: &Expr) -> Expr {
    match eq {
        Expr::Eq(l, r) => simplify(Expr::sub((**l).clone(), (**r).clone())),
        other => simplify(other.clone()),
    }
}

/// Solve a single equation `eq` (or `expr = 0`) for `var`.
pub(crate) fn solve_single(eq: &Expr, var: &str) -> Option<Expr> {
    let f = eq_to_zero_expr(eq);
    // Clear denominators if `f` is a rational expression `N/D = 0` -> solve `N = 0`.
    let combined = poly::together_expr(f.clone());
    let (num, den) = poly::split_fraction(&combined);
    let target = if !den.is_one() { num } else { f };

    // 1. Symbolic linear `a*x + b = 0 -> x = -b/a`.
    if let Some((a, b)) = extract_linear(&target, var)
        && !a.is_zero()
    {
        let sol = simplify(Expr::div(Expr::neg(b), a));
        return Some(Expr::Solutions(vec![Expr::Eq(
            Box::new(Expr::sym(var)),
            Box::new(sol),
        )]));
    }

    // 2. Symbolic quadratic `a*x^2 + b*x + c = 0`.
    if let Some((a, b, c)) = extract_quadratic(&target, var)
        && !a.is_zero()
    {
        let disc = simplify(Expr::sub(
            Expr::pow(b.clone(), Expr::int(2)),
            Expr::mul(Expr::int(4), Expr::mul(a.clone(), c)),
        ));
        let two_a = simplify(Expr::mul(Expr::int(2), a));
        if disc.is_zero() {
            let r = simplify(Expr::div(Expr::neg(b), two_a));
            return Some(Expr::Solutions(vec![Expr::Eq(
                Box::new(Expr::sym(var)),
                Box::new(r),
            )]));
        }
        let sqrt_d = simplify(Expr::pow(disc, Expr::Rat(Rat { num: 1, den: 2 })));
        let r1 = simplify(Expr::div(
            Expr::sub(Expr::neg(b.clone()), sqrt_d.clone()),
            two_a.clone(),
        ));
        let r2 = simplify(Expr::div(Expr::add(Expr::neg(b), sqrt_d), two_a));
        let mut sols = vec![
            Expr::Eq(Box::new(Expr::sym(var)), Box::new(r1)),
            Expr::Eq(Box::new(Expr::sym(var)), Box::new(r2)),
        ];
        sols.dedup();
        return Some(Expr::Solutions(sols));
    }

    // 3. Univariate rational polynomial of any degree via `poly_roots_q`.
    if let Some(p) = poly::PolyQ::from_expr(&expand(target.clone()), var)
        && p.degree() >= 1
        && let Some(roots) = poly::poly_roots_q(&p)
    {
        let mut sols: Vec<Expr> = Vec::new();
        for r in roots {
            let eq_sol = Expr::Eq(Box::new(Expr::sym(var)), Box::new(r));
            if !sols.contains(&eq_sol) {
                sols.push(eq_sol);
            }
        }
        return Some(Expr::Solutions(sols));
    }

    // 4. Isolatable transcendental / radical equations (`e^u = c`, `ln(u) = c`, `sin(u) = c`, `sqrt(u) = c`).
    if let Some(sols) = solve_isolatable(eq, var, 0) {
        let eqs: Vec<Expr> = sols
            .into_iter()
            .map(|r| Expr::Eq(Box::new(Expr::sym(var)), Box::new(simplify(r))))
            .collect();
        return Some(Expr::Solutions(eqs));
    }

    // 5. Numeric fallback for univariate real equations without extra free parameters.
    let mut fvars = target.free_vars();
    fvars.remove(var);
    if fvars.is_empty()
        && let Some(root) = nsolve(eq, var, 1.0).or_else(|| nsolve(eq, var, -1.0))
    {
        return Some(Expr::Solutions(vec![Expr::Eq(
            Box::new(Expr::sym(var)),
            Box::new(Expr::Float(root)),
        )]));
    }
    None
}

fn solve_isolatable(eq: &Expr, var: &str, depth: usize) -> Option<Vec<Expr>> {
    if depth >= 6 {
        return None;
    }
    let (mut lhs, mut rhs) = match eq {
        Expr::Eq(l, r) => ((**l).clone(), (**r).clone()),
        other => (other.clone(), Expr::zero()),
    };
    if !lhs.contains_var(var) && rhs.contains_var(var) {
        core::mem::swap(&mut lhs, &mut rhs);
    }
    if rhs.contains_var(var) {
        lhs = simplify(Expr::sub(lhs, rhs));
        rhs = Expr::zero();
    }
    // Peel additive constants: `f(x) + c = rhs -> f(x) = rhs - c`
    if let Expr::Add(terms) = lhs.clone() {
        let mut v_terms = Vec::new();
        let mut c_terms = Vec::new();
        for t in terms {
            if t.contains_var(var) {
                v_terms.push(t);
            } else {
                c_terms.push(t);
            }
        }
        if !c_terms.is_empty() && !v_terms.is_empty() {
            let new_lhs = simplify(Expr::Add(v_terms));
            let new_rhs = simplify(Expr::sub(rhs, Expr::Add(c_terms)));
            return solve_isolatable(
                &Expr::Eq(Box::new(new_lhs), Box::new(new_rhs)),
                var,
                depth + 1,
            );
        }
    }
    // Peel multiplicative constants: `c * f(x) = rhs -> f(x) = rhs / c`
    if let Expr::Mul(factors) = lhs.clone() {
        let mut v_facs = Vec::new();
        let mut c_facs = Vec::new();
        for f in factors {
            if f.contains_var(var) {
                v_facs.push(f);
            } else {
                c_facs.push(f);
            }
        }
        if !c_facs.is_empty() && !v_facs.is_empty() {
            let new_lhs = simplify(Expr::Mul(v_facs));
            let new_rhs = simplify(Expr::div(rhs, Expr::Mul(c_facs)));
            return solve_isolatable(
                &Expr::Eq(Box::new(new_lhs), Box::new(new_rhs)),
                var,
                depth + 1,
            );
        }
    }

    if matches!(&lhs, Expr::Sym(s) if s == var) {
        return Some(vec![rhs]);
    }

    // Power `b^u = rhs` or `u^k = rhs`
    if let Expr::Pow(base, exp) = lhs {
        if !base.contains_var(var) && exp.contains_var(var) {
            let target_u = if *base == Expr::euler_e() {
                Expr::call("ln", vec![rhs])
            } else {
                Expr::div(Expr::call("ln", vec![rhs]), Expr::call("ln", vec![*base]))
            };
            return solve_isolatable(&Expr::Eq(exp, Box::new(target_u)), var, depth + 1);
        }
        if base.contains_var(var) && !exp.contains_var(var) {
            if *exp == Expr::Rat(Rat { num: 1, den: 2 }) {
                let sq = simplify(Expr::pow(rhs, Expr::int(2)));
                return solve_isolatable(&Expr::Eq(base, Box::new(sq)), var, depth + 1);
            }
            if let Some(k) = exp.as_int()
                && k != 0
            {
                let inv_k = Expr::Rat(Rat::new(1, k)?);
                let root = simplify(Expr::pow(rhs, inv_k));
                let mut out = solve_isolatable(
                    &Expr::Eq(base.clone(), Box::new(root.clone())),
                    var,
                    depth + 1,
                )?;
                if k % 2 == 0
                    && !root.is_zero()
                    && let Some(mut neg_sols) =
                        solve_isolatable(&Expr::Eq(base, Box::new(Expr::neg(root))), var, depth + 1)
                {
                    out.append(&mut neg_sols);
                }
                return Some(out);
            }
        }
        return None;
    }

    // Unary invertible function `fn(u) = rhs`
    if let Expr::Call(name, args) = lhs
        && args.len() == 1
    {
        let inv_rhs = match name.as_str() {
            "ln" => Some(Expr::pow(Expr::euler_e(), rhs)),
            "exp" => Some(Expr::call("ln", vec![rhs])),
            "sin" => Some(exact_asin(&rhs)),
            "cos" => Some(exact_acos(&rhs)),
            "tan" => Some(exact_atan(&rhs)),
            "asin" => Some(Expr::call("sin", vec![rhs])),
            "acos" => Some(Expr::call("cos", vec![rhs])),
            "atan" => Some(Expr::call("tan", vec![rhs])),
            "sinh" => Some(Expr::call("asinh", vec![rhs])),
            "cosh" => Some(Expr::call("acosh", vec![rhs])),
            "tanh" => Some(Expr::call("atanh", vec![rhs])),
            "sqrt" => Some(Expr::pow(rhs, Expr::int(2))),
            _ => None,
        }?;
        return solve_isolatable(
            &Expr::Eq(Box::new(args[0].clone()), Box::new(inv_rhs)),
            var,
            depth + 1,
        );
    }
    None
}

fn exact_asin(v: &Expr) -> Expr {
    if v.is_zero() {
        return Expr::zero();
    }
    if v.is_one() {
        return Expr::div(Expr::pi(), Expr::int(2));
    }
    if v.is_neg_one() {
        return Expr::neg(Expr::div(Expr::pi(), Expr::int(2)));
    }
    if *v == Expr::Rat(Rat { num: 1, den: 2 }) {
        return Expr::div(Expr::pi(), Expr::int(6));
    }
    if *v == Expr::Rat(Rat { num: -1, den: 2 }) {
        return Expr::neg(Expr::div(Expr::pi(), Expr::int(6)));
    }
    Expr::call("asin", vec![v.clone()])
}

fn exact_acos(v: &Expr) -> Expr {
    if v.is_one() {
        return Expr::zero();
    }
    if v.is_zero() {
        return Expr::div(Expr::pi(), Expr::int(2));
    }
    if v.is_neg_one() {
        return Expr::pi();
    }
    if *v == Expr::Rat(Rat { num: 1, den: 2 }) {
        return Expr::div(Expr::pi(), Expr::int(3));
    }
    Expr::call("acos", vec![v.clone()])
}

fn exact_atan(v: &Expr) -> Expr {
    if v.is_zero() {
        return Expr::zero();
    }
    if v.is_one() {
        return Expr::div(Expr::pi(), Expr::int(4));
    }
    if v.is_neg_one() {
        return Expr::neg(Expr::div(Expr::pi(), Expr::int(4)));
    }
    Expr::call("atan", vec![v.clone()])
}

/// Solve a linear system `[eq1, eq2, ...]` for `[x1, x2, ...]` exactly over `Expr`.
pub(crate) fn solve_linear_system_eqs(eqs: &[Expr], vars: &[String]) -> Option<Expr> {
    let m = eqs.len();
    let n = vars.len();
    if m == 0 || n == 0 || m != n || n > 12 {
        return None;
    }
    let var_set: BTreeSet<&str> = vars.iter().map(String::as_str).collect();
    let mut mat = vec![vec![Expr::zero(); n]; n];
    let mut rhs = vec![Expr::zero(); n];

    for (row, eq) in eqs.iter().enumerate() {
        let f = expand(eq_to_zero_expr(eq));
        let terms = match f {
            Expr::Add(ts) => ts,
            other => vec![other],
        };
        for t in terms {
            // Check which variables from `vars` appear in `t`.
            let mut found_idx: Option<usize> = None;
            let mut coeff = t.clone();
            for (col, v) in vars.iter().enumerate() {
                if !t.contains_var(v) {
                    continue;
                }
                if found_idx.is_some() {
                    return None; // Nonlinear product `x*y`
                }
                // Extract linear coefficient of `v` in `t`.
                let (a, b) = extract_linear(&t, v)?;
                if !b.is_zero() || a.free_vars().iter().any(|fv| var_set.contains(fv.as_str())) {
                    return None;
                }
                found_idx = Some(col);
                coeff = a;
            }
            if let Some(col) = found_idx {
                mat[row][col] = simplify(Expr::add(mat[row][col].clone(), coeff));
            } else {
                rhs[row] = simplify(Expr::sub(rhs[row].clone(), t));
            }
        }
    }

    let sols = linalg::solve_matrix_vec(&mat, &rhs)?;
    let out: Vec<Expr> = vars
        .iter()
        .zip(sols)
        .map(|(v, val)| Expr::Eq(Box::new(Expr::sym(v)), Box::new(simplify(val))))
        .collect();
    Some(Expr::Solutions(out))
}

/// High-precision Newton-Raphson + damped secant numerical root solver (`nsolve`).
pub(crate) fn nsolve(eq: &Expr, var: &str, x0: f64) -> Option<f64> {
    if !x0.is_finite() {
        return None;
    }
    let f = eq_to_zero_expr(eq);
    let df = diff(&f, var);
    let mut x = x0;
    for _ in 0..80 {
        let fx = f.eval_real(var, x)?;
        if math::abs(fx) < 1e-12 {
            return Some(if math::abs(x) < 1e-13 { 0.0 } else { x });
        }
        let mut dfx = df.eval_real(var, x).unwrap_or(f64::NAN);
        if !dfx.is_finite() || math::abs(dfx) < 1e-14 {
            let h = 1e-7 * math::abs(x).max(1.0);
            let fp = f.eval_real(var, x + h)?;
            let fm = f.eval_real(var, x - h)?;
            dfx = (fp - fm) / (2.0 * h);
        }
        if !dfx.is_finite() || math::abs(dfx) < 1e-15 {
            break;
        }
        let step = fx / dfx;
        let next = x - step;
        if !next.is_finite() {
            break;
        }
        x = next;
        if math::abs(step) < 1e-13 * math::abs(x).max(1.0) {
            let chk = f.eval_real(var, x)?;
            if math::abs(chk) < 1e-9 {
                return Some(if math::abs(x) < 1e-13 { 0.0 } else { x });
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Ordinary Differential Equation Solver (`dsolve` / `ode`)
// ---------------------------------------------------------------------------

/// Solve 1st-order linear (`a*y' + b*y = q`) and 2nd-order constant-coefficient
/// homogeneous (`a*y'' + b*y' + c*y = 0`) ODEs symbolically.
pub(crate) fn dsolve(eq: &Expr, y: &str, x: &str) -> Option<Expr> {
    let f = expand(eq_to_zero_expr(eq));
    let yp = format!("{y}'");
    let ypp = format!("{y}''");

    let has_ypp = f.contains_var(&ypp);
    let has_yp = f.contains_var(&yp);

    // Extract linear coefficients in `(y'', y', y)` with remaining `q(x)`.
    let terms = match f {
        Expr::Add(ts) => ts,
        other => vec![other],
    };
    let mut c2 = Expr::zero();
    let mut c1 = Expr::zero();
    let mut c0 = Expr::zero();
    let mut rem = Expr::zero();

    for t in terms {
        let h2 = t.contains_var(&ypp);
        let h1 = t.contains_var(&yp);
        let h0 = t.contains_var(y);
        let count = usize::from(h2) + usize::from(h1) + usize::from(h0);
        if count > 1 {
            return None; // Nonlinear coupling
        }
        if h2 {
            let (a, b) = extract_linear(&t, &ypp)?;
            if !b.is_zero() {
                return None;
            }
            c2 = simplify(Expr::add(c2, a));
        } else if h1 {
            let (a, b) = extract_linear(&t, &yp)?;
            if !b.is_zero() {
                return None;
            }
            c1 = simplify(Expr::add(c1, a));
        } else if h0 {
            let (a, b) = extract_linear(&t, y)?;
            if !b.is_zero() {
                return None;
            }
            c0 = simplify(Expr::add(c0, a));
        } else {
            rem = simplify(Expr::add(rem, t));
        }
    }

    // 2nd-order constant-coefficient (homogeneous AND non-homogeneous via Variation of Parameters).
    if has_ypp && !c2.is_zero() {
        if c2.contains_var(x) || c1.contains_var(x) || c0.contains_var(x) {
            return None;
        }
        let disc = simplify(Expr::sub(
            Expr::pow(c1.clone(), Expr::int(2)),
            Expr::mul(Expr::int(4), Expr::mul(c2.clone(), c0)),
        ));
        let two_a = simplify(Expr::mul(Expr::int(2), c2.clone()));
        let alpha = simplify(Expr::div(Expr::neg(c1), two_a.clone()));
        let x_sym = Expr::sym(x);
        let c1_sym = Expr::sym("C1");
        let c2_sym = Expr::sym("C2");

        let (y1, y2) = if disc.is_zero() {
            let exp_a = Expr::pow(Expr::euler_e(), Expr::mul(alpha, x_sym.clone()));
            (exp_a.clone(), simplify(Expr::mul(x_sym, exp_a)))
        } else {
            let dz = disc.eval_const_complex()?;
            if !dz.is_real() {
                return None;
            }
            if dz.re > 0.0 {
                let sd = simplify(Expr::pow(disc, Expr::Rat(Rat { num: 1, den: 2 })));
                let r1 = simplify(Expr::add(
                    alpha.clone(),
                    Expr::div(sd.clone(), two_a.clone()),
                ));
                let r2 = simplify(Expr::sub(alpha, Expr::div(sd, two_a)));
                (
                    Expr::pow(Expr::euler_e(), Expr::mul(r1, x_sym.clone())),
                    Expr::pow(Expr::euler_e(), Expr::mul(r2, x_sym)),
                )
            } else {
                let beta = simplify(Expr::div(
                    Expr::pow(Expr::neg(disc), Expr::Rat(Rat { num: 1, den: 2 })),
                    two_a,
                ));
                let bx = simplify(Expr::mul(beta, x_sym.clone()));
                if alpha.is_zero() {
                    (
                        Expr::call("cos", vec![bx.clone()]),
                        Expr::call("sin", vec![bx]),
                    )
                } else {
                    let exp_a = Expr::pow(Expr::euler_e(), Expr::mul(alpha, x_sym));
                    (
                        simplify(Expr::mul(
                            exp_a.clone(),
                            Expr::call("cos", vec![bx.clone()]),
                        )),
                        simplify(Expr::mul(exp_a, Expr::call("sin", vec![bx]))),
                    )
                }
            }
        };

        let yh = simplify(Expr::add(
            Expr::mul(c1_sym, y1.clone()),
            Expr::mul(c2_sym, y2.clone()),
        ));
        if rem.is_zero() {
            return Some(Expr::Eq(Box::new(Expr::sym(y)), Box::new(yh)));
        }
        // Variation of Parameters for `c2*y'' + c1*y' + c0*y = g(x)` where `g = -rem`:
        let g = simplify(Expr::div(Expr::neg(rem), c2));
        let w = super::trigsimp(simplify(Expr::sub(
            Expr::mul(y1.clone(), diff(&y2, x)),
            Expr::mul(diff(&y1, x), y2.clone()),
        )));
        if w.is_zero() {
            return None;
        }
        let u1_prime = simplify(Expr::neg(Expr::div(
            Expr::mul(y2.clone(), g.clone()),
            w.clone(),
        )));
        let u2_prime = simplify(Expr::div(Expr::mul(y1.clone(), g), w));
        let u1 = integrate(&u1_prime, x)?;
        let u2 = integrate(&u2_prime, x)?;
        let yp_sol = simplify(Expr::add(Expr::mul(u1, y1), Expr::mul(u2, y2)));
        return Some(Expr::Eq(
            Box::new(Expr::sym(y)),
            Box::new(simplify(Expr::add(yh, yp_sol))),
        ));
    }

    // 1st-order linear: `c1*y' + c0*y + rem = 0` -> `y' + p(x)*y = q(x)`
    if has_yp && !has_ypp && !c1.is_zero() {
        let p = simplify(Expr::div(c0, c1.clone()));
        let q = simplify(Expr::div(Expr::neg(rem), c1));
        let int_p = integrate(&p, x)?;
        let mu = simplify(Expr::pow(Expr::euler_e(), int_p.clone()));
        let inv_mu = simplify(Expr::pow(Expr::euler_e(), Expr::neg(int_p)));
        let rhs_int = if q.is_zero() {
            Expr::zero()
        } else {
            integrate(&simplify(Expr::mul(mu, q)), x)?
        };
        let sol = simplify(Expr::mul(inv_mu, Expr::add(rhs_int, Expr::sym("C1"))));
        return Some(Expr::Eq(Box::new(Expr::sym(y)), Box::new(sol)));
    }

    None
}

// ---------------------------------------------------------------------------
// Nonlinear 2-Variable System Substitution Solver
// ---------------------------------------------------------------------------

/// Solve a system of equations: tries exact linear solver first, then 2-variable
/// substitution elimination (`solve([x^2 + y = 5, x + y = 3], [x, y])`).
pub(crate) fn solve_system_eqs(eqs: &[Expr], vars: &[String]) -> Option<Expr> {
    if let Some(lin) = solve_linear_system_eqs(eqs, vars) {
        return Some(lin);
    }
    if eqs.len() != 2 || vars.len() != 2 {
        return None;
    }
    let (v0, v1) = (&vars[0], &vars[1]);
    // Try isolating one variable linearly in either equation and substituting into the other.
    for (eq_idx, other_idx) in [(0usize, 1usize), (1, 0)] {
        let f_lin = eq_to_zero_expr(&eqs[eq_idx]);
        let f_other = eq_to_zero_expr(&eqs[other_idx]);
        for (iso_v, rem_v) in [(v1, v0), (v0, v1)] {
            if let Some((a, b)) = extract_linear(&f_lin, iso_v)
                && !a.is_zero()
                && !a.contains_var(iso_v)
                && !b.contains_var(iso_v)
            {
                let iso_expr = simplify(Expr::div(Expr::neg(b), a));
                let reduced = simplify(f_other.substitute(iso_v, &iso_expr));
                let Some(Expr::Solutions(sols)) = solve_single(&reduced, rem_v) else {
                    continue;
                };
                let mut pairs = Vec::new();
                for s in sols {
                    if let Expr::Eq(_, val) = s {
                        let iso_val = simplify(iso_expr.substitute(rem_v, &val));
                        let pair = if rem_v == v0 {
                            Expr::Vec(vec![*val, iso_val])
                        } else {
                            Expr::Vec(vec![iso_val, *val])
                        };
                        if !pairs.contains(&pair) {
                            pairs.push(pair);
                        }
                    }
                }
                if !pairs.is_empty() {
                    return Some(Expr::Vec(pairs));
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Symbolic Laplace & Inverse Laplace Transform
// ---------------------------------------------------------------------------

/// Symbolic unilateral Laplace transform `L{f(t)}(s)`.
pub(crate) fn laplace(expr: &Expr, t: &str, s: &str) -> Option<Expr> {
    laplace_rec(&simplify(expr.clone()), t, s, 0).map(simplify)
}

fn laplace_rec(expr: &Expr, t: &str, s: &str, depth: usize) -> Option<Expr> {
    if depth >= 8 {
        return None;
    }
    let s_sym = Expr::sym(s);
    if !expr.contains_var(t) {
        return Some(Expr::div(expr.clone(), s_sym));
    }
    if let Expr::Add(terms) = expr {
        let mut out = Vec::with_capacity(terms.len());
        for term in terms {
            out.push(laplace_rec(term, t, s, depth + 1)?);
        }
        return Some(simplify(Expr::Add(out)));
    }
    if let Expr::Mul(factors) = expr {
        let mut consts = Vec::new();
        let mut vars = Vec::new();
        for f in factors {
            if f.contains_var(t) {
                vars.push(f.clone());
            } else {
                consts.push(f.clone());
            }
        }
        if !consts.is_empty() && !vars.is_empty() {
            let inner = if vars.len() == 1 {
                vars.pop().unwrap_or(Expr::one())
            } else {
                Expr::Mul(vars)
            };
            return Some(Expr::mul(
                simplify(Expr::Mul(consts)),
                laplace_rec(&inner, t, s, depth + 1)?,
            ));
        }
        // Frequency shift: `e^(a*t) * g(t) -> G(s - a)`
        for (idx, f) in factors.iter().enumerate() {
            if let Expr::Pow(b, e) = f
                && **b == Expr::euler_e()
                && let Some((a, c)) = extract_linear(e, t)
                && !a.is_zero()
            {
                let mut rest = factors.clone();
                rest.remove(idx);
                let g = if rest.len() == 1 {
                    rest.pop().unwrap_or(Expr::one())
                } else {
                    Expr::Mul(rest)
                };
                let big_g = laplace_rec(&g, t, s, depth + 1)?;
                let shifted = big_g.substitute(s, &Expr::sub(s_sym, a));
                return Some(if c.is_zero() {
                    shifted
                } else {
                    Expr::mul(Expr::pow(Expr::euler_e(), c), shifted)
                });
            }
        }
        // Frequency differentiation: `t^n * g(t) -> (-1)^n * d^n/ds^n G(s)` (`1 <= n <= 4`)
        for (idx, f) in factors.iter().enumerate() {
            if let Some(n) = extract_var_nonneg_int_power(f, t)
                && (1..=4).contains(&n)
            {
                let mut rest = factors.clone();
                rest.remove(idx);
                let g = if rest.len() == 1 {
                    rest.pop().unwrap_or(Expr::one())
                } else {
                    Expr::Mul(rest)
                };
                let big_g = laplace_rec(&g, t, s, depth + 1)?;
                let d_g = diff_n(&big_g, s, n as usize);
                let sign = if n % 2 == 0 { 1 } else { -1 };
                return Some(simplify(Expr::mul(Expr::int(sign), d_g)));
            }
        }
    }
    // `t` or `t^n` -> `n! / s^(n+1)`
    if let Some(n) = extract_var_nonneg_int_power(expr, t)
        && (1..=12).contains(&n)
    {
        let mut fact = 1i128;
        for k in 2..=n {
            fact = fact.checked_mul(k)?;
        }
        return Some(Expr::div(
            Expr::int(fact),
            Expr::pow(s_sym, Expr::int(n + 1)),
        ));
    }
    // `e^(a*t + c)` -> `e^c / (s - a)`
    if let Expr::Pow(b, e) = expr
        && **b == Expr::euler_e()
        && let Some((a, c)) = extract_linear(e, t)
    {
        let base_t = Expr::div(Expr::one(), Expr::sub(s_sym, a));
        return Some(if c.is_zero() {
            base_t
        } else {
            Expr::mul(Expr::pow(Expr::euler_e(), c), base_t)
        });
    }
    // `sin(w*t)`, `cos(w*t)`, `sinh(w*t)`, `cosh(w*t)`
    if let Expr::Call(name, args) = expr
        && args.len() == 1
        && let Some((w, phi)) = extract_linear(&args[0], t)
        && phi.is_zero()
        && !w.is_zero()
    {
        let s2 = Expr::pow(s_sym.clone(), Expr::int(2));
        let w2 = Expr::pow(w.clone(), Expr::int(2));
        return match name.as_str() {
            "sin" => Some(Expr::div(w, Expr::add(s2, w2))),
            "cos" => Some(Expr::div(s_sym, Expr::add(s2, w2))),
            "sinh" => Some(Expr::div(w, Expr::sub(s2, w2))),
            "cosh" => Some(Expr::div(s_sym, Expr::sub(s2, w2))),
            _ => None,
        };
    }
    // Try expanding `expr` once if not yet matched.
    let exp_e = expand(expr.clone());
    if exp_e != *expr {
        return laplace_rec(&exp_e, t, s, depth + 1);
    }
    None
}

/// Symbolic inverse Laplace transform `L^-1{F(s)}(t)` for rational functions via partial fractions.
pub(crate) fn ilaplace(expr: &Expr, s: &str, t: &str) -> Option<Expr> {
    let decomposed = poly::apart_expr(expr, s).unwrap_or_else(|| simplify(expr.clone()));
    ilaplace_rec(&decomposed, s, t, 0).map(simplify)
}

fn ilaplace_rec(expr: &Expr, s: &str, t: &str, depth: usize) -> Option<Expr> {
    if depth >= 8 {
        return None;
    }
    if expr.is_zero() {
        return Some(Expr::zero());
    }
    if let Expr::Add(terms) = expr {
        let mut out = Vec::with_capacity(terms.len());
        for term in terms {
            out.push(ilaplace_rec(term, s, t, depth + 1)?);
        }
        return Some(simplify(Expr::Add(out)));
    }
    let (num, den) = poly::split_fraction(expr);
    let t_sym = Expr::sym(t);

    // Case 1: `c / (a*s + b)^k` -> `(c / a^k) * t^(k-1) / (k-1)! * e^(-b/a * t)`
    let (den_base, power_k) = match &den {
        Expr::Pow(b, e) if e.as_int().is_some_and(|k| (1..=8).contains(&k)) => {
            ((**b).clone(), e.as_int().unwrap_or(1) as usize)
        }
        other => (other.clone(), 1usize),
    };
    if !num.contains_var(s)
        && let Some((a, b)) = extract_linear(&den_base, s)
        && !a.is_zero()
    {
        let mut fact = 1i128;
        for j in 2..power_k {
            fact *= j as i128;
        }
        let coeff = simplify(Expr::div(
            num,
            Expr::mul(
                Expr::pow(a.clone(), Expr::int(power_k as i128)),
                Expr::int(fact),
            ),
        ));
        let shift = simplify(Expr::div(Expr::neg(b), a));
        let mut term = coeff;
        if power_k > 1 {
            term = Expr::mul(
                term,
                Expr::pow(t_sym.clone(), Expr::int((power_k - 1) as i128)),
            );
        }
        if !shift.is_zero() {
            term = Expr::mul(term, Expr::pow(Expr::euler_e(), Expr::mul(shift, t_sym)));
        }
        return Some(simplify(term));
    }

    // Case 2: `(A*s + B) / (a*s^2 + b*s + c)` -> complete the square `(s - alpha)^2 + w^2`
    if power_k == 1
        && let Some((big_a, big_b)) = extract_linear(&num, s)
        && let Some((a, b, c)) = extract_quadratic(&den_base, s)
        && !a.is_zero()
    {
        let big_a = simplify(Expr::div(big_a, a.clone()));
        let big_b = simplify(Expr::div(big_b, a.clone()));
        let b_norm = simplify(Expr::div(b, a.clone()));
        let c_norm = simplify(Expr::div(c, a));
        // `s^2 + b_norm*s + c_norm = (s - alpha)^2 + w2` where `alpha = -b_norm/2`
        let alpha = simplify(Expr::div(Expr::neg(b_norm), Expr::int(2)));
        let w2 = simplify(Expr::sub(c_norm, Expr::pow(alpha.clone(), Expr::int(2))));
        let w2v = w2.eval_const_complex()?;
        if !w2v.is_real() {
            return None;
        }
        // `A*s + B = A*(s - alpha) + (B + A*alpha)`
        let sin_coeff_num = simplify(Expr::add(big_b, Expr::mul(big_a.clone(), alpha.clone())));
        let osc = if w2v.re > 0.0 {
            let w = simplify(Expr::pow(w2, Expr::Rat(Rat { num: 1, den: 2 })));
            let wt = simplify(Expr::mul(w.clone(), t_sym.clone()));
            Expr::add(
                Expr::mul(big_a, Expr::call("cos", vec![wt.clone()])),
                Expr::mul(Expr::div(sin_coeff_num, w), Expr::call("sin", vec![wt])),
            )
        } else if w2v.re < 0.0 {
            let w = simplify(Expr::pow(Expr::neg(w2), Expr::Rat(Rat { num: 1, den: 2 })));
            let wt = simplify(Expr::mul(w.clone(), t_sym.clone()));
            Expr::add(
                Expr::mul(big_a, Expr::call("cosh", vec![wt.clone()])),
                Expr::mul(Expr::div(sin_coeff_num, w), Expr::call("sinh", vec![wt])),
            )
        } else {
            Expr::add(big_a, Expr::mul(sin_coeff_num, t_sym.clone()))
        };
        return Some(if alpha.is_zero() {
            simplify(osc)
        } else {
            simplify(Expr::mul(
                Expr::pow(Expr::euler_e(), Expr::mul(alpha, t_sym)),
                osc,
            ))
        });
    }
    None
}

// ---------------------------------------------------------------------------
// Vector Calculus, Curve Analysis & Numerical Optimization
// ---------------------------------------------------------------------------

/// Divergence `div(F, vars) = sum_i dF_i / d(var_i)`.
pub(crate) fn divergence(field: &[Expr], vars: &[String]) -> Option<Expr> {
    if field.is_empty() || field.len() != vars.len() {
        return None;
    }
    let mut sum = Expr::zero();
    for (f, v) in field.iter().zip(vars.iter()) {
        sum = Expr::add(sum, diff(f, v));
    }
    Some(simplify(sum))
}

/// 3D Curl `curl([P, Q, R], [x, y, z])`.
pub(crate) fn curl(field: &[Expr], vars: &[String]) -> Option<Vec<Expr>> {
    if field.len() != 3 || vars.len() != 3 {
        return None;
    }
    let (p, q, r) = (&field[0], &field[1], &field[2]);
    let (x, y, z) = (&vars[0], &vars[1], &vars[2]);
    Some(vec![
        simplify(Expr::sub(diff(r, y), diff(q, z))),
        simplify(Expr::sub(diff(p, z), diff(r, x))),
        simplify(Expr::sub(diff(q, x), diff(p, y))),
    ])
}

/// Laplacian `laplacian(f, vars) = sum_i d^2 f / d(var_i)^2`.
pub(crate) fn laplacian(expr: &Expr, vars: &[String]) -> Option<Expr> {
    if vars.is_empty() {
        return None;
    }
    let mut sum = Expr::zero();
    for v in vars {
        sum = Expr::add(sum, diff_n(expr, v, 2));
    }
    Some(simplify(sum))
}

/// Wronskian determinant `W(f_1, ..., f_n)(x)`.
pub(crate) fn wronskian(funcs: &[Expr], var: &str) -> Option<Expr> {
    let n = funcs.len();
    if n == 0 || n > 6 {
        return None;
    }
    let mut mat = vec![vec![Expr::zero(); n]; n];
    for col in 0..n {
        let mut cur = simplify(funcs[col].clone());
        for row in mat.iter_mut().take(n) {
            row[col] = cur.clone();
            cur = diff(&cur, var);
        }
    }
    linalg::det(&mat)
}

/// Tangent line expression `f(x0) + f'(x0)*(x - x0)` expanded/simplified.
pub(crate) fn tangent_line(expr: &Expr, var: &str, x0: &Expr) -> Option<Expr> {
    let y0 = try_safe_subst(expr, var, x0)?;
    let df = diff(expr, var);
    let slope = try_safe_subst(&df, var, x0)?;
    let dx = Expr::sub(Expr::sym(var), x0.clone());
    Some(simplify(expand(Expr::add(y0, Expr::mul(slope, dx)))))
}

/// Find real critical points of `expr` (`f'(x) = 0`) and return `[x_crit, f(x_crit)]` pairs.
pub(crate) fn extrema(expr: &Expr, var: &str) -> Option<Expr> {
    let df = diff(expr, var);
    let Expr::Solutions(sols) = solve_single(&df, var)? else {
        return None;
    };
    let mut pts = Vec::new();
    for s in sols {
        if let Expr::Eq(_, x_crit) = s {
            if x_crit.contains_var("i") {
                continue;
            }
            let y_val = simplify(expr.substitute(var, &x_crit));
            pts.push(Expr::Vec(vec![*x_crit, y_val]));
        }
    }
    Some(Expr::Vec(pts))
}

/// Arc length `∫_a^b sqrt(1 + (f'(x))^2) dx`.
pub(crate) fn arc_length(expr: &Expr, var: &str, lo: &Expr, hi: &Expr) -> Option<Expr> {
    let df = diff(expr, var);
    let integrand = simplify(Expr::pow(
        Expr::add(Expr::one(), Expr::pow(df, Expr::int(2))),
        Expr::Rat(Rat { num: 1, den: 2 }),
    ));
    integrate_definite(&integrand, var, lo, hi)
}

/// Numerical golden-section + parabolic Brent optimization on `[a, b]`.
/// Returns `[x_opt, f(x_opt)]`.
pub(crate) fn optimize_1d(expr: &Expr, var: &str, a: f64, b: f64, maximize: bool) -> Option<Expr> {
    if !a.is_finite() || !b.is_finite() || a >= b {
        return None;
    }
    let eval_obj = |x: f64| -> Option<f64> {
        let v = expr.eval_real(var, x)?;
        Some(if maximize { -v } else { v })
    };
    let mut lo = a;
    let mut hi = b;
    const INV_PHI: f64 = 0.618_033_988_749_894_9;
    let mut c = hi - INV_PHI * (hi - lo);
    let mut d = lo + INV_PHI * (hi - lo);
    let mut fc = eval_obj(c)?;
    let mut fd = eval_obj(d)?;
    for _ in 0..90 {
        if math::abs(hi - lo) < 1e-11 * math::abs(lo + hi).max(1.0) {
            break;
        }
        if fc < fd {
            hi = d;
            d = c;
            fd = fc;
            c = hi - INV_PHI * (hi - lo);
            fc = eval_obj(c)?;
        } else {
            lo = c;
            c = d;
            fc = fd;
            d = lo + INV_PHI * (hi - lo);
            fd = eval_obj(d)?;
        }
    }
    let mut x_best = 0.5 * (lo + hi);
    let mut f_best = eval_obj(x_best)?;
    // Also check endpoints in case extremum lies on the boundary.
    for end in [a, b] {
        if let Some(fe) = eval_obj(end)
            && fe < f_best
        {
            x_best = end;
            f_best = fe;
        }
    }
    let y_best = if maximize { -f_best } else { f_best };
    let x_out = if math::abs(x_best) < 1e-11 {
        0.0
    } else {
        x_best
    };
    let y_out = if math::abs(y_best) < 1e-11 {
        0.0
    } else {
        y_best
    };
    Some(Expr::Vec(vec![Expr::Float(x_out), Expr::Float(y_out)]))
}
