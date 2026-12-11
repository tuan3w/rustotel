// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Byte-identity of the encoder against fixtures produced by the real opentelemetry-python
//! 1.44 encoder (`tests/golden/gen_golden.py`). Every scenario here mirrors the recipe of the
//! same name in that script.
//!
//! Ported from `exporter/opentelemetry-exporter-otlp-proto-common/tests/test_trace_encoder.py`
//! and `test_attribute_encoder.py`; the upstream tests compare protobuf *objects*, these compare
//! the serialised bytes the exporter actually puts on the wire.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "test code"
)]

use rustotel_core::{
    BoundedAttributes, BoundedVec, Event, InstrumentationScope, Link, Opaque, Resource,
    SpanContext, SpanData, SpanKind, Status, StatusCode, TraceFlags, TraceState, Value,
};
use rustotel_otlp::encode::{
    encode_any_value, encode_attributes, encode_export_request, encode_span,
};
use std::sync::Arc;

#[path = "support/logs.rs"]
mod logs;

use logs::{capture_logs, logs_containing};
use rustotel_core::diag::Level;

const TRACE_ID: u128 = 0x3E0C63257DE34C926F9EFCD03927272E;
const BASE: u64 = 683_647_322 * 1_000_000_000;

fn fixture(name: &str) -> Vec<u8> {
    let path = format!("{}/tests/golden/{name}.bin", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&path).unwrap_or_else(|e| {
        panic!("missing golden fixture {path}: {e} (run tests/golden/gen_golden.py)")
    })
}

