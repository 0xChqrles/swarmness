//! Pure deterministic math primitives:
//! - permutation-invariant Neumaier compensated summation, mean, and sample standard deviation
//! - SplitMix64 PRNG and Box-Muller standard normal generator (zero external crates)
//! - full-precision `erf`, `erfc`, and standard normal CDF `Phi`
//! - exponential-convergence numerical quadrature for shared-error exclusive runs

use std::f64::consts::{FRAC_2_SQRT_PI, PI, SQRT_2};

/// Neumaier compensated sum over an already-ordered slice.
pub fn neumaier_sum(values: &[f64]) -> f64 {
    let mut sum = 0.0_f64;
    let mut c = 0.0_f64;
    for &x in values {
        let t = sum + x;
        if sum.abs() >= x.abs() {
            c += (sum - t) + x;
        } else {
            c += (x - t) + sum;
        }
        sum = t;
    }
    sum + c
}

/// Permutation-invariant sum: sorts a copy using `f64::total_cmp` before Neumaier summation.
pub fn exact_sum(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    neumaier_sum(&sorted)
}

/// Permutation-invariant arithmetic mean. Returns `None` for an empty slice.
pub fn exact_mean(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    Some(exact_sum(values) / (values.len() as f64))
}

/// Permutation-invariant sample standard deviation (divisor `n - 1`) about the sample mean.
/// Returns `None` if `values.len() < 2`, any value is non-finite, or intermediate sums overflow.
pub fn exact_sample_sd(values: &[f64]) -> Option<f64> {
    if values.len() < 2 || values.iter().any(|v| !v.is_finite()) {
        return None;
    }
    let mean = exact_mean(values)?;
    if !mean.is_finite() {
        return None;
    }
    let mut sq_diffs: Vec<f64> = values.iter().map(|&v| (v - mean) * (v - mean)).collect();
    sq_diffs.sort_by(f64::total_cmp);
    let ss = neumaier_sum(&sq_diffs);
    if !ss.is_finite() {
        return None;
    }
    let var = ss / ((values.len() - 1) as f64);
    if !var.is_finite() {
        return None;
    }
    Some(var.max(0.0).sqrt())
}

/// Deterministic 64-bit SplitMix64 PRNG with Box-Muller Gaussian sampling.
/// Completely pure and self-contained (zero external RNG crates, zero global state).
#[derive(Debug, Clone)]
pub struct SplitMix64 {
    state: u64,
    spare_normal: Option<f64>,
}

