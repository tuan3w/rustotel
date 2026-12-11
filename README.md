# rustotel

The trace pipeline of the OpenTelemetry Python SDK, ported to Rust, behind the standard
`opentelemetry-api`.

Creating spans, setting attributes, sampling, batching and exporting over OTLP run in native
code. Instrumentation packages and propagators keep working unchanged, because they only talk to
`opentelemetry-api`. Metrics and logs stay on the stock SDK.

> **Status: alpha.** The spans are checked against the stock SDK field by field (see
> [Compatibility](#compatibility)), but there is no production history yet. Try it behind a flag
> on one service and compare the traces before rolling it out.

## Why

Tracing cost in a Python service is mostly the cost of Python objects: a span, its attributes,
its context, the batch processor and the exporter thread competing for the GIL. A small FastAPI
app under `opentelemetry-instrument uvicorn`, one worker, 8 connections, 5 child spans per
request, jemalloc:

| | requests per second | server CPU per request | p99 latency |
|---|---|---|---|
| no tracing | 9,167 | 108 us | 1.2 ms |
| stock SDK and instrumentation | 1,510 | 665 us | 20.5 ms |
| rustotel | 6,365 | 160 us | 1.7 ms |

That is about 4.2 times the requests per second of the stock SDK on the same CPU, and about 52 us
of tracing overhead per request instead of 557 us. Conditions, the glibc results, other
measurements and what did not help are in [docs/PERFORMANCE.md](docs/PERFORMANCE.md). Numbers
from one machine show the method and the order of magnitude, not a promise; reproduce them with
`bench/http_bench.py`.

Where the saving comes from:

| | stock | rustotel |
|---|---|---|
| export thread, CPU per 512-span batch (5 attributes each, gRPC, jemalloc) | 13,597 us | 169 us |
| ASGI instrumentation overhead per request, in-process (300 routes, jemalloc) | +382 us | +27 us |
| finding the route of a request with about 630 routes | 205 us | 1.2 us |

## Install

```
pip install rustotel
```

Python 3.10 or newer (one `abi3` wheel per platform). Tested on Linux with Python 3.12 and 3.13.
Other platforms build from source with a Rust 1.83+ toolchain; they are not tested.
`opentelemetry-api` and `opentelemetry-sdk` `>=1.45.2,<1.46` are required: this is a port of 1.45.3,
and 1.45.2 is the first release with the fixes for the two advisories GHSA-xcq7-p3pf-p88h and
GHSA-mf5v-w3w3-f6cg (1.45.3 differs from 1.45.2 only in version strings).

## Use

With auto-instrumentation, no code change:

```
export OTEL_PYTHON_CONFIGURATOR=rustotel
export OTEL_TRACES_EXPORTER=otlp
export OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4317
opentelemetry-instrument uvicorn app:app
```

Start uvicorn through its `uvicorn` script, as above, not `python -m uvicorn`: under
`opentelemetry-instrument` the second form makes every request a child of one long span, with the
stock SDK too.

Without `OTEL_PYTHON_CONFIGURATOR=rustotel` the stock SDK is used, even when rustotel is
installed. That is also the rollback.

In code:

```python
import rustotel

rustotel.install()        # environment-configured, idempotent, sets the global provider
```

or build a `rustotel.TracerProvider(...)` and attach `rustotel.export.BatchSpanProcessor(
rustotel.export.OTLPSpanExporter())`.

### Export protocol

The protocol follows the stock SDK's environment rules, so the same variables pick the same wire
protocol with or without rustotel.

| `OTEL_EXPORTER_OTLP_PROTOCOL` | exporter | endpoint |
|---|---|---|
| `grpc` or unset | native OTLP/gRPC, plaintext | `http://host:4317` |
| `http/protobuf` | native OTLP/HTTP | `http://host:4318`, `/v1/traces` is appended |
| anything else | stock SDK, with a warning | |

Headers, timeout, compression (`gzip`, `deflate`), retry with backoff on the retryable codes and
the batch processor variables (`OTEL_BSP_*`) follow the stock exporter. TLS is not implemented:
an `https://` endpoint falls back to the stock exporter with a warning naming the reason.

## ASGI, FastAPI and Starlette

Under the same configurator, rustotel also replaces the stock `opentelemetry-instrumentation-asgi`,
`-fastapi` and `-starlette` (0.66b3). Spans, attributes, events, the `http send` and `http receive`
child spans, HTTP server metrics and the instrumentation scope are the stock ones; the biggest
single difference is how a request's route is found (an index instead of asking every route:
about 1 us instead of 205 us with about 630 routes). Set `RUSTOTEL_ASGI_INSTRUMENTATION=stock` to keep
the stock instrumentors with the rustotel SDK. Details, options and the few deliberate
differences: [docs/ASGI.md](docs/ASGI.md).

## What is and is not supported

Supported: tracer provider, tracers, spans (attributes, events, links, status, exceptions),
samplers (`always_on`, `always_off`, `traceidratio`, `parentbased_*`), id generators, limits,
resource and its environment detectors, W3C `traceparent`, `tracestate`, simple and batch span
processors, OTLP over gRPC and HTTP, fork safety, `force_flush` and `shutdown`. Python
`SpanProcessor`s and exporters you add yourself work, through the slow path: they are called
with the native span.

Not supported:

* TLS endpoints (fall back to the stock exporter).
* Other trace exporters selected by environment, such as `console`, and custom processors passed
  to the SDK configurator: the configurator falls back to the stock SDK for traces, with a warning.
* Metrics and logs: they stay on the stock SDK.
* Extended attributes (maps and bytes), composite samplers, third-party resource detector entry
  points, SDK-internal metrics.
* Free-threaded Python.
* Native spans are not instances of `opentelemetry.sdk.trace.ReadableSpan`.

The exact list, with the reasons, is in [CONTRACT.md](CONTRACT.md).

## Operating notes

* **Shutdown under uvicorn loses the queued tail.** uvicorn re-raises `SIGTERM` after a graceful
  stop, so the exit-time flush never runs. This is true of the stock SDK too. Opt in with
  `app = rustotel.flush_on_shutdown(app)`, which flushes when the ASGI lifespan shutdown
  completes. It needs lifespan enabled. See [docs/OPERATIONS.md](docs/OPERATIONS.md).
* **Fork.** A forked child (uvicorn workers, celery prefork) rebuilds its own exporter and
  connection and exports its own spans.
* **A blocked collector never blocks the application.** The queue is bounded, and drops are
  counted, not silent: `processor.stats()`.
* **Missing native module.** `import rustotel` raises a clear `ImportError`; callers can catch it
  and use the stock SDK.

## Compatibility

The wire format is the stock one, so rustotel and stock processes can run in one fleet.

* The OTLP encoder is byte-identical to the stock Python encoder on the parity scenarios
  (including 34 adversarial cases from an independent review).
* The parity suites (`tests/parity`, `tests/asgi_parity`) run the same applications through the
  stock SDK and through rustotel and compare the exported OTLP field by field; `asgi_parity`
  also compares the HTTP metric data points, in all three semantic-convention modes.
* Upstream `opentelemetry-python` tests are ported: see [CONFORMANCE.md](CONFORMANCE.md) for what
  is ported, skipped, or not applicable, and why.
* gRPC export is tested against `grpcio` and `python-h2` servers. It has **not** been tested against
  a gRPC server written in Go (the OpenTelemetry Collector, the Datadog Agent). If you use one,
  please check, and report what you find.

## Development

Layout, build, tests and how it was ported: [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md),
[PORTING.md](PORTING.md) and `porting/`. Dependency policy and what is in the build:
[docs/SUPPLY-CHAIN.md](docs/SUPPLY-CHAIN.md). The Rust crates (`rustotel-core`, `rustotel-otlp`,
`rustotel-http`) have no dependencies and can be used from Rust directly; `rustotel-py` adds
only `pyo3`.

## License

Apache-2.0, see [LICENSE](LICENSE). This is a derivative of `opentelemetry-python` and
`opentelemetry-python-contrib`; attributions are in [NOTICE](NOTICE).
