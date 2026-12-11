# Porting notes

rustotel is a port of the trace pipeline of `opentelemetry-python`. This file is the index;
the per-area tables (Python file:line range -> Rust item, status, intentional deviations)
live in `porting/*.md` so that independent workers do not collide.

## Upstream sources (shallow clones in `/tmp/otel-upstream/`, read-only)

`tests/conformance/inventory.py` reads the python checkout from its argument, `$RUSTOTEL_UPSTREAM`, else
`/tmp/otel-upstream/opentelemetry-python`. The `file:lines` ranges of the `porting/*.md` tables refer to the pinned commit below.

| repo | ref | commit |
|---|---|---|
| open-telemetry/opentelemetry-python | tag `v1.45.3` (= installed `opentelemetry-api`/`-sdk`/exporters 1.45.3; 1.45.3 contains the fixes for GHSA-xcq7-p3pf-p88h and GHSA-mf5v-w3w3-f6cg) | `0d6a13758d15115f2768f981ee13cd52f1dc12bc` |
| open-telemetry/opentelemetry-python-contrib | tag `v0.66b3` (= installed `opentelemetry-instrumentation-asgi/-fastapi/-starlette` 0.66b3; read from `/tmp/otel-upstream/opentelemetry-python-contrib`) | `39c8e192ff768e5d6d09406ded6a9ba4b079f06c` |
| open-telemetry/opentelemetry-proto | tag `v1.10.0` (the tag `scripts/proto_codegen.sh` of the python repo pins; installed `opentelemetry-proto` 1.45.3, byte-identical to 1.44.0) | `ca839c51f706f5d53bfb46f06c3e90c3af3a52c6` |
| open-telemetry/opentelemetry-rust | `main` as of 2026-12-10 (prior art for Rust API naming only; no code copied, not a dependency) | `e6bc436866ae27de07bd976672abd3a25722809e` |

## Tables

| area | file |
|---|---|
| rustotel-core: attributes, limits, ids, sampling, span, tracer, provider | `porting/core-a.md` |
| rustotel-core: tracestate, propagation, resource, processors, batch, export | `porting/core-b.md` |
| rustotel-otlp: encoder, config, HTTP exporter | `porting/otlp.md` |
| rustotel-py + python/rustotel: API glue, configurator | `porting/py.md` |
| ASGI / FastAPI / Starlette server instrumentation: `rustotel-http`, `rustotel-py/src/asgi`, `python/rustotel/instrumentation` | `porting/asgi.md` |
| upstream tests -> Rust / pytest | `CONFORMANCE.md` |

Every table row: `Python file:lines | Rust module::item | status (ported / partial / not-ported) | deviation + reason`.
