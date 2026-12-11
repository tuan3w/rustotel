# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
import pytest
from opentelemetry.sdk.trace.export import SimpleSpanProcessor
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter

import rustotel


@pytest.fixture
def exporter():
    return InMemorySpanExporter()


@pytest.fixture
def provider(exporter):
    p = rustotel.TracerProvider(shutdown_on_exit=False)
    p.add_span_processor(SimpleSpanProcessor(exporter))
    yield p
    p.shutdown()


@pytest.fixture
def tracer(provider):
    return provider.get_tracer("t", "1")
