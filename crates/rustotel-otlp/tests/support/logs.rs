// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Captures the `diag` log records of the process for assertions.

use rustotel_core::diag::{self, Level};
use std::sync::{Mutex, Once};

static LOGS: Mutex<Vec<(Level, String, String)>> = Mutex::new(Vec::new());

pub fn capture_logs() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        diag::set_handler(Box::new(|level, logger, message| {
            LOGS.lock()
                .unwrap()
                .push((level, logger.to_owned(), message.to_owned()));
        }));
    });
}

pub fn logs_containing(needle: &str) -> Vec<(Level, String, String)> {
    LOGS.lock()
        .unwrap()
        .iter()
        .filter(|(_, _, m)| m.contains(needle))
        .cloned()
        .collect()
}
