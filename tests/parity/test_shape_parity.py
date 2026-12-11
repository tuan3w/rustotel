# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""Same scenario under the stock SDK 1.44 and under rustotel, OTLP requests compared at the sink."""
from __future__ import annotations

import difflib
import json
import re

import harness
import pytest
import scenarios
from scenarios import SCENARIOS

def run(side: str, name: str) -> harness.Run:
    if side == "rustotel":
        harness.require_rust()
    return harness.cached_run(side, SCENARIOS[name])


dumps, assert_same = harness.dumps, harness.assert_same


NAMES = sorted(SCENARIOS)
# racy by nature: the stock BSP thread rarely runs while the producer holds the GIL, the native worker really runs concurrently
RACY = {"bsp_queue_overflow_drops_oldest"}
LOOSE = [n for n in NAMES if n != "limits_invalid_env" and n not in RACY]
NO_FLUSH_OK = {"after_shutdown"}  # the provider is shut down by the scenario itself: force_flush() then returns False
STRICT = [n for n in NAMES if SCENARIOS[n].strict]


# -------------------------------------------------------------------------------- harness self-check (stock vs stock)


@pytest.mark.parametrize("name", STRICT + ["nested_sync", "limits_counts_env", "many_spans_multiple_batches"])
def test_harness_selfcheck_stock_vs_stock(name):
    """The harness itself is deterministic: stock run twice is equal after normalisation (strict: byte-for-byte)."""
    a = harness.run_scenario("stock", name, SCENARIOS[name].env)
    b = harness.run_scenario("stock", name, SCENARIOS[name].env)
    assert "error" not in a.result and "error" not in b.result, (a.result.get("error"), b.result.get("error"))
    assert_same(harness.normalise_run(a), harness.normalise_run(b), "normalised spans")
    if SCENARIOS[name].strict:
        assert [r.body for r in a.requests] == [r.body for r in b.requests]


# -------------------------------------------------------------------------------- parity


@pytest.mark.parametrize("name", LOOSE)
def test_scenario_runs_cleanly(name):
    for side in ("stock", "rustotel"):
        r = run(side, name)
        assert "error" not in r.result, f"{side}: {r.result.get('error')}"
        assert r.result.get("flush") is (name not in NO_FLUSH_OK), f"{side}: force_flush returned {r.result.get('flush')}"
        assert r.result.get("provider_type") == ("opentelemetry" if side == "stock" else "rustotel")
    exp = SCENARIOS[name].expect_spans
    if exp is not None:
        for side in ("stock", "rustotel"):
            assert len(run(side, name).spans()) == exp, f"{side} exported {len(run(side, name).spans())} spans, expected {exp}"


@pytest.mark.parametrize("name", LOOSE)
def test_shape_parity(name):
    """Decoded OTLP identical: resource, scope(+schema_url), every span field, in export order."""
    s, r = run("stock", name), run("rustotel", name)
    if harness.dumps(harness.normalise_run(s)) != harness.dumps(harness.normalise_run(r)):
        maybe_xfail("shape", name)
    assert_same(harness.normalise_run(s), harness.normalise_run(r), "normalised OTLP spans")
    assert not harness.span_times_ok(r), harness.span_times_ok(r)


@pytest.mark.parametrize("name", LOOSE)
def test_observations_parity(name):
    s, r = run("stock", name), run("rustotel", name)
    assert_same(s.result.get("obs"), r.result.get("obs"), "scenario observations")


# (test, scenario) -> reason. xfail(strict) so that fixing the deviation is noticed.
KNOWN_DEVIATIONS: dict[tuple[str, str], str] = {
    ("shape", "attr_lone_surrogate"): (
        "lone surrogate in a str attribute: stock drops the whole attribute at export time (encoder logs ERROR 'Failed to encode key bad'); "
        "rustotel keeps it with U+FFFD replacement (documented choice: Rust strings cannot hold surrogates)."
    ),
    ("log_records", "attr_lone_surrogate"): "see ('shape', 'attr_lone_surrogate')",
    ("log_records", "attr_int_overflow"): (
        "int outside i64: stock logs ERROR 'Failed to encode key big: Value out of range: ...' from the OTLP encoder "
        "(logger opentelemetry.exporter.otlp.proto.common._internal) at export time; rustotel logs the SDK-style WARNING "
        "'Invalid type int for attribute ...' (logger opentelemetry.attributes) at set_attribute time. Spans on the wire are identical."
    ),
}


def maybe_xfail(test: str, name: str) -> None:
    reason = KNOWN_DEVIATIONS.get((test, name))
    if reason:
        pytest.xfail(reason)