impl SplitMix64 {
    pub fn new(seed: u64) -> Self {
        Self {
            state: seed,
            spare_normal: None,
        }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform integer in `0..bound` using unbiased rejection sampling.
    pub fn next_usize(&mut self, bound: usize) -> usize {
        assert!(bound > 0, "bound must be > 0");
        let bound_u64 = bound as u64;
        let threshold = bound_u64.wrapping_neg() % bound_u64;
        loop {
            let r = self.next_u64();
            if r >= threshold {
                return (r % bound_u64) as usize;
            }
        }
    }

    /// Uniform float in `(0, 1]` using 53 bits of precision (never 0.0, safe for `ln`).
    pub fn next_open01(&mut self) -> f64 {
        let v = (self.next_u64() >> 11) + 1;
        (v as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    /// Standard normal `N(0, 1)` variate using Box-Muller transform.
    pub fn next_normal(&mut self) -> f64 {
        if let Some(z) = self.spare_normal.take() {
            return z;
        }
        let u1 = self.next_open01();
        let u2 = ((self.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64));
        let r = (-2.0 * u1.ln()).sqrt();
        let theta = 2.0 * PI * u2;
        let z0 = r * theta.cos();
        let z1 = r * theta.sin();
        self.spare_normal = Some(z1);
        z0
    }
}

/// High-precision error function `erf(x)` accurate to `< 1e-14` across the entire real line.
///
/// Uses:
/// - for `|x| <= 3.5`: non-alternating confluent hypergeometric series (strictly positive terms,
///   zero catastrophic cancellation),
/// - for `|x| > 3.5`: `sign(x) * (1.0 - erfc(|x|))` via Laplace's continued fraction.
pub fn erf(x: f64) -> f64 {
    if x.is_nan() {
        return f64::NAN;
    }
    if x == 0.0 {
        return 0.0;
    }
    let sign = x.signum();
    let ax = x.abs();
    if ax <= 3.5 {
        sign * erf_series(ax)
    } else if ax >= 6.0 {
        // For |x| >= 6.0, erfc(|x|) < 2.2e-17 < f64 machine epsilon / 4.
        sign
    } else {
        sign * (1.0 - erfc_cf(ax))
    }
}

/// High-precision complementary error function `erfc(x) = 1 - erf(x)`.
/// Preserves relative accuracy in the upper tail (`x > 3.5`) without `1 - erf(x)` cancellation.
pub fn erfc(x: f64) -> f64 {
    if x.is_nan() {
        return f64::NAN;
    }
    if x == 0.0 {
        return 1.0;
    }
    if x < 0.0 {
        return 2.0 - erfc(-x);
    }
    if x <= 3.5 {
        1.0 - erf_series(x)
    } else if x >= 27.5 {
        // Underflows below f64 min subnormal.
        0.0
    } else {
        erfc_cf(x)
    }
}

/// Non-alternating series for `erf(x)`, `x >= 0`:
/// `erf(x) = (2/sqrt(pi)) * x * exp(-x^2) * sum_{n>=0} (2 x^2)^n / (1 * 3 * ... * (2n+1))`.
fn erf_series(x: f64) -> f64 {
    let x2 = x * x;
    let two_x2 = 2.0 * x2;
    let mut term = 1.0_f64;
    let mut sum = 1.0_f64;
    for n in 1..200 {
        term *= two_x2 / ((2 * n + 1) as f64);
        sum += term;
        if term <= sum * 1e-16 {
            break;
        }
    }
    (FRAC_2_SQRT_PI * x * (-x2).exp() * sum).min(1.0)
}

/// Laplace continued fraction for `erfc(x)`, `x > 3.5`:
/// `erfc(x) = (exp(-x^2) / sqrt(pi)) * 1 / (x + (1/2)/(x + (2/2)/(x + (3/2)/(x + ...))))`.
/// Evaluated bottom-up with strictly positive terms (zero cancellation).
fn erfc_cf(x: f64) -> f64 {
    // 60 terms gives < 1e-16 relative error for all x >= 3.5.
    let mut cf = 0.0_f64;
    for k in (1..=60).rev() {
        cf = (0.5 * (k as f64)) / (x + cf);
    }
    let inv_sqrt_pi = 0.5 * FRAC_2_SQRT_PI;
    inv_sqrt_pi * (-x * x).exp() / (x + cf)
}

/// Standard normal cumulative distribution function `Phi(z) = P(Z <= z)`.
pub fn normal_cdf(z: f64) -> f64 {
    if z.is_nan() {
        return f64::NAN;
    }
    0.5 * erfc(-z / SQRT_2)
}

/// Standard normal PDF `phi(z) = exp(-z^2 / 2) / sqrt(2*pi)`.
pub fn normal_pdf(z: f64) -> f64 {
    let inv_sqrt_2pi = 1.0 / (2.0 * PI).sqrt();
    inv_sqrt_2pi * (-0.5 * z * z).exp()
}

/// Computes `E_{u ~ N(0,1)}[ f(u) ]` using the trapezoidal rule on `[-10, 10]`.
///
/// For any bounded smooth function `f(u)`, the integrand `phi(u) * f(u)` decays
/// as `exp(-50) ~ 2e-22` at the endpoints, and trapezoidal quadrature converges
/// exponentially fast (error `< 1e-14` with `n_steps = 400`, step `h = 0.05`).
pub fn expect_standard_normal<F: Fn(f64) -> f64>(f: F) -> f64 {
    let limit = 10.0_f64;
    let steps = 400usize;
    let h = (2.0 * limit) / (steps as f64);
    let mut sum = 0.0_f64;
    let mut c = 0.0_f64;
    for i in 0..=steps {
        let u = -limit + (i as f64) * h;
        let w = if i == 0 || i == steps { 0.5 } else { 1.0 };
        let val = w * normal_pdf(u) * f(u);
        let t = sum + val;
        if sum.abs() >= val.abs() {
            c += (sum - t) + val;
        } else {
            c += (val - t) + sum;
        }
        sum = t;
    }
    (sum + c) * h
}

/// Composite 5-point Gauss-Legendre quadrature on `[a, b]` with `panels` uniform sub-panels.
fn gauss_legendre_5_composite<F: Fn(f64) -> f64>(a: f64, b: f64, panels: usize, f: &F) -> f64 {
    if !a.is_finite() || !b.is_finite() || b <= a || panels == 0 {
        return 0.0;
    }
    // 5-point Gauss-Legendre nodes and weights on [-1, 1] (exact for degree <= 9 polynomials).
    const NODES: [f64; 5] = [
        -0.906_179_845_938_664,
        -0.538_469_310_105_683_1,
        0.0,
        0.538_469_310_105_683_1,
        0.906_179_845_938_664,
    ];
    const WEIGHTS: [f64; 5] = [
        0.236_926_885_056_189_1,
        0.478_628_670_499_366_5,
        0.568_888_888_888_888_9,
        0.478_628_670_499_366_5,
        0.236_926_885_056_189_1,
    ];

    let panel_width = (b - a) / (panels as f64);
    let half = 0.5 * panel_width;
    let mut sum = 0.0_f64;
    let mut c = 0.0_f64;
    for p in 0..panels {
        let mid = a + ((p as f64) + 0.5) * panel_width;
        let mut panel_sum = 0.0_f64;
        for idx in 0..5 {
            let u = mid + half * NODES[idx];
            panel_sum += WEIGHTS[idx] * normal_pdf(u) * f(u);
        }
        let val = half * panel_sum;
        let t = sum + val;
        if sum.abs() >= val.abs() {
            c += (sum - t) + val;
        } else {
            c += (val - t) + sum;
        }
        sum = t;
    }
    sum + c
}

/// Computes `E_{u ~ N(0,1)}[ f(u) ]` with adaptive sub-panel refinement around a sharp
/// transition centered at `center` with characteristic width `width`.
///
/// Splits `[-10, 10]` at `[center - 12 * width, center + 12 * width]` and applies
/// composite 5-point Gauss-Legendre quadrature on each piece, maintaining `< 1e-13`
/// accuracy even when `width << 0.05`.
pub fn expect_standard_normal_refined<F: Fn(f64) -> f64>(center: f64, width: f64, f: F) -> f64 {
    let limit = 10.0_f64;
    if !center.is_finite() || !width.is_finite() || width <= 0.0 {
        return expect_standard_normal(f);
    }
    let half_win = 12.0 * width;
    let a = (center - half_win).clamp(-limit, limit);
    let b = (center + half_win).clamp(-limit, limit);

    let mut total = 0.0_f64;
    if a > -limit {
        let panels = (((a - (-limit)) / 0.5).ceil() as usize).max(8);
        total += gauss_legendre_5_composite(-limit, a, panels, &f);
    }
    if b > a {
        total += gauss_legendre_5_composite(a, b, 40, &f);
    }
    if limit > b {
        let panels = (((limit - b) / 0.5).ceil() as usize).max(8);
        total += gauss_legendre_5_composite(b, limit, panels, &f);
    }
    total
}
