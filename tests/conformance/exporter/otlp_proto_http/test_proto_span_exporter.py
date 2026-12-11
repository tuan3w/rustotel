# Copyright The OpenTelemetry Authors
# SPDX-License-Identifier: Apache-2.0
# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""Scenarios of ``test_proto_span_exporter.py`` (1.45.3) through rustotel's native exporter.

The upstream tests intercept ``requests`` with ``mocket``, patch the clock and the shutdown event
and read private attributes (``_endpoint``, ``_client._headers``, ...). rustotel has no
``requests``: the native exporter talks plain ``http://`` (HTTPS is out of scope) to a local sink
(``conformance.sink.OtlpSink``) and every scenario is asserted on what the sink actually received,
on the export result and on the log records. Real time replaces the mocked clock, so the delays
are as short as the scenario allows.
"""

import os
import time
import unittest
from logging import WARNING
from unittest.mock import patch

import rustotel
from opentelemetry.exporter.otlp.common import http as _http
from opentelemetry.exporter.otlp.proto.http import Compression
from opentelemetry.sdk.environment_variables import (
    OTEL_EXPORTER_OTLP_COMPRESSION,
    OTEL_EXPORTER_OTLP_ENDPOINT,
    OTEL_EXPORTER_OTLP_HEADERS,
    OTEL_EXPORTER_OTLP_TIMEOUT,
    OTEL_EXPORTER_OTLP_TRACES_COMPRESSION,
    OTEL_EXPORTER_OTLP_TRACES_ENDPOINT,
    OTEL_EXPORTER_OTLP_TRACES_HEADERS,
    OTEL_EXPORTER_OTLP_TRACES_TIMEOUT,
)
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import sampling
from opentelemetry.sdk.trace.export import SpanExportResult
from rustotel.export import NativeBatchSpanProcessor, OTLPSpanExporter

from conformance.pipeline import Pipeline
from conformance.sink import OtlpSink, closed_port

_LOGGER_NAME = "opentelemetry.exporter.otlp.proto.http.trace_exporter"
_COMMON_LOGGER_NAME = "opentelemetry.exporter.otlp.proto.http._common"
DEFAULT_TRACES_EXPORT_PATH = "v1/traces"
OS_ENV_HEADERS = "envHeader1=val1,envHeader2=val2,missingValue"

SUCCESS = SpanExportResult.SUCCESS
FAILURE = SpanExportResult.FAILURE


class TestOTLPSpanExporter(unittest.TestCase):
    def setUp(self):
        # nothing of the host environment may leak into the exporters
        cleaned = {
            k: v
            for k, v in os.environ.items()
            if not k.startswith("OTEL_EXPORTER_OTLP")
        }
        patcher = patch.dict("os.environ", cleaned, clear=True)
        patcher.start()
        self.addCleanup(patcher.stop)

    def _export(self, sink, **exporter_kwargs):
        """One export of one span through a native exporter pointed at ``sink``."""
        pipeline = Pipeline(endpoint=sink.traces_url, **exporter_kwargs)
        try:
            return pipeline.export()
        finally:
            pipeline.shutdown()

    # max_request_size

    def test_max_request_size_default(self):
        # the default (64 MiB) is not observable on the wire: a normal batch is sent
        with OtlpSink() as sink:
            self.assertEqual(self._export(sink), SUCCESS)
            self.assertEqual(len(sink.requests), 1)

    def test_oversized_payload_dropped_before_send(self):
        with OtlpSink() as sink:
            pipeline = Pipeline(endpoint=sink.traces_url, max_request_size=1)
            with self.assertLogs(_LOGGER_NAME, level=WARNING) as logs:
                result = pipeline.export()
            pipeline.shutdown()
            self.assertEqual(result, FAILURE)
            self.assertEqual(sink.requests, [])
            self.assertTrue(
                any(
                    r.getMessage().startswith("Dropping span batch: serialized size ")
                    and r.getMessage().endswith("bytes exceeds max_request_size 1 bytes.")
                    for r in logs.records
                ),
                logs.output,
            )

    def test_max_request_size_zero_disables(self):
        with OtlpSink() as sink:
            self.assertEqual(self._export(sink, max_request_size=0), SUCCESS)

    def test_negative_max_request_size_disables_limit(self):
        with OtlpSink() as sink:
            self.assertEqual(self._export(sink, max_request_size=-1), SUCCESS)
            self.assertEqual(len(sink.requests), 1)

    def test_oversized_payload_measured_before_compression(self):
        # a highly compressible batch whose gzip size is below a limit that the uncompressed
        # size still exceeds: it is dropped only if the size is measured before compression
        with OtlpSink() as sink:
            pipeline = Pipeline(endpoint=sink.traces_url, compression="gzip")
            self.assertEqual(pipeline.export(spans=200), SUCCESS)
            pipeline.shutdown()
            (request,) = sink.requests
            compressed, uncompressed = len(request.raw_body), len(request.body)
            limit = (compressed + uncompressed) // 2
            self.assertLess(compressed, limit)
            self.assertLess(limit, uncompressed)
        with OtlpSink() as sink:
            pipeline = Pipeline(
                endpoint=sink.traces_url, compression="gzip", max_request_size=limit
            )
            self.assertEqual(pipeline.export(spans=200), FAILURE)
            pipeline.shutdown()
            self.assertEqual(sink.requests, [])

    # compression arguments

    def test_compression_dual_enum_acceptance(self):
        cases = (
            (Compression.NoCompression, None),
            (Compression.Deflate, "deflate"),
            (Compression.Gzip, "gzip"),
            (_http.Compression.NONE, None),
            (_http.Compression.DEFLATE, "deflate"),
            (_http.Compression.GZIP, "gzip"),
        )
        for compression, expected in cases:
            with self.subTest(compression=compression), OtlpSink() as sink:
                self.assertEqual(self._export(sink, compression=compression), SUCCESS)
                self.assertEqual(
                    sink.requests[0].headers.get("content-encoding"), expected
                )

    def test_compression_options(self):
        cases = (
            (Compression.NoCompression, None),
            (Compression.Gzip, "gzip"),
            (Compression.Deflate, "deflate"),
            (_http.Compression.NONE, None),
            (_http.Compression.GZIP, "gzip"),
            (_http.Compression.DEFLATE, "deflate"),
        )
        for compression, expected_encoding in cases:
            with self.subTest(compression=compression), OtlpSink() as sink:
                self.assertEqual(self._export(sink, compression=compression), SUCCESS)
                request = sink.requests[0]
                self.assertEqual(
                    request.headers.get("content-encoding"), expected_encoding
                )
                # `Received.body` decompresses with the stock decoders
                (resource_spans,) = request.decode().resource_spans
                self.assertEqual(len(resource_spans.scope_spans[0].spans), 1)

    # what is sent

    def test_export_single_span(self):
        with OtlpSink() as sink:
            self.assertEqual(self._export(sink), SUCCESS)
            (request,) = sink.requests
            self.assertEqual(request.method, "POST")
            self.assertEqual(request.path, "/v1/traces")
            (resource_spans,) = request.decode().resource_spans
            (span,) = resource_spans.scope_spans[0].spans
            self.assertEqual(span.name, "abc")

    def test_export_spans_different_resources(self):
        with OtlpSink() as sink:
            processor = NativeBatchSpanProcessor(
                OTLPSpanExporter(endpoint=sink.traces_url),
                schedule_delay_millis=3_600_000,
            )
            for name, host in (("from-a", "a"), ("from-b", "b")):
                provider = rustotel.TracerProvider(
                    resource=Resource({"host": host}),
                    sampler=sampling.ALWAYS_ON,
                    shutdown_on_exit=False,
                )
                provider.add_span_processor(processor)
                provider.get_tracer(__name__).start_span(name).end()
            processor.force_flush(30000)
            processor.shutdown()
            (request,) = sink.requests
            body = request.decode()
            self.assertEqual(len(body.resource_spans), 2)
            self.assertEqual(
                sorted(
                    rs.scope_spans[0].spans[0].name for rs in body.resource_spans
                ),
                ["from-a", "from-b"],
            )

    def test_default_endpoint_and_headers(self):
        # the default endpoint is http://localhost:4318/v1/traces
        try:
            sink = OtlpSink(port=4318)
        except OSError:
            self.skipTest("port 4318 is busy: cannot observe the default endpoint")
        with sink:
            pipeline = Pipeline()
            self.assertEqual(pipeline.export(), SUCCESS)
            pipeline.shutdown()
            (request,) = sink.requests
            self.assertEqual(request.path, "/" + DEFAULT_TRACES_EXPORT_PATH)
            self.assertEqual(
                request.headers.get("content-type"), "application/x-protobuf"
            )
            self.assertIn("user-agent", request.headers)
            self.assertNotIn("content-encoding", request.headers)

    def test_custom_endpoint(self):
        cases = (
            ("constructor", lambda sink: ({}, {"endpoint": sink.traces_url})),
            (
                "generic_env",
                lambda sink: ({OTEL_EXPORTER_OTLP_ENDPOINT: sink.url}, {}),
            ),
            (
                "per_signal_env",
                lambda sink: ({OTEL_EXPORTER_OTLP_TRACES_ENDPOINT: sink.traces_url}, {}),
            ),
        )
        for label, setup in cases:
            with self.subTest(label), OtlpSink() as sink:
                env, kwargs = setup(sink)
                with patch.dict("os.environ", env):
                    pipeline = Pipeline(**kwargs)
                    self.assertEqual(pipeline.export(), SUCCESS)
                    pipeline.shutdown()
                (request,) = sink.requests
                self.assertEqual(request.path, "/v1/traces")

    def test_custom_headers(self):
        cases = (
            ("constructor", {}, {"headers": {"x-api-key": "secret"}}),
            ("generic_env", {OTEL_EXPORTER_OTLP_HEADERS: "x-api-key=secret"}, {}),
            (
                "per_signal_env",
                {OTEL_EXPORTER_OTLP_TRACES_HEADERS: "x-api-key=secret"},
                {},
            ),
        )
        for label, env, kwargs in cases:
            with self.subTest(label), OtlpSink() as sink, patch.dict("os.environ", env):
                self.assertEqual(self._export(sink, **kwargs), SUCCESS)
                self.assertEqual(sink.requests[0].headers["x-api-key"], "secret")

    def test_configuration_precedence(self):
        # the effective endpoint, headers and compression, seen on the wire (the timeout is
        # not observable)
        common = {
            OTEL_EXPORTER_OTLP_HEADERS: "common-key=common-value",
            OTEL_EXPORTER_OTLP_COMPRESSION: "gzip",
            OTEL_EXPORTER_OTLP_TIMEOUT: "5",
        }
        signal = {
            OTEL_EXPORTER_OTLP_TRACES_HEADERS: "signal-key=signal-value",
            OTEL_EXPORTER_OTLP_TRACES_COMPRESSION: "deflate",
            OTEL_EXPORTER_OTLP_TRACES_TIMEOUT: "7",
        }
        with OtlpSink() as sink:
            with patch.dict("os.environ", {**common, OTEL_EXPORTER_OTLP_ENDPOINT: sink.url}):
                pipeline = Pipeline()
                self.assertEqual(pipeline.export(), SUCCESS)
                pipeline.shutdown()
            headers = sink.requests[-1].headers
            self.assertEqual(sink.requests[-1].path, "/v1/traces")
            self.assertEqual(headers.get("content-encoding"), "gzip")
            self.assertEqual(headers.get("common-key"), "common-value")

            env = {
                **common,
                **signal,
                OTEL_EXPORTER_OTLP_ENDPOINT: "http://127.0.0.1:9",
                OTEL_EXPORTER_OTLP_TRACES_ENDPOINT: sink.traces_url,
            }
            with patch.dict("os.environ", env):
                pipeline = Pipeline()
                self.assertEqual(pipeline.export(), SUCCESS)
                pipeline.shutdown()
                self.assertEqual(len(sink.requests), 2)
                headers = sink.requests[-1].headers
                self.assertEqual(headers.get("content-encoding"), "deflate")
                self.assertEqual(headers.get("signal-key"), "signal-value")
                self.assertNotIn("common-key", headers)

                pipeline = Pipeline(
                    endpoint=sink.url + "/explicit/v1/traces",
                    headers={"explicit-key": "explicit-value"},
                    compression=_http.Compression.NONE,
                    timeout=9,
                )
                self.assertEqual(pipeline.export(), SUCCESS)
                pipeline.shutdown()
            request = sink.requests[-1]
            self.assertEqual(request.path, "/explicit/v1/traces")
            self.assertNotIn("content-encoding", request.headers)
            self.assertEqual(request.headers.get("explicit-key"), "explicit-value")
            # the constructor headers are merged over the environment's, not instead of them
            self.assertEqual(request.headers.get("signal-key"), "signal-value")
            self.assertNotIn("common-key", request.headers)

    def test_headers_parse_from_env(self):
        # extra (removed upstream in 1.45): a malformed entry is skipped with a warning
        with patch.dict("os.environ", {OTEL_EXPORTER_OTLP_HEADERS: OS_ENV_HEADERS}):
            with self.assertLogs(level="WARNING") as cm:
                _ = OTLPSpanExporter()
                self.assertEqual(
                    cm.records[0].message,
                    (
                        "Header format invalid! Header values in environment "
                        "variables must be URL encoded per the OpenTelemetry "
                        "Protocol Exporter specification or a comma separated "
                        "list of name=value occurrences: missingValue"
                    ),
                )

    # retries

    def test_export_retryable_status_codes(self):
        for status_code in (429, 502, 503, 504):
            with self.subTest(status_code=status_code), OtlpSink(
                statuses=(status_code, 200)
            ) as sink:
                self.assertEqual(self._export(sink, timeout=30.0), SUCCESS)
                self.assertEqual(len(sink.requests), 2)

    def test_export_non_retryable_status_codes(self):
        for status_code in (400, 401, 403, 404, 408, 500, 501):
            with self.subTest(status_code=status_code), OtlpSink(
                statuses=(status_code,)
            ) as sink:
                self.assertEqual(self._export(sink), FAILURE)
                self.assertEqual(len(sink.requests), 1)

    def test_export_retry_after_header(self):
        # 1 s instead of 5 s: the header replaces the 0.8-1.2 s backoff exactly
        with OtlpSink(statuses=((429, {"Retry-After": "1"}), 200)) as sink:
            self.assertEqual(self._export(sink, timeout=60.0), SUCCESS)
            first, second = sink.requests
            self.assertEqual(len(sink.requests), 2)
            self.assertTrue(0.95 < second.at - first.at < 1.4, second.at - first.at)

    def test_export_retry_after_header_http_date(self):
        # a date in the past is a zero delay
        past = "Thu, 01 Jan 1970 00:00:00 GMT"
        with OtlpSink(statuses=((503, {"Retry-After": past}), 200)) as sink:
            self.assertEqual(self._export(sink, timeout=60.0), SUCCESS)
            first, second = sink.requests
            self.assertLess(second.at - first.at, 0.5)

    def test_export_connection_error(self):
        # the connection is dropped after the request: it is posted again at once
        with OtlpSink(statuses=(0, 200)) as sink:
            started = time.monotonic()
            self.assertEqual(self._export(sink, timeout=5.0), SUCCESS)
            self.assertEqual(len(sink.requests), 2)
            self.assertLess(time.monotonic() - started, 1.0)

    def test_retry_timeout_records_metrics(self):
        # adapted: the metrics are not ported. Two 503 in a 1.5 s budget: the second backoff
        # (2 s) does not fit, so the export gives up after the second request.
        with OtlpSink(statuses=(503,), reason="UNAVAILABLE") as sink:
            pipeline = Pipeline(endpoint=sink.traces_url, timeout=1.5)
            with self.assertLogs(level=WARNING) as warning:
                before = time.time()
                self.assertEqual(pipeline.export(), FAILURE)
                after = time.time()
            pipeline.shutdown()
            self.assertEqual(len(sink.requests), 2)
            # there is a +/-20% jitter on each backoff
            self.assertTrue(0.75 < after - before < 1.25)
            self.assertIn(
                "Transient error UNAVAILABLE encountered while exporting spans batch, retrying in",
                warning.records[0].message,
            )

    def test_export_no_collector_available_retryable(self):
        # extra: a port nobody listens on (connection refused) is retryable
        pipeline = Pipeline(endpoint=f"http://127.0.0.1:{closed_port()}", timeout=1.5)
        with self.assertLogs(level=WARNING) as warning:
            self.assertEqual(pipeline.export(), FAILURE)
        pipeline.shutdown()
        self.assertTrue(
            warning.records[0].message.startswith("Transient error "),
            warning.records[0].message,
        )

    def test_timeout_set_correctly(self):
        # extra: a server slower than the timeout makes the export give up after ~0.4 s
        with OtlpSink(delay=3.0) as sink:
            pipeline = Pipeline(endpoint=sink.traces_url, timeout=0.4)
            before = time.time()
            with self.assertLogs(level=WARNING):
                result = pipeline.export()
            elapsed = time.time() - before
            self.assertEqual(result, FAILURE)
            self.assertAlmostEqual(0.4, elapsed, delta=0.35)
            pipeline.shutdown()
