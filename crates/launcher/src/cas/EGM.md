# crates/launcher/src/cas

## Overview
Pure `#![no_std]` + `alloc` Computer Algebra System (CAS) powering symbolic math,
exact rational/complex arithmetic, polynomial algebra, calculus, equation & ODE solvers,
symbolic linear algebra, number theory, and LaTeX rendering inside CAS.
Zero external dependencies; compiles cleanly for `x86_64-unknown-none`.

## Interface
- `[mod.rs:Rat]`, `[mod.rs:C64]`, `[mod.rs:Expr]` — exact `i128/i128` rationals,
  complex `f64` numbers, and canonical symbolic AST (`Rat`, `Float`, `Sym`, `Add`,
  `Mul`, `Pow`, `Call`, `Eq`, `Vec`, `Mat`, `Solutions`) with pretty-printing
  (`Expr::format_with`) and LaTeX rendering (`Expr::to_latex`).
- `[mod.rs:simplify]`, `[mod.rs:expand]`, `[mod.rs:trigsimp]`, `[mod.rs:ratsimp]`,
  `[mod.rs:radsimp]`, `[mod.rs:trigexpand]`, `[mod.rs:trigreduce]`,
  `[mod.rs:logexpand]`, `[mod.rs:logcombine]`, `[mod.rs:check_equiv]` — canonical
  algebraic simplification (rational folding, like-term/power combining, exact
  square-root multiplication & radical denominator rationalization, complex
  products & rationalization, special trig angles, Pythagorean & hyperbolic
  identities, trig expansion/power-reduction, log expansion/combination,
  rational-function polynomial GCD & content reduction, and algebraic +
  deterministic complex/real multi-point equivalence checking).
- `[mod.rs:CasEnv]`, `[mod.rs:is_cas_fn_name]`, `[mod.rs:resolve_cas_fn_name]`,
  `[mod.rs:eval_cas_call]`, `[mod.rs:parse_sym_expr]`,
  `[mod.rs:collect_paren_arg_slices]` — token-slice bridge from `calc::Parser`
  with sheet variable, `ans`, `lineN`, and symbolic user-function expansion plus
  126-language command resolution via `calc_vocab.rgyi18n` (zero hardcoded
  foreign aliases).
- `[poly.rs:PolyQ]`, `[poly.rs:factor_expr]`, `[poly.rs:collect_expr]`,
  `[poly.rs:together_expr]`, `[poly.rs:apart_expr]`, `[poly.rs:poly_roots_expr]`,
  `[poly.rs:poly_egcd]`, `[poly.rs:resultant_expr]`, `[poly.rs:discriminant_expr]`,
  `[poly.rs:pade_expr]` — exact univariate polynomials over `Q`, Euclidean
  division, monic GCD & extended Bézout GCD, Sylvester resultant & discriminant,
  exact `[m/n]` Padé rational approximants, integer & polynomial factorization
  (Rational Root Theorem, square-free splitting, general integer quartic
  splitting, multivariate common monomials), partial fractions, Durand-Kerner
  complex/real root finding, and exact number theory (`prime_factor_expr`,
  `divisors_expr`, `euler_totient`, `egcd`, `mod_inv`, `mod_pow_i128`,
  `chinese_remainder`, `mobius`, `divisor_sigma`, `jacobi_symbol`,
  `continued_fraction`, `bernoulli`, `stirling2`, `bell`, `catalan`, `prev_prime`,
  `nth_prime`).
- `[calculus.rs:diff]`, `[calculus.rs:diff_n]`, `[calculus.rs:integrate]`,
  `[calculus.rs:integrate_definite]`, `[calculus.rs:numeric_integrate]`,
  `[calculus.rs:limit]`, `[calculus.rs:limit_dir]`, `[calculus.rs:taylor]`,
  `[calculus.rs:summation]`, `[calculus.rs:product_seq]`,
  `[calculus.rs:solve_single]`, `[calculus.rs:solve_linear_system_eqs]`,
  `[calculus.rs:solve_system_eqs]`, `[calculus.rs:nsolve]`, `[calculus.rs:dsolve]`,
  `[calculus.rs:laplace]`, `[calculus.rs:ilaplace]`, `[calculus.rs:divergence]`,
  `[calculus.rs:curl]`, `[calculus.rs:laplacian]`, `[calculus.rs:wronskian]`,
  `[calculus.rs:tangent_line]`, `[calculus.rs:extrema]`, `[calculus.rs:arc_length]`,
  `[calculus.rs:optimize_1d]` — symbolic differentiation (`d/dx ln(|u|) = u'/u`,
  gradient/Jacobian/Hessian/divergence/curl/Laplacian/Wronskian), indefinite &
  definite integration (partial fractions, linear/quadratic, cyclic exp*trig IBP,
  trig power reduction, radical quadratics, improper `±inf` & exact Gaussian
  integrals, adaptive Simpson fallback), directional & `±inf` limits with
  L'Hôpital's rule, symbolic Laplace & inverse Laplace transforms, Taylor/Maclaurin
  series, finite & closed-form Faulhaber summations, linear & 2-variable nonlinear
  equation solvers, 1st/2nd-order homogeneous & non-homogeneous ODEs (Variation of
  Parameters), curve analysis, and 1D golden-section optimization.
- `[linalg.rs:det]`, `[linalg.rs:inv]`, `[linalg.rs:adjugate]`, `[linalg.rs:pinv]`,
  `[linalg.rs:transpose]`, `[linalg.rs:trace]`, `[linalg.rs:rref]`,
  `[linalg.rs:rank]`, `[linalg.rs:nullspace]`, `[linalg.rs:colspace]`,
  `[linalg.rs:rowspace]`, `[linalg.rs:lu_decomp]`, `[linalg.rs:qr_decomp]`,
  `[linalg.rs:cholesky]`, `[linalg.rs:gram_schmidt]`, `[linalg.rs:kron]`,
  `[linalg.rs:singular_values]`, `[linalg.rs:charpoly]`, `[linalg.rs:eigenvals]`,
  `[linalg.rs:eigenvecs]`, `[linalg.rs:solve_matrix_vec]`, `[linalg.rs:mat_mul]`,
  `[linalg.rs:mat_pow]`, `[linalg.rs:dot]`, `[linalg.rs:cross]`,
  `[linalg.rs:vec_norm]` — exact symbolic and rational linear algebra over `Expr`.

## Invariants
- `[mod.rs:MAX_CAS_DEPTH]` / `[mod.rs:MAX_CAS_NODES]` — all recursive algebraic,
  differentiation, integration, and summation routines enforce strict depth and
  node-count bounds so live typing on adversarial inputs cannot hang or overflow
  the stack.
- `[mod.rs:simplify]` — recursion depth is propagated across `simplify_mul`,
  `simplify_pow`, and `distribute_mul` without resetting to 0 (no infinite loop
  on repeated complex binomial powers like `(1 + i)^4` or complex fractions like
  `1/(1 + i)`).
- `[mod.rs:is_cas_fn_name]` — every CAS operation requires an explicit function
  call or multi-element/nested bracket literal (`[1, 2]`, `[[1, 2], [3, 4]]`),
  preserving single-element `[expr]` grouping and ensuring file queries (`[draft]`,
  `foo-bar`, `README.md`, `src/cas.rs`, ISO dates) are never hijacked.

## Side Effects
- None. Pure `#![no_std]` + `alloc` computation.

## Verification
- Run: `cargo test --workspace --no-fail-fast --locked`
