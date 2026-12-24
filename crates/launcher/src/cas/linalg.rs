// SPDX-License-Identifier: AGPL-3.0-only

//! Exact symbolic and rational linear algebra (`det`, `inv`, `transpose`, `trace`, `rref`,
//! `rank`, `nullspace`, `charpoly`, `eigenvals`, `eigenvecs`, `solve_matrix_vec`, `dot`,
//! `cross`, `vec_norm`, matrix products & integer powers) for the `#![no_std]` RGXY CAS.

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;

use super::{Expr, Rat, expand, poly, simplify};

const MAX_MAT_DIM: usize = 12;

fn is_rect(m: &[Vec<Expr>]) -> Option<(usize, usize)> {
    let r = m.len();
    if r == 0 || r > MAX_MAT_DIM {
        return None;
    }
    let c = m[0].len();
    if c == 0 || c > MAX_MAT_DIM || m.iter().any(|row| row.len() != c) {
        return None;
    }
    Some((r, c))
}

pub(crate) fn eye(n: usize) -> Vec<Vec<Expr>> {
    let mut m = vec![vec![Expr::zero(); n]; n];
    for (i, row) in m.iter_mut().enumerate() {
        row[i] = Expr::one();
    }
    m
}

pub(crate) fn transpose(m: &[Vec<Expr>]) -> Option<Vec<Vec<Expr>>> {
    let (r, c) = is_rect(m)?;
    let mut out = vec![vec![Expr::zero(); r]; c];
    for (i, row) in m.iter().enumerate() {
        for (j, val) in row.iter().enumerate() {
            out[j][i] = val.clone();
        }
    }
    Some(out)
}

pub(crate) fn trace(m: &[Vec<Expr>]) -> Option<Expr> {
    let (r, c) = is_rect(m)?;
    if r != c {
        return None;
    }
    let mut acc = Expr::zero();
    for (i, row) in m.iter().enumerate() {
        acc = Expr::add(acc, row[i].clone());
    }
    Some(simplify(acc))
}

pub(crate) fn mat_mul(a: &[Vec<Expr>], b: &[Vec<Expr>]) -> Option<Expr> {
    let (ra, ca) = is_rect(a)?;
    let (rb, cb) = is_rect(b)?;
    if ca != rb {
        return None;
    }
    let mut out = vec![vec![Expr::zero(); cb]; ra];
    for i in 0..ra {
        for j in 0..cb {
            let mut sum = Expr::zero();
            for k in 0..ca {
                sum = Expr::add(sum, Expr::mul(a[i][k].clone(), b[k][j].clone()));
            }
            out[i][j] = simplify(sum);
        }
    }
    Some(Expr::Mat(out))
}

pub(crate) fn mat_vec_mul(a: &[Vec<Expr>], v: &[Expr]) -> Option<Expr> {
    let (ra, ca) = is_rect(a)?;
    if ca != v.len() {
        return None;
    }
    let mut out = Vec::with_capacity(ra);
    for row in a {
        let mut sum = Expr::zero();
        for (entry, x) in row.iter().zip(v.iter()) {
            sum = Expr::add(sum, Expr::mul(entry.clone(), x.clone()));
        }
        out.push(simplify(sum));
    }
    Some(Expr::Vec(out))
}

pub(crate) fn mat_pow(m: &[Vec<Expr>], exp: i32) -> Option<Expr> {
    let (r, c) = is_rect(m)?;
    if r != c || exp.unsigned_abs() > 32 {
        return None;
    }
    if exp == 0 {
        return Some(Expr::Mat(eye(r)));
    }
    let (mut base, mut p) = if exp < 0 {
        (inv(m)?, exp.unsigned_abs())
    } else {
        (m.to_vec(), exp as u32)
    };
    let mut acc = eye(r);
    while p > 0 {
        if p & 1 == 1 {
            let Expr::Mat(next) = mat_mul(&acc, &base)? else {
                return None;
            };
            acc = next;
        }
        p >>= 1;
        if p > 0 {
            let Expr::Mat(sq) = mat_mul(&base, &base)? else {
                return None;
            };
            base = sq;
        }
    }
    Some(Expr::Mat(acc))
}

