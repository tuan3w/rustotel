# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""Disposition of every upstream test that is NOT ported to pytest in this directory.

``MAPPING`` maps an upstream test file (as listed in ``inventory.json``) to the
pytest file here that ports its tests (``None``: nothing ported to Python).
``CLASSIFICATION`` lists, per upstream file, ``(fnmatch pattern over
"Class::test", status, reason)`` for the tests that are not ported to pytest.
``gen_conformance.py`` fails when an upstream test is neither ported (same
``Class::test`` id present in the mapped pytest file), nor classified here, nor
ported to Rust (``// ported from ...`` comment in ``crates/``).

status:
* ``skipped``: in scope of the port but not covered by pytest here (reason says why)
* ``n.a.``: not applicable to rustotel by design (reason says why)
"""

from __future__ import annotations

import fnmatch

MAPPING = {
    "opentelemetry-sdk/tests/trace/test_trace.py": "sdk/trace/test_trace.py",
    "opentelemetry-sdk/tests/trace/test_sampling.py": "sdk/trace/test_sampling.py",
    "opentelemetry-sdk/tests/trace/test_span_processor.py": "sdk/trace/test_span_processor.py",
    "opentelemetry-sdk/tests/trace/test_implementation.py": "sdk/trace/test_implementation.py",
    "opentelemetry-sdk/tests/trace/test_globals.py": "sdk/trace/test_globals.py",
    "opentelemetry-sdk/tests/trace/test_sdk_metrics.py": None,
    "opentelemetry-sdk/tests/trace/export/test_export.py": "sdk/trace/export/test_export.py",
    "opentelemetry-sdk/tests/trace/export/test_in_memory_span_exporter.py": "sdk/trace/export/test_in_memory_span_exporter.py",
    "opentelemetry-sdk/tests/resources/test_resources.py": "sdk/resources/test_resources.py",
    "opentelemetry-sdk/tests/resources/test_resource_bytes_attributes.py": "sdk/resources/test_resource_bytes_attributes.py",
    "opentelemetry-sdk/tests/test_util.py": None,
    "opentelemetry-sdk/tests/shared_internal/test_batch_processor.py": None,
    "opentelemetry-api/tests/util/test_re.py": None,
    "exporter/opentelemetry-exporter-otlp-proto-common/tests/test_trace_encoder.py": "exporter/otlp_proto_common/test_trace_encoder.py",
    "exporter/opentelemetry-exporter-otlp-proto-common/tests/test_attribute_encoder.py": None,
    "exporter/opentelemetry-exporter-otlp-proto-common/tests/test_bytes_resource.py": "exporter/otlp_proto_common/test_bytes_resource.py",
    "exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py": "exporter/otlp_proto_http/test_proto_span_exporter.py",
    "exporter/opentelemetry-exporter-otlp-proto-http/tests/test_common.py": "exporter/otlp_proto_http/test_common.py",
    "exporter/opentelemetry-exporter-otlp-common/tests/test_http_client.py": None,
    "exporter/opentelemetry-exporter-http-transport/tests/test_requests_transport.py": None,
    "exporter/opentelemetry-exporter-http-transport/tests/test_urllib3_transport.py": None,
    "exporter/opentelemetry-exporter-http-transport/tests/test_load_transport.py": None,
    "opentelemetry-api/tests/trace/test_defaultspan.py": None,
    "opentelemetry-api/tests/trace/test_globals.py": "api/trace/test_globals.py",
    "opentelemetry-api/tests/trace/test_immutablespancontext.py": None,
    "opentelemetry-api/tests/trace/test_proxy.py": "api/trace/test_proxy.py",
    "opentelemetry-api/tests/trace/test_span_context.py": None,
    "opentelemetry-api/tests/trace/test_status.py": None,
    "opentelemetry-api/tests/trace/test_tracer.py": "api/trace/test_tracer.py",
    "opentelemetry-api/tests/trace/test_tracestate.py": None,
    "opentelemetry-api/tests/trace/propagation/test_textmap.py": None,
    "opentelemetry-api/tests/trace/propagation/test_tracecontexthttptextformat.py": "api/trace/propagation/test_tracecontexthttptextformat.py",
    "opentelemetry-api/tests/attributes/test_attributes.py": None,
}

STOCK_API = (
    "subject is a stock opentelemetry-api class/function that rustotel does not replace "
    "(rustotel only sees opentelemetry-api); its behaviour is independent of rustotel, "
    "the rustotel-side port of the same logic (if any) is counted in the Rust column"
)
DIRECT_SPAN = (
    "constructs a span directly (`_Span(name, context, ...)`, `start()`): rustotel spans are "
    "created already started by a rustotel tracer only (no Python constructor, no start state machine)"
)
STOCK_RES = (
    "subject is the stock `opentelemetry.sdk.resources` class/function (Resource, detectors, "
    "aggregation): rustotel takes a stock Resource unchanged; only the provider-level resolution "
    "(default resource, env, what the encoder writes) is ported (see the pytest file)"
)
METRICS = (
    "SDK-internal metrics (`OTEL_PYTHON_SDK_INTERNAL_METRICS_ENABLED`, `otel.sdk.*` instruments) "
    "are not ported: `TracerProvider(meter_provider=)` is accepted and ignored (porting/py.md)"
)
REQUESTS_TRANSPORT = (
    "tests the `requests` session, credential-provider or transport machinery of the stock HTTP exporter, which the "
    "native exporter does not have (plain `http://`, no TLS, no sessions: porting/otlp.md)"
)
MULTI_STOCK = (
    "tests the stock pure-Python Synchronous/ConcurrentMultiSpanProcessor classes, which rustotel "
    "does not use (its multi-processor is native Rust; see the Rust column)"
)

CLASSIFICATION = {
    "opentelemetry-sdk/tests/trace/test_trace.py": [
        ("TestTracer::test_tracer_provider_accepts_concurrent_multi_span_processor", "skipped",
         "asserts the private `TracerProvider._active_span_processor`: rustotel keeps its processors "
         "in the native provider (a ConcurrentMultiSpanProcessor passed as `active_span_processor=` is "
         "accepted and called as a Python processor)"),
        ("TestSpanCreation::test_span_processor_for_source", "skipped",
         "asserts the private `Span._span_processor` identity: native spans reach the processors "
         "through the native provider, there is no per-span processor attribute"),
        ("TestReadableSpan::*", "n.a.",
         "tests the stock `ReadableSpan`/`Event`/`Link` constructors and `copy.deepcopy` of a "
         "ReadableSpan built by hand; rustotel spans are a different (native) class"),
        ("TestSpan::test_basic_span", "n.a.", DIRECT_SPAN),
        ("TestSpan::test_start_span", "n.a.", DIRECT_SPAN),
        ("TestSpan::test_start_accepts_context", "n.a.",
         DIRECT_SPAN + "; the `on_start(span, parent_context=...)` contract it checks is covered by "
         "TestSimpleSpanProcessor::test_on_start_accepts_context and "
         "TestBatchSpanProcessor::test_on_start_accepts_parent_context"),
        ("TestSpanProcessor::test_to_json", "n.a.",
         DIRECT_SPAN + " with fixed ids and no start time, then compares exact JSON strings "
         "(the same comparison through a rustotel tracer: `rustotel_specific/test_to_json.py`)"),
        ("TestSpanProcessor::test_attributes_to_json", "n.a.",
         DIRECT_SPAN + " with fixed ids and no start time, then compares exact JSON strings "
         "(the same comparison through a rustotel tracer: `rustotel_specific/test_to_json.py`)"),
        ("TestTraceFlags::*", "n.a.", "`TraceFlags` is the stock opentelemetry-api class"),
        ("TestTracerConfig::*", "n.a.", "`_TracerConfig` is a stock SDK dataclass, used unchanged by rustotel"),
    ],
    "opentelemetry-sdk/tests/trace/test_implementation.py": [
        ("TestTracerImplementation::test_span", "n.a.", DIRECT_SPAN),
    ],
    "opentelemetry-sdk/tests/trace/test_sdk_metrics.py": [
        ("*", "skipped", METRICS),
    ],
    "opentelemetry-sdk/tests/trace/test_span_processor.py": [
        ("MultiSpanProcessorTestBase::*", "n.a.", MULTI_STOCK),
        ("TestSynchronousMultiSpanProcessor::*", "n.a.", MULTI_STOCK),
        ("TestConcurrentMultiSpanProcessor::*", "n.a.", MULTI_STOCK),
    ],
    "opentelemetry-sdk/tests/resources/test_resources.py": [
        ("TestServiceInstanceIdResourceDetector::test_detect_fork_generates_new_id", "skipped",
         "needs a real `fork()`; the pid-change logic it relies on is the Rust test "
         "`test_detect_pid_change_generates_new_id`, and no pytest covers the fork itself"),
        ("*", "n.a.", STOCK_RES),
    ],
    "exporter/opentelemetry-exporter-otlp-proto-common/tests/test_attribute_encoder.py": [
        ("*", "n.a.", "tests the stock `_encode_attributes` helper of opentelemetry-exporter-otlp-proto-common (not used by rustotel, which encodes natively; "
         "the native encoder is tested in Rust and by the OTLP wire tests of test_trace_encoder)"),
    ],
    "exporter/opentelemetry-exporter-otlp-proto-common/tests/test_bytes_resource.py": [
        ("TestBytesResourceExports::test_encode_metrics", "n.a.", "the metrics encoder and SDK keep the stock implementation; rustotel replaces the trace pipeline only"),
        ("TestBytesResourceExports::test_encode_logs", "n.a.", "the logs encoder and SDK keep the stock implementation; rustotel replaces the trace pipeline only"),
    ],
    "opentelemetry-sdk/tests/shared_internal/test_batch_processor.py": [
        ("*", "n.a.", "tests the stock pure-Python `BatchProcessor` (threading implementation shared by the span and log "
         "processors), which rustotel replaces by the native BatchSpanProcessor: the semantics that matter are ported to Rust "
         "(Rust column) and checked end-to-end in `rustotel_specific/test_native_batch_span_processor.py`"),
    ],
    "opentelemetry-api/tests/util/test_re.py": [
        ("*", "n.a.", "stock `opentelemetry.util.re` (header parsing helpers of opentelemetry-api); the native header parsing is tested in Rust"),
    ],
    "opentelemetry-sdk/tests/test_util.py": [
        ("*", "n.a.", "stock `opentelemetry.sdk.util` (BoundedList/BoundedDict/ns_to_iso_str) not replaced by rustotel; "
         "the native bounded collections are tested in Rust (see the Rust column)"),
    ],
    "exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py": [
        ("TestOTLPSpanExporter::test_exporter_metrics_disabled_by_default", "skipped", METRICS),
        ("TestOTLPSpanExporter::test_oversized_payload_records_failure_metric", "skipped", METRICS),
        ("TestOTLPSpanExporter::test_shutdown_interrupts_retry_backoff", "skipped",
         "the native exporter is owned by its processor: `rustotel.export.OTLPSpanExporter` has no Python "
         "`shutdown()`/`export()`, so an exporter shutdown cannot be issued from a second thread while an export "
         "retries; a processor shutdown waits for the in-flight export (porting/core-b.md). The Rust exporter's "
         "`ShutdownHandle` behaviour is a Rust test (Rust column, if ported there)"),
        ("TestOTLPSpanExporter::test_default_transport_is_requests", "n.a.", REQUESTS_TRANSPORT),
        ("TestOTLPSpanExporter::test_session_uses_requests_transport", "n.a.", REQUESTS_TRANSPORT),
        ("TestOTLPSpanExporter::test_credential_provider_uses_requests", "n.a.", REQUESTS_TRANSPORT),
        ("TestOTLPSpanExporter::test_entrypoint_wrong_type_raises", "n.a.", REQUESTS_TRANSPORT),
        ("TestOTLPSpanExporter::test_entrypoint_missing_raises", "n.a.", REQUESTS_TRANSPORT),
        ("TestOTLPSpanExporter::test_custom_transport", "n.a.", REQUESTS_TRANSPORT),
        ("TestOTLPSpanExporter::test_certificate_args", "n.a.", REQUESTS_TRANSPORT),
        ("TestOTLPSpanExporter::test_shutdown_closes_transport", "n.a.",
         "asserts `close()` of the `requests` transport on shutdown; the native exporter has no transport object "
         "(shutdown drops the keep-alive connection: Rust `Sender::disconnect`, `test_shutdown_closes_transport` of "
         "test_http_client.py)"),
        ("TestOTLPSpanExporter::test_force_flush", "n.a.",
         "the native exporter object has no `force_flush()` (Python returns True: nothing is buffered); the processor "
         "that owns it has one"),
        ("TestOTLPSpanExporter::test_export_encoding_failure", "n.a.",
         "patches the stock `encode_spans` to raise; the native encoder cannot fail for a batch (a value it cannot "
         "encode skips its key, see the golden tests)"),
    ],
    "exporter/opentelemetry-exporter-otlp-proto-http/tests/test_common.py": [
        ("TestResolveCommon::test_normalize_compression", "n.a.",
         "normalises the stock `Compression` enum of the stock exporter package into the `_http.Compression` enum; "
         "the native exporter reads either from `value` (see `test_compression_dual_enum_acceptance`)"),
        ("TestBuildTransport::*", "n.a.", REQUESTS_TRANSPORT),
        ("TestLoadSessionFromEnvvar::*", "n.a.", REQUESTS_TRANSPORT),
    ],
    "exporter/opentelemetry-exporter-http-transport/tests/test_requests_transport.py": [
        ("*", "n.a.", "tests the stock `RequestsHTTPTransport` of opentelemetry-exporter-http-transport; the native "
         "exporter has its own minimal HTTP/1.1 client (Rust tests in `src/exporter/http/`, the retry policy on top "
         "of any transport in `src/exporter/retry/tests.rs`)"),
    ],
    "exporter/opentelemetry-exporter-http-transport/tests/test_urllib3_transport.py": [
        ("*", "n.a.", "tests the stock `Urllib3HTTPTransport`, which the native exporter has no counterpart of"),
    ],
    "exporter/opentelemetry-exporter-http-transport/tests/test_load_transport.py": [
        ("*", "n.a.", "tests the entry-point loader of pluggable stock transports; the native exporter has one fixed "
         "transport"),
    ],
    "opentelemetry-api/tests/trace/test_defaultspan.py": [("*", "n.a.", STOCK_API)],
    "opentelemetry-api/tests/trace/test_immutablespancontext.py": [("*", "n.a.", STOCK_API)],
    "opentelemetry-api/tests/trace/test_span_context.py": [("*", "n.a.", STOCK_API)],
    "opentelemetry-api/tests/trace/test_status.py": [("*", "n.a.", STOCK_API)],
    "opentelemetry-api/tests/trace/test_tracestate.py": [("*", "n.a.", STOCK_API)],
    "opentelemetry-api/tests/trace/propagation/test_textmap.py": [("*", "n.a.", STOCK_API)],
    "opentelemetry-api/tests/trace/propagation/test_tracecontexthttptextformat.py": [
        ("*", "n.a.", STOCK_API + " (the two scenarios involving a rustotel span are ported)"),
    ],
    "opentelemetry-api/tests/attributes/test_attributes.py": [("*", "n.a.", STOCK_API)],
    "opentelemetry-api/tests/trace/test_globals.py": [
        ("TestGlobals::test_get_tracer", "n.a.", "mock-based test of the API's global `get_tracer` proxying; no SDK involved"),
        ("TestGlobalsConcurrency::test_set_tracer_provider_many_threads", "n.a.",
         "mock-based concurrency test of the API's `set_tracer_provider` once-guard; no SDK involved"),
    ],
}


# Failing pytest tests that are findings (rustotel deviates from the stock SDK, reported to the
# owner): "Class::test" (as junit reports it) -> what differs. A failing test without an entry
# is printed as UNTRIAGED by gen_conformance.py --junit.
FINDINGS = {}


# Ported pytest tests whose subject is a stock SDK object that rustotel re-exports unchanged
# (``rustotel.sampling`` / ``rustotel.id_generator`` / ``rustotel.export`` stock processors and
# exporters / ``SpanLimits``): they run as upstream wrote them and pass or fail independently of
# the native code, so they are counted apart from the native coverage. ``(fnmatch pattern over
# "Class::test", reason)`` per upstream file; every pattern must match a ported test.
STOCK_SAMPLERS = (
    "the samplers are the stock `opentelemetry.sdk.trace.sampling` classes, called directly; "
    "`TracerProvider` converts the built-in ones to native samplers (decision parity: "
    "`rustotel_specific/test_native_vs_stock.py`)"
)
STOCK_PROCESSORS = (
    "`rustotel.export` returns the stock processor for a Python exporter; the native tracer only "
    "supplies the spans it processes"
)
STOCK_CODE_UNDER_TEST = {
    "opentelemetry-sdk/tests/trace/test_sampling.py": [("*", STOCK_SAMPLERS)],
    "opentelemetry-sdk/tests/trace/test_trace.py": [
        ("TestSpanLimits::test_limits_defaults", "`SpanLimits` is the stock class"),
        ("TestSpanLimits::test_limits_attribute_length_limits_code", "`SpanLimits` is the stock class"),
        ("TestSpanLimits::test_limits_values_code", "`SpanLimits` is the stock class"),
        ("TestSpanLimits::test_limits_values_env", "`SpanLimits` is the stock class"),
        ("TestSpanLimits::test_invalid_env_vars_raise", "`SpanLimits` is the stock class"),
        ("TestRandomIdGenerator::*", "`RandomIdGenerator` is the stock class"),
    ],
    "opentelemetry-sdk/tests/trace/export/test_export.py": [
        ("TestSimpleSpanProcessor::*", STOCK_PROCESSORS),
        ("TestBatchSpanProcessor::*", STOCK_PROCESSORS),
        ("TestConsoleSpanExporter::*", "`ConsoleSpanExporter` is the stock class"),
    ],
    "opentelemetry-sdk/tests/trace/export/test_in_memory_span_exporter.py": [
        ("*", "`InMemorySpanExporter` is the stock class; the native tracer only supplies the spans"),
    ],
}


def stock_code_under_test(up_file: str, test_id: str) -> str | None:
    """The reason ``up_file::test_id`` exercises stock code (None: it exercises native code)."""
    for pattern, reason in STOCK_CODE_UNDER_TEST.get(up_file, []):
        if fnmatch.fnmatchcase(test_id, pattern):
            return reason
    return None