@pytest.mark.parametrize("name", LOOSE)
def test_log_records_parity(name):
    """Warnings emitted through the original logger names (e.g. invalid attribute values)."""
    s, r = run("stock", name), run("rustotel", name)
    if harness.norm_logs(s.result.get("logs", [])) != harness.norm_logs(r.result.get("logs", [])):
        maybe_xfail("log_records", name)
    assert_same(harness.norm_logs(s.result.get("logs", [])), harness.norm_logs(r.result.get("logs", [])), "WARNING+ log records")


@pytest.mark.parametrize("name", LOOSE)
def test_request_envelope_parity(name):
    """HTTP envelope: path, content-type, content-encoding and request count/sizes class."""
    s, r = run("stock", name), run("rustotel", name)
    for a, b in zip(s.requests, r.requests):
        assert a.path == b.path == "/v1/traces"
        for h in ("content-type", "content-encoding"):
            assert a.headers.get(h) == b.headers.get(h), h
    assert [x.span_count() for x in s.requests] or not [x.span_count() for x in r.requests]
    assert sum(x.span_count() for x in s.requests) == sum(x.span_count() for x in r.requests)


def test_gzip_and_custom_headers_from_env():
    """OTEL_EXPORTER_OTLP_COMPRESSION=gzip + OTEL_EXPORTER_OTLP_HEADERS reach the collector the same way."""
    s, r = run("stock", "gzip_and_headers"), run("rustotel", "gzip_and_headers")
    assert s.requests and r.requests
    for h in ("content-encoding", "x-api-key", "x-tenant", "content-type"):
        assert s.requests[0].headers.get(h) == r.requests[0].headers.get(h), h
    assert r.requests[0].headers["content-encoding"] == "gzip"
    assert r.requests[0].wire_body != r.requests[0].body  # really compressed on the wire


def test_user_agent_header_is_set():
    """Informational: stock sends 'OTel-OTLP-Exporter-Python/<ver>'; rustotel must at least identify itself."""
    r = run("rustotel", "nested_sync")
    assert r.requests[0].headers.get("user-agent"), r.requests[0].headers


def test_bsp_batch_size_env_honoured():
    """OTEL_BSP_MAX_EXPORT_BATCH_SIZE=100: no request carries more than 100 spans on either side; nothing lost."""
    for side in ("stock", "rustotel"):
        r = run(side, "bsp_batch_size_env")
        sizes = [x.span_count() for x in r.requests]
        assert sum(sizes) == 250 and max(sizes) <= 100, (side, sizes)


def test_bsp_queue_overflow_drops_oldest_and_warns():
    """Queue of 5, 20 spans: never more than the 20 produced, the NEWEST span survives (oldest dropped), 'Queue full' logged.
    Exact survivors differ legitimately (native worker drains concurrently, stock thread starves behind the GIL)."""
    for side in ("stock", "rustotel"):
        r = harness.cached_run(side, SCENARIOS["bsp_queue_overflow_drops_oldest"]) if side == "stock" else run(side, "bsp_queue_overflow_drops_oldest")
        names = [sp["name"] for _, _, sp in r.spans()]
        assert "s19" in names and 5 <= len(names) < 20, (side, names)
        assert any("Queue full" in l["message"] for l in r.result["logs"]), (side, r.result["logs"])


@pytest.mark.parametrize("name", STRICT)
def test_strict_bytes_identical(name):
    """Deterministic ids/timestamps/resource: the raw (decompressed) OTLP request bodies are byte-identical."""
    s, r = run("stock", name), run("rustotel", name)
    assert "error" not in s.result and "error" not in r.result, (s.result.get("error"), r.result.get("error"))
    sb, rb = [x.body for x in s.requests], [x.body for x in r.requests]
    if sb != rb:
        # show a decoded diff first: it is what a human can act on
        assert_same([harness.decode_request(b) for b in sb], [harness.decode_request(b) for b in rb], "decoded (un-normalised) requests")
        pytest.fail(f"decoded equal but bytes differ: stock={[len(b) for b in sb]} rust={[len(b) for b in rb]}\nstock={sb[0].hex()}\nrust ={rb[0].hex()}")
    assert [x.headers.get("content-type") for x in s.requests] == [x.headers.get("content-type") for x in r.requests]


# -------------------------------------------------------------------------------- isolated oddities


def test_limits_invalid_env_raises_like_stock():
    """SpanLimits() with a garbage OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT raises ValueError at provider construction."""
    s, r = run("stock", "limits_invalid_env"), run("rustotel", "limits_invalid_env")
    for x in (s, r):
        assert "error" in x.result and "ValueError" in x.result["error"], x.result
        assert "OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT must be a non-negative integer but got not-a-number" in x.result["error"]
