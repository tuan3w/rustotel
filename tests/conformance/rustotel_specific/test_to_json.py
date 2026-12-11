# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""rustotel-specific conformance: ``Span.to_json`` equals the stock ``ReadableSpan.to_json``.

Not an upstream file. ``rustotel`` re-implements ``to_json`` over the public read API
(``rustotel._compat.span_to_json``); ``ConsoleSpanExporter`` prints it. The same span, with fixed
ids, times, resource and attributes, goes through the stock SDK and through rustotel, and the
output must be identical, text and all.
"""

import json
import unittest

import rustotel
from opentelemetry import trace as trace_api
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import TracerProvider as StockTracerProvider
from opentelemetry.sdk.trace.id_generator import IdGenerator
from opentelemetry.trace import Link, SpanContext, SpanKind, Status, StatusCode, TraceFlags, TraceState

TRACE_ID = 0x3E0C63257DE34C926F9EFCD03927272E
SPAN_ID = 0x34BF92DEEFC58C92
START = 1_683_647_322_123_456_789
RESOURCE = Resource({"service.name": "to-json", "service.version": "1.2.3", "deployment.tier": 3}, "https://schema")


class FixedIds(IdGenerator):
    def generate_span_id(self):
        return SPAN_ID

    def generate_trace_id(self):
        return TRACE_ID


def remote_parent(flags=TraceFlags.SAMPLED):
    return trace_api.set_span_in_context(
        trace_api.NonRecordingSpan(
            SpanContext(
                TRACE_ID,
                0x00F067AA0BA902B7,
                is_remote=True,
                trace_flags=TraceFlags(flags),
                trace_state=TraceState([("congo", "t61rcWkgMzE"), ("rojo", "00f067aa0ba902b7")]),
            )
        )
    )


def build(provider_class, **scenario):
    """One ended span of ``scenario`` on a provider of ``provider_class``; returns the span."""
    provider = provider_class(id_generator=FixedIds(), resource=RESOURCE, shutdown_on_exit=False)
    tracer = provider.get_tracer("to-json-scope", "9.9.9")
    link_context = SpanContext(0xABCDEF, 0x1234, is_remote=False, trace_flags=TraceFlags(0))
    span = tracer.start_span(
        scenario.get("name", "work"),
        context=scenario.get("context"),
        kind=scenario.get("kind", SpanKind.INTERNAL),
        attributes=scenario.get("attributes"),
        links=[Link(link_context, {"link.key": "v", "link.n": 7})] if scenario.get("links") else None,
        start_time=START,
    )
    for name, attributes, offset in scenario.get("events", []):
        span.add_event(name, attributes, START + offset)
    if "status" in scenario:
        span.set_status(scenario["status"])
    if scenario.get("end", True):
        span.end(START + 5_000_000)
    return span


SCENARIOS = {
    "minimal": {},
    "kind_server_with_remote_parent": {"kind": SpanKind.SERVER, "context": remote_parent()},
    "remote_parent_with_extra_flags": {"context": remote_parent(TraceFlags.SAMPLED | TraceFlags.RANDOM_TRACE_ID)},
    "attributes_of_every_type": {
        "attributes": {
            "str": "text",
            "int": -42,
            "float": 3.5,
            "bool": True,
            "list_str": ["a", "b"],
            "list_int": [1, 2, 3],
            "unicode": "häagen-dazs \u2603",
        }
    },
    "events": {
        "events": [
            ("first", None, 1_000),
            ("second", {"k": "v", "n": 1}, 2_000_000),
        ]
    },
    "links": {"links": True},
    "status_error_with_description": {"status": Status(StatusCode.ERROR, "it broke")},
    "status_ok": {"status": Status(StatusCode.OK)},
    "empty_name": {"name": ""},
    "everything_together": {
        "name": "GET /items/{id}",
        "kind": SpanKind.CLIENT,
        "context": remote_parent(),
        "attributes": {"http.method": "GET", "http.status_code": 200},
        "events": [("exception", {"exception.type": "ValueError"}, 3_000)],
        "links": True,
        "status": Status(StatusCode.ERROR, "boom"),
    },
    "not_ended": {"end": False},
}


class TestToJsonMatchesStock(unittest.TestCase):
    def test_json_is_identical_to_the_stock_readable_span(self):
        for label, scenario in SCENARIOS.items():
            with self.subTest(scenario=label):
                stock = build(StockTracerProvider, **scenario).to_json()
                ours = build(rustotel.TracerProvider, **scenario).to_json()
                self.assertEqual(ours, stock)

    def test_indent_argument_is_honoured_like_stock(self):
        stock = build(StockTracerProvider, **SCENARIOS["everything_together"])
        ours = build(rustotel.TracerProvider, **SCENARIOS["everything_together"])
        for indent in (None, 0, 2, 4):
            with self.subTest(indent=indent):
                self.assertEqual(ours.to_json(indent=indent), stock.to_json(indent=indent))

    def test_the_comparison_is_not_vacuous(self):
        text = build(rustotel.TracerProvider, **SCENARIOS["everything_together"]).to_json()
        document = json.loads(text)
        self.assertEqual(document["name"], "GET /items/{id}")
        self.assertEqual(document["context"]["trace_id"], f"0x{TRACE_ID:032x}")
        self.assertEqual(document["parent_id"], "0x00f067aa0ba902b7")
        self.assertEqual(document["status"], {"status_code": "ERROR", "description": "boom"})
        self.assertEqual(document["resource"]["attributes"]["service.name"], "to-json")
        self.assertEqual(len(document["events"]), 1)
        self.assertEqual(len(document["links"]), 1)
        self.assertTrue(document["end_time"].endswith("Z"))


if __name__ == "__main__":
    unittest.main()
