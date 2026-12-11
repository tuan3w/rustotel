// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! Golden tests: every expectation in `tests/golden/*.tsv` was produced by the stock Python
//! functions (see `tests/golden/gen.py`).

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    reason = "test helpers: a malformed golden file must abort the test with a message"
)]

#[path = "golden/reader.rs"]
mod reader;

use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;

use reader::{rows, Row, Val};
use rustotel_http::metrics;
use rustotel_http::pystr::{is_space, strip, unquote};
use rustotel_http::{
    active_requests_attributes, asgi_default_name, collect_request_attributes, duration_attributes,
    fastapi_route_name, host_port_url, int_from_python_str, is_matchable, literal_prefix,
    needs_python_redaction, normalise_request_header_name, normalise_response_header_name,
    redact_query_string, redact_value, sanitize_method, server_status, split_excluded_urls,
    starlette_route_name, synthetic_type, AttrValue, Attributes, ClientAddr, Excluder, HttpStatus,
    NamePatterns, Prefix, PythonInt, RequestView, RouteIndex, ServerAddr, SpanStatusKind,
    StabilityMode,
};

fn mode(name: &str) -> StabilityMode {
    match name {
        "default" => StabilityMode::Default,
        "http" => StabilityMode::Http,
        "http/dup" => StabilityMode::HttpDup,
        other => panic!("unknown mode {other}"),
    }
}

fn val(value: &AttrValue<'_>) -> Val {
    match value {
        AttrValue::Str(text) => Val::Str(text.to_string()),
        AttrValue::Int(number) => Val::Int(*number),
    }
}

fn flat(attrs: &Attributes<'_>) -> Vec<(String, Val)> {
    attrs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), val(value)))
        .collect()
}

fn flat_refs(attrs: &[(&'static str, &AttrValue<'_>)]) -> Vec<(String, Val)> {
    attrs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), val(value)))
        .collect()
}

fn as_refs(strings: &[String]) -> Vec<&str> {
    strings.iter().map(String::as_str).collect()
}

/// The request fields of a golden row, owned.
struct Scope {
    scheme: Option<String>,
    server: Option<(String, Option<i64>)>,
    http_version: Option<String>,
    path: Option<String>,
    query_string: Option<String>,
    method: Option<String>,
    hosts: Vec<String>,
    user_agent: Option<String>,
    client: Option<(Option<String>, Option<i64>)>,
}

impl Scope {
    fn read(row: &mut Row) -> Self {
        Self {
            scheme: row.opt_str(),
            server: row
                .opt_addr()
                .map(|(host, port)| (host.expect("server host"), port)),
            http_version: row.opt_str(),
            path: row.opt_str(),
            query_string: row.opt_str(),
            method: row.opt_str(),
            hosts: row.strs(),
            user_agent: row.opt_str(),
            client: row.opt_addr(),
        }
    }

