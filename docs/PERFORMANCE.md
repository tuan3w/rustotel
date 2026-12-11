# Performance

All numbers are from one machine (Intel i7-14700F, Linux, Python 3.13), with benchmarks pinned to
dedicated cores and the allocator set explicitly per run. They show the order of magnitude and
the method; your workload, allocator and hardware will differ. The allocator matters for
micro-benchmarks (see below) and not for stock.

## Current numbers (revision `0cfa1b5` and later)

### Requests per second and latency (`bench/http_bench.py`, revision `8dd3a7e`)

uvicorn with one worker (server pinned to 2 cores, client and OTLP sink on their own cores),
started with `opentelemetry-instrument`, the real FastAPI instrumentation, 8 keep-alive
connections in a closed loop, 5 child spans per request plus the server span and the `http send`
and `http receive` spans. Median of 5 runs of 10 s after a 3 s warm-up; the range is in
parentheses. Spans are exported over OTLP/HTTP to a local sink; every span arrived in every
run.

jemalloc (the allocator production images preload):

| mode | req/s | server CPU per request | p50 | p99 |
|---|---|---|---|---|
| no tracing | 9167 (8753..10173) | 108 us | 0.83 ms | 1.17 ms |
| stock SDK and instrumentation | 1510 (1441..1630) | 665 us | 3.38 ms | 20.45 ms |
| rustotel | 6365 (6184..7402) | 160 us | 1.21 ms | 1.72 ms |

glibc:

| mode | req/s | server CPU per request | p50 | p99 |
|---|---|---|---|---|
| no tracing | 10060 (9548..10262) | 99 us | 0.78 ms | 1.07 ms |
| stock SDK and instrumentation | 1574 (1496..1595) | 637 us | 3.18 ms | 17.70 ms |
| rustotel | 6360 (6318..6872) | 164 us | 1.17 ms | 1.83 ms |

Extra server CPU per request over the untraced app: stock 557 us (jemalloc) and 538 us (glibc),
rustotel 52 us and 64 us. The exporter thread costs about 4 to 7 us per request with rustotel and
about 220 us with stock. The server is saturated in this test, so req/s is limited by the server's
CPU; a production service that is not saturated sees the saving as CPU headroom and tail latency
instead.

```
PYTHONPATH=python python bench/http_bench.py --reps 5 --seconds 10 --warmup 3 --conns 8 --children 5 --activation auto
```

### A small FastAPI app under `opentelemetry-instrument uvicorn`, server CPU per request

User plus system CPU of the whole server process (every thread, including the exporter thread),
per completed request, at fixed concurrency after a warm-up, median of several windows. Export
is OTLP/gRPC to a local sink. glibc allocator. Four independent launches, launch-to-launch
standard deviation 0.2%.

| configuration | CPU per request | throughput equivalent |
|---|---|---|
| no tracing at all | 139 us | 7212 |
| stock SDK + stock instrumentation | 880 us | 1137 |
| rustotel SDK + rustotel ASGI instrumentation (revision `a193c6c`) | 248 us | 4030 |
| the same after the first optimisation round (`0cfa1b5`) | about 241 us | about 4150 |

Tracing overhead over the untraced app: about 741 us per request with the stock SDK, about 109 us
with rustotel (about 100 us after round 1). The last row is the measured ratio, 1.031x
(interleaved against the previous revision, standard deviation 0.008), applied to the measured
248 us. Python (FastAPI, Starlette, the application) accounts for about 80% of the
remaining CPU; Rust is about 7% of the main thread's instructions.

### In-process ASGI driver, overhead over a plain FastAPI app (300 routes, query string, path parameter)

Median of 3 runs of 20000 requests, all-thread CPU, a driver written independently of the
project's own benchmark.

| configuration | glibc | jemalloc |
|---|---|---|
| stock SDK + stock instrumentation | +399 us | +382 us |
| rustotel SDK + stock instrumentation | +220 us | +191 us |
| rustotel SDK + rustotel instrumentation (revision `9138371`) | +45 us | +27 us |

With about 630 routes, finding the route of a request takes about 1.2 us instead of 205 us with the
stock instrumentation, which asks every route.

### Exporter thread, 512-span batches with 5 attributes (`bench/grpc_exporter.py`)

CPU of the client threads other than the producer, median of 5 runs of 200 batches. Wire bytes
are client to server at steady state.

