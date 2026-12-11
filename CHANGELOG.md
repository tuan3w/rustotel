# Changelog

Versions follow [Semantic Versioning](https://semver.org/); while the version is 0.x any release may change the Python or the Rust API. The version lives in one place, `[workspace.package] version` in `Cargo.toml`.

## 0.1.0 - 2026-12-11

First release. Alpha: not production-proven; verify the output against your collector before relying on it.

### Added

- A Rust port of the trace pipeline of `opentelemetry-sdk` 1.45.3 (tag `v1.45.3`) behind the standard `opentelemetry-api`: tracer provider, tracers, spans, attributes with the SDK's validation, events, links, status, samplers (always on/off, trace-id ratio, parent based, `OTEL_TRACES_SAMPLER`), random id generator, span limits, resources and the environment detectors, W3C trace context, simple and batch span processors. Python `SpanProcessor`s and samplers still work and are the slow path.
- Native trace exporters: OTLP/gRPC over plaintext HTTP/2 (the default when `OTEL_EXPORTER_OTLP_PROTOCOL` is unset, as in the SDK) and OTLP/HTTP protobuf over plain `http://`, with gzip and deflate, retry with backoff and the stock configuration variables. The protobuf is byte-identical to the stock encoder in the strict parity scenarios (`tests/parity`).
- `opentelemetry_configurator` and `opentelemetry_tracer_provider` entry points named `rustotel` (`OTEL_PYTHON_CONFIGURATOR=rustotel`, `OTEL_PYTHON_TRACER_PROVIDER=rustotel`) and `rustotel.install()`. A configuration the native code does not serve (gRPC with TLS, other trace exporters, custom span processors) logs a warning and uses the stock SDK setup.
- Native ASGI, FastAPI and Starlette server instrumentation, a port of `opentelemetry-instrumentation-asgi/-fastapi/-starlette` 0.66b3 (`rustotel[asgi]`). Under `opentelemetry-instrument` with `OTEL_PYTHON_CONFIGURATOR=rustotel` it replaces the stock instrumentors; `RUSTOTEL_ASGI_INSTRUMENTATION=stock` keeps the stock ones.
- `rustotel.flush_on_shutdown(app)`: an opt-in ASGI wrapper that flushes the provider when the lifespan shutdown completes, because uvicorn re-raises SIGTERM and `atexit` never runs (`docs/OPERATIONS.md`).
- Provider statistics (`TracerProvider.stats()`) and the Rust crates `rustotel-core`, `rustotel-otlp`, `rustotel-http` (zero dependencies, not published to crates.io).
- Wheels for CPython 3.10 and newer (one abi3 wheel per platform): Linux x86_64 and aarch64 (`manylinux2014`, glibc 2.17 or newer) and macOS arm64 (11.0 or newer); an sdist (`rust-version` 1.83: `cargo check` passes with 1.83.0; the release is built with 1.99.1). Wheels carry `LICENSE`, `NOTICE` and `THIRD-PARTY-NOTICES`; releases come with `SHA256SUMS`, a CycloneDX SBOM and a GitHub build-provenance attestation.

### Known limits

- Compatibility is with `opentelemetry-api` / `-sdk` `>=1.45.2,<1.46`; the tests run on 1.45.3. 1.45.2 is the first release with the fixes for GHSA-xcq7-p3pf-p88h and GHSA-mf5v-w3w3-f6cg (in earlier releases the stock trace-context propagator takes quadratic time on crafted `tracestate` and `traceparent` headers); the lower bound keeps those releases out. The ASGI extra is pinned to `0.66b3`, which pins the API to 1.45.3.
- No TLS (gRPC over `https://`, HTTPS endpoints), no proxies; native spans are not `opentelemetry.sdk.trace.ReadableSpan` instances; metrics and logs stay on the stock SDK; free-threaded CPython is not supported. The complete list is in `CONTRACT.md`.
- macOS: the Python package builds its resource with the stock `Resource.create`, so it is the stock one. The Rust core's own detectors (for Rust embedders only) ask `/usr/bin/uname` on non-Linux Unix and report `process.owner` on Linux only (stock: only with `psutil`). The test suites ran on macOS only in CI (`macOS arm64` job, informational). Windows and Linux musl have no wheels.
