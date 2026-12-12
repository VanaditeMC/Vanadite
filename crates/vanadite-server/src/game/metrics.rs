//! Tick timing statistics.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

const WINDOW: usize = 100;

#[derive(Debug, Default, Clone)]
pub struct RegionLoad {
    pub regions: usize,
    pub players: usize,
    pub slowest: Duration,
    pub total: Duration,
}

#[derive(Debug, Default)]
pub struct Metrics {
    ticks: VecDeque<(Instant, Duration)>,
    pub last_regions: RegionLoad,
}

impl Metrics {
    pub fn record(&mut self, start: Instant, took: Duration) {
        if self.ticks.len() == WINDOW {
            self.ticks.pop_front();
        }
        self.ticks.push_back((start, took));
    }

    /// Ticks per second over the last 100 ticks (at most 20).
    pub fn tps(&self) -> f64 {
        match (self.ticks.front(), self.ticks.back()) {
            (Some(first), Some(last)) if self.ticks.len() > 1 => {
                let span = last.0.duration_since(first.0).as_secs_f64();
                if span <= 0.0 {
                    20.0
                } else {
                    ((self.ticks.len() - 1) as f64 / span).min(20.0)
                }
            }
            _ => 20.0,
        }
    }

    /// Mean milliseconds per tick over the last 100 ticks.
    pub fn mspt(&self) -> f64 {
        if self.ticks.is_empty() {
            return 0.0;
        }
        self.ticks.iter().map(|(_, d)| d.as_secs_f64()).sum::<f64>() * 1000.0
            / self.ticks.len() as f64
    }

    pub fn max_mspt(&self) -> f64 {
        self.ticks
            .iter()
            .map(|(_, d)| d.as_secs_f64() * 1000.0)
            .fold(0.0, f64::max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tps_and_mspt() {
        let mut m = Metrics::default();
        let t0 = Instant::now();
        for i in 0..21u32 {
            m.record(
                t0 + Duration::from_millis(u64::from(i) * 100),
                Duration::from_millis(10),
            );
        }
        assert!((m.tps() - 10.0).abs() < 0.01);
        assert!((m.mspt() - 10.0).abs() < 0.01);
    }
}
