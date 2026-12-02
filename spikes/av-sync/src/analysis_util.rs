//! Tiny statistics helpers for the report.

pub fn min(v: &[f64]) -> f64 {
    v.iter().copied().fold(f64::INFINITY, f64::min)
}

pub fn max(v: &[f64]) -> f64 {
    v.iter().copied().fold(f64::NEG_INFINITY, f64::max)
}

/// Value at quantile q (0..=1) of a copy of `v`, nearest-rank.
pub fn pct(v: &[f64], q: f64) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    s[((s.len() - 1) as f64 * q).round() as usize]
}

/// "n=.. min .. p50 .. p99 .. max .. mean .."
pub fn summary(v: &[f64]) -> String {
    if v.is_empty() {
        return "n=0".into();
    }
    let mean = v.iter().sum::<f64>() / v.len() as f64;
    format!(
        "n={} min {:.2} p50 {:.2} p99 {:.2} max {:.2} mean {:.2}",
        v.len(),
        min(v),
        pct(v, 0.5),
        pct(v, 0.99),
        max(v),
        mean
    )
}
