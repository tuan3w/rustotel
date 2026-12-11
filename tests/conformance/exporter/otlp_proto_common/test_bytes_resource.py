# Copyright The OpenTelemetry Authors
# SPDX-License-Identifier: Apache-2.0
# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.

"""Every OTLP encoder groups telemetry by using the Resource as a dict key, so
a Resource carrying a bytes attribute must survive the whole export path.

Adapted: only spans exist in rustotel; the span goes through the native
encoder and exporter and the decoded request is checked, including the
``bytes_value`` the stock encoder produces.
"""

import unittest

import rustotel
from opentelemetry.sdk.resources import Resource

from conformance.sdk.resources.test_resources import _wire_resource

_BYTES_RESOURCE = {"service.name": "svc", "build.id": b"\x01\x02\x03"}


class TestBytesResourceExports(unittest.TestCase):
    def setUp(self):
        self.resource = Resource.create(_BYTES_RESOURCE)

    def test_encode_spans(self):
        provider = rustotel.TracerProvider(
            resource=self.resource, shutdown_on_exit=False
        )
        resource_spans = _wire_resource(provider)
        attributes = {
            kv.key: kv.value for kv in resource_spans.resource.attributes
        }
        self.assertEqual(attributes["service.name"].string_value, "svc")
        self.assertEqual(attributes["build.id"].bytes_value, b"\x01\x02\x03")
        provider.shutdown()
