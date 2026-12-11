// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! `excluded_urls`: which request URLs are not traced.

use super::api::api;
use pyo3::prelude::*;
use pyo3::types::PyString;
use rustotel_http::{split_excluded_urls, Excluder};

pub(super) enum Excluded {
    Nothing,
    /// Only literal patterns: substring search without Python.
    Native(Excluder),
    /// `re.compile("|".join(patterns)).search`.
    Regex(Py<PyAny>),
    /// An object with `url_disabled(url)` that is not the stock `ExcludeList`.
    Custom(Py<PyAny>),
}

impl Excluded {
    /// `excluded_urls` as the stock middleware accepts it: `None`, a comma-separated string of
    /// regexes, or an `ExcludeList`-like object.
    pub(super) fn from_py(py: Python<'_>, arg: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        let Some(arg) = arg.filter(|a| !a.is_none()) else {
            return Ok(Excluded::Nothing);
        };
        if let Ok(text) = arg.cast::<PyString>() {
            let text = text.to_cow()?;
            return Self::from_patterns(py, &split_excluded_urls(&text));
        }
        let stock_list = py
            .import("opentelemetry.util.http")?
            .getattr("ExcludeList")?;
        if arg.get_type().is(&stock_list) {
            let list = arg.getattr("_excluded_urls")?;
            let patterns = list
                .try_iter()?
                .map(|p| p?.extract::<String>())
                .collect::<PyResult<Vec<_>>>()?;
            let refs: Vec<&str> = patterns.iter().map(String::as_str).collect();
            return Self::from_patterns(py, &refs);
        }
        Ok(Excluded::Custom(arg.clone().unbind()))
    }

    fn from_patterns(py: Python<'_>, patterns: &[&str]) -> PyResult<Self> {
        if patterns.is_empty() {
            return Ok(Excluded::Nothing);
        }
        if let Some(native) = Excluder::compile(patterns) {
            return Ok(Excluded::Native(native));
        }
        let re = api(py)?.re(py);
        let compiled = re.call_method1("compile", (patterns.join("|"),))?;
        Ok(Excluded::Regex(compiled.getattr("search")?.unbind()))
    }

    pub(super) fn is_nothing(&self) -> bool {
        matches!(self, Excluded::Nothing)
    }

    pub(super) fn url_disabled(&self, py: Python<'_>, url: &str) -> PyResult<bool> {
        match self {
            Excluded::Nothing => Ok(false),
            Excluded::Native(native) => Ok(native.url_disabled(url)),
            Excluded::Regex(search) => Ok(!search.bind(py).call1((url,))?.is_none()),
            Excluded::Custom(list) => list
                .bind(py)
                .call_method1("url_disabled", (url,))?
                .is_truthy(),
        }
    }
}
