# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""Shared helpers of the conformance suite.

Upstream tests do ``from opentelemetry.sdk import trace`` and then use
``trace.TracerProvider`` / ``trace.Span`` / ``trace.SpanLimits`` / ... .  The
ported tests do ``from conformance.support import trace`` instead: the
namespace below answers the names rustotel replaces with the rustotel
objects and falls back to the stock SDK module for everything else.  The
fallback is therefore an explicit, greppable list of "this is still the stock
SDK object" (see ``REPLACED``).

Also vendored here (from ``tests/opentelemetry-test-utils`` of the upstream
repo, Apache-2.0): ``new_tracer``, ``reset_trace_globals``,
``MockTextMapPropagator``/``NOOPTextMapPropagator``.
"""

from __future__ import annotations

import types
from functools import partial

import rustotel
import rustotel.export
import rustotel.id_generator
import rustotel.sampling
from opentelemetry import trace as trace_api
from opentelemetry.context import Context
from opentelemetry.propagators.textmap import (
    CarrierT,
    Getter,
    Setter,
    TextMapPropagator,
    default_getter,
    default_setter,
)
from opentelemetry.sdk import trace as _sdk_trace
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import export as _sdk_export
from opentelemetry.util._once import Once

REPLACED = {
    "TracerProvider": rustotel.TracerProvider,
    "Span": rustotel.Span,
    "Tracer": rustotel.Tracer,
    "SpanLimits": rustotel.SpanLimits,
    "sampling": rustotel.sampling,
    "id_generator": rustotel.id_generator,
}


class _TraceNamespace(types.ModuleType):
    """``opentelemetry.sdk.trace`` with the rustotel replacements applied."""

    def __getattr__(self, name):
        try:
            return REPLACED[name]
        except KeyError:
            return getattr(_sdk_trace, name)


trace = _TraceNamespace("rustotel_conformance_trace")


class _ExportNamespace(types.ModuleType):
    """``opentelemetry.sdk.trace.export`` seen through ``rustotel.export``.

    ``rustotel.export`` re-exports the stock pure-Python processors/exporters
    that work on rustotel spans and adds the native ones; names it does not
    define (``SpanExporter``, ``SpanExportResult``, ``logger``, ...) are the
    stock SDK ones.
    """

    def __getattr__(self, name):
        try:
            return getattr(rustotel.export, name)
        except AttributeError:
            return getattr(_sdk_export, name)


export = _ExportNamespace("rustotel_conformance_export")


def subprocess_env(**extra: str) -> dict[str, str]:
    """``os.environ`` plus a PYTHONPATH that lets a child import this rustotel."""
    import os
    from pathlib import Path

    root = str(Path(rustotel.__file__).resolve().parent.parent)
    path = os.environ.get("PYTHONPATH")
    return {
        **os.environ,
        "PYTHONPATH": root if not path else root + os.pathsep + path,
        **extra,
    }


def new_tracer(span_limits=None, resource=None) -> trace_api.Tracer:
    """``opentelemetry.test.spantestutil.new_tracer`` on rustotel."""
    provider_factory = rustotel.TracerProvider
    if resource is not None:
        provider_factory = partial(provider_factory, resource=resource)
    return provider_factory(span_limits=span_limits).get_tracer(__name__)


def reset_trace_globals() -> None:
    """``opentelemetry.test.globals_test.reset_trace_globals`` (WARNING: tests only)."""
    trace_api._TRACER_PROVIDER_SET_ONCE = Once()
    trace_api._TRACER_PROVIDER = None
    trace_api._PROXY_TRACER_PROVIDER = trace_api.ProxyTracerProvider()


class NOOPTextMapPropagator(TextMapPropagator):
    """A propagator that does not extract nor inject (``opentelemetry.test.mock_textmap``)."""

    def extract(
        self,
        carrier: CarrierT,
        context: Context | None = None,
        getter: Getter = default_getter,
    ) -> Context:
        return Context()

    def inject(
        self,
        carrier: CarrierT,
        context: Context | None = None,
        setter: Setter = default_setter,
    ) -> None:
        return None

    @property
    def fields(self):
        return set()


__all__ = [
    "REPLACED",
    "Resource",
    "NOOPTextMapPropagator",
    "export",
    "new_tracer",
    "reset_trace_globals",
    "subprocess_env",
    "trace",
]
