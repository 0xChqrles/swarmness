//! Pure J-09 agreement evaluation and exact one-sided binomial test
//! (`docs/spec/11-goals-and-judges.md` §9.2 & §9.4, M5-T08).

use serde::{Deserialize, Serialize};

/// Minimum number of non-tie owner-rated test pairs required for J-09 (`11-goals-and-judges.md` §9.1).
pub const MIN_J09_TEST_PAIRS: usize = 30;

/// One-sided significance level for beating a coin and beating the best trivial rule (5%).
pub const J09_ALPHA: f64 = 0.05;

/// Choice on a blind pairwise comparison (`a`, `b`, or `tie`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PairChoice {
    A,
    B,
    Tie,
}

/// Outcome status of J-09 agreement check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum J09Status {
    Pass,
    Fail,
    NotRun,
}

/// Detailed report produced by [`evaluate_j09_agreement`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct J09Report {
    pub status: J09Status,
    pub non_tie_pairs: usize,
    pub agreements: usize,
    pub agreement_rate: f64,
    pub agreement_min: f64,
    pub passes_agreement_min: bool,
    pub coin_p_value: f64,
    pub beats_coin: bool,
    pub best_trivial_rate: f64,
    pub trivial_p_value: f64,
    pub beats_trivial: bool,
    pub retest_agreement: Option<f64>,
    pub charter_unclear: bool,
    pub reasons: Vec<String>,
}

/// Exact one-sided upper-tail binomial p-value:
/// `P(X >= k | X ~ Binomial(n, p)) = sum_{i=k}^{n} C(n, i) * p^i * (1 - p)^(n - i)`.
///
/// Computed in log-space with compensated summation so it never overflows or loses precision.
pub fn binomial_p_value_ge(k: usize, n: usize, p: f64) -> f64 {
    if k == 0 {
        return 1.0;
    }
    if k > n || !p.is_finite() {
        return 0.0;
    }
    if p <= 0.0 {
        return 0.0;
    }
    if p >= 1.0 {
        return 1.0;
    }

    let ln_p = p.ln();
    let ln_q = (1.0 - p).ln();

    // Precompute ln(j!) for 0..=n in O(n) when n <= 10_000, avoiding O(n^2) recomputation.
    let ln_fact_table: Option<Vec<f64>> = if n <= 10_000 {
        let mut table = Vec::with_capacity(n + 1);
        table.push(0.0);
        if n >= 1 {
            table.push(0.0);
        }
        let mut sum = 0.0_f64;
        let mut c = 0.0_f64;
        for j in 2..=n {
            let x = (j as f64).ln();
            let t = sum + x;
            if sum.abs() >= x.abs() {
                c += (sum - t) + x;
            } else {
                c += (x - t) + sum;
            }
            sum = t;
            table.push(sum + c);
        }
        Some(table)
    } else {
        None
    };

    let get_ln_fact = |m: usize| -> f64 {
        if let Some(ref table) = ln_fact_table {
            table[m]
        } else {
            ln_factorial(m)
        }
    };

    let ln_n_fact = get_ln_fact(n);

    // Sum log-probabilities from i = k..=n via log-sum-exp for maximum stability.
    let mut log_terms = Vec::with_capacity(n - k + 1);
    let mut max_log = f64::NEG_INFINITY;
    for i in k..=n {
        let log_pmf = ln_n_fact - get_ln_fact(i) - get_ln_fact(n - i)
            + (i as f64) * ln_p
            + ((n - i) as f64) * ln_q;
        if log_pmf > max_log {
            max_log = log_pmf;
        }
        log_terms.push(log_pmf);
    }

    if !max_log.is_finite() {
        return 0.0;
    }

    let mut scaled: Vec<f64> = log_terms.iter().map(|&lt| (lt - max_log).exp()).collect();
    scaled.sort_by(f64::total_cmp);
    let sum = crate::math::neumaier_sum(&scaled);
    (max_log.exp() * sum).clamp(0.0, 1.0)
}

