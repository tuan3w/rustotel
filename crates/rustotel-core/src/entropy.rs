//! Operating-system entropy for seeds and identifiers (not for cryptography).
//!
//! The single source of random bytes of the workspace: the id generator, the service instance
//! id and the exporter backoff jitter all draw from [`random_bytes`], so each of them can reseed
//! after a `fork` by simply asking again.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Distinguishes two fallback draws made within the clock's resolution.
static FALLBACK_COUNTER: AtomicU64 = AtomicU64::new(0);

/// `N` random bytes from `/dev/urandom`, or, where that cannot be read, from std's randomly
/// keyed `SipHash` mixed with the clock, the process id and a counter.
///
/// Every call reads fresh entropy: there is no state a forked child could share with its parent.
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    if !fill_from_urandom(&mut bytes) {
        fill_from_hashers(&mut bytes);
    }
    bytes
}

fn fill_from_urandom(bytes: &mut [u8]) -> bool {
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(bytes))
        .is_ok()
}

fn fill_from_hashers(bytes: &mut [u8]) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let draw = FALLBACK_COUNTER.fetch_add(1, Ordering::Relaxed);
    for (index, chunk) in bytes.chunks_mut(8).enumerate() {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u128(nanos);
        hasher.write_u32(std::process::id());
        hasher.write_u64(draw);
        hasher.write_usize(index);
        chunk.copy_from_slice(&hasher.finish().to_le_bytes()[..chunk.len()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_are_independent() {
        assert_ne!(random_bytes::<16>(), random_bytes::<16>());
    }

    #[test]
    fn fallback_fills_every_byte_and_differs_between_draws() {
        let mut first = [0u8; 13];
        let mut second = [0u8; 13];
        fill_from_hashers(&mut first);
        fill_from_hashers(&mut second);
        assert_ne!(first, second);
        assert!(
            first[8..].iter().any(|&b| b != 0),
            "the short tail chunk is filled"
        );
    }
}