fn kv(items: &[(&str, Value)]) -> Vec<(String, Value)> {
    items
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

fn s(v: &str) -> Value {
    Value::String(v.to_owned())
}

fn arr(items: Vec<Value>) -> Value {
    Value::Array(items)
}

fn bounded(maxlen: Option<usize>, items: Vec<(String, Value)>) -> BoundedAttributes {
    let mut a = BoundedAttributes::new(maxlen, None);
    for (k, v) in items {
        a.set(&k, v).expect("mutable attributes");
    }
    a
}

fn attrs(items: &[(&str, Value)]) -> BoundedAttributes {
    bounded(None, kv(items))
}

fn state(entries: &[(&str, &str)]) -> Arc<TraceState> {
    let e: Vec<(String, String)> = entries
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    Arc::new(TraceState::from_entries(&e))
}

fn ctx_full(
    trace_id: u128,
    span_id: u64,
    remote: bool,
    flags: u8,
    entries: &[(&str, &str)],
) -> SpanContext {
    SpanContext::new(trace_id, span_id, remote, TraceFlags(flags), state(entries))
}

/// `ctx(span_id=...)` of the generator: default trace id, sampled, local, no trace state.
fn ctx(span_id: u64) -> SpanContext {
    ctx_full(TRACE_ID, span_id, false, 1, &[])
}

fn ctx_remote(span_id: u64, remote: bool) -> SpanContext {
    ctx_full(TRACE_ID, span_id, remote, 1, &[])
}

fn resource(items: &[(&str, Value)], schema: Option<&str>) -> Arc<Resource> {
    Arc::new(Resource::new(kv(items), schema))
}

fn scope(
    name: &str,
    version: Option<&str>,
    schema: Option<&str>,
    attributes: &[(&str, Value)],
) -> Arc<InstrumentationScope> {
    let mut sc = InstrumentationScope::new(name, version, schema);
    sc.attributes = kv(attributes);
    Arc::new(sc)
}

/// `span(...)` helper of the generator.
fn span(name: &str, context: SpanContext) -> SpanData {
    SpanData {
        name: name.to_owned(),
        context,
        parent: None,
        kind: SpanKind::Internal,
        start_time: BASE,
        end_time: Some(BASE + 1000),
        attributes: BoundedAttributes::new(None, None),
        events: BoundedVec::new(None),
        links: BoundedVec::new(None),
        status: Status::unset(),
        resource: Arc::new(Resource::new(vec![], None)),
        scope: Arc::new(InstrumentationScope::default()),
    }
}

fn event(name: &str, attributes: BoundedAttributes, timestamp: u64) -> Event {
    Event {
        name: name.to_owned(),
        timestamp,
        attributes,
    }
}

fn link(context: SpanContext, attributes: BoundedAttributes) -> Link {
    Link {
        context,
        attributes,
    }
}

fn bounded_vec<T>(maxlen: usize, items: Vec<T>) -> BoundedVec<T> {
    let mut v = BoundedVec::new(Some(maxlen));
    for i in items {
        v.push(i);
    }
    v
}

fn encode(spans: Vec<SpanData>) -> Vec<u8> {
    let spans: Vec<Arc<SpanData>> = spans.into_iter().map(Arc::new).collect();
    let mut out = Vec::new();
    encode_export_request(&spans, &mut out);
    out
}

#[track_caller]
fn assert_golden(name: &str, spans: Vec<SpanData>) {
    let expected = fixture(name);
    let got = encode(spans);
    if got != expected {
        let at = got
            .iter()
            .zip(&expected)
            .position(|(a, b)| a != b)
            .unwrap_or(got.len().min(expected.len()));
        panic!(
            "{name}: encoding differs from the python golden bytes: first difference at offset {at}, got {} bytes, expected {} bytes\n got: {:02x?}\nwant: {:02x?}",
            got.len(),
            expected.len(),
            &got[at.saturating_sub(8)..(at + 24).min(got.len())],
            &expected[at.saturating_sub(8)..(at + 24).min(expected.len())],
        );
    }
}

// Tests ported from test_trace_encoder.py.

fn exhaustive_spans() -> Vec<SpanData> {
    let starts: Vec<u64> = [0u64, 150, 300, 400, 500, 600]
        .iter()
        .map(|d| BASE + d * 1_000_000)
        .collect();
    let ends: Vec<u64> = starts
        .iter()
        .zip([50u64, 100, 200, 300, 400, 500])
        .map(|(s, d)| s + d * 1_000_000)
        .collect();
    let parent_span_context = ctx_full(TRACE_ID, 0x1111111111111111, true, 0, &[]);
    let other_context = ctx_full(TRACE_ID, 0x2222222222222222, false, 0, &[]);

    let mut span1 = span(
        "test-span-1",
        ctx_full(TRACE_ID, 0x34BF92DEEFC58C92, false, 1, &[]),
    );
    span1.parent = Some(parent_span_context.clone());
    span1.events.push(event(
        "event0",
        attrs(&[
            ("annotation_bool", Value::Bool(true)),
            ("annotation_string", s("annotation_test")),
            ("key_float", Value::Double(0.3)),
        ]),
        BASE + 50 * 1_000_000,
    ));
    span1.links.push(link(
        other_context.clone(),
        attrs(&[("key_bool", Value::Bool(true))]),
    ));
    span1.resource = resource(&[], Some("resource_schema_url"));
    span1.start_time = starts[0];
    span1.attributes = attrs(&[
        ("key_bool", Value::Bool(false)),
        ("key_string", s("hello_world")),
        ("key_float", Value::Double(111.22)),
    ]);
    span1.status = Status::new(StatusCode::Error, Some("Example description"));
    span1.end_time = Some(ends[0]);

    let some_resource = resource(&[("key_resource", s("some_resource"))], None);
    let mut span2 = span("test-span-2", parent_span_context.clone());
    span2.resource = some_resource.clone();
    span2.start_time = starts[1];
    span2.end_time = Some(ends[1]);

    let mut span3 = span("test-span-3", other_context.clone());
    span3.resource = resource(&[("key_resource", s("some_resource"))], None);
    span3.start_time = starts[2];
    span3.attributes = attrs(&[("key_string", s("hello_world"))]);
    span3.end_time = Some(ends[2]);

    let mut span4 = span("test-span-4", other_context.clone());
    span4.resource = resource(&[], Some("resource_schema_url"));
    span4.scope = scope("name", Some("version"), None, &[]);
    span4.start_time = starts[3];
    span4.end_time = Some(ends[3]);

    let mut span5 = span("test-span-5", other_context.clone());
    span5.resource = resource(
        &[("key_resource", s("another_resource"))],
        Some("resource_schema_url"),
    );
    span5.scope = scope(
        "scope_1_name",
        Some("scope_1_version"),
        Some("scope_1_schema_url"),
        &[],
    );
    span5.start_time = starts[4];
    span5.end_time = Some(ends[4]);

    let mut span6 = span("test-span-6", other_context);
    span6.resource = resource(
        &[("key_resource", s("another_resource"))],
        Some("resource_schema_url"),
    );
    span6.scope = scope(
        "scope_2_name",
        Some("scope_2_version"),
        Some("scope_2_schema_url"),
        &[("one", s("1")), ("two", Value::Int(2))],
    );
    span6.start_time = starts[5];
    span6.end_time = Some(ends[5]);

    vec![span1, span2, span3, span4, span5, span6]
}

#[test]
fn test_encode_spans() {
    // ported from test_trace_encoder.py::TestOTLPTraceEncoder::test_encode_spans
    assert_golden("exhaustive", exhaustive_spans());
}

#[test]
fn test_encode_status_code_translations() {
    // ported from test_trace_encoder.py::TestOTLPTraceEncoder::test_encode_status_code_translations
    // `Status` is always a set sub-message (`7a ..`), code UNSET is the proto default (omitted).
    let flags_tail = [0x85, 0x01, 0x00, 0x01, 0x00, 0x00];
    for (code, status_bytes) in [
        (StatusCode::Unset, vec![0x7a, 0x00]),
        (StatusCode::Ok, vec![0x7a, 0x02, 0x18, 0x01]),
        (StatusCode::Error, vec![0x7a, 0x02, 0x18, 0x02]),
    ] {
        let mut sd = span("s", ctx(1));
        sd.status = Status::new(code, None);
        let mut out = Vec::new();
        encode_span(&sd, &mut out);
        let tail = [status_bytes.as_slice(), &flags_tail].concat();
        assert!(out.ends_with(&tail), "{code:?}: {out:02x?}");
    }
}

#[test]
fn empty_request() {
    assert_golden("empty_request", vec![]);
}

#[test]
fn minimal_span() {
    let mut sd = span("s", ctx_full(1, 1, false, 1, &[]));
    sd.start_time = 1;
    sd.end_time = Some(2);
    // `encode_span` is the span message embedded in the request
    let mut one = Vec::new();
    encode_span(&sd, &mut one);
    let request = fixture("minimal_span");
    assert!(
        request.windows(one.len()).any(|w| w == one.as_slice()),
        "encode_span bytes not found in the request"
    );
    assert_golden("minimal_span", vec![sd]);
}

#[test]
fn unended_span() {
    let mut running = span("running", ctx(0x34BF92DEEFC58C92));
    running.start_time = 0;
    running.end_time = None;
    let mut started = span("started", ctx(2));
    started.start_time = 7;
    started.end_time = None;
    let mut zero = span("zero_times", ctx(3));
    zero.start_time = 0;
    zero.end_time = Some(0);
    assert_golden("unended_span", vec![running, started, zero]);
}

#[test]
fn kinds_and_statuses() {
    let mut out = Vec::new();
    let kinds = [
        ("INTERNAL", SpanKind::Internal),
        ("SERVER", SpanKind::Server),
        ("CLIENT", SpanKind::Client),
        ("PRODUCER", SpanKind::Producer),
        ("CONSUMER", SpanKind::Consumer),
    ];
    for (i, (name, kind)) in kinds.into_iter().enumerate() {
        let mut sd = span(&format!("kind-{name}"), ctx(10 + i as u64));
        sd.kind = kind;
        out.push(sd);
    }
    let long = "x".repeat(200);
    let unicode = "ünïcode ☃ ".repeat(30);
    let statuses = [
        Status::new(StatusCode::Unset, None),
        Status::new(StatusCode::Ok, None),
        Status::new(StatusCode::Error, None),
        Status::new(StatusCode::Error, Some("boom")),
        Status::new(StatusCode::Error, Some("")),
        Status::new(StatusCode::Error, Some(&long)),
        Status::new(StatusCode::Error, Some(&unicode)),
    ];
    for (i, status) in statuses.into_iter().enumerate() {
        let mut sd = span(&format!("status-{i}"), ctx(100 + i as u64));
        sd.status = status;
        out.push(sd);
    }
    assert_golden("kinds_and_statuses", out);
}

/// `attribute_value_cases()` of the generator, in order.
#[allow(
    clippy::approx_constant,
    reason = "3.14 is a fixture value, not an approximation of PI"
)]
fn attribute_value_cases() -> Vec<(&'static str, Value)> {
    let i = Value::Int;
    let f = Value::Double;
    vec![
        ("str", s("world")),
        ("str_empty", s("")),
        ("str_unicode", s("héllo ☃ 日本語 \u{1f600}")),
        ("str_127", s(&"a".repeat(127))),
        ("str_128", s(&"b".repeat(128))),
        ("bool_true", Value::Bool(true)),
        ("bool_false", Value::Bool(false)),
        ("int_zero", i(0)),
        ("int_one", i(1)),
        ("int_neg", i(-1)),
        ("int_128", i(128)),
        ("int_max", i(i64::MAX)),
        ("int_min", i(i64::MIN)),
        ("float", f(3.14)),
        ("float_zero", f(0.0)),
        ("float_negzero", f(-0.0)),
        ("float_inf", f(f64::INFINITY)),
        ("float_ninf", f(f64::NEG_INFINITY)),
        ("float_nan", f(f64::NAN)),
        ("float_tiny", f(f64::from_bits(1))),
        ("bytes", Value::Bytes(b"x00\x01\x02".to_vec())),
        ("bytes_empty", Value::Bytes(vec![])),
        ("bytes_all", Value::Bytes((0..=255u8).collect())),
        ("list_str", arr(vec![s("hola"), s("bonjour")])),
        ("list_str_empty_elems", arr(vec![s(""), s("a"), s("")])),
        ("list_int", arr(vec![i(1), i(2)])),
        ("list_int_edge", arr(vec![i(0), i(-1), i(i64::MAX)])),
        ("list_float", arr(vec![f(1.4), f(2.4)])),
        (
            "list_bool",
            arr(vec![Value::Bool(true), Value::Bool(false)]),
        ),
        ("list_empty", arr(vec![])),
        ("list_none", arr(vec![Value::Null, s("a"), Value::Null])),
        (
            "list_bytes",
            arr(vec![Value::Bytes(b"x".to_vec()), Value::Bytes(vec![])]),
        ),
        (
            "list_nested",
            arr(vec![arr(vec![i(1), i(2)]), arr(vec![s("a")]), arr(vec![])]),
        ),
        ("tuple", arr(vec![i(1), i(2)])),
        ("none", Value::Null),
        (
            "map",
            Value::Map(vec![
                ("k".to_owned(), s("v")),
                (
                    "n".to_owned(),
                    Value::Map(vec![
                        ("x".to_owned(), i(1)),
                        ("y".to_owned(), arr(vec![Value::Bool(true)])),
                    ]),
                ),
                ("e".to_owned(), Value::Map(vec![])),
            ]),
        ),
        ("", s("empty key")),
    ]
}

