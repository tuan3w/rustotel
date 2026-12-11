# Development

## Layout

| path | what |
|---|---|
| `crates/rustotel-core` | pure Rust, zero dependencies: faithful port of the SDK trace pipeline (TracerProvider/Tracer/Span, samplers, id generators, limits, attributes with SDK validation, Resource + env detectors, tracestate/W3C traceparent, SpanProcessor/SimpleSpanProcessor/BatchSpanProcessor, SpanExporter, InMemorySpanExporter). Usable from any Rust program. |
| `crates/rustotel-otlp` | pure Rust, depends on core only: hand-written OTLP protobuf encoder (byte-identical to the Python encoder), HTTP/1.1 exporter on `std::net` with retry/backoff/timeout/headers, zero-dependency gzip and deflate |
| `crates/rustotel-py` | PyO3 0.29.3 (abi3-py310) bindings: the `rustotel._native` module |
| `python/rustotel` | the Python package: opentelemetry-api implementations over `_native`, configurator + tracer-provider entry points, `install()` |
| `tests/conformance` | upstream `opentelemetry-python` tests ported to pytest (see `CONFORMANCE.md`) |
| `tests/parity` | stock SDK vs rustotel: decoded OTLP requests and raw bytes compared, FastAPI and other real instrumentations |
| `bench/` | micro and HTTP benchmarks (results in `bench/results/`) |
| `PORTING.md`, `porting/*.md` | upstream commits, Python file:line -> Rust item tables with every deviation |
| `CONTRACT.md` | exactly what is and is not implemented |

## Build and test

```
export CARGO_HOME=/tmp/cargo-otel CARGO_TARGET_DIR=/tmp/otel-target-seed   # keep caches off /
cargo build --release --locked -p rustotel-py
cp $CARGO_TARGET_DIR/release/lib_native.so python/rustotel/_native.abi3.so   # git-ignored
cargo test --locked --workspace
PYTHONPATH=python <python with opentelemetry-sdk 1.45.3> -m pytest tests -q
```

Minimum Rust version: **1.83** (`rust-version` of the workspace; `pyo3 0.29.3` needs it). Only the
current stable toolchain is exercised here, 1.83 itself is not built in CI.

The OTLP crate's gzip tests decode with python's `gzip`/`zlib`: the interpreter is
`$RUSTOTEL_TEST_PYTHON`, else `python3` on `PATH` (standard library only). Without one those
checks print `SKIPPED python verification` and pass; set `RUSTOTEL_REQUIRE_PYTHON=1` to make that
a failure (CI does). `crates/rustotel-otlp/tests/grpc_interop.rs` starts Python gRPC and HTTP/2 servers
with the same interpreter, which therefore needs `grpcio`, `grpcio-status`, `h2` and
`opentelemetry-proto` (`googleapis-common-protos` comes with them); a venv with the test
dependencies is simplest, point `$RUSTOTEL_TEST_PYTHON` at its `python`. `tests/parity` uses `$PARITY_PYTHON`, else the interpreter running pytest,
which must have the OTLP exporter and the instrumentations installed. `tests/conformance/regen.sh`
regenerates `CONFORMANCE.md`; its inventory step needs the upstream checkout (`$RUSTOTEL_UPSTREAM`,
default `/tmp/otel-upstream/opentelemetry-python`). `.github/workflows/ci.yml` runs fmt, clippy,
tests, docs and the Python conformance and binding suites.

`pyproject.toml` declares a maturin build (`maturin build --release`) for wheels; it was not
exercised here.
