# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""rustotel-specific conformance: attribute cleaning of the native span vs stock ``BoundedAttributes``.

Not an upstream file. Every case is run through the stock ``BoundedAttributes`` (the oracle,
``opentelemetry-api`` 1.45.3) and through a native span, and the stored attributes, the
``dropped`` counter and the warnings (logger name and text) must be the same. The value and key
lists cover what ``test_attributes.py`` of the SDK checks one by one and what it cannot: objects
with and without ``__str__``/``__repr__``, subclasses, ABC-registered sequences, keys that are
not strings, keys that collide after ``str()``, truncation at depth.

Known difference, not compared: a ``maxlen`` of 0 makes the stock container drop everything
before it looks at keys or values, the binding converts them first and so still logs the
warnings about a key that is not a string.
"""

import collections.abc
import enum
import logging
import math
import unittest
import uuid

import rustotel
from opentelemetry import trace as trace_api
from opentelemetry.attributes import BoundedAttributes
from opentelemetry.sdk.trace import SpanLimits
from opentelemetry.sdk.trace import TracerProvider as StockTracerProvider


class NoStr:
    pass


class WithStr:
    def __str__(self):
        return "with-str"


class WithRepr:
    def __repr__(self):
        return "with-repr"


class StrSubclass(str):
    pass


class IntSubclass(int):
    pass


class Number(enum.IntEnum):
    ONE = 1


class Sequence(collections.abc.Sequence):
    def __init__(self, *items):
        self._items = items

    def __getitem__(self, index):
        return self._items[index]

    def __len__(self):
        return len(self._items)


VALUES = [
    None,
    True,
    1,
    2.5,
    "s",
    b"b",
    b"\xff",
    [],
    [1, "a", None],
    [[1, 2], [3]],
    (1, 2),
    {"a": 1, "b": [1, "x"]},
    {},
    {1: "a"},
    {None: "a"},
    {"": 1},
    {b"k": 1},
    {NoStr(): 1, "ok": 2},
    NoStr(),
    WithStr(),
    WithRepr(),
    uuid.UUID(int=1),
    {1, 2},
    StrSubclass("sub"),
    IntSubclass(5),
    Number.ONE,
    Sequence(1, 2),
    bytearray(b"ab"),
    range(3),
    memoryview(b"ab"),
    "x" * 30,
    ["y" * 30, b"z" * 30],
    {"k": "w" * 30},
    float("nan"),
    10**30,
    [10**30, 1],
    {"d": {"e": {"f": ["g" * 30]}}},
    {1: "a", "1": "b"},
    {2.5: "x", "2.5": "y"},
    {True: 1, "True": 2},
]

KEYS = [1, None, "", 0, b"k", (1,), 2.5, StrSubclass("sk"), NoStr(), WithStr()]


class Capture(logging.Handler):
    def __init__(self):
        super().__init__()
        self.records = []

    def emit(self, record):
        self.records.append((record.name, record.getMessage()))


def observe(call):
    handler = Capture()
    root = logging.getLogger()
    level = root.level
    root.addHandler(handler)
    root.setLevel(logging.DEBUG)
    try:
        outcome = call()
    except Exception as error:  # pylint: disable=broad-exception-caught
        outcome = ("raised", type(error).__name__)
    finally:
        root.removeHandler(handler)
        root.setLevel(level)
    return outcome, handler.records


def same(left, right):
    if isinstance(left, float) and isinstance(right, float):
        return left == right or (math.isnan(left) and math.isnan(right))
    if isinstance(left, (tuple, list)) and isinstance(right, (tuple, list)):
        return len(left) == len(right) and all(
            same(a, b) for a, b in zip(left, right)
        )
    if isinstance(left, dict) and isinstance(right, dict):
        return left.keys() == right.keys() and all(
            same(left[key], right[key]) for key in left
        )
    return left == right


class TestAttributeCleaningMatchesStock(unittest.TestCase):
    def compare(self, case, stock, native):
        expected, expected_logs = observe(stock)
        actual, actual_logs = observe(native)
        with self.subTest(case=case):
            self.assertTrue(
                same(expected, actual), f"stock {expected!r} native {actual!r}"
            )
            self.assertEqual(expected_logs, actual_logs)

    def test_values_through_every_entry_point(self):
        for maxlen in (None, 2):
            for max_value_len in (None, 5):
                limits = SpanLimits(
                    max_span_attributes=maxlen,
                    max_event_attributes=maxlen,
                    max_link_attributes=maxlen,
                    max_attribute_length=max_value_len,
                )
                provider = rustotel.TracerProvider(
                    shutdown_on_exit=False, span_limits=limits
                )
                tracer = provider.get_tracer(__name__)
                for value in VALUES:
                    self._compare_value(
                        tracer, maxlen, max_value_len, value
                    )

    def _compare_value(self, tracer, maxlen, max_value_len, value):
        def stock(items, immutable, setter=None):
            def run():
                attributes = BoundedAttributes(
                    maxlen,
                    None if setter else items,
                    immutable=immutable,
                    max_value_len=max_value_len,
                )
                if setter:
                    setter(attributes)
                return dict(attributes), attributes.dropped

            return run

        def set_item(attributes):
            attributes["k"] = value

        def set_items(attributes):
            attributes._set_items({"k": value, "k2": 1})

        def native_span(use):
            def run():
                span = tracer.start_span("s")
                return use(span)

            return run

        def native_set(span):
            span.set_attribute("k", value)
            return dict(span.attributes), span.dropped_attributes

        def native_set_items(span):
            span.set_attributes({"k": value, "k2": 1})
            return dict(span.attributes), span.dropped_attributes

        def native_event(span):
            span.add_event("e", {"k": value})
            event = span.events[0]
            return dict(event.attributes), event.dropped_attributes

        def native_link(span):
            span.add_link(trace_api.SpanContext(1, 2, False), {"k": value})
            link = span.links[0]
            return dict(link.attributes), link.dropped_attributes

        def native_start():
            span = tracer.start_span(
                "s", attributes={"k": value, "k2": 1}
            )
            return dict(span.attributes), span.dropped_attributes

        case = (maxlen, max_value_len, repr(value)[:40])
        self.compare(("set_attribute",) + case, stock(None, False, set_item), native_span(native_set))
        self.compare(("set_attributes",) + case, stock(None, False, set_items), native_span(native_set_items))
        self.compare(("start_span",) + case, stock({"k": value, "k2": 1}, True), native_start)
        self.compare(("add_event",) + case, stock({"k": value}, True), native_span(native_event))
        self.compare(("add_link",) + case, stock({"k": value}, True), native_span(native_link))

    def test_keys(self):
        for maxlen in (None, 2):
            provider = rustotel.TracerProvider(
                shutdown_on_exit=False,
                span_limits=SpanLimits(max_span_attributes=maxlen),
            )
            tracer = provider.get_tracer(__name__)
            for key in KEYS:

                def stock_set():
                    attributes = BoundedAttributes(maxlen, None, immutable=False)
                    attributes[key] = 1
                    return dict(attributes), attributes.dropped

                def native_set():
                    span = tracer.start_span("s")
                    span.set_attribute(key, 1)
                    return dict(span.attributes), span.dropped_attributes

                def stock_map():
                    attributes = BoundedAttributes(maxlen, {key: 1, "z": 2})
                    return dict(attributes), attributes.dropped

                def native_map():
                    span = tracer.start_span("s", attributes={key: 1, "z": 2})
                    return dict(span.attributes), span.dropped_attributes

                self.compare(("key", maxlen, repr(key)), stock_set, native_set)
                self.compare(("key in mapping", maxlen, repr(key)), stock_map, native_map)

    def test_a_link_whose_attributes_are_all_dropped_is_still_valid(self):
        stock = StockTracerProvider().get_tracer(__name__)
        native = rustotel.TracerProvider(shutdown_on_exit=False).get_tracer(
            __name__
        )
        invalid_context = trace_api.SpanContext(
            1, 0, False, trace_state=trace_api.TraceState()
        )
        for attributes in ({None: 1}, {"bad": NoStr()}, {}, None):
            with self.subTest(attributes=attributes):
                counts = []
                for tracer in (stock, native):
                    span = tracer.start_span("s")
                    span.add_link(invalid_context, attributes)
                    counts.append(len(span.links))
                self.assertEqual(counts[0], counts[1])

    def test_deeply_nested_value_raises_recursion_error_like_stock(self):
        nested = []
        nested.append(nested)
        provider = rustotel.TracerProvider(shutdown_on_exit=False)
        span = provider.get_tracer(__name__).start_span("s")
        with self.assertRaises(RecursionError):
            span.set_attribute("k", nested)
        with self.assertRaises(RecursionError):
            BoundedAttributes(None, {"k": nested})


if __name__ == "__main__":
    unittest.main()