| allocator | exporter | CPU per batch | CPU per span | wire bytes per batch |
|---|---|---|---|---|
| glibc | stock gRPC | 14070 us | 27.5 us | 90906 |
| glibc | rustotel gRPC | 332 us | 0.65 us | 91118 |
| glibc | rustotel HTTP | 325 us | 0.63 us | 91056 |
| jemalloc | stock gRPC | 13597 us | 26.6 us | 90906 |
| jemalloc | rustotel gRPC | 169 us | 0.33 us | 91118 |
| jemalloc | rustotel HTTP | 169 us | 0.33 us | 91056 |

### What did not help

* Returning exported spans to the producer thread for freeing (47 cross-thread frees per request
  down to 0.2): 2.5 us per request in-process under glibc, nothing under jemalloc, below 1% in
  paired end-to-end runs.
* A native `__call__` for the ASGI middleware, dropping the outer `ServerErrorMiddleware`: under
  0.3 us, and they change behaviour when the instrumentation itself fails.

### Reproducing

`bench/micro.py`, `bench/http_bench.py`, `bench/grpc_exporter.py` and `bench/asgi_bench.py` take
the benchmark lock themselves, pin to cores 20-23 and set the allocator through `LD_PRELOAD`
(unset it for glibc). The end-to-end figures above come from a separate evaluation harness that
is not part of this repository.

## Earlier measurements

The tables below were taken before the review fixes of the batch processor and the span end
path, before the native ASGI instrumentation and before the optimisation round. They are kept
for the per-span breakdown and are only indicative.

The producer path is not affected by the gRPC exporter: interleaved runs against the previous
main (5 each, same machine) showed no case more than 0.7% slower under jemalloc. An earlier
apparent 3-6% slowdown was layout noise: the same binary moved by 2-15% with the directory name
or the size of the environment.

Micro (30000 spans per case, 5 reps, median CPU us per span; total = request thread + exporter thread):

| case | stock SDK total | rustotel total | ratio | stock request thread | rustotel request thread |
|---|---|---|---|---|---|
| bare start/end | 27.9 | 0.73 | 38x | 13.5 | 0.57 |
| 5 attributes | 45.6 | 1.62 | 28x | 17.9 | 1.31 |
| nested x3 (`start_as_current_span`) | 34.1 | 2.53 | 13.5x | 18.9 | 2.33 |
| with event | 41.3 | 1.34 | 31x | 18.4 | 1.09 |
| with exception | 114.2 | 61.8 | 1.8x | 82.9 | 61.2 |
| `start_as_current_span` ctx manager | 32.8 | 2.04 | 16x | 18.0 | 1.88 |
| instrumented style (set_span_in_context + attach/detach) | 44.3 | 3.80 | 11.7x | 19.0 | 3.48 |

Exporter thread CPU per span: 14-31 us (stock BatchSpanProcessor + protobuf + `requests`) vs 0.16-0.59 us (native worker).
The exception case is dominated by `traceback.format_exception` (Python), the obvious next target.

HTTP (uvicorn + FastAPI + the real FastAPI instrumentation, 5 child spans + server span + asgi
spans, 8 keep-alive connections, 10 s x 5 reps):

| mode | req/s | server CPU us/req (all threads) | p99 ms | extra CPU over plain |
|---|---|---|---|---|
| plain (no SDK, no instrumentation) | 10244 | 97.6 | 0.84 | - |
| stock SDK | 1699 | 592.5 | 16.2 | +495 us (6.07x) |
| rustotel | 5212 | 194.7 | 1.78 | +97 us (1.99x) |

Commands (they take `/tmp/bench.lock` themselves and pin app/client/sink to cores 20-21/22/23):

```
PYTHONPATH=python python bench/micro.py --reps 5 --spans 30000
PYTHONPATH=python python bench/http_bench.py --reps 5 --seconds 10 --warmup 3 --conns 8 --children 5
```

Parity evidence (`tests/parity`): byte-identical raw OTLP bodies in the strict deterministic
scenarios, equal decoded requests in the ~90-scenario battery, FastAPI server span equal field by
field under both explicit and `opentelemetry-instrument` activation, plus httpx, requests, urllib,
sqlalchemy, redis, starlette. Measured for this revision (pinned to 6 cores, one run each):
`tests/parity` 455 passed, 2 xfailed in 167 s; `tests/conformance` + `tests/binding` 245 passed,
1 skipped, 3 xfailed in 51 s (the skip is the `cargo test -- --list` cross-check, enabled with
`RUSTOTEL_CARGO_LIST=1`); `cargo test --locked -p rustotel-core -p rustotel-otlp` 437 passed, 3 ignored (the
`#[ignore]`d benchmarks). Documented xfails: see `CONFORMANCE.md` and the xfail reasons in
`tests/parity`.
