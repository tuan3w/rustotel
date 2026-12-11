# Copyright The OpenTelemetry Authors
# SPDX-License-Identifier: Apache-2.0
# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""A rustotel provider whose resource carries a ``bytes`` attribute.

``Resource`` is the stock class, so ``hash``/``to_json`` are the stock
implementations; what rustotel owns is that the resource it keeps and hands to
its spans is that same object, stays usable as a dict key and serialisable
(``Span.to_json`` embeds ``resource.to_json()``), and that the provider
accepts it.
"""

import json
import unittest

import rustotel
from conformance.sdk.resources.test_resources import _wire_resource
from opentelemetry.sdk.resources import Resource

_BYTES_RESOURCE = {"service.name": "svc", "build.id": b"\x01\x02\x03"}


class TestResourceWithBytesAttribute(unittest.TestCase):
    def setUp(self):
        self.provider = rustotel.TracerProvider(
            resource=Resource.create(_BYTES_RESOURCE), shutdown_on_exit=False
        )
        self.resource = self.provider.get_tracer("t").start_span("s").resource

    def test_resource_is_hashable(self):
        hash(self.resource)

    def test_resource_usable_as_dict_key(self):
        """OTLP encoders group telemetry by Resource identity."""
        self.assertEqual({self.resource: "value"}[self.resource], "value")

    def test_resource_to_json_is_valid_json(self):
        payload = json.loads(self.resource.to_json())
        self.assertEqual(payload["attributes"]["build.id"], "010203")
        span = self.provider.get_tracer("t").start_span("s")
        span.end()
        self.assertEqual(
            json.loads(span.to_json())["resource"]["attributes"]["build.id"],
            "010203",
        )

    def test_equal_resources_hash_equally(self):
        self.assertEqual(
            hash(self.resource), hash(Resource.create(dict(_BYTES_RESOURCE)))
        )

    def test_differing_bytes_hash_differently(self):
        other = Resource.create({"service.name": "svc", "build.id": b"\xff"})
        self.assertNotEqual(hash(self.resource), hash(other))

    def test_bytes_and_equivalent_string_are_distinct(self):
        """The hash fallback must not make b"\\x01\\x02\\x03" collide with "010203"."""
        as_text = Resource.create(
            {"service.name": "svc", "build.id": "010203"}
        )
        self.assertNotEqual(self.resource, as_text)

    def test_bytes_attribute_is_sent_as_bytes_value(self):
        wire = {
            kv.key: kv.value
            for kv in _wire_resource(self.provider).resource.attributes
        }
        self.assertEqual(wire["build.id"].WhichOneof("value"), "bytes_value")
        self.assertEqual(wire["build.id"].bytes_value, b"\x01\x02\x03")
