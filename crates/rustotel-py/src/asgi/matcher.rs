// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! Name matching for header capture and header sanitising.
//!
//! The patterns are Python regular expressions, matched case-insensitively. A list made only of
//! simple patterns (see [`rustotel_http::NamePatterns`]) is matched natively; every other list,
//! and any name that is not plain ASCII, is matched by `re.compile("|".join(patterns),
//! re.IGNORECASE)` exactly as the stock code builds it. The compiled regex is created when first
//! needed, so an invalid pattern raises where the stock code raises.

use super::api::api;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use rustotel_http::{is_matchable, NamePatterns};

/// Which `re` entry point the stock code applies to the names.
#[derive(Clone, Copy)]
pub(super) enum Anchor {
    /// `fullmatch` (header capture).
    Full,
    /// `search` (header sanitising).
    Search,
}

pub(super) struct Matcher {
    patterns: Vec<String>,
    anchor: Anchor,
    native: Option<NamePatterns>,
    regex: PyOnceLock<Py<PyAny>>,
}

impl Matcher {
    pub(super) fn new(patterns: Vec<String>, anchor: Anchor) -> Self {
        let refs: Vec<&str> = patterns.iter().map(String::as_str).collect();
        let native = NamePatterns::compile(&refs);
        Matcher {
            patterns,
            anchor,
            native,
            regex: PyOnceLock::new(),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    /// Compiles the Python regex now, so that an invalid pattern fails at construction.
    pub(super) fn compile_now(&self, py: Python<'_>) -> PyResult<()> {
        if self.native.is_none() {
            self.regex(py)?;
        }
        Ok(())
    }

    fn regex<'a>(&'a self, py: Python<'a>) -> PyResult<&'a Py<PyAny>> {
        self.regex.get_or_try_init(py, || {
            let re = api(py)?.re(py);
            let flags = re.getattr("IGNORECASE")?;
            let compiled = re.call_method1("compile", (self.patterns.join("|"), flags))?;
            let entry = match self.anchor {
                Anchor::Full => "fullmatch",
                Anchor::Search => "search",
            };
            Ok(compiled.getattr(entry)?.unbind())
        })
    }

    pub(super) fn matches(&self, py: Python<'_>, name: &str) -> PyResult<bool> {
        match &self.native {
            Some(native) if is_matchable(name) => Ok(match self.anchor {
                Anchor::Full => native.full_match(name),
                Anchor::Search => native.search(name),
            }),
            _ => self.regex(py)?.bind(py).call1((name,))?.is_truthy(),
        }
    }
}
