// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! The backoff schedule both OTLP exporters share (`_MAX_RETRIES`/`_MAX_RETRYS`, `2**n *
//! random.uniform(1 - jitter, 1 + jitter)` of their `export` loops).

use rustotel_core::entropy::random_bytes;
use std::time::Duration;

/// `_MAX_RETRIES`.
pub(crate) const MAX_RETRYS: u32 = 6;

/// `_DEFAULT_JITTER`: the backoff varies by +/-20%.
const DEFAULT_JITTER: f64 = 0.2;

/// xorshift64* for the backoff jitter: cheap, not for security.
pub(crate) struct Jitter {
    state: u64,
    amplitude: f64,
}

impl Jitter {
    pub(crate) fn new() -> Self {
        Self::with_amplitude(DEFAULT_JITTER)
    }

    /// `jitter` of `_OTLPHTTPClient`, clamped to `[0, 1]`.
    pub(crate) fn with_amplitude(amplitude: f64) -> Self {
        Jitter {
            state: Self::fresh_state(),
            amplitude: amplitude.clamp(0.0, 1.0),
        }
    }

    /// Never zero, the one state xorshift cannot leave.
    fn fresh_state() -> u64 {
        u64::from_le_bytes(random_bytes::<8>()) | 1
    }

    /// Draws a new seed: a forked child would otherwise replay its parent's backoffs.
    pub(crate) fn reseed(&mut self) {
        self.state = Self::fresh_state();
    }

    /// Uniform in `[low, high)`.
    fn uniform(&mut self, low: f64, high: f64) -> f64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        // The top 53 bits are exactly representable in an `f64`.
        let unit = (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64;
        low + (high - low) * unit
    }

    /// The wait before attempt `retry_num + 1`: `2**retry_num` seconds with the jitter.
    pub(crate) fn backoff(&mut self, retry_num: u32) -> Duration {
        let spread = self.amplitude;
        Duration::from_secs_f64(
            f64::from(1u32 << retry_num) * self.uniform(1.0 - spread, 1.0 + spread),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jitter_stays_in_range_and_is_never_stuck() {
        let mut jitter = Jitter::new();
        let draws: Vec<f64> = (0..64).map(|_| jitter.uniform(0.8, 1.2)).collect();
        assert!(draws.iter().all(|d| (0.8..1.2).contains(d)));
        assert!(draws.windows(2).any(|pair| pair[0] != pair[1]));
    }

    #[test]
    fn reseeding_starts_a_new_sequence() {
        let mut parent = Jitter::new();
        let mut child = Jitter::new();
        child.state = parent.state;
        child.reseed();
        let parent_draws: Vec<f64> = (0..4).map(|_| parent.uniform(0.0, 1.0)).collect();
        let child_draws: Vec<f64> = (0..4).map(|_| child.uniform(0.0, 1.0)).collect();
        assert_ne!(parent_draws, child_draws);
    }
}
