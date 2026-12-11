# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""Exporter behaviour against a misbehaving collector: stock OTLPSpanExporter vs the native exporter.

What must match (production relies on it): the retryable statuses of the stock exporter (1.45:
429, 502, 503 and 504; 408, 500 and 501 are not retried) are retried and the batch is delivered,
``Retry-After`` replaces the backoff, a dropped connection is posted again at once, the
non-retryable statuses are not retried, empty or invalid ``OTEL_EXPORTER_OTLP_*`` values are
handled alike and an unreachable collector never crashes or wedges the process.
"""
from __future__ import annotations

import harness
import pytest
from scenarios import SCENARIOS

SC = SCENARIOS["nested_sync"]  # 4 spans, one batch


def run(side, **kw):
    if side == "rustotel":
        harness.require_rust()
    return harness.run_scenario(side, "nested_sync", SC.env, **kw)


def gaps(r):
    """Seconds between consecutive requests of a run."""
    times = [c.received_ns / 1e9 for c in r.requests]
    return [b - a for a, b in zip(times, times[1:])]


@pytest.mark.parametrize(
    "statuses",
    [(503, 503), (429,), (502,), (504,)],
    ids=["503x2", "429", "502", "504"],
)
def test_retryable_status_is_retried_and_delivered(statuses):
    s, r = run("stock", statuses=statuses), run("rustotel", statuses=statuses)
    assert s.requests[-1].span_count() == 4  # stock reference: delivered after retries
    assert len(s.requests) == len(statuses) + 1, [len(s.requests)]
    assert len(r.requests) == len(statuses) + 1, f"rustotel made {len(r.requests)} requests, stock {len(s.requests)}"
    assert r.requests[-1].span_count() == 4
    assert r.requests[0].body == r.requests[-1].body  # same payload re-sent


@pytest.mark.parametrize("status", [400, 401, 403, 404, 408, 413, 500, 501])
def test_non_retryable_status_is_not_retried(status):
    s, r = run("stock", statuses=(status, status, status)), run("rustotel", statuses=(status, status, status))
    assert len(s.requests) == len(r.requests) == 1, f"stock sent {len(s.requests)} requests for {status}, rustotel {len(r.requests)}"


def test_retry_after_seconds_replaces_the_backoff():
    statuses = ((429, {"Retry-After": "1"}),)
    s, r = run("stock", statuses=statuses), run("rustotel", statuses=statuses)
    for run_ in (s, r):
        assert len(run_.requests) == 2, run_.side
        # the exponential backoff would be 0.8-1.2 s with jitter: the header is exact
        assert 0.95 < gaps(run_)[0] < 1.4, (run_.side, gaps(run_))


def test_retry_after_in_the_past_retries_at_once():
    statuses = ((503, {"Retry-After": "Thu, 01 Jan 1970 00:00:00 GMT"}),)
    s, r = run("stock", statuses=statuses), run("rustotel", statuses=statuses)
    for run_ in (s, r):
        assert len(run_.requests) == 2, run_.side
        assert gaps(run_)[0] < 0.5, (run_.side, gaps(run_))


def test_retry_after_beyond_the_timeout_gives_up():
    statuses = ((503, {"Retry-After": "60"}),) * 3
    s, r = run("stock", statuses=statuses), run("rustotel", statuses=statuses)
    assert len(s.requests) == len(r.requests) == 1, (len(s.requests), len(r.requests))


def test_dropped_connection_is_posted_again_at_once():
    s, r = run("stock", statuses=(0,)), run("rustotel", statuses=(0,))
    for run_ in (s, r):
        assert len(run_.requests) == 2, run_.side
        assert gaps(run_)[0] < 0.5, (run_.side, gaps(run_))
        assert run_.requests[-1].span_count() == 4


@pytest.mark.parametrize(
    "extra_env",
    [
        {"OTEL_EXPORTER_OTLP_TRACES_ENDPOINT": "", "OTEL_EXPORTER_OTLP_ENDPOINT": "{sink}"},
        {"OTEL_EXPORTER_OTLP_TRACES_TIMEOUT": "", "OTEL_EXPORTER_OTLP_TIMEOUT": "5"},
        {"OTEL_EXPORTER_OTLP_TRACES_TIMEOUT": "not-a-number"},
        {"OTEL_EXPORTER_OTLP_TRACES_COMPRESSION": "bogus"},
        {"OTEL_EXPORTER_OTLP_TRACES_COMPRESSION": "  GZIP "},
        {"OTEL_EXPORTER_OTLP_TRACES_COMPRESSION": "", "OTEL_EXPORTER_OTLP_COMPRESSION": "deflate"},
        {"OTEL_EXPORTER_OTLP_TRACES_HEADERS": "", "OTEL_EXPORTER_OTLP_HEADERS": "x-env=1"},
    ],
    ids=["empty-endpoint", "empty-timeout", "invalid-timeout", "invalid-compression", "gzip-spaces", "empty-compression", "empty-headers"],
)
def test_empty_or_invalid_environment_values_are_handled_alike(extra_env):
    s, r = run("stock", extra_env=extra_env), run("rustotel", extra_env=extra_env)
    assert len(s.requests) == len(r.requests) == 1, (len(s.requests), len(r.requests))
    assert s.requests[0].path == r.requests[0].path == "/v1/traces"
    for name in ("content-encoding", "x-env"):
        assert s.requests[0].headers.get(name) == r.requests[0].headers.get(name), name
    assert r.requests[0].span_count() == 4


def test_unreachable_collector_does_not_wedge_or_crash():
    s, r = run("stock", sink_down=True, timeout=120), run("rustotel", sink_down=True, timeout=120)
    assert "error" not in r.result, r.result.get("error")
    assert "error" not in s.result, s.result.get("error")
    # stock retries until its timeout (~10 s here); rustotel must not take longer than stock plus a margin
    assert r.result["elapsed_s"] <= s.result["elapsed_s"] + 5, (s.result["elapsed_s"], r.result["elapsed_s"])