const CLEAN_KEYS: [&str; 29] = [
    "str",
    "str_empty",
    "str_unicode",
    "str_127",
    "str_128",
    "bool_true",
    "bool_false",
    "int_zero",
    "int_one",
    "int_neg",
    "int_128",
    "int_max",
    "int_min",
    "float",
    "float_zero",
    "float_negzero",
    "float_inf",
    "float_ninf",
    "float_nan",
    "float_tiny",
    "list_str",
    "list_str_empty_elems",
    "list_int",
    "list_int_edge",
    "list_float",
    "list_bool",
    "list_empty",
    "list_none",
    "tuple",
];

/// Values the SDK keeps after `_clean_attribute`.
fn clean_attribute_cases() -> Vec<(String, Value)> {
    let all = attribute_value_cases();
    CLEAN_KEYS
        .iter()
        .map(|k| {
            (
                (*k).to_owned(),
                all.iter().find(|(n, _)| n == k).expect("case").1.clone(),
            )
        })
        .collect()
}

#[test]
fn attribute_values() {
    let mut sd = span("attrs", ctx(0x34BF92DEEFC58C92));
    sd.attributes = bounded(None, clean_attribute_cases());
    assert_golden("attribute_values", vec![sd]);
}

#[test]
fn attribute_values_events_links_resource() {
    let cases = clean_attribute_cases();
    let mut sd = span("attrs-everywhere", ctx(0x34BF92DEEFC58C92));
    sd.resource = Arc::new(Resource::new(cases.clone(), Some("https://schema/res")));
    sd.attributes = bounded(None, cases.clone());
    sd.events
        .push(event("e", bounded(None, cases.clone()), BASE + 1));
    sd.links.push(link(ctx(9), bounded(None, cases.clone())));
    let mut sc = InstrumentationScope::new("scope", Some("1.0"), Some("https://schema/scope"));
    sc.attributes = cases;
    sd.scope = Arc::new(sc);
    assert_golden("attribute_values_events_links_resource", vec![sd]);
}