/// Exact symbolic & rational determinant.
///
/// Uses direct closed formulas for 1x1..3x3, cofactor expansion for small symbolic matrices
/// (`n <= 6`), and exact Gaussian elimination over `Expr` for larger matrices.
pub(crate) fn det(m: &[Vec<Expr>]) -> Option<Expr> {
    let (r, c) = is_rect(m)?;
    if r != c {
        return None;
    }
    let n = r;
    if n == 1 {
        return Some(simplify(m[0][0].clone()));
    }
    if n == 2 {
        return Some(simplify(expand(Expr::sub(
            Expr::mul(m[0][0].clone(), m[1][1].clone()),
            Expr::mul(m[0][1].clone(), m[1][0].clone()),
        ))));
    }
    if n == 3 {
        let a = &m[0];
        let b = &m[1];
        let c = &m[2];
        let t0 = Expr::mul(
            a[0].clone(),
            Expr::sub(
                Expr::mul(b[1].clone(), c[2].clone()),
                Expr::mul(b[2].clone(), c[1].clone()),
            ),
        );
        let t1 = Expr::mul(
            a[1].clone(),
            Expr::sub(
                Expr::mul(b[0].clone(), c[2].clone()),
                Expr::mul(b[2].clone(), c[0].clone()),
            ),
        );
        let t2 = Expr::mul(
            a[2].clone(),
            Expr::sub(
                Expr::mul(b[0].clone(), c[1].clone()),
                Expr::mul(b[1].clone(), c[0].clone()),
            ),
        );
        return Some(simplify(expand(Expr::add(Expr::sub(t0, t1), t2))));
    }
    // Check if matrix has symbolic entries; cofactor expansion is clean & division-free for n <= 6.
    let has_sym = m
        .iter()
        .any(|row| row.iter().any(|e| !e.free_vars().is_empty()));
    if has_sym && n <= 6 {
        let mut acc = Expr::zero();
        for j in 0..n {
            if m[0][j].is_zero() {
                continue;
            }
            let minor = submatrix(m, 0, j);
            let sub_d = det(&minor)?;
            let term = Expr::mul(m[0][j].clone(), sub_d);
            acc = if j % 2 == 0 {
                Expr::add(acc, term)
            } else {
                Expr::sub(acc, term)
            };
        }
        return Some(simplify(expand(acc)));
    }

    // Exact Gaussian elimination with pivoting over `Expr`.
    let mut a = m.to_vec();
    let mut sign = 1i128;
    for col in 0..n {
        let pivot_row = (col..n).find(|&row| !a[row][col].is_zero());
        let Some(p) = pivot_row else {
            return Some(Expr::zero());
        };
        if p != col {
            a.swap(col, p);
            sign = -sign;
        }
        let piv = a[col][col].clone();
        for row in (col + 1)..n {
            if a[row][col].is_zero() {
                continue;
            }
            let factor = simplify(Expr::div(a[row][col].clone(), piv.clone()));
            a[row][col] = Expr::zero();
            for k in (col + 1)..n {
                let sub = Expr::mul(factor.clone(), a[col][k].clone());
                a[row][k] = simplify(Expr::sub(a[row][k].clone(), sub));
            }
        }
    }
    let mut prod = Expr::int(sign);
    for (i, row) in a.iter().enumerate() {
        prod = Expr::mul(prod, row[i].clone());
    }
    Some(simplify(prod))
}

