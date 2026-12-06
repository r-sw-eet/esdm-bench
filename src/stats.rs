//! Latency summaries. Every sample is kept (a run has at most some ten thousand), so the
//! percentiles are exact, not bucketed.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Lat {
    pub n: u64,
    pub mean_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
}

pub fn summarize(samples_us: &[u64]) -> Lat {
    if samples_us.is_empty() {
        return Lat::default();
    }
    let mut v = samples_us.to_vec();
    v.sort_unstable();
    let pct = |p: f64| {
        let idx = ((p * v.len() as f64).ceil() as usize).clamp(1, v.len()) - 1;
        v[idx] as f64 / 1000.0
    };
    let r = |x: f64| (x * 1000.0).round() / 1000.0;
    Lat {
        n: v.len() as u64,
        mean_ms: r(v.iter().sum::<u64>() as f64 / v.len() as f64 / 1000.0),
        p50_ms: r(pct(0.50)),
        p95_ms: r(pct(0.95)),
        p99_ms: r(pct(0.99)),
        max_ms: r(*v.last().unwrap() as f64 / 1000.0),
    }
}

pub fn median(xs: &[f64]) -> Option<f64> {
    if xs.is_empty() {
        return None;
    }
    let mut v = xs.to_vec();
    v.sort_by(f64::total_cmp);
    let m = v.len() / 2;
    Some(if v.len() % 2 == 1 { v[m] } else { (v[m - 1] + v[m]) / 2.0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_rank_percentiles() {
        let s: Vec<u64> = (1..=100).map(|x| x * 1000).collect();
        let l = summarize(&s);
        assert_eq!(l.p50_ms, 50.0);
        assert_eq!(l.p95_ms, 95.0);
        assert_eq!(l.p99_ms, 99.0);
        assert_eq!(l.max_ms, 100.0);
        assert_eq!(l.n, 100);
    }

    #[test]
    fn median_of_even_count() {
        assert_eq!(median(&[4.0, 1.0, 3.0, 2.0]), Some(2.5));
        assert_eq!(median(&[]), None);
    }
}
