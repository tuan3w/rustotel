// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! The error of every configuration the SDK rejects.

use std::fmt;

/// A configuration the Python SDK rejects with `ValueError`: a sampler ratio outside
/// `[0.0, 1.0]`, a negative or unparsable span limit. The field is the exact Python message.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ConfigError(pub String);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}