fn submatrix(m: &[Vec<Expr>], skip_r: usize, skip_c: usize) -> Vec<Vec<Expr>> {
    m.iter()
        .enumerate()
        .filter(|(r, _)| *r != skip_r)
        .map(|(_, row)| {
            row.iter()
                .enumerate()
                .filter(|(c, _)| *c != skip_c)
                .map(|(_, v)| v.clone())
                .collect()
        })
        .collect()
}

/// Reduced Row Echelon Form (RREF) via exact Gauss-Jordan elimination over `Expr`.
pub(crate) fn rref(m: &[Vec<Expr>]) -> Option<Vec<Vec<Expr>>> {
    let (rows, cols) = is_rect(m)?;
    let (res, _) = rref_with_pivots(m, rows, cols);
    Some(res)
}

fn rref_with_pivots(m: &[Vec<Expr>], rows: usize, cols: usize) -> (Vec<Vec<Expr>>, Vec<usize>) {
    let mut a = m.to_vec();
    let mut pivots = Vec::new();
    let mut r = 0usize;
    for c in 0..cols {
        if r >= rows {
            break;
        }
        let Some(p) = (r..rows).find(|&i| !a[i][c].is_zero()) else {
            continue;
        };
        if p != r {
            a.swap(r, p);
        }
        let piv = a[r][c].clone();
        for slot in &mut a[r][c..cols] {
            *slot = simplify(Expr::div(slot.clone(), piv.clone()));
        }
        for i in 0..rows {
            if i == r || a[i][c].is_zero() {
                continue;
            }
            let f = a[i][c].clone();
            a[i][c] = Expr::zero();
            for j in (c + 1)..cols {
                let sub = Expr::mul(f.clone(), a[r][j].clone());
                a[i][j] = simplify(Expr::sub(a[i][j].clone(), sub));
            }
        }
        pivots.push(c);
        r += 1;
    }
    (a, pivots)
}

pub(crate) fn rank(m: &[Vec<Expr>]) -> Option<usize> {
    let (rows, cols) = is_rect(m)?;
    let (_, pivots) = rref_with_pivots(m, rows, cols);
    Some(pivots.len())
}

/// Compute a basis for the nullspace (kernel) `{ x : M*x = 0 }`.
pub(crate) fn nullspace(m: &[Vec<Expr>]) -> Option<Vec<Vec<Expr>>> {
    let (rows, cols) = is_rect(m)?;
    let (red, pivots) = rref_with_pivots(m, rows, cols);
    let mut basis = Vec::new();
    for free_col in 0..cols {
        if pivots.contains(&free_col) {
            continue;
        }
        let mut v = vec![Expr::zero(); cols];
        v[free_col] = Expr::one();
        for (row_idx, &pcol) in pivots.iter().enumerate() {
            if !red[row_idx][free_col].is_zero() {
                v[pcol] = simplify(Expr::neg(red[row_idx][free_col].clone()));
            }
        }
        basis.push(v);
    }
    Some(basis)
}

/// Exact symbolic & rational matrix inverse via Gauss-Jordan `[M | I] -> [I | M^-1]`.
pub(crate) fn inv(m: &[Vec<Expr>]) -> Option<Vec<Vec<Expr>>> {
    let (r, c) = is_rect(m)?;
    if r != c {
        return None;
    }
    let n = r;
    let mut aug = vec![vec![Expr::zero(); 2 * n]; n];
    for i in 0..n {
        for j in 0..n {
            aug[i][j] = m[i][j].clone();
        }
        aug[i][n + i] = Expr::one();
    }
    let (red, pivots) = rref_with_pivots(&aug, n, 2 * n);
    // Invertible iff the first `n` columns are all pivot columns.
    if pivots.len() < n || pivots[n - 1] >= n {
        return None;
    }
    let mut out = vec![vec![Expr::zero(); n]; n];
    for i in 0..n {
        for j in 0..n {
            out[i][j] = simplify(red[i][n + j].clone());
        }
    }
    Some(out)
}

