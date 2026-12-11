// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Id generation: `sdk/trace/id_generator.py`.
//!
//! `RandomIdGenerator` draws uniformly random non-zero ids from a per-thread xoshiro256++ (no
//! dependencies, no lock) seeded from [`entropy`](crate::entropy). [`after_fork_child`] makes
//! every thread reseed on its next draw, which Python gets for free from `os.fork` reseeding
//! `random`.

use crate::entropy::random_bytes;
use crate::types::{SpanId, TraceId};
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

/// `IdGenerator`: produces the ids of new spans. Called on the span-start hot path from every
/// thread, so implementations must be cheap and must not return `0`.
pub trait IdGenerator: Send + Sync {
    /// A new non-zero span id.
    fn generate_span_id(&self) -> SpanId;

    /// A new non-zero trace id.
    fn generate_trace_id(&self) -> TraceId;

    /// Whether the 56 least significant bits of generated trace ids are uniformly random
    /// (sets the `random-trace-id` flag of root spans). `false` unless overridden.
    fn is_trace_id_random(&self) -> bool {
        false
    }
}

/// Bumped by [`after_fork_child`]; a thread-local generator whose generation differs reseeds.
static GENERATION: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
struct Xoshiro256PlusPlus {
    s: [u64; 4],
    generation: u64,
}

impl Xoshiro256PlusPlus {
    /// Never matches the real generation (it starts at 0 and only grows by one per fork, so
    /// `u64::MAX` is unreachable in practice): forces seeding on first use.
    const UNSEEDED: Self = Xoshiro256PlusPlus {
        s: [0; 4],
        generation: u64::MAX,
    };

    #[inline]
    fn next_u64(&mut self) -> u64 {
        let s = &mut self.s;
        let result = s[0].wrapping_add(s[3]).rotate_left(23).wrapping_add(s[0]);
        let t = s[1] << 17;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(45);
        result
    }

    fn reseed(&mut self) {
        // Read the generation first: a fork racing with this reseed only causes one extra reseed.
        self.generation = GENERATION.load(Ordering::Acquire);
        self.s = os_seed();
    }
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// 256 bits of OS entropy, never all zero (the one state xoshiro cannot leave).
fn os_seed() -> [u64; 4] {
    let bytes = random_bytes::<32>();
    let seed = std::array::from_fn(|i| {
        let mut word = [0u8; 8];
        word.copy_from_slice(&bytes[i * 8..(i + 1) * 8]);
        u64::from_le_bytes(word)
    });
    if seed == [0; 4] {
        let mut mix = 0x1234_5678_9ABC_DEF0;
        return [0; 4].map(|_| splitmix64(&mut mix));
    }
    seed
}

thread_local! {
    static RNG: Cell<Xoshiro256PlusPlus> = const { Cell::new(Xoshiro256PlusPlus::UNSEEDED) };
}

fn next_u64() -> u64 {
    RNG.with(|cell| {
        let mut rng = cell.get();
        if rng.generation != GENERATION.load(Ordering::Relaxed) {
            rng.reseed();
        }
        let v = rng.next_u64();
        cell.set(rng);
        v
    })
}

/// `while x == INVALID: x = getrandbits(..)`: draws until `next` returns a non-zero value.
fn non_zero_u64(mut next: impl FnMut() -> u64) -> u64 {
    loop {
        let v = next();
        if v != 0 {
            return v;
        }
    }
}

/// The 128-bit variant of [`non_zero_u64`]: two draws (high word first) per attempt.
fn non_zero_u128(mut next: impl FnMut() -> u64) -> u128 {
    loop {
        let hi = u128::from(next());
        let lo = u128::from(next());
        let v = (hi << 64) | lo;
        if v != 0 {
            return v;
        }
    }
}

/// `RandomIdGenerator`: uniformly random non-zero ids.
#[derive(Clone, Copy, Debug, Default)]
pub struct RandomIdGenerator;

impl IdGenerator for RandomIdGenerator {
    fn generate_span_id(&self) -> SpanId {
        non_zero_u64(next_u64)
    }

    fn generate_trace_id(&self) -> TraceId {
        non_zero_u128(next_u64)
    }