/// `bigint_attribute_cases()` of the generator.
fn bigint_attribute_cases() -> Vec<(&'static str, Value)> {
    let big = |d: &str| Value::BigInt(d.to_owned());
    vec![
        ("a", Value::Int(1)),
        ("big", big("1180591620717411303424")),
        ("neg", big("-1180591620717411303424")),
        ("just_over", big("9223372036854775808")),
        ("just_under", big("-9223372036854775809")),
        (
            "list_big",
            arr(vec![Value::Int(1), big("18446744073709551616")]),
        ),
        ("ok_max", Value::Int(i64::MAX)),
        ("ok_min", Value::Int(i64::MIN)),
        ("b", s("x")),
    ]
}

#[test]
fn bigint_attributes() {
    // ints outside int64 stay in the SDK's attributes but the encoder drops that key (and logs)
    capture_logs();
    let cases: Vec<(String, Value)> = bigint_attribute_cases()
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
    let mut sd = span("bigint", ctx(0x34BF92DEEFC58C92));
    sd.resource = Arc::new(Resource::new(cases.clone(), None));
    sd.attributes = bounded(None, cases.clone());
    sd.events
        .push(event("e", bounded(None, cases.clone()), BASE + 1));
    sd.links.push(link(ctx(9), bounded(None, cases.clone())));
    let mut sc = InstrumentationScope::new("scope", Some("1.0"), None);
    sc.attributes = cases;
    sd.scope = Arc::new(sc);
    assert_golden("bigint_attributes", vec![sd]);
    for (key, digits) in [
        ("big", "1180591620717411303424"),
        ("neg", "-1180591620717411303424"),
        ("just_over", "9223372036854775808"),
        ("just_under", "-9223372036854775809"),
        ("list_big", "18446744073709551616"),
    ] {
        let logged = logs_containing(&format!(
            "Failed to encode key {key}: Value out of range: {digits}"
        ));
        assert!(logged.len() >= 5, "{key}: {logged:?}"); // resource, span, event, link, scope
        assert_eq!(logged[0].0, Level::Error);
        assert_eq!(
            logged[0].1,
            "opentelemetry.exporter.otlp.proto.common._internal"
        );
    }
    for ok in ["a", "ok_max", "ok_min", "b"] {
        assert!(
            logs_containing(&format!("Failed to encode key {ok}:")).is_empty(),
            "{ok}"
        );
    }
}

#[test]
fn trace_state_and_ids() {
    let mut v = Vec::new();
    let mk = |name: &str, c: SpanContext| span(name, c);
    v.push(mk(
        "ts-two",
        ctx_full(
            TRACE_ID,
            0x34BF92DEEFC58C92,
            false,
            1,
            &[("a", "1"), ("b", "2")],
        ),
    ));
    v.push(mk(
        "ts-one",
        ctx_full(TRACE_ID, 2, false, 1, &[("congo", "t61rcWkgMzE")]),
    ));
    v.push(mk("ts-empty", ctx_full(TRACE_ID, 3, false, 1, &[])));
    v.push(mk("ids-max", ctx_full(u128::MAX, u64::MAX, false, 1, &[])));
    v.push(mk("ids-small", ctx_full(1, 1, false, 1, &[])));
    let mut zero = mk("ids-zero", ctx_full(0, 0, false, 1, &[]));
    zero.parent = Some(ctx_full(0, 0, false, 1, &[]));
    v.push(zero);
    v.push(mk("flags-0", ctx_full(TRACE_ID, 4, false, 0, &[])));
    v.push(mk("flags-3", ctx_full(TRACE_ID, 5, false, 3, &[])));
    assert_golden("trace_state_and_ids", v);
}

#[test]
fn remote_flags() {
    let mut v = vec![span("no-parent", ctx(1))];
    let mut local = span("local-parent", ctx(2));
    local.parent = Some(ctx_remote(0xAAAA, false));
    v.push(local);
    let mut remote = span("remote-parent", ctx(3));
    remote.parent = Some(ctx_remote(0xBBBB, true));
    v.push(remote);
    let mut links = span("links", ctx(4));
    links.links.push(link(
        ctx_remote(0xC1, false),
        BoundedAttributes::new(None, None),
    ));
    links
        .links
        .push(link(ctx_remote(0xC2, true), attrs(&[("k", s("v"))])));
    links.links.push(link(
        ctx_full(TRACE_ID, 0xC3, true, 1, &[("a", "b")]),
        BoundedAttributes::new(None, None),
    ));
    v.push(links);
    assert_golden("remote_flags", v);
}