/// Solve `A * x = b` for square invertible `A` via exact Gauss-Jordan elimination.
pub(crate) fn solve_matrix_vec(a: &[Vec<Expr>], b: &[Expr]) -> Option<Vec<Expr>> {
    let (r, c) = is_rect(a)?;
    if r != c || b.len() != r {
        return None;
    }
    let n = r;
    let mut aug = vec![vec![Expr::zero(); n + 1]; n];
    for i in 0..n {
        for j in 0..n {
            aug[i][j] = a[i][j].clone();
        }
        aug[i][n] = b[i].clone();
    }
    let (red, pivots) = rref_with_pivots(&aug, n, n + 1);
    if pivots.len() < n || pivots[n - 1] >= n {
        return None;
    }
    Some((0..n).map(|i| simplify(red[i][n].clone())).collect())
}

/// Characteristic polynomial `det(var * I - M)` expanded in `var`.
pub(crate) fn charpoly(m: &[Vec<Expr>], var: &str) -> Option<Expr> {
    let (r, c) = is_rect(m)?;
    if r != c || r > 6 {
        return None;
    }
    let n = r;
    let mut shifted = vec![vec![Expr::zero(); n]; n];
    for i in 0..n {
        for j in 0..n {
            if i == j {
                shifted[i][j] = Expr::sub(Expr::sym(var), m[i][j].clone());
            } else {
                shifted[i][j] = Expr::neg(m[i][j].clone());
            }
        }
    }
    det(&shifted).map(expand)
}

/// Exact (or Durand-Kerner numeric for degree >= 3 irreducible) eigenvalues of `M`.
pub(crate) fn eigenvals(m: &[Vec<Expr>]) -> Option<Vec<Expr>> {
    let var = "__eig_lam";
    let cp = charpoly(m, var)?;
    if let Some(p) = poly::PolyQ::from_expr(&cp, var) {
        return poly::poly_roots_q(&p);
    }
    // Symbolic 2x2 fallback via quadratic formula.
    if m.len() == 2
        && let Some((a, b, c)) = super::calculus::extract_quadratic(&cp, var)
        && !a.is_zero()
    {
        let disc = simplify(Expr::sub(
            Expr::pow(b.clone(), Expr::int(2)),
            Expr::mul(Expr::int(4), Expr::mul(a.clone(), c)),
        ));
        let sqrt_d = simplify(Expr::pow(disc, Expr::Rat(Rat { num: 1, den: 2 })));
        let two_a = Expr::mul(Expr::int(2), a);
        return Some(vec![
            simplify(Expr::div(
                Expr::sub(Expr::neg(b.clone()), sqrt_d.clone()),
                two_a.clone(),
            )),
            simplify(Expr::div(Expr::add(Expr::neg(b), sqrt_d), two_a)),
        ]);
    }
    None
}

/// Compute eigenvectors for each distinct eigenvalue of `M` via `nullspace(M - lambda*I)`.
pub(crate) fn eigenvecs(m: &[Vec<Expr>]) -> Option<Expr> {
    let (r, c) = is_rect(m)?;
    if r != c {
        return None;
    }
    let vals = eigenvals(m)?;
    let mut seen: Vec<Expr> = Vec::new();
    let mut pairs: Vec<Expr> = Vec::new();
    for lam in vals {
        if seen.contains(&lam) {
            continue;
        }
        seen.push(lam.clone());
        let mut shifted = m.to_vec();
        for (i, row) in shifted.iter_mut().enumerate() {
            row[i] = simplify(Expr::sub(row[i].clone(), lam.clone()));
        }
        let basis = nullspace(&shifted)?;
        let basis_expr = Expr::Vec(basis.into_iter().map(Expr::Vec).collect());
        pairs.push(Expr::Eq(Box::new(lam), Box::new(basis_expr)));
    }
    Some(Expr::Solutions(pairs))
}