    fn with_view<R>(&self, run: impl FnOnce(&RequestView<'_>) -> R) -> R {
        let hosts = as_refs(&self.hosts);
        let view = RequestView {
            scheme: self.scheme.as_deref(),
            server: self
                .server
                .as_ref()
                .map(|(host, port)| ServerAddr { host, port: *port }),
            http_version: self.http_version.as_deref(),
            path: self.path.as_deref(),
            query_string: self.query_string.as_deref(),
            method: self.method.as_deref(),
            hosts: &hosts,
            user_agent: self.user_agent.as_deref(),
            client: self.client.as_ref().map(|(host, port)| ClientAddr {
                host: host.as_deref(),
                port: *port,
            }),
        };
        run(&view)
    }
}

#[test]
fn stability_mode_and_schema_url() {
    let all = rows("semconv.tsv");
    assert!(all.len() >= 80);
    for mut row in all {
        let opt_in = row.opt_str();
        let expected = mode(&row.str());
        let (old, new, schema) = (row.bool(), row.bool(), row.str());
        let actual = StabilityMode::from_opt_in(opt_in.as_deref());
        assert_eq!(actual, expected, "{} {opt_in:?}", row.context());
        assert_eq!((actual.report_old(), actual.report_new()), (old, new));
        assert_eq!(actual.schema_url(), schema);
    }
}

#[test]
fn sanitize_method_matches_stock() {
    let all = rows("sanitize_method.tsv");
    assert!(all.len() >= 300);
    for mut row in all {
        let (method, capture, expected) = (row.str(), row.bool(), row.str());
        assert_eq!(
            sanitize_method(&method, capture),
            expected,
            "{} {method:?} {capture}",
            row.context()
        );
    }
}

#[test]
fn host_port_url_matches_stock() {
    let all = rows("host_port_url.tsv");
    assert!(all.len() >= 400);
    for mut row in all {
        let scope = Scope::read(&mut row);
        let (server_host, port, url) = (row.str(), row.opt_int(), row.str());
        let actual = scope.with_view(host_port_url);
        assert_eq!(
            (actual.server_host, actual.port, actual.url),
            (server_host, port, url),
            "{}",
            row.context()
        );
        row.finish();
    }
}

#[test]
fn collect_request_attributes_matches_stock() {
    let all = rows("collect_request_attributes.tsv");
    assert!(all.len() >= 1000);
    let (mut redactions_skipped, mut redactions_run) = (0, 0);
    for mut row in all {
        let scope = Scope::read(&mut row);
        let (mode, capture) = (mode(&row.str()), row.bool());
        let (before, redacted) = (row.opt_str(), row.opt_str());
        let expected = row.attrs();
        let called = Cell::new(false);
        let actual = scope
            .with_view(|view| {
                collect_request_attributes::<Infallible>(view, mode, capture, |url| {
                    called.set(true);
                    assert_eq!(
                        Some(url),
                        before.as_deref(),
                        "{}: redacted another url",
                        row.context()
                    );
                    Ok(redacted.clone().expect("stock redacted"))
                })
                .map(|attrs| flat(&attrs))
            })
            .unwrap_or_else(|never| match never {});
        assert_eq!(actual, expected, "{}", row.context());
        let url = before.as_deref();
        assert_eq!(
            called.get(),
            url.is_some_and(needs_python_redaction),
            "{}",
            row.context()
        );
        match (url, called.get()) {
            (Some(_), true) => redactions_run += 1,
            (Some(url), false) => {
                redactions_skipped += 1;
                assert_eq!(
                    redacted.as_deref(),
                    Some(url),
                    "{}: skipped a redaction that changes the url",
                    row.context()
                );
            }
            (None, _) => assert!(!mode.report_old()),
        }
        row.finish();
    }
    assert!(
        redactions_run > 20 && redactions_skipped > 200,
        "{redactions_run} {redactions_skipped}"
    );
}

#[test]
fn redact_query_string_matches_stock() {
    let all = rows("redact_query.tsv");
    assert!(all.len() >= 2000);
    let mut changed = 0;
    for mut row in all {
        let (query, expected) = (row.str(), row.str());
        let actual = redact_query_string(&query);
        assert_eq!(actual, expected, "{} {query:?}", row.context());
        assert_eq!(
            matches!(actual, std::borrow::Cow::Owned(_)),
            query != expected,
            "{} {query:?}: owned exactly when something was redacted",
            row.context()
        );
        changed += usize::from(query != expected);
    }
    assert!(
        changed > 500,
        "the data must contain real redactions: {changed}"
    );
}

#[test]
fn redaction_predicate_never_hides_a_change() {
    let all = rows("redact.tsv");
    assert!(all.len() >= 2000);
    let (mut skipped, mut changed) = (0, 0);
    for mut row in all {
        let (url, redacted) = (row.str(), row.str());
        if url != redacted {
            changed += 1;
            assert!(
                needs_python_redaction(&url),
                "{}: {url:?} -> {redacted:?}",
                row.context()
            );
        }
        if !needs_python_redaction(&url) {
            skipped += 1;
            assert_eq!(url, redacted, "{}", row.context());
        }
    }
    assert!(
        skipped > 300,
        "the predicate must let plain urls through: {skipped}"
    );
    assert!(
        changed > 200,
        "the data must contain real redactions: {changed}"
    );
}

#[test]
fn synthetic_type_matches_stock() {
    let all = rows("user_agent.tsv");
    assert!(all.len() >= 400);
    for mut row in all {
        let (agent, expected) = (row.str(), row.opt_str());
        assert_eq!(
            synthetic_type(&agent).map(str::to_owned),
            expected,
            "{} {agent:?}",
            row.context()
        );
    }
}

#[test]
fn server_status_matches_stock() {
    let all = rows("status.tsv");
    assert!(all.len() >= 200);
    for mut row in all {
        let invalid;
        let status = if row.next_is('I') {
            HttpStatus::Code(row.int())
        } else {
            invalid = row.str();
            HttpStatus::Invalid(&invalid)
        };
        let mode = mode(&row.str());
        let (span_attrs, metric_attrs) = (row.attrs(), row.attrs());
        let (code, description) = (row.str(), row.opt_str());
        let outcome = server_status(status, mode);
        assert_eq!(flat(&outcome.attrs), span_attrs, "{}", row.context());
        assert_eq!(
            span_attrs, metric_attrs,
            "stock span and metric attributes differ"
        );
        let kind = match outcome.status {
            SpanStatusKind::Unset => "UNSET",
            SpanStatusKind::Error => "ERROR",
        };
        assert_eq!(kind, code, "{}", row.context());
        assert_eq!(outcome.description, description, "{}", row.context());
        row.finish();
    }
}

#[test]
fn int_from_python_str_matches_stock() {
    let all = rows("content_length.tsv");
    assert!(all.len() >= 600);
    for mut row in all {
        let (text, expected) = (row.str(), row.str());
        let actual = match int_from_python_str(&text) {
            PythonInt::Value(value) => format!("V{value}"),
            PythonInt::NotAnInteger => "E".to_owned(),
            PythonInt::NeedsPython => "P".to_owned(),
        };
        assert_eq!(actual, expected, "{} {text:?}", row.context());
    }
}

#[test]
fn span_names_match_stock() {
    let all = rows("span_name.tsv");
    assert!(all.len() >= 600);
    for mut row in all {
        let kind = row.str();
        let (method, subject, capture) = (row.opt_str(), row.opt_str(), row.bool());
        let (name, route) = (row.str(), row.opt_str());
        let (method, subject) = (method.as_deref(), subject.as_deref());
        let context = row.context();
        match kind.as_str() {
            "asgi" => assert_eq!(
                asgi_default_name(subject, method, capture),
                name,
                "{context}"
            ),
            "fastapi" => {
                let actual = fastapi_route_name(method, subject, capture);
                assert_eq!((actual.name, actual.route), (name, route), "{context}");
            }
            "starlette" => {
                let actual = starlette_route_name(method, subject);
                assert_eq!((actual.name, actual.route), (name, route), "{context}");
            }
            other => panic!("unknown kind {other}"),
        }
    }
}

#[test]
fn header_name_matching_matches_stock_regexes() {
    let all = rows("header_match.tsv");
    assert!(all.len() >= 3000);
    let (mut compared, mut refused) = (0, 0);
    for mut row in all {
        let patterns = row.strs();
        let (simple, name) = (row.bool(), row.str());
        let (full, search) = (row.opt_bool(), row.opt_bool());
        let compiled = NamePatterns::compile(&as_refs(&patterns));
        assert_eq!(compiled.is_some(), simple, "{} {patterns:?}", row.context());
        let Some(compiled) = compiled else {
            refused += 1;
            continue;
        };
        if !is_matchable(&name) {
            continue;
        }
        compared += 1;
        assert_eq!(
            Some(compiled.full_match(&name)),
            full,
            "{} {patterns:?} {name:?}",
            row.context()
        );
        assert_eq!(
            Some(compiled.search(&name)),
            search,
            "{} {patterns:?} {name:?}",
            row.context()
        );
    }
    assert!(compared > 1000 && refused > 500, "{compared} {refused}");
}

#[test]
fn header_value_redaction_matches_stock() {
    let all = rows("header_redact.tsv");
    assert!(all.len() >= 2000);
    let mut compared = 0;
    for mut row in all {
        let patterns = row.strs();
        let (simple, header, value, expected) = (row.bool(), row.str(), row.str(), row.str());
        let Some(compiled) = NamePatterns::compile(&as_refs(&patterns)) else {
            assert!(!simple, "{}", row.context());
            continue;
        };
        if is_matchable(&header) {
            compared += 1;
            assert_eq!(
                redact_value(Some(&compiled), &header, &value),
                expected,
                "{} {patterns:?} {header:?}",
                row.context()
            );
        }
    }
    assert!(compared > 1000, "{compared}");
}

#[test]
fn header_attribute_names_match_stock() {
    let all = rows("header_normalise.tsv");
    assert!(all.len() >= 40);
    for mut row in all {
        let (name, request, response) = (row.str(), row.str(), row.str());
        assert_eq!(
            normalise_request_header_name(&name),
            request,
            "{} {name:?}",
            row.context()
        );
        assert_eq!(
            normalise_response_header_name(&name),
            response,
            "{} {name:?}",
            row.context()
        );
    }
}

/// `collect_custom_headers_attributes` assembled from the crate's building blocks: group the
/// values by exact name, keep the names that fully match, redact, and let a later name that
/// normalises to the same key overwrite the earlier value in place (dict assignment).
#[test]
fn header_capture_assembly_matches_stock() {
    let all = rows("header_collect.tsv");
    assert!(all.len() >= 300);
    for mut row in all {
        let headers = row.list(|row| {
            let pair = row.strs();
            (pair[0].clone(), pair[1].clone())
        });
        let (capture, sanitize) = (row.strs(), row.strs());
        let expected = row.map(Row::strs);
        let capture = NamePatterns::compile(&as_refs(&capture)).expect("simple capture patterns");
        let sanitize =
            NamePatterns::compile(&as_refs(&sanitize)).expect("simple sanitize patterns");

        let mut grouped: Vec<(&str, Vec<&str>)> = Vec::new();
        for (name, value) in &headers {
            assert!(is_matchable(name));
            match grouped.iter_mut().find(|(known, _)| known == name) {
                Some((_, values)) => values.push(value),
                None => grouped.push((name, vec![value])),
            }
        }
        let mut actual: Vec<(String, Vec<String>)> = Vec::new();
        for (name, values) in grouped
            .into_iter()
            .filter(|(name, _)| capture.full_match(name))
        {
            let key = normalise_request_header_name(&name.to_lowercase());
            let values: Vec<String> = values
                .into_iter()
                .map(|value| redact_value(Some(&sanitize), name, value).into_owned())
                .collect();
            match actual.iter_mut().find(|(known, _)| *known == key) {
                Some(slot) => slot.1 = values,
                None => actual.push((key, values)),
            }
        }
        assert_eq!(actual, expected, "{}", row.context());
    }
}

#[test]
fn url_exclusion_matches_stock() {
    let all = rows("exclude.tsv");
    assert!(all.len() >= 1000);
    let mut compared = 0;
    for mut row in all {
        let patterns = row.strs();
        let (simple, url, expected) = (row.bool(), row.str(), row.opt_bool());
        let Some(excluder) = Excluder::compile(&as_refs(&patterns)) else {
            assert!(!simple, "{}", row.context());
            continue;
        };
        compared += 1;
        assert_eq!(
            Some(excluder.url_disabled(&url)),
            expected,
            "{} {patterns:?} {url:?}",
            row.context()
        );
    }
    assert!(compared > 500, "{compared}");
}

#[test]
fn excluded_url_splitting_matches_stock() {
    let all = rows("exclude_split.tsv");
    assert!(all.len() >= 200);
    for mut row in all {
        let (text, expected) = (row.str(), row.strs());
        assert_eq!(
            split_excluded_urls(&text),
            expected,
            "{} {text:?}",
            row.context()
        );
    }
}

#[test]
fn route_candidates_cover_every_stock_match() {
    let all = rows("route.tsv");
    assert!(all.len() >= 100);
    let (mut matched, mut pruned, mut total) = (0, 0, 0);
    for mut row in all {
        let formats = row.strs();
        let paths = row.strs();
        let matches = row.list(|row| row.list(|row| usize::try_from(row.int()).unwrap()));
        let prefixes: Vec<Prefix<'_>> = formats
            .iter()
            .map(|f| Prefix::from_path_format(Some(f)))
            .collect();
        let index = RouteIndex::new(&prefixes);
        let mut candidates = Vec::new();
        for (path, expected) in paths.iter().zip(&matches) {
            index.candidates(path, &mut candidates);
            assert!(
                candidates.windows(2).all(|pair| pair[0] < pair[1]),
                "{} not ascending",
                row.context()
            );
            for route in expected {
                assert!(
                    candidates.contains(route),
                    "{}: {formats:?} {path:?}: {route} not in {candidates:?}",
                    row.context()
                );
            }
            matched += expected.len();
            pruned += formats.len() - candidates.len();
            total += formats.len();
        }
        row.finish();
    }
    assert!(matched > 500, "{matched}");
    assert!(
        pruned * 3 > total,
        "the index must prune most routes: {pruned} of {total}"
    );
}

#[test]
fn literal_prefix_matches_the_path_format_grammar() {
    let all = rows("route_prefix.tsv");
    assert!(all.len() >= 80);
    for mut row in all {
        let (format, expected) = (row.str(), row.opt_str());
        assert_eq!(
            literal_prefix(&format).map(str::to_owned),
            expected,
            "{} {format:?}",
            row.context()
        );
    }
}

#[test]
fn metric_attribute_selection_matches_stock() {
    let all = rows("metrics.tsv");
    assert!(all.len() >= 800);
    for mut row in all {
        let input = row.attrs();
        let mode = mode(&row.str());
        let (duration, active) = (row.attrs(), row.attrs());
        let mut attrs = Attributes::new();
        for (key, value) in &input {
            let key = static_key(key);
            match value {
                Val::Str(text) => attrs.push(key, text.as_str()),
                Val::Int(number) => attrs.push(key, *number),
            }
        }
        let new = mode == StabilityMode::Http;
        assert_eq!(
            flat_refs(&duration_attributes(&attrs, new)),
            duration,
            "{}",
            row.context()
        );
        assert_eq!(
            flat_refs(&active_requests_attributes(&attrs, mode)),
            active,
            "{}",
            row.context()
        );
    }
}

/// Keys the generator mixes in besides the ones the metric lists name.
const EXTRA_KEYS: [&str; 8] = [
    "http.target",
    "http.url",
    "user_agent.original",
    "client.address",
    "net.peer.ip",
    "server.address",
    "http.request.method_original",
    "url.path",
];

/// `Attributes` keys are `&'static str`, so a parsed key is looked up among the known ones.
fn static_key(key: &str) -> &'static str {
    metrics::DURATION_KEYS_OLD
        .iter()
        .chain(metrics::DURATION_KEYS_NEW)
        .chain(metrics::ACTIVE_REQUESTS_KEYS_OLD)
        .chain(metrics::ACTIVE_REQUESTS_KEYS_NEW)
        .chain(&EXTRA_KEYS)
        .find(|known| **known == key)
        .copied()
        .unwrap_or_else(|| panic!("unlisted key {key}"))
}