#[test]
fn events_links_dropped() {
    let mut first = span("dropped", ctx(0x34BF92DEEFC58C92));
    first.attributes = bounded(
        Some(3),
        (0..8).map(|i| (format!("k{i}"), Value::Int(i))).collect(),
    );
    first.events = bounded_vec(
        2,
        (0..6u64)
            .map(|i| {
                event(
                    &format!("event-{i}"),
                    attrs(&[("i", Value::Int(i as i64))]),
                    BASE + i,
                )
            })
            .collect(),
    );
    first.links = bounded_vec(
        1,
        (0..3u64)
            .map(|i| link(ctx(0x100 + i), attrs(&[("i", Value::Int(i as i64))])))
            .collect(),
    );
    let mut second = span("inner-dropped", ctx(2));
    let noisy = bounded(
        Some(1),
        kv(&[
            ("a", Value::Int(1)),
            ("b", Value::Int(2)),
            ("c", Value::Int(3)),
        ]),
    );
    second.events.push(event("noisy", noisy, BASE + 5));
    second
        .events
        .push(event("", BoundedAttributes::new(None, None), 0));
    second
        .events
        .push(event("t0", attrs(&[("x", Value::Int(1))]), 0));
    let link_attrs = bounded(
        Some(2),
        kv(&[("a", s("1")), ("b", s("2")), ("c", s("3")), ("d", s("4"))]),
    );
    second.links.push(link(ctx(0x77), link_attrs));
    assert_golden("events_links_dropped", vec![first, second]);
}

#[test]
fn exception_event() {
    let stack = format!(
        "Traceback (most recent call last):\n{}ValueError: boom\n",
        "  File \"app.py\", line 10, in handler\n    raise ValueError(\"boom\")\n".repeat(40)
    );
    let mut sd = span("request", ctx(0x34BF92DEEFC58C92));
    sd.kind = SpanKind::Server;
    sd.status = Status::new(StatusCode::Error, Some("ValueError: boom"));
    sd.events.push(event(
        "exception",
        attrs(&[
            ("exception.type", s("ValueError")),
            ("exception.message", s("boom")),
            ("exception.stacktrace", s(&stack)),
            ("exception.escaped", s("False")),
        ]),
        BASE + 10,
    ));
    assert_golden("exception_event", vec![sd]);
}

#[test]
fn grouping() {
    let one = Value::Int(1);
    let two = Value::Int(2);
    let named = |n: &str| resource(&[("service.name", s(n))], None);
    let a1 = named("A");
    let a2 = resource(&[("x", one.clone()), ("y", two.clone())], None);
    let a3 = resource(&[("y", two.clone()), ("x", one.clone())], None); // equal, other insertion order
    let b = named("B");
    let a_schema = resource(&[("service.name", s("A"))], Some("https://schema/r"));
    let s1 = scope("s1", Some("1"), None, &[]);
    let s1_equal = scope("s1", Some("1"), None, &[]);
    let s2 = scope("s2", Some("1"), Some("https://schema/s"), &[]);
    let s1_v2 = scope("s1", Some("2"), None, &[]);
    let s3a = scope("s3", None, None, &[("p", one.clone()), ("q", two.clone())]);
    let s3b = scope("s3", None, None, &[("q", two), ("p", one.clone())]);
    let s3c = scope("s3", None, None, &[("p", one)]);
    let order = [
        (&a1, &s1),
        (&b, &s1),
        (&a1, &s2),
        (&a1, &s1_equal),
        (&b, &s2),
        (&a1, &s1_v2),
        (&a2, &s3a),
        (&a3, &s3b),
        (&a_schema, &s1),
        (&a3, &s3c),
        (&b, &s1_equal),
        (&a2, &s1),
    ];
    let spans = order
        .iter()
        .enumerate()
        .map(|(i, (r, sc))| {
            let mut sd = span(&format!("g{i}"), ctx(i as u64 + 1));
            sd.resource = Arc::clone(r);
            sd.scope = Arc::clone(sc);
            sd
        })
        .collect();
    assert_golden("grouping", spans);
}

#[test]
fn scope_variants() {
    let scopes = [
        scope("only-name", None, None, &[]),
        scope("empty-version", Some(""), None, &[]),
        scope("", None, Some("https://schema/only"), &[]),
        scope(
            "full",
            Some("1.2.3"),
            Some("https://schema/full"),
            &[
                ("a", s("b")),
                ("n", Value::Int(1)),
                ("l", arr(vec![Value::Int(1), Value::Int(2)])),
            ],
        ),
        scope(
            "opentelemetry.instrumentation.asgi",
            Some("0.65b0"),
            Some("https://opentelemetry.io/schemas/1.11.0"),
            &[],
        ),
    ];
    let spans = scopes
        .into_iter()
        .enumerate()
        .map(|(i, sc)| {
            let mut sd = span(&format!("scope-{i}"), ctx(i as u64 + 1));
            sd.scope = sc;
            sd
        })
        .collect();
    assert_golden("scope_variants", spans);
}

#[test]
fn resource_variants() {
    let mut a = span("r-empty-attrs", ctx(1));
    a.resource = resource(&[], None);
    let mut b = span("r-schema-only", ctx(2));
    b.resource = resource(&[], Some("https://schema/r"));
    let mut c = span("r-many", ctx(3));
    let many: Vec<(String, Value)> = (0..30)
        .map(|i| (format!("attr.{i}"), s(&format!("value-{i}").repeat(i + 1))))
        .collect();
    c.resource = Arc::new(Resource::new(many, None));
    assert_golden("resource_variants", vec![a, b, c]);
}

#[test]
fn large_span() {
    let mut a = span(&"n".repeat(20000), ctx(1));
    a.attributes = attrs(&[("big", s(&"v".repeat(70000))), ("small", Value::Int(1))]);
    let b = span("after", ctx(2));
    assert_golden("large_span", vec![a, b]);
}

