# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: adapted to rustotel.
"""Selects the implementation under test: ``RUSTOTEL_ASGI_TARGET=stock|rustotel`` (default rustotel).

The upstream tests are written against the stock ``opentelemetry-instrumentation-{asgi,fastapi,
starlette}``. Running them with ``stock`` validates the port itself (the stock instrumentation is
the oracle); running them with ``rustotel`` checks ours. Everything target specific lives here:
the instrumentation modules, the tracer provider of ``TestBase`` and the ASGI test bases (vendored
from ``opentelemetry.test.asgitestutil`` so that they derive from this ``TestBase``).

``stock-on-rustotel`` is a diagnostic: the stock instrumentation on top of ``rustotel.TracerProvider``.
It separates what the rustotel SDK changes from what our instrumentation changes.
"""

from __future__ import annotations

import asyncio
import importlib
import os
from unittest import IsolatedAsyncioTestCase

from asgiref.testing import ApplicationCommunicator
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter
from opentelemetry.test.test_base import TestBase as _StockTestBase

NAME = os.environ.get("RUSTOTEL_ASGI_TARGET", "rustotel")
if NAME not in ("stock", "rustotel", "stock-on-rustotel"):
    raise RuntimeError(
        f"RUSTOTEL_ASGI_TARGET must be 'stock', 'rustotel' or 'stock-on-rustotel', got {NAME!r}"
    )

_PACKAGE = "rustotel.instrumentation" if NAME == "rustotel" else "opentelemetry.instrumentation"

asgi = importlib.import_module(f"{_PACKAGE}.asgi")
fastapi = importlib.import_module(f"{_PACKAGE}.fastapi")
starlette = importlib.import_module(f"{_PACKAGE}.starlette")

if NAME == "stock":
    from opentelemetry.sdk.trace import TracerProvider
    from opentelemetry.sdk.trace.export import SimpleSpanProcessor
else:
    from rustotel import TracerProvider
    from rustotel.export import SimpleSpanProcessor


class TestBase(_StockTestBase):
    """``opentelemetry.test.test_base.TestBase`` with the target's tracer provider."""

    def sorted_spans(self, spans):
        # the public ``start_time``: rustotel spans have no ``_start_time``
        return sorted(spans, key=lambda s: s.start_time, reverse=True)

    @staticmethod
    def create_tracer_provider(**kwargs):
        tracer_provider = TracerProvider(**kwargs)
        memory_exporter = InMemorySpanExporter()
        tracer_provider.add_span_processor(SimpleSpanProcessor(memory_exporter))
        return tracer_provider, memory_exporter


def setup_testing_defaults(scope):
    scope.update(
        {
            "client": ("127.0.0.1", 32767),
            "headers": [],
            "http_version": "1.0",
            "method": "GET",
            "path": "/",
            "query_string": b"",
            "scheme": "http",
            "server": ("127.0.0.1", 80),
            "type": "http",
        }
    )


FIRST_OUTPUT_TIMEOUT = 0.25


class AsyncAsgiTestBase(TestBase, IsolatedAsyncioTestCase):
    def setUp(self):
        super().setUp()

        self.scope = {}
        setup_testing_defaults(self.scope)
        self.communicator = None

    def tearDown(self):
        if self.communicator:
            asyncio.get_event_loop().run_until_complete(self.communicator.wait())

    def seed_app(self, app):
        self.communicator = ApplicationCommunicator(app, self.scope)

    async def send_input(self, message):
        await self.communicator.send_input(message)

    async def send_default_request(self):
        await self.send_input({"type": "http.request", "body": b""})

    async def get_output(self, timeout=0.01):
        return await self.communicator.receive_output(timeout)

    async def get_all_output(self, timeout=0.01):
        # upstream waits `timeout` (10 ms) for every message, the first one included: on a loaded
        # CI runner that can expire before a response that is on its way arrives, and the test then
        # sees no output at all. The first message gets a longer wait; the tail keeps `timeout`.
        outputs = []
        wait = max(timeout, FIRST_OUTPUT_TIMEOUT)
        while True:
            try:
                outputs.append(await self.communicator.receive_output(wait))
            except asyncio.TimeoutError:
                break
            wait = timeout
        return outputs


def instrumentor_entry_points(name):
    """The ``opentelemetry_instrumentor`` entry points called ``name``.

    rustotel registers none of its own: the stock entry points stay and resolve to the rustotel
    instrumentors once ``rustotel.instrumentation.hookup`` swapped the module attributes (see
    ``tests/asgi_native/test_hookup.py``), so these are the stock ones for every target.
    """
    from opentelemetry.util._importlib_metadata import entry_points

    return [
        ep
        for ep in entry_points(group="opentelemetry_instrumentor", name=name)
        if ep.value.startswith("opentelemetry.instrumentation.")
    ]


def restrict_instrumentors_to(name):
    """A stand-in for ``_load.entry_points`` that only yields the target's ``name`` instrumentor.

    The upstream tests run in an environment where the instrumentation under test is the only
    one installed; here every installed instrumentor is registered, so the loader is narrowed
    to the one entry point the test is about.
    """
    from opentelemetry.instrumentation.auto_instrumentation import _load

    real = _load.entry_points
    mine = {(ep.name, ep.value) for ep in instrumentor_entry_points(name)}

    def entry_points(**params):
        found = real(**params)
        if params.get("group") != "opentelemetry_instrumentor":
            return found
        return [ep for ep in found if (ep.name, ep.value) in mine]

    return entry_points