/// Dot product of two equal-length vectors.
pub(crate) fn dot(a: &[Expr], b: &[Expr]) -> Option<Expr> {
    if a.is_empty() || a.len() != b.len() {
        return None;
    }
    let mut sum = Expr::zero();
    for (x, y) in a.iter().zip(b.iter()) {
        sum = Expr::add(sum, Expr::mul(x.clone(), y.clone()));
    }
    Some(simplify(sum))
}

/// 3D cross product `a × b`.
pub(crate) fn cross(a: &[Expr], b: &[Expr]) -> Option<Vec<Expr>> {
    if a.len() != 3 || b.len() != 3 {
        return None;
    }
    Some(vec![
        simplify(Expr::sub(
            Expr::mul(a[1].clone(), b[2].clone()),
            Expr::mul(a[2].clone(), b[1].clone()),
        )),
        simplify(Expr::sub(
            Expr::mul(a[2].clone(), b[0].clone()),
            Expr::mul(a[0].clone(), b[2].clone()),
        )),
        simplify(Expr::sub(
            Expr::mul(a[0].clone(), b[1].clone()),
            Expr::mul(a[1].clone(), b[0].clone()),
        )),
    ])
}

/// Exact Euclidean norm `sqrt(sum_i v_i^2)`.
pub(crate) fn vec_norm(v: &[Expr]) -> Option<Expr> {
    if v.is_empty() {
        return None;
    }
    let mut sum = Expr::zero();
    for x in v {
        sum = Expr::add(sum, Expr::pow(x.clone(), Expr::int(2)));
    }
    Some(simplify(Expr::pow(sum, Expr::Rat(Rat { num: 1, den: 2 }))))
}

/// Classical adjugate (transpose of cofactor matrix) `adj(M)` so `M * adj(M) = det(M) * I`.
pub(crate) fn adjugate(m: &[Vec<Expr>]) -> Option<Vec<Vec<Expr>>> {
    let (r, c) = is_rect(m)?;
    if r != c || r > 6 {
        return None;
    }
    let n = r;
    if n == 1 {
        return Some(vec![vec![Expr::one()]]);
    }
    let mut out = vec![vec![Expr::zero(); n]; n];
    for (j, out_row) in out.iter_mut().enumerate() {
        for (i, slot) in out_row.iter_mut().enumerate() {
            let minor = submatrix(m, i, j);
            let d = det(&minor)?;
            *slot = if (i + j) % 2 == 0 {
                simplify(d)
            } else {
                simplify(Expr::neg(d))
            };
        }
    }
    Some(out)
}

/// Exact Doolittle LU decomposition `[L, U]` such that `L * U = M` (unit lower-triangular `L`).
pub(crate) fn lu_decomp(m: &[Vec<Expr>]) -> Option<Expr> {
    let (r, c) = is_rect(m)?;
    if r != c {
        return None;
    }
    let n = r;
    let mut l = eye(n);
    let mut u = vec![vec![Expr::zero(); n]; n];
    for i in 0..n {
        for j in i..n {
            let mut sum = Expr::zero();
            for k in 0..i {
                sum = Expr::add(sum, Expr::mul(l[i][k].clone(), u[k][j].clone()));
            }
            u[i][j] = simplify(Expr::sub(m[i][j].clone(), sum));
        }
        if u[i][i].is_zero() {
            return None; // Requires row pivoting
        }
        for j in (i + 1)..n {
            let mut sum = Expr::zero();
            for k in 0..i {
                sum = Expr::add(sum, Expr::mul(l[j][k].clone(), u[k][i].clone()));
            }
            l[j][i] = simplify(Expr::div(Expr::sub(m[j][i].clone(), sum), u[i][i].clone()));
        }
    }
    Some(Expr::Vec(vec![Expr::Mat(l), Expr::Mat(u)]))
}