fn big_batch_span(i: u64, res: &Arc<Resource>, sc: &Arc<InstrumentationScope>) -> SpanData {
    let mut sd = span(
        &format!("GET /items/{i}"),
        ctx_full(0x1000 + u128::from(i), 0x2000 + i, false, 1, &[]),
    );
    sd.parent = Some(ctx_full(
        0x1000 + u128::from(i),
        0x3000 + i,
        i % 3 == 0,
        1,
        &[],
    ));
    sd.resource = Arc::clone(res);
    sd.scope = Arc::clone(sc);
    sd.kind = [
        SpanKind::Server,
        SpanKind::Client,
        SpanKind::Producer,
        SpanKind::Consumer,
    ][(i % 4) as usize];
    sd.attributes = attrs(&[
        ("i", Value::Int(i as i64)),
        ("s", s(&"x".repeat((i % 50) as usize))),
        ("f", Value::Double(i as f64 / 7.0)),
        ("b", Value::Bool(i % 2 == 0)),
    ]);
    sd.start_time = BASE + i * 1000;
    sd.end_time = Some(BASE + i * 1000 + 500 + i);
    sd
}

#[test]
fn big_batch() {
    let res = resource(&[("service.name", s("big")), ("k", s("v"))], None);
    let sc = scope("big.scope", Some("1"), None, &[]);
    assert_golden(
        "big_batch",
        (0..1500).map(|i| big_batch_span(i, &res, &sc)).collect(),
    );
}

#[test]
fn big_batch_grouped() {
    let resources: Vec<_> = (0..3)
        .map(|j| resource(&[("service.name", s(&format!("svc{j}")))], None))
        .collect();
    let scopes: Vec<_> = (0..2)
        .map(|j| scope(&format!("scope{j}"), Some("1"), None, &[]))
        .collect();
    let spans = (0..700u64)
        .map(|i| {
            big_batch_span(
                i,
                &resources[((i * 7) % 3) as usize],
                &scopes[((i / 3) % 2) as usize],
            )
        })
        .collect();
    assert_golden("big_batch_grouped", spans);
}

/// The production shape; also used by the gzip/benchmark tests.
pub fn server_span_batch() -> Vec<SpanData> {
    let res = resource(
        &[
            ("telemetry.sdk.language", s("python")),
            ("telemetry.sdk.name", s("opentelemetry")),
            ("telemetry.sdk.version", s("1.44.0")),
            ("service.name", s("example-api")),
            ("service.version", s("1.0.0")),
            ("deployment.environment", s("dev")),
            ("host.name", s("app-1")),
            ("process.pid", Value::Int(4242)),
        ],
        None,
    );
    let asgi = scope(
        "opentelemetry.instrumentation.asgi",
        Some("0.65b0"),
        Some("https://opentelemetry.io/schemas/1.11.0"),
        &[],
    );
    let sqla = scope(
        "opentelemetry.instrumentation.sqlalchemy",
        Some("0.65b0"),
        None,
        &[],
    );
    let mut out = Vec::new();
    for i in 0..20u64 {
        let tid = 0x4BF92F3577B34DA6A3CE929D0E0E4736u128 + u128::from(i);
        let mut server = span(
            "GET /api/v1/projects/{project_id}/items",
            ctx_full(
                tid,
                0x00F067AA0BA902B7 + i,
                false,
                1,
                &[("dd", "s:1;p:abcdef")],
            ),
        );
        server.parent = Some(ctx_full(tid, 0xAAAAAAAAAAAAAAAA, true, 1, &[]));
        server.resource = Arc::clone(&res);
        server.scope = Arc::clone(&asgi);
        server.kind = SpanKind::Server;
        server.attributes = attrs(&[
            ("http.scheme", s("https")),
            ("http.host", s("api.example.com")),
            ("net.host.port", Value::Int(443)),
            ("http.flavor", s("1.1")),
            ("http.target", s(&format!("/api/v1/projects/{i}/items"))),
            (
                "http.url",
                s(&format!(
                    "https://api.example.com/api/v1/projects/{i}/items?page=1"
                )),
            ),
            ("http.method", s("GET")),
            ("http.server_name", s("api.example.com")),
            (
                "http.user_agent",
                s("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36"),
            ),
            ("net.peer.ip", s("203.0.113.7")),
            ("net.peer.port", Value::Int(51000 + i as i64)),
            ("http.route", s("/api/v1/projects/{project_id}/items")),
            ("http.status_code", Value::Int(200)),
            ("enduser.id", s(&format!("user-{i}"))),
        ]);
        server.start_time = BASE + i * 10_000_000;
        server.end_time = Some(BASE + i * 10_000_000 + 4_000_000);
        let mut db = span("SELECT appdb", ctx_full(tid, 0x1000 + i, false, 1, &[]));
        db.parent = Some(ctx_full(tid, 0x00F067AA0BA902B7 + i, false, 1, &[]));
        db.resource = Arc::clone(&res);
        db.scope = Arc::clone(&sqla);
        db.kind = SpanKind::Client;
        db.attributes = attrs(&[
            ("db.system", s("postgresql")),
            ("db.name", s("appdb")),
            (
                "db.statement",
                s("SELECT items.id, items.name FROM items WHERE items.project_id = $1 LIMIT $2"),
            ),
            ("db.user", s("appdb")),
            ("net.peer.name", s("127.0.0.1")),
            ("net.peer.port", Value::Int(5433)),
        ]);
        db.start_time = BASE + i * 10_000_000 + 1_000_000;
        db.end_time = Some(BASE + i * 10_000_000 + 3_000_000);
        out.push(db);
        out.push(server);
    }
    out
}

#[test]
fn server_span() {
    assert_golden("server_span", server_span_batch());
}

// Tests ported from test_attribute_encoder.py. The python side serialises
// `Resource(attributes=_encode_attributes(d))`: the attributes are repeated field 1.

