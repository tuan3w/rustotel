# Copyright The OpenTelemetry Authors
# SPDX-License-Identifier: Apache-2.0
# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""``TestResolveCommon`` of ``test_common.py`` (1.45.3) through rustotel's native exporter.

The upstream tests call the private ``_resolve_*`` helpers of the stock package. The native
exporter resolves the same environment rules internally, so every case is observed where it
matters: the request a local sink receives (``conformance.sink.OtlpSink``) and the warnings the
exporter logs. The effective timeout is not observable (only the warning on an invalid value is).
"""

import os
import unittest
from unittest.mock import patch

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
from opentelemetry.sdk.trace.export import SpanExportResult

from conformance.pipeline import Pipeline
from conformance.sink import OtlpSink

_COMMON_LOGGER_NAME = "opentelemetry.exporter.otlp.proto.http._common"
_USER_AGENT_PREFIX = "rustotel/"


class TestResolveCommon(unittest.TestCase):
    def setUp(self):
        patcher = patch.dict("os.environ", {}, clear=False)
        patcher.start()
        self.addCleanup(patcher.stop)
        for name in [k for k in os.environ if k.startswith("OTEL_EXPORTER_OTLP")]:
            del os.environ[name]

    def _deliver(self, env, **exporter_kwargs):
        """Export one span with ``env`` set; the request the sink saw (None: nothing arrived)."""
        sink = exporter_kwargs.pop("sink")
        with patch.dict("os.environ", env):
            pipeline = Pipeline(**exporter_kwargs)
            result = pipeline.export()
            pipeline.shutdown()
        self.assertEqual(result, SpanExportResult.SUCCESS)
        return sink.requests[-1]

    def test_resolve_endpoint(self):
        with OtlpSink() as sink:
            cases = [
                # per-signal wins over base and is used verbatim (no path added)
                (
                    "per_signal_verbatim",
                    {
                        OTEL_EXPORTER_OTLP_TRACES_ENDPOINT: sink.url + "/custom/per-signal",
                        OTEL_EXPORTER_OTLP_ENDPOINT: "http://127.0.0.1:9",
                    },
                    "/custom/per-signal",
                ),
                (
                    "base_no_trailing_slash",
                    {OTEL_EXPORTER_OTLP_ENDPOINT: sink.url},
                    "/v1/traces",
                ),
                (
                    "base_trailing_slash_normalized",
                    {OTEL_EXPORTER_OTLP_ENDPOINT: sink.url + "/"},
                    "/v1/traces",
                ),
                (
                    "empty_per_signal_falls_back",
                    {
                        OTEL_EXPORTER_OTLP_ENDPOINT: sink.url,
                        OTEL_EXPORTER_OTLP_TRACES_ENDPOINT: "",
                    },
                    "/v1/traces",
                ),
            ]
            for label, env, path in cases:
                with self.subTest(label):
                    request = self._deliver(env, sink=sink)
                    self.assertEqual(request.path, path)
        # the default endpoint is http://localhost:4318: a set but empty base falls back to it
        for label, env in (
            ("empty_base_falls_back_to_default", {OTEL_EXPORTER_OTLP_ENDPOINT: ""}),
            ("default_traces", {}),
        ):
            with self.subTest(label):
                try:
                    default_sink = OtlpSink(port=4318)
                except OSError:
                    self.skipTest("port 4318 is busy: cannot observe the default endpoint")
                with default_sink:
                    request = self._deliver(env, sink=default_sink)
                    self.assertEqual(request.path, "/v1/traces")

    def test_resolve_headers(self):
        cases = [
            ("defaults_only", {}, None, {}),
            (
                "general_env_merged",
                {OTEL_EXPORTER_OTLP_HEADERS: "k1=v1,k2=v2"},
                None,
                {"k1": "v1", "k2": "v2"},
            ),
            # per-signal var is used instead of (not merged with) the general one
            (
                "per_signal_overrides_general",
                {
                    OTEL_EXPORTER_OTLP_HEADERS: "api-key=general,shared=g",
                    OTEL_EXPORTER_OTLP_TRACES_HEADERS: "api-key=per-signal",
                },
                None,
                {"api-key": "per-signal"},
            ),
            # empty per-signal var falls back to (inherits) the general one
            (
                "empty_per_signal_falls_back_to_general",
                {
                    OTEL_EXPORTER_OTLP_HEADERS: "api-key=general",
                    OTEL_EXPORTER_OTLP_TRACES_HEADERS: "",
                },
                None,
                {"api-key": "general"},
            ),
            # explicit arg wins over env and base
            (
                "explicit_arg_overrides",
                {OTEL_EXPORTER_OTLP_HEADERS: "api-key=from-env"},
                {"api-key": "explicit", "Content-Type": "text/plain"},
                {"api-key": "explicit", "content-type": "text/plain"},
            ),
            # env override of a default header must replace it
            (
                "env_overrides_default_header_case_insensitively",
                {OTEL_EXPORTER_OTLP_HEADERS: "user-agent=custom-agent"},
                None,
                {"user-agent": "custom-agent", "content-type": "application/x-protobuf"},
            ),
            (
                "explicit_arg_overrides_default_header_case_insensitively",
                {},
                {"User-Agent": "explicit-agent"},
                {"user-agent": "explicit-agent", "content-type": "application/x-protobuf"},
            ),
        ]
        for label, env, headers_arg, expected in cases:
            with self.subTest(label), OtlpSink() as sink:
                kwargs = {"endpoint": sink.traces_url, "sink": sink}
                if headers_arg is not None:
                    kwargs["headers"] = headers_arg
                request = self._deliver(env, **kwargs)
                for name, value in expected.items():
                    self.assertEqual(request.headers.get(name), value, name)
                if label == "defaults_only":
                    self.assertEqual(
                        request.headers["content-type"], "application/x-protobuf"
                    )
                    self.assertTrue(request.headers["user-agent"].startswith(_USER_AGENT_PREFIX))
                if label == "per_signal_overrides_general":
                    self.assertNotIn("shared", request.headers)

    def test_resolve_timeout(self):
        cases = [
            (
                "per_signal_wins",
                {OTEL_EXPORTER_OTLP_TRACES_TIMEOUT: "5", OTEL_EXPORTER_OTLP_TIMEOUT: "7"},
                False,
            ),
            ("falls_back_to_general", {OTEL_EXPORTER_OTLP_TIMEOUT: "7"}, False),
            ("fractional", {OTEL_EXPORTER_OTLP_TRACES_TIMEOUT: "2.5"}, False),
            ("default", {}, False),
            (
                "empty_per_signal_falls_back_to_general",
                {OTEL_EXPORTER_OTLP_TRACES_TIMEOUT: "", OTEL_EXPORTER_OTLP_TIMEOUT: "7"},
                False,
            ),
            ("empty_falls_back_to_default", {OTEL_EXPORTER_OTLP_TRACES_TIMEOUT: ""}, False),
            (
                "invalid_value_logs_and_defaults",
                {OTEL_EXPORTER_OTLP_TRACES_TIMEOUT: "not-a-number"},
                True,
            ),
        ]
        for label, env, warns in cases:
            with self.subTest(label), OtlpSink() as sink:
                if warns:
                    with self.assertLogs(_COMMON_LOGGER_NAME, level="WARNING") as logs:
                        self._deliver(env, endpoint=sink.traces_url, sink=sink)
                    self.assertEqual(
                        logs.records[0].getMessage(),
                        "Invalid timeout value 'not-a-number', using default of 10 seconds",
                    )
                else:
                    with self.assertNoLogs(_COMMON_LOGGER_NAME, level="WARNING"):
                        self._deliver(env, endpoint=sink.traces_url, sink=sink)

    def test_resolve_compression(self):
        cases = [
            ("gzip", {OTEL_EXPORTER_OTLP_TRACES_COMPRESSION: "gzip"}, "gzip", False),
            ("deflate", {OTEL_EXPORTER_OTLP_TRACES_COMPRESSION: "deflate"}, "deflate", False),
            ("none", {OTEL_EXPORTER_OTLP_TRACES_COMPRESSION: "none"}, None, False),
            (
                "case_and_whitespace",
                {OTEL_EXPORTER_OTLP_TRACES_COMPRESSION: "  GzIp  "},
                "gzip",
                False,
            ),
            (
                "falls_back_to_general",
                {OTEL_EXPORTER_OTLP_COMPRESSION: "deflate"},
                "deflate",
                False,
            ),
            (
                "per_signal_wins",
                {
                    OTEL_EXPORTER_OTLP_TRACES_COMPRESSION: "gzip",
                    OTEL_EXPORTER_OTLP_COMPRESSION: "deflate",
                },
                "gzip",
                False,
            ),
            (
                "empty_per_signal_falls_back_to_general",
                {
                    OTEL_EXPORTER_OTLP_TRACES_COMPRESSION: "",
                    OTEL_EXPORTER_OTLP_COMPRESSION: "gzip",
                },
                "gzip",
                False,
            ),
            ("default", {}, None, False),
            ("invalid_warns", {OTEL_EXPORTER_OTLP_TRACES_COMPRESSION: "bogus"}, None, True),
        ]
        for label, env, expected, warns in cases:
            with self.subTest(label), OtlpSink() as sink:
                if warns:
                    with self.assertLogs(_COMMON_LOGGER_NAME, level="WARNING") as logs:
                        request = self._deliver(env, endpoint=sink.traces_url, sink=sink)
                    self.assertEqual(
                        logs.records[0].getMessage(), "Unsupported compression type: bogus"
                    )
                else:
                    request = self._deliver(env, endpoint=sink.traces_url, sink=sink)
                self.assertEqual(request.headers.get("content-encoding"), expected)
