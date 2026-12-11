# Operations

## Spans queued at SIGTERM are lost under `uvicorn` (stock SDK and rustotel alike)

Under `opentelemetry-instrument uvicorn app:app`, a `SIGTERM` (what Kubernetes, systemd and `docker stop` send)
ends the process without the exit-time flush. Spans that the batch processor has queued but not yet exported
are lost. rustotel behaves exactly like the stock SDK here (same counts in every run below); it is not a rustotel
regression, and rustotel does not change it.

### Measured loss

Harness: `tests/parity/test_grpc_e2e.py` (FastAPI app, 200 sequential requests = 798 spans, OTLP/gRPC to an in-process
sink, `opentelemetry-instrument uvicorn`, uvicorn 0.51.0, opentelemetry-sdk 1.44.0, the version of the time; not repeated on 1.45.3). SIGTERM is sent right after the last
response and no timer tick fell between the first export and the signal (the sink saw exactly one export), so the
loss below is the whole tail since the last tick, the worst case of "up to the last `OTEL_BSP_SCHEDULE_DELAY`".
Spans arrived at the sink, of 798, three repetitions each, all
repetitions identical, stock and rustotel identical:

| `OTEL_BSP_SCHEDULE_DELAY` | SIGINT right after the last request | SIGTERM right after the last request | SIGTERM after waiting delay + 0.5 s |
|---|---|---|---|
| 5000 ms (default) | 798 (0 lost) | **512 (286 lost, 36 %)** | 798 (0 lost) |
| 1000 ms | 798 (0 lost) | **512 (286 lost)** | 798 (0 lost) |
| 60000 ms | 798 (0 lost) | **512 (286 lost)** | 798 (0 lost; 1 repetition) |

The 512 that do arrive are the first full batch, which the processor exports as soon as the queue reaches
`OTEL_BSP_MAX_EXPORT_BATCH_SIZE` (512) without waiting for the timer. Everything after it waits for the next
tick. A shorter delay shrinks the window, it does not close it: a SIGTERM that follows the last span by less than one
delay still loses it. [INFERENCE] In steady traffic the expected loss is therefore about `rate x delay / 2` and at
most `rate x delay`; only the burst-then-SIGTERM case above was measured.

### Why

`uvicorn.server.Server.capture_signals` (uvicorn/server.py, 0.51.0) replaces the handlers for SIGINT/SIGTERM
with `Server.handle_exit`, which only sets `should_exit`. After `Server.serve` has shut down gracefully
(`Server.shutdown` stops listening, waits for connections, then runs the ASGI **lifespan shutdown**), the context
manager restores the original handlers and calls `signal.raise_signal(captured_signal)` again for every captured
signal. With the original disposition:

* SIGINT: Python's handler raises `KeyboardInterrupt`, the interpreter exits normally, `atexit` runs and the
  provider's shutdown flushes the queue. Nothing is lost.
* SIGTERM: default disposition, the process is killed by the signal (exit status -15). The interpreter does not
  finalize, `atexit` never runs, the SDK's `TracerProvider` shutdown (and rustotel's) never happens.

So the only place left to export the tail is *before* the re-raise: the lifespan shutdown, or earlier.

### Mitigations (cheapest first), with measured effect

All measured with the same harness, SIGTERM right after the last request, spans arrived of 798.

1. **Lower `OTEL_BSP_SCHEDULE_DELAY`.** 1 s: still 512 (286 lost); 5 s: 512. Narrows the window for steady traffic
   (see the inference above), does not remove it, and costs more, smaller exports. It does not help a burst
   that ends just before SIGTERM.
2. **Kubernetes `preStop` sleep of one schedule delay (plus margin).** E.g. for the default 5 s delay:
   `lifecycle: {preStop: {exec: {command: ["sleep", "6"]}}}`. The pod keeps running for that time, so the batch
   timer ticks at least once and exports whatever was queued before SIGTERM arrives. Measured: SIGTERM after waiting
   delay + 0.5 s with no traffic in between: 798/798 at 1 s, 5 s and 60 s. It only works if requests stopped arriving
   at the pod before the sleep ends (endpoint removal runs in parallel with `preStop`, so give it a margin) and it
   consumes that many seconds of `terminationGracePeriodSeconds`. With a 60 s delay this is not practical.
3. **ASGI lifespan-shutdown flush: `rustotel.flush_on_shutdown(app)`** (`python/rustotel/asgi.py`). Wraps the served
   ASGI app; when the wrapped app completes its lifespan shutdown, and before that completion reaches uvicorn, it
   calls `force_flush(5000)` on the global tracer provider (in a worker thread so the loop is not blocked; never
   raises; works for rustotel and stock providers). Measured under `opentelemetry-instrument uvicorn fastapi_app_flush:app`
   (`tests/parity/test_flush_on_shutdown.py`): SIGTERM right after the last request, **798/798 at 60 s, 5 s and 1 s
   delays** with rustotel, 798/798 at 60 s and 5 s with a stock provider (the wrapper module loaded standalone),
   the process still ends with status -15, no duplicates; the same app unwrapped: 512/798. This confirms that the
   lifespan shutdown runs before uvicorn re-raises the signal. It needs uvicorn to run the lifespan protocol
   (the FastAPI/Starlette default; not with `--lifespan off`, nor if the app rejects the lifespan scope), and a second
   Ctrl-C (`force_exit`) skips the lifespan shutdown. It flushes the queue within the timeout; if the collector is down
   the flush gives up after the timeout and the remainder is lost.

Not measured: gunicorn with `UvicornWorker`, hypercorn, granian, uvicorn `--workers N`, Windows.