fn encoded_attributes(items: Vec<(String, Value)>) -> Vec<u8> {
    let mut out = Vec::new();
    encode_attributes(1, &items, &mut out);
    out
}

#[allow(
    clippy::approx_constant,
    reason = "3.14 is a fixture value, not an approximation of PI"
)]
#[test]
fn test_encode_attributes_all_kinds() {
    // ported from test_attribute_encoder.py::TestOTLPAttributeEncoder::test_encode_attributes_all_kinds
    let items = kv(&[
        ("a", Value::Int(1)),
        ("b", Value::Double(3.14)),
        ("c", Value::Bool(false)),
        ("hello", s("world")),
        ("greet", arr(vec![s("hola"), s("bonjour")])),
        ("data", arr(vec![Value::Int(1), Value::Int(2)])),
        (
            "data_granular",
            arr(vec![Value::Double(1.4), Value::Double(2.4)]),
        ),
        ("binary_data", Value::Bytes(b"x00\x01\x02".to_vec())),
    ]);
    assert_eq!(encoded_attributes(items), fixture("attr_all_kinds"));
}

fn unsupported(type_name: &str) -> Value {
    Value::Unsupported(Opaque {
        type_repr: format!("<class '{type_name}'>"),
        text: None,
    })
}

#[test]
fn test_encode_attributes_error_logs_key() {
    // ported from test_attribute_encoder.py::TestOTLPAttributeEncoder::test_encode_attributes_error_logs_key
    capture_logs();
    let items = kv(&[
        ("a", Value::Int(1)),
        ("bad_key", unsupported("CallingStrRaisesException")),
        ("b", Value::Int(2)),
    ]);
    assert_eq!(encoded_attributes(items), fixture("attr_error_skips_key"));
    let logged = logs_containing("Failed to encode key bad_key:");
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert_eq!(logged[0].0, Level::Error);
    assert_eq!(
        logged[0].1,
        "opentelemetry.exporter.otlp.proto.common._internal"
    );
}

#[test]
fn unsupported_values_nested_are_skipped_whole() {
    capture_logs();
    let items = kv(&[
        ("a", Value::Int(1)),
        ("bad", unsupported("object")),
        (
            "nested_bad",
            arr(vec![Value::Int(1), unsupported("object")]),
        ),
        (
            "map_bad",
            Value::Map(vec![("k".to_owned(), unsupported("object"))]),
        ),
        ("b", Value::Int(2)),
    ]);
    assert_eq!(
        encoded_attributes(items),
        fixture("attrs_unsupported_nested")
    );
    for key in ["bad", "nested_bad", "map_bad"] {
        assert_eq!(
            logs_containing(&format!("Failed to encode key {key}:")).len(),
            1,
            "{key}"
        );
    }
}

#[test]
fn attributes_the_sdk_would_have_cleaned() {
    // nested sequences, mappings, None, bytes and the empty key reach the raw encoder only
    let items: Vec<(String, Value)> = attribute_value_cases()
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
    assert_eq!(encoded_attributes(items), fixture("attrs_uncleaned"));
}

#[test]
fn any_value_bodies() {
    // `_encode_value(value).SerializePartialToString()` for every case
    for (name, value) in attribute_value_cases() {
        if name.is_empty() {
            continue;
        }
        let mut out = Vec::new();
        encode_any_value(&value, &mut out).unwrap();
        assert_eq!(out, fixture(&format!("any_{name}")), "any_{name}");
    }
}

#[test]
fn any_value_error_leaves_buffer_untouched() {
    let mut out = vec![1, 2, 3];
    let v = arr(vec![Value::Int(1), unsupported("object")]);
    assert!(encode_any_value(&v, &mut out).is_err());
    assert_eq!(out, [1, 2, 3]);
}

#[test]
fn encode_appends_to_existing_buffer() {
    let spans: Vec<Arc<SpanData>> = exhaustive_spans().into_iter().map(Arc::new).collect();
    let mut out = vec![0xAA, 0xBB];
    encode_export_request(&spans, &mut out);
    assert_eq!(&out[..2], [0xAA, 0xBB]);
    assert_eq!(&out[2..], fixture("exhaustive").as_slice());
}

// Seeded pseudo-random batches: the LCG and every draw mirror `fuzz_batch` of gen_golden.py.

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn wide(&mut self) -> u64 {
        let a = self.next();
        let b = self.next();
        (a << 31) | b
    }
    fn wide_signed(&mut self) -> i64 {
        self.wide() as i64 - (1i64 << 61)
    }
}

fn fuzz_attrs(r: &mut Rng, max_count: u64) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for j in 0..r.below(max_count) {
        let kind = r.below(9);
        let v = match kind {
            0 => {
                let n = r.below(1000);
                let m = r.below(30) as usize;
                s(&format!("s{n}").repeat(m))
            }
            1 => Value::Bool(r.below(2) == 0),
            2 => Value::Int(r.wide_signed()),
            3 => Value::Double((r.next() % 1_000_000_000) as f64 / 7.0),
            4 => {
                let n = r.below(5);
                arr((0..n).map(|_| s(&format!("e{}", r.below(100)))).collect())
            }
            5 => {
                let n = r.below(5);
                arr((0..n).map(|_| Value::Int(r.wide_signed())).collect())
            }
            6 => {
                let n = r.below(5);
                arr((0..n).map(|_| Value::Bool(r.below(2) == 0)).collect())
            }
            7 => {
                let n = r.below(5);
                arr((0..n)
                    .map(|_| Value::Double((r.next() % 1000) as f64 / 8.0))
                    .collect())
            }
            _ => s(&"z".repeat(120 + r.below(20) as usize)),
        };
        out.push((format!("k{j}"), v));
    }
    out
}

