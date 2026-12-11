# Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
"""Python-side helpers the native module calls (object construction that must produce the
stock SDK classes, and the pieces that are not worth a native implementation)."""

from __future__ import annotations

import functools
import inspect
import json
from collections.abc import Callable, Mapping
from types import MappingProxyType
from typing import Any

from opentelemetry import trace as trace_api
from opentelemetry.attributes import BoundedAttributes
from opentelemetry.sdk import util
from opentelemetry.sdk.trace import Event
from opentelemetry.sdk.util.instrumentation import InstrumentationInfo, InstrumentationScope


def make_event(name: str, attributes: dict, timestamp: int, dropped: int) -> Event:
    """``opentelemetry.sdk.trace.Event`` whose ``dropped_attributes`` is the native count."""
    bounded = BoundedAttributes(attributes=attributes)
    bounded.dropped = dropped
    return Event(name=name, attributes=bounded, timestamp=timestamp)


def make_link(context: trace_api.SpanContext, attributes: dict, dropped: int) -> trace_api.Link:
    """``opentelemetry.trace.Link`` whose ``dropped_attributes`` is the native count."""
    bounded = BoundedAttributes(attributes=attributes)
    bounded.dropped = dropped
    return trace_api.Link(context=context, attributes=bounded)


def instrumentation_info(scope: InstrumentationScope) -> InstrumentationInfo:
    """The deprecated ``InstrumentationInfo`` view of an ``InstrumentationScope``."""
    return InstrumentationInfo(scope.name, scope.version, scope.schema_url)


def readonly(mapping: dict) -> MappingProxyType:
    """The read-only view ``ReadableSpan.attributes`` hands out."""
    return MappingProxyType(mapping)


def decorate(scope: Any, func: Callable[..., Any]) -> Callable[..., Any]:
    """``_AgnosticContextManager.__call__`` (opentelemetry/util/_decorator.py): wraps ``func``
    so that a copy of the native ``scope`` is entered on every call; coroutine functions keep
    the span open until they finish."""
    if inspect.iscoroutinefunction(func):

        @functools.wraps(func)
        async def async_wrapper(*args, **kwargs):
            with scope._recreate():
                return await func(*args, **kwargs)

        return async_wrapper

    @functools.wraps(func)
    def inner(*args, **kwargs):
        with scope._recreate():
            return func(*args, **kwargs)

    return inner


def _format_context(context: trace_api.SpanContext) -> dict[str, str]:
    return {
        "trace_id": f"0x{trace_api.format_trace_id(context.trace_id)}",
        "span_id": f"0x{trace_api.format_span_id(context.span_id)}",
        "trace_state": repr(context.trace_state),
    }


def _format_attributes(attributes: Mapping[str, Any] | None) -> dict[str, Any] | None:
    if attributes is not None and not isinstance(attributes, dict):
        return dict(attributes)
    return attributes


def span_to_json(span: Any, indent: int | None = 4) -> str:
    """``ReadableSpan.to_json`` (sdk/trace/__init__.py:524-560) over the public read API."""
    parent_id = None
    if span.parent is not None:
        parent_id = f"0x{trace_api.format_span_id(span.parent.span_id)}"

    start_time = None
    if span.start_time:
        start_time = util.ns_to_iso_str(span.start_time)

    end_time = None
    if span.end_time:
        end_time = util.ns_to_iso_str(span.end_time)

    status = {"status_code": str(span.status.status_code.name)}
    if span.status.description:
        status["description"] = span.status.description

    context = span.context
    f_span = {
        "name": span.name,
        "context": _format_context(context) if context else None,
        "kind": str(span.kind),
        "parent_id": parent_id,
        "start_time": start_time,
        "end_time": end_time,
        "status": status,
        "attributes": _format_attributes(span.attributes),
        "events": [
            {
                "name": event.name,
                "timestamp": util.ns_to_iso_str(event.timestamp),
                "attributes": _format_attributes(event.attributes),
            }
            for event in span.events
        ],
        "links": [
            {
                "context": _format_context(link.context),
                "attributes": _format_attributes(link.attributes),
            }
            for link in span.links
        ],
        "resource": json.loads(span.resource.to_json()),
    }
    return json.dumps(f_span, indent=indent)
