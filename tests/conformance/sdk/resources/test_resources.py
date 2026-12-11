# Copyright The OpenTelemetry Authors
# SPDX-License-Identifier: Apache-2.0
# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""How a rustotel ``TracerProvider`` resolves and ships its resource.

``Resource`` (creation, merge, detectors, env parsing) is the stock SDK class
and is used unchanged by rustotel: the upstream tests of the class itself are
classified ``n.a.`` in CONFORMANCE.md. What rustotel owns, and what is
ported here from the tests that touch ``Resource.create()`` env resolution,
is: the default provider resource, the resource spans expose, and the
resource attributes / schema_url the native OTLP encoder writes.
"""

import unittest
from os import environ
from unittest.mock import patch

import rustotel
from opentelemetry.sdk.resources import (
    _OPENTELEMETRY_SDK_VERSION,
    OTEL_RESOURCE_ATTRIBUTES,
    OTEL_SERVICE_NAME,
    SERVICE_NAME,
    TELEMETRY_SDK_LANGUAGE,
    TELEMETRY_SDK_NAME,
    TELEMETRY_SDK_VERSION,
    Resource,
)

from conformance.pipeline import Pipeline
from conformance.sink import OtlpSink


def _wire_resource(provider):
    """Export one span of ``provider`` through the native exporter; return the decoded ResourceSpans."""
    with OtlpSink() as sink:
        pipeline = Pipeline(endpoint=sink.traces_url)
        pipeline.provider = provider  # keep the provider (and its resource) under test
        provider.add_span_processor(pipeline.processor)
        span = provider.get_tracer("resources").start_span("s")
        span.end()
        assert pipeline.processor.force_flush(10_000)
        pipeline.shutdown()
        (request,) = sink.requests
        (resource_spans,) = request.decode().resource_spans
        return resource_spans


def _kv(resource_pb):
    out = {}
    for kv in resource_pb.attributes:
        which = kv.value.WhichOneof("value")
        value = getattr(kv.value, which)
        if which == "array_value":
            value = tuple(
                getattr(v, v.WhichOneof("value")) for v in value.values
            )
        out[kv.key] = value
    return out


class TestResources(unittest.TestCase):
    def setUp(self) -> None:
        patcher = patch.dict(environ, {OTEL_RESOURCE_ATTRIBUTES: ""})
        patcher.start()
        self.addCleanup(patcher.stop)
        for key in (OTEL_SERVICE_NAME, "OTEL_EXPERIMENTAL_RESOURCE_DETECTORS"):
            environ.pop(key, None)

    @patch("sys.executable", "/usr/bin/python3")
    def test_create(self):
        # adapted: the resource of a default provider is ``Resource.create()``
        # (sdk attributes + service.name, ``unknown_service:<basename of
        # sys.executable>``), the one passed explicitly is kept
        # as is (same object, schema_url included), env attributes are merged,
        # and the native encoder writes exactly these attributes.
        provider = rustotel.TracerProvider(shutdown_on_exit=False)
        attributes = provider.resource.attributes
        self.assertIsInstance(provider.resource, Resource)
        self.assertEqual(attributes[SERVICE_NAME], "unknown_service:python3")
        self.assertEqual(attributes[TELEMETRY_SDK_NAME], "opentelemetry")
        self.assertEqual(attributes[TELEMETRY_SDK_LANGUAGE], "python")
        self.assertEqual(
            attributes[TELEMETRY_SDK_VERSION], _OPENTELEMETRY_SDK_VERSION
        )
        self.assertEqual(provider.resource.schema_url, "")

        schema_url = "https://opentelemetry.io/schemas/1.3.0"
        explicit = Resource.create(
            {"service": "ui", "version": 1, "has_bugs": True, "cost": 112.12},
            schema_url,
        )
        provider = rustotel.TracerProvider(
            resource=explicit, shutdown_on_exit=False
        )
        self.assertIs(provider.resource, explicit)
        span = provider.get_tracer("t").start_span("s")
        self.assertIs(span.resource, explicit)

        resource_spans = _wire_resource(provider)
        self.assertEqual(resource_spans.schema_url, schema_url)
        self.assertEqual(_kv(resource_spans.resource), dict(explicit.attributes))
        self.assertEqual(
            [kv.key for kv in resource_spans.resource.attributes],
            list(explicit.attributes),
        )

        with patch.dict(environ, {OTEL_RESOURCE_ATTRIBUTES: "key=value"}):
            provider = rustotel.TracerProvider(shutdown_on_exit=False)
            self.assertEqual(provider.resource.attributes["key"], "value")
            self.assertEqual(
                _kv(_wire_resource(provider).resource)["key"], "value"
            )

    @patch("sys.executable", "")
    def test_service_name_without_sys_executable(self):
        provider = rustotel.TracerProvider(shutdown_on_exit=False)
        self.assertEqual(
            provider.resource.attributes[SERVICE_NAME], "unknown_service"
        )
        self.assertEqual(
            _kv(_wire_resource(provider).resource)[SERVICE_NAME],
            "unknown_service",
        )

    @patch.dict(
        environ,
        {"OTEL_RESOURCE_ATTRIBUTES": "key1=env_value1,key2=env_value2"},
    )
    def test_env_priority(self):
        provider = rustotel.TracerProvider(shutdown_on_exit=False)
        self.assertEqual(provider.resource.attributes["key1"], "env_value1")
        self.assertEqual(provider.resource.attributes["key2"], "env_value2")

        provider = rustotel.TracerProvider(
            resource=Resource.create({"key1": "value1", "key2": "value2"}),
            shutdown_on_exit=False,
        )
        wire = _kv(_wire_resource(provider).resource)
        self.assertEqual(wire["key1"], "value1")
        self.assertEqual(wire["key2"], "value2")

    @patch.dict(
        environ,
        {
            OTEL_SERVICE_NAME: "test-srv-name",
            OTEL_RESOURCE_ATTRIBUTES: "service.name=svc-name-from-resource",
        },
    )
    def test_service_name_env(self):
        provider = rustotel.TracerProvider(shutdown_on_exit=False)
        self.assertEqual(
            provider.resource.attributes["service.name"], "test-srv-name"
        )
        self.assertEqual(
            _kv(_wire_resource(provider).resource)["service.name"],
            "test-srv-name",
        )

        provider = rustotel.TracerProvider(
            resource=Resource.create({"service.name": "from-code"}),
            shutdown_on_exit=False,
        )
        self.assertEqual(
            _kv(_wire_resource(provider).resource)["service.name"], "from-code"
        )


class TestOTELResourceDetector(unittest.TestCase):
    @patch.dict(
        environ,
        {
            OTEL_SERVICE_NAME: "from-service-name",
            OTEL_RESOURCE_ATTRIBUTES: "service.name=from-resource-attrs",
        },
    )
    def test_service_name_env_precedence(self):
        provider = rustotel.TracerProvider(shutdown_on_exit=False)
        self.assertEqual(
            provider.resource.attributes["service.name"], "from-service-name"
        )
        self.assertEqual(
            _kv(_wire_resource(provider).resource)["service.name"],
            "from-service-name",
        )
