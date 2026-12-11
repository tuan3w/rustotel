// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! `http_capture_headers_server_request/response` and `..._sanitize_fields`: the headers that
//! become `http.request.header.*` / `http.response.header.*` span attributes.

use super::matcher::{Anchor, Matcher};
use super::scope::{decode_header, for_each_header, ScopeResult};
use pyo3::prelude::*;
use rustotel_core::Value;
use rustotel_http::{normalise_request_header_name, normalise_response_header_name};

const REDACTED: &str = "[REDACTED]";

#[derive(Clone, Copy)]
pub(super) enum Direction {
    Request,
    Response,
}

pub(super) struct HeaderCapture {
    request: Option<Matcher>,
    response: Option<Matcher>,
    sanitize: Matcher,
}

impl HeaderCapture {
    pub(super) fn new(
        request: Option<Vec<String>>,
        response: Option<Vec<String>>,
        sanitize: Vec<String>,
    ) -> Self {
        let matcher = |patterns: Vec<String>| Matcher::new(patterns, Anchor::Full);
        HeaderCapture {
            request: request.map(matcher),
            response: response.map(matcher),
            sanitize: Matcher::new(sanitize, Anchor::Search),
        }
    }

    /// Compiles the sanitiser now, where the stock `SanitizeValue.__init__` compiles it.
    pub(super) fn compile_sanitizer(&self, py: Python<'_>) -> PyResult<()> {
        self.sanitize.compile_now(py)
    }

    pub(super) fn captures(&self, direction: Direction) -> bool {
        self.matcher(direction).is_some()
    }

    fn matcher(&self, direction: Direction) -> Option<&Matcher> {
        match direction {
            Direction::Request => self.request.as_ref(),
            Direction::Response => self.response.as_ref(),
        }
    }

    /// `collect_custom_headers_attributes` for a scope or message `headers` list: the matching
    /// headers grouped by name, sanitised, under their normalised attribute names (a later name
    /// that normalises to an earlier key replaces its value, keeping its position).
    pub(super) fn attributes(
        &self,
        py: Python<'_>,
        direction: Direction,
        headers: Option<&Bound<'_, PyAny>>,
    ) -> ScopeResult<Vec<(String, Value)>> {
        let (Some(capture), Some(headers)) = (self.matcher(direction), headers) else {
            return Ok(Vec::new());
        };
        let mut groups: Vec<(String, Vec<String>)> = Vec::new();
        for_each_header(headers, |name, value| {
            let name = decode_header(&name)?;
            if !capture.matches(py, &name)? {
                return Ok(());
            }
            let value = decode_header(&value)?;
            let value = if !self.sanitize.is_empty() && self.sanitize.matches(py, &name)? {
                REDACTED.to_owned()
            } else {
                value.into_owned()
            };
            match groups.iter_mut().find(|(known, _)| *known == name) {
                Some((_, values)) => values.push(value),
                None => groups.push((name.into_owned(), vec![value])),
            }
            Ok(())
        })?;
        let mut out: Vec<(String, Value)> = Vec::with_capacity(groups.len());
        for (name, values) in groups {
            let key = match direction {
                Direction::Request => normalise_request_header_name(&name),
                Direction::Response => normalise_response_header_name(&name),
            };
            let value = Value::Array(values.into_iter().map(Value::String).collect());
            match out.iter_mut().find(|(known, _)| *known == key) {
                Some(slot) => slot.1 = value,
                None => out.push((key, value)),
            }
        }
        Ok(out)
    }
}