    fn is_trace_id_random(&self) -> bool {
        true
    }
}

/// Call in the child process after `fork()` (the Python bindings register it with
/// `os.register_at_fork(after_in_child=...)`): every thread-local generator reseeds lazily, so
/// parent and child never emit the same ids.
pub fn after_fork_child() {
    GENERATION.fetch_add(1, Ordering::AcqRel);
}

#[cfg(test)]
mod tests {
    use super::*;

    // ported from tests/trace/test_trace.py::TestRandomIdGenerator::test_generate_span_id_avoids_invalid
    #[test]
    fn test_generate_span_id_avoids_invalid() {
        let mut calls = 0;
        let mut seq = [0u64, 0x0000_0000_DEAD_BEF0].into_iter();
        let id = non_zero_u64(|| {
            calls += 1;
            seq.next().unwrap()
        });
        assert_ne!(id, 0);
        assert_eq!(id, 0x0000_0000_DEAD_BEF0);
        assert_eq!(calls, 2);
    }

    // ported from tests/trace/test_trace.py::TestRandomIdGenerator::test_generate_trace_id_avoids_invalid
    #[test]
    fn test_generate_trace_id_avoids_invalid() {
        // two 64-bit draws per attempt: the first attempt is all zero, the second is 0xDEADBEEF
        let mut calls = 0;
        let mut seq = [0u64, 0, 0, 0xDEAD_BEEF].into_iter();
        let id = non_zero_u128(|| {
            calls += 1;
            seq.next().unwrap()
        });
        assert_ne!(id, 0);
        assert_eq!(id, 0xDEAD_BEEF);
        assert_eq!(calls, 4);
    }

    // ported from tests/trace/test_trace.py::TestRandomIdGenerator::test_is_trace_id_random_returns_true
    #[test]
    fn test_is_trace_id_random_returns_true() {
        assert!(RandomIdGenerator.is_trace_id_random());
    }

    #[test]
    fn default_generator_is_not_random() {
        struct G;
        impl IdGenerator for G {
            fn generate_span_id(&self) -> SpanId {
                1
            }
            fn generate_trace_id(&self) -> TraceId {
                1
            }
        }
        assert!(!G.is_trace_id_random());
    }

    #[test]
    fn ids_are_non_zero_and_distinct() {
        let g = RandomIdGenerator;
        let mut seen = std::collections::HashSet::new();
        for _ in 0..10_000 {
            let t = g.generate_trace_id();
            let s = g.generate_span_id();
            assert_ne!(t, 0);
            assert_ne!(s, 0);
            assert!(seen.insert(t));
        }
    }

    #[test]
    fn threads_get_independent_streams() {
        let handles: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(|| {
                    (0..8)
                        .map(|_| RandomIdGenerator.generate_span_id())
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut all = std::collections::HashSet::new();
        for h in handles {
            for id in h.join().unwrap() {
                assert!(all.insert(id));
            }
        }
    }

    #[test]
    fn after_fork_child_reseeds_the_thread_local_generator() {
        // run on a fresh thread so the thread-local state is private to this test
        std::thread::spawn(|| {
            let g = RandomIdGenerator;
            let _ = g.generate_span_id();
            let before = RNG.with(|c| c.get().s);
            // simulate a forked child: same state, bumped generation
            after_fork_child();
            let _ = g.generate_span_id();
            let after = RNG.with(|c| c.get());
            // a reseed replaces the whole state; advancing one step would only permute it
            assert_ne!(after.s[0], before[0]);
            assert_eq!(after.generation, GENERATION.load(Ordering::Relaxed));
        })
        .join()
        .unwrap();
    }

    #[test]
    fn xoshiro_reference_vector() {
        // reference outputs of xoshiro256++ for state [1, 2, 3, 4] (Vigna's reference code)
        let mut r = Xoshiro256PlusPlus {
            s: [1, 2, 3, 4],
            generation: 0,
        };
        assert_eq!(r.next_u64(), 41943041);
        assert_eq!(r.next_u64(), 58720359);
        assert_eq!(r.next_u64(), 3588806011781223);
        assert_eq!(r.next_u64(), 3591011842654386);
    }
}