fn fuzz_batch(seed: u64, count: u64) -> Vec<SpanData> {
    let mut r = Rng(seed);
    let resources: Vec<_> = (0..3i64)
        .map(|j| {
            resource(
                &[
                    ("service.name", s(&format!("fuzz{j}"))),
                    ("n", Value::Int(j)),
                    ("p", s(&"x".repeat(j as usize * 60))),
                ],
                if j == 2 {
                    Some("https://schema/r")
                } else {
                    None
                },
            )
        })
        .collect();
    let scopes: Vec<_> = (0..3i64)
        .map(|j| {
            let sa = [("sa", Value::Int(j))];
            scope(
                &format!("fuzz.scope{j}"),
                Some(&format!("1.{j}")),
                if j == 1 {
                    Some("https://schema/s")
                } else {
                    None
                },
                if j == 2 { &sa } else { &[] },
            )
        })
        .collect();
    let mut out = Vec::new();
    for i in 0..count {
        let name = if r.below(40) == 0 {
            format!("n{i}{}", "x".repeat(16370 + r.below(30) as usize))
        } else {
            format!("n{i}{}", "x".repeat(r.below(300) as usize))
        };
        let trace_id = ((u128::from(r.wide())) << 66)
            | ((u128::from(r.wide())) << 4)
            | u128::from(r.below(16));
        let span_id = (r.wide() << 2) | 1;
        let parent = match r.below(3) {
            1 => Some(ctx_full(trace_id, r.wide() | 1, false, 1, &[])),
            2 => Some(ctx_full(trace_id, r.wide() | 1, true, 1, &[])),
            _ => None,
        };
        let kind = [
            SpanKind::Internal,
            SpanKind::Server,
            SpanKind::Client,
            SpanKind::Producer,
            SpanKind::Consumer,
        ][r.below(5) as usize];
        let status = match r.below(4) {
            0 => Status::new(StatusCode::Unset, None),
            1 => Status::new(StatusCode::Ok, None),
            2 => Status::new(StatusCode::Error, Some(&"e".repeat(r.below(200) as usize))),
            _ => Status::new(StatusCode::Error, None),
        };
        let start = r.wide() + 1;
        let end = if r.below(10) == 0 {
            None
        } else {
            Some(start + r.below(1_000_000_000))
        };
        let attributes = bounded(None, fuzz_attrs(&mut r, 8));
        let mut events = BoundedVec::new(None);
        for _ in 0..r.below(3) {
            let name = format!("ev{}", r.below(50));
            let attrs = bounded(None, fuzz_attrs(&mut r, 3));
            events.push(event(&name, attrs, start + r.below(1000)));
        }
        let mut links = BoundedVec::new(None);
        for _ in 0..r.below(2) {
            let span = r.wide() | 1;
            let remote = r.below(2) == 0;
            let attrs = bounded(None, fuzz_attrs(&mut r, 3));
            links.push(link(ctx_full(trace_id, span, remote, 1, &[]), attrs));
        }
        let state_entry = format!("v{i}");
        let entries: Vec<(&str, &str)> = if r.below(4) == 0 {
            vec![("k", state_entry.as_str())]
        } else {
            vec![]
        };
        let res = &resources[r.below(3) as usize];
        let sc = &scopes[r.below(3) as usize];
        let flags = r.below(4) as u8;
        let mut sd = span(&name, ctx_full(trace_id, span_id, false, flags, &entries));
        sd.parent = parent;
        sd.resource = Arc::clone(res);
        sd.scope = Arc::clone(sc);
        sd.attributes = attributes;
        sd.events = events;
        sd.links = links;
        sd.kind = kind;
        sd.status = status;
        sd.start_time = start;
        sd.end_time = end;
        out.push(sd);
    }
    out
}

#[test]
fn fuzz_batches_are_byte_identical() {
    for seed in [1u64, 2, 3] {
        assert_golden(&format!("fuzz_{seed}"), fuzz_batch(seed, 300));
    }
}

/// Numbers for `porting/otlp.md`: `cargo test --release -p rustotel-otlp --test golden -- --ignored --nocapture`.
#[test]
#[ignore]
fn encode_numbers() {
    let res = resource(&[("service.name", s("big")), ("k", s("v"))], None);
    let sc = scope("big.scope", Some("1"), None, &[]);
    let batches: Vec<(&str, Vec<Arc<SpanData>>)> = vec![
        (
            "server_span (40 spans)",
            server_span_batch().into_iter().map(Arc::new).collect(),
        ),
        (
            "big_batch (1500 spans)",
            (0..1500)
                .map(|i| Arc::new(big_batch_span(i, &res, &sc)))
                .collect(),
        ),
        (
            "fuzz_1 (300 spans, 3x3 groups)",
            fuzz_batch(1, 300).into_iter().map(Arc::new).collect(),
        ),
    ];
    for (name, spans) in batches {
        let mut out = Vec::new();
        encode_export_request(&spans, &mut out);
        let size = out.len();
        let start = std::time::Instant::now();
        let mut iters = 0u32;
        while start.elapsed() < std::time::Duration::from_millis(600) {
            out.clear();
            encode_export_request(&spans, &mut out);
            iters += 1;
        }
        let per = start.elapsed().as_secs_f64() / f64::from(iters);
        println!(
            "{name}: {size} B in {:.1} us ({:.2} us/span, {:.0} MB/s)",
            per * 1e6,
            per * 1e6 / spans.len() as f64,
            size as f64 / per / 1e6
        );
    }
}