#[test]
fn unquote_matches_urllib() {
    let all = rows("unquote.tsv");
    assert!(all.len() >= 1000);
    for mut row in all {
        let (text, expected) = (row.str(), row.str());
        assert_eq!(unquote(&text), expected, "{} {text:?}", row.context());
    }
}

#[test]
fn strip_matches_str_strip() {
    let all = rows("strip.tsv");
    assert!(all.len() >= 300);
    for mut row in all {
        let (text, expected) = (row.str(), row.str());
        assert_eq!(strip(&text), expected, "{} {text:?}", row.context());
    }
}

/// Upper-casing, lower-casing and whitespace agree with Python on every code point that
/// Python's Unicode database assigns; the only exceptions are mappings to characters that
/// Rust's newer Unicode version added, which Python cannot produce.
#[test]
fn unicode_case_mapping_and_whitespace_match_python() {
    let (mut upper, mut lower) = (HashMap::new(), HashMap::new());
    let (mut spaces, mut assigned) = (HashSet::new(), Vec::new());
    for mut row in rows("unicode.tsv") {
        match row.raw().as_str() {
            "U" => {
                let (cp, text) = (row.int(), row.str());
                upper.insert(cp, text);
            }
            "L" => {
                let (cp, text) = (row.int(), row.str());
                lower.insert(cp, text);
            }
            "W" => {
                spaces.insert(row.int());
            }
            "A" => assigned.push((row.int(), row.int())),
            other => panic!("unknown kind {other}"),
        }
    }
    assert!(assigned.len() > 100 && upper.len() > 1000 && lower.len() > 1000);
    let known = |c: char| {
        let cp = i64::from(u32::from(c));
        assigned
            .binary_search_by(|&(first, last)| {
                if last < cp {
                    Ordering::Less
                } else if first > cp {
                    Ordering::Greater
                } else {
                    Ordering::Equal
                }
            })
            .is_ok()
    };
    let mut skewed = 0;
    for &(first, last) in &assigned {
        for cp in first..=last {
            let c = char::from_u32(u32::try_from(cp).unwrap()).expect("assigned scalar");
            let own = c.to_string();
            for (rust, python) in [
                (
                    c.to_uppercase().collect::<String>(),
                    upper.get(&cp).unwrap_or(&own),
                ),
                (
                    c.to_lowercase().collect::<String>(),
                    lower.get(&cp).unwrap_or(&own),
                ),
            ] {
                if rust.chars().all(known) {
                    assert_eq!(&rust, python, "U+{cp:04X}");
                } else {
                    skewed += 1;
                }
            }
        }
    }
    assert!(
        skewed <= 8,
        "{skewed} mappings target characters newer than Python's Unicode"
    );
    for cp in (0..0x11_0000u32).filter_map(char::from_u32) {
        assert_eq!(
            is_space(cp),
            spaces.contains(&i64::from(u32::from(cp))),
            "isspace U+{:04X}",
            u32::from(cp)
        );
    }
}