/// Gram-Schmidt orthogonalization (unnormalized orthogonal basis if `normalize == false`,
/// orthonormal basis if `normalize == true`).
pub(crate) fn gram_schmidt(vecs: &[Vec<Expr>], normalize: bool) -> Option<Vec<Vec<Expr>>> {
    if vecs.is_empty() || vecs.len() > MAX_MAT_DIM {
        return None;
    }
    let dim = vecs[0].len();
    if dim == 0 || vecs.iter().any(|v| v.len() != dim) {
        return None;
    }
    let mut ortho: Vec<Vec<Expr>> = Vec::with_capacity(vecs.len());
    for v in vecs {
        let mut w = v.clone();
        for q in &ortho {
            let num = dot(&w, q)?;
            let den = dot(q, q)?;
            if den.is_zero() {
                continue;
            }
            let proj = simplify(Expr::div(num, den));
            for (wi, qi) in w.iter_mut().zip(q.iter()) {
                *wi = simplify(Expr::sub(wi.clone(), Expr::mul(proj.clone(), qi.clone())));
            }
        }
        if w.iter().any(|x| !x.is_zero()) {
            if normalize {
                let nrm = vec_norm(&w)?;
                if !nrm.is_zero() {
                    for wi in &mut w {
                        *wi = simplify(Expr::div(wi.clone(), nrm.clone()));
                    }
                }
            }
            ortho.push(w);
        }
    }
    Some(ortho)
}

/// Exact Gram-Schmidt QR decomposition `[Q, R]` (`M = Q * R`, orthonormal columns in `Q`,
/// upper-triangular `R`) for full-column-rank matrices (`rows >= cols`).
pub(crate) fn qr_decomp(m: &[Vec<Expr>]) -> Option<Expr> {
    let (rows, cols) = is_rect(m)?;
    if rows < cols {
        return None;
    }
    let mt = transpose(m)?;
    let q_cols = gram_schmidt(&mt, true)?;
    if q_cols.len() != cols {
        return None;
    }
    let q = transpose(&q_cols)?;
    let qt = transpose(&q)?;
    let Expr::Mat(mut r_mat) = mat_mul(&qt, m)? else {
        return None;
    };
    // Zero strict lower triangle (exact orthogonality cleanup).
    for (i, row) in r_mat.iter_mut().enumerate() {
        for slot in row.iter_mut().take(i) {
            *slot = Expr::zero();
        }
    }
    Some(Expr::Vec(vec![Expr::Mat(q), Expr::Mat(r_mat)]))
}

/// Cholesky decomposition `L` (`M = L * L^T`, lower-triangular) for symmetric positive-definite `M`.
pub(crate) fn cholesky(m: &[Vec<Expr>]) -> Option<Vec<Vec<Expr>>> {
    let (r, c) = is_rect(m)?;
    if r != c {
        return None;
    }
    let n = r;
    // Verify symmetry.
    for i in 0..n {
        for j in (i + 1)..n {
            if !simplify(Expr::sub(m[i][j].clone(), m[j][i].clone())).is_zero() {
                return None;
            }
        }
    }
    let mut l = vec![vec![Expr::zero(); n]; n];
    let half = Expr::Rat(Rat { num: 1, den: 2 });
    for i in 0..n {
        for j in 0..=i {
            let mut sum = Expr::zero();
            for k in 0..j {
                sum = Expr::add(sum, Expr::mul(l[i][k].clone(), l[j][k].clone()));
            }
            if i == j {
                let diag = simplify(Expr::sub(m[i][i].clone(), sum));
                if let Some(z) = diag.eval_const_complex()
                    && (!z.is_real() || z.re <= 0.0)
                {
                    return None;
                }
                l[i][j] = simplify(Expr::pow(diag, half.clone()));
            } else {
                if l[j][j].is_zero() {
                    return None;
                }
                l[i][j] = simplify(Expr::div(Expr::sub(m[i][j].clone(), sum), l[j][j].clone()));
            }
        }
    }
    Some(l)
}