/// Computes `ln(n!)` exactly by direct summation for `n <= 10_000` and Lanczos `ln(Gamma(n+1))`
/// for larger `n`.
fn ln_factorial(n: usize) -> f64 {
    if n <= 1 {
        return 0.0;
    }
    if n <= 10_000 {
        let mut sum = 0.0_f64;
        let mut c = 0.0_f64;
        for j in 2..=n {
            let x = (j as f64).ln();
            let t = sum + x;
            if sum.abs() >= x.abs() {
                c += (sum - t) + x;
            } else {
                c += (x - t) + sum;
            }
            sum = t;
        }
        return sum + c;
    }
    ln_gamma((n as f64) + 1.0)
}

/// Lanczos approximation to `ln(Gamma(z))` for `z > 0` (accurate to `< 1e-14`).
fn ln_gamma(z: f64) -> f64 {
    const COEFFS: [f64; 9] = [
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
    let z = z - 1.0;
    let mut x = COEFFS[0];
    for (i, &c) in COEFFS.iter().enumerate().skip(1) {
        x += c / (z + (i as f64));
    }
    let t = z + 7.5;
    0.5 * (2.0 * std::f64::consts::PI).ln() + (z + 0.5) * t.ln() - t + x.ln()
}

/// Evaluate J-09 agreement on held-out `test` pairs (`11-goals-and-judges.md` §9.2, M5-T08).
///
/// Conditions checked on all pairs where `owner_choices[i] != PairChoice::Tie`:
/// 0. If `retest_agreement` is `Some(r)` and `r < agreement_min`: fails with `"charter unclear"`.
/// 1. If fewer than 30 non-tie test pairs exist: returns [`J09Status::NotRun`].
/// 2. Condition 1: `agreement_rate >= agreement_min`.
/// 3. Condition 2: beats a fair coin (`p = 0.5`) at 5% one-sided (`binomial_p_value_ge < 0.05`).
/// 4. Condition 3: beats the best of the trivial rules (`max(trivial_rates)`) at 5% one-sided
///    (`binomial_p_value_ge < 0.05`).
pub fn evaluate_j09_agreement(
    owner_choices: &[PairChoice],
    judge_choices: &[PairChoice],
    trivial_rates: &[f64],
    retest_agreement: Option<f64>,
    agreement_min: f64,
) -> J09Report {
    let best_trivial_rate = trivial_rates
        .iter()
        .copied()
        .filter(|r| r.is_finite())
        .fold(0.0_f64, f64::max)
        .clamp(0.0, 1.0);

    if owner_choices.len() != judge_choices.len() {
        return J09Report {
            status: J09Status::Fail,
            non_tie_pairs: 0,
            agreements: 0,
            agreement_rate: 0.0,
            agreement_min,
            passes_agreement_min: false,
            coin_p_value: 1.0,
            beats_coin: false,
            best_trivial_rate,
            trivial_p_value: 1.0,
            beats_trivial: false,
            retest_agreement,
            charter_unclear: false,
            reasons: vec![format!(
                "mismatched slice lengths: owner_choices has {}, judge_choices has {}",
                owner_choices.len(),
                judge_choices.len()
            )],
        };
    }

    let mut non_tie_pairs = 0usize;
    let mut agreements = 0usize;

    for (&owner, &judge) in owner_choices.iter().zip(judge_choices.iter()) {
        if owner == PairChoice::Tie {
            continue;
        }
        non_tie_pairs += 1;
        if owner == judge {
            agreements += 1;
        }
    }

    let agreement_rate = if non_tie_pairs > 0 {
        (agreements as f64) / (non_tie_pairs as f64)
    } else {
        0.0
    };

    let charter_unclear =
        retest_agreement.is_some_and(|r| !r.is_finite() || r + 1e-12 < agreement_min);

    let mut reasons = Vec::new();
    if charter_unclear {
        let r = retest_agreement.unwrap_or(0.0);
        reasons.push(format!(
            "charter unclear: owner retest agreement {r:.3} is below agreement_min {agreement_min:.3}"
        ));
    }

    let coin_p_value = if non_tie_pairs > 0 {
        binomial_p_value_ge(agreements, non_tie_pairs, 0.5)
    } else {
        1.0
    };
    let trivial_p_value = if non_tie_pairs > 0 {
        binomial_p_value_ge(agreements, non_tie_pairs, best_trivial_rate)
    } else {
        1.0
    };

    let passes_agreement_min =
        non_tie_pairs > 0 && agreement_min.is_finite() && (agreement_rate + 1e-12 >= agreement_min);
    let beats_coin = non_tie_pairs > 0 && coin_p_value < J09_ALPHA;
    let beats_trivial = non_tie_pairs > 0 && trivial_p_value < J09_ALPHA;

    if charter_unclear {
        return J09Report {
            status: J09Status::Fail,
            non_tie_pairs,
            agreements,
            agreement_rate,
            agreement_min,
            passes_agreement_min,
            coin_p_value,
            beats_coin,
            best_trivial_rate,
            trivial_p_value,
            beats_trivial,
            retest_agreement,
            charter_unclear: true,
            reasons,
        };
    }

    if non_tie_pairs < MIN_J09_TEST_PAIRS {
        reasons.push(format!(
            "not_run: found {non_tie_pairs} non-tie test pairs, need at least {MIN_J09_TEST_PAIRS}"
        ));
        return J09Report {
            status: J09Status::NotRun,
            non_tie_pairs,
            agreements,
            agreement_rate,
            agreement_min,
            passes_agreement_min: false,
            coin_p_value,
            beats_coin: false,
            best_trivial_rate,
            trivial_p_value,
            beats_trivial: false,
            retest_agreement,
            charter_unclear: false,
            reasons,
        };
    }

    if !passes_agreement_min {
        reasons.push(format!(
            "agreement rate {agreement_rate:.3} ({agreements}/{non_tie_pairs}) is below agreement_min {agreement_min:.3}"
        ));
    }
    if !beats_coin {
        reasons.push(format!(
            "does not beat coin at 5% one-sided (p = {coin_p_value:.4})"
        ));
    }
    if !beats_trivial {
        reasons.push(format!(
            "does not beat best trivial rule ({best_trivial_rate:.3}) at 5% one-sided (p = {trivial_p_value:.4})"
        ));
    }

    let status = if passes_agreement_min && beats_coin && beats_trivial {
        J09Status::Pass
    } else {
        J09Status::Fail
    };

    J09Report {
        status,
        non_tie_pairs,
        agreements,
        agreement_rate,
        agreement_min,
        passes_agreement_min,
        coin_p_value,
        beats_coin,
        best_trivial_rate,
        trivial_p_value,
        beats_trivial,
        retest_agreement,
        charter_unclear: false,
        reasons,
    }
}

/// Evaluate owner blind promotion check (`11-goals-and-judges.md` §9.4 step 3):
/// new base is confirmed when owner prefers `A` (candidate) over `B` (old champion)
/// on enough non-tie pairs to beat a fair coin at 5% one-sided (e.g. 10 of 12).
///
/// Returns `(confirmed, preferred_new, non_tie_total, p_value)`.
pub fn evaluate_owner_promotion(choices: &[PairChoice]) -> (bool, usize, usize, f64) {
    let mut non_tie = 0usize;
    let mut preferred_new = 0usize;
    for &c in choices {
        match c {
            PairChoice::A => {
                non_tie += 1;
                preferred_new += 1;
            }
            PairChoice::B => {
                non_tie += 1;
            }
            PairChoice::Tie => {}
        }
    }
    if non_tie == 0 {
        return (false, 0, 0, 1.0);
    }
    let p_value = binomial_p_value_ge(preferred_new, non_tie, 0.5);
    (p_value < J09_ALPHA, preferred_new, non_tie, p_value)
}