/// Column-space basis vectors of `M` (original pivot columns identified by RREF).
pub(crate) fn colspace(m: &[Vec<Expr>]) -> Option<Vec<Vec<Expr>>> {
    let (rows, cols) = is_rect(m)?;
    let (_, pivots) = rref_with_pivots(m, rows, cols);
    let mut basis = Vec::with_capacity(pivots.len());
    for pcol in pivots {
        basis.push((0..rows).map(|r| m[r][pcol].clone()).collect());
    }
    Some(basis)
}

/// Row-space basis vectors of `M` (non-zero rows of RREF).
pub(crate) fn rowspace(m: &[Vec<Expr>]) -> Option<Vec<Vec<Expr>>> {
    let (rows, cols) = is_rect(m)?;
    let (red, pivots) = rref_with_pivots(m, rows, cols);
    Some(red.into_iter().take(pivots.len()).collect())
}

/// Exact Moore-Penrose pseudoinverse `M^+` for full-column-rank (`(M^T M)^-1 M^T`) or
/// full-row-rank (`M^T (M M^T)^-1`) matrices.
pub(crate) fn pinv(m: &[Vec<Expr>]) -> Option<Vec<Vec<Expr>>> {
    let (rows, cols) = is_rect(m)?;
    let mt = transpose(m)?;
    if rows >= cols {
        let Expr::Mat(mtm) = mat_mul(&mt, m)? else {
            return None;
        };
        if let Some(inv_mtm) = inv(&mtm) {
            let Expr::Mat(res) = mat_mul(&inv_mtm, &mt)? else {
                return None;
            };
            return Some(res);
        }
    }
    let Expr::Mat(mmt) = mat_mul(m, &mt)? else {
        return None;
    };
    let inv_mmt = inv(&mmt)?;
    let Expr::Mat(res) = mat_mul(&mt, &inv_mmt)? else {
        return None;
    };
    Some(res)
}

/// Kronecker tensor product `A ⊗ B`.
pub(crate) fn kron(a: &[Vec<Expr>], b: &[Vec<Expr>]) -> Option<Vec<Vec<Expr>>> {
    let (ra, ca) = is_rect(a)?;
    let (rb, cb) = is_rect(b)?;
    if ra * rb > MAX_MAT_DIM || ca * cb > MAX_MAT_DIM {
        return None;
    }
    let mut out = vec![vec![Expr::zero(); ca * cb]; ra * rb];
    for i in 0..ra {
        for j in 0..ca {
            for p in 0..rb {
                for q in 0..cb {
                    out[i * rb + p][j * cb + q] =
                        simplify(Expr::mul(a[i][j].clone(), b[p][q].clone()));
                }
            }
        }
    }
    Some(out)
}

/// Exact / numeric singular values `sigma_i(M) = sqrt(eigenvals(M^T * M))` (sorted descending).
pub(crate) fn singular_values(m: &[Vec<Expr>]) -> Option<Vec<Expr>> {
    let (rows, cols) = is_rect(m)?;
    let mt = transpose(m)?;
    let gram = if rows >= cols {
        let Expr::Mat(g) = mat_mul(&mt, m)? else {
            return None;
        };
        g
    } else {
        let Expr::Mat(g) = mat_mul(m, &mt)? else {
            return None;
        };
        g
    };
    let eigs = eigenvals(&gram)?;
    let half = Expr::Rat(Rat { num: 1, den: 2 });
    let mut svs: Vec<Expr> = eigs
        .into_iter()
        .map(|ev| simplify(Expr::pow(ev, half.clone())))
        .collect();
    svs.sort_by(|a, b| {
        let va = a.eval_const_complex().map(|z| z.abs()).unwrap_or(0.0);
        let vb = b.eval_const_complex().map(|z| z.abs()).unwrap_or(0.0);
        vb.total_cmp(&va)
    });
    Some(svs)
}
