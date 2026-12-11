# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""Span-API microbenchmark: stock opentelemetry-sdk 1.44 vs rustotel (vs the no-op API as the loop floor).

    flock /tmp/bench.lock python bench/micro.py [--reps 5] [--spans 30000] [--sides noop,stock,rustotel] [--cases ...]

(the script also takes the flock itself). The process under test runs on cores 20-21, the OTLP sink
(tests/parity/sink.py) on core 23, this orchestrator on core 22. Per case: producer wall time, CPU of the main
thread and CPU of ALL other threads (stock BatchSpanProcessor thread / native worker) from
/proc/self/task/*/schedstat (ns), measured from before the loop to after force_flush; so exporter CPU per span is
included. Spans delivered to the sink are checked (a drop would understate exporter CPU).
"""
from __future__ import annotations

import argparse
import gc
import json
import os
import subprocess
import sys
import time
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import _common as C  # noqa: E402

CASES = ["bare", "attrs5", "nested3", "event", "exception", "ctx_manager", "instrumented_style"]
SPANS_PER_ITER = {"nested3": 3}


# --------------------------------------------------------------------------------------- worker side
def worker(side: str, cases: list[str], spans: int, sink: str, out: str) -> None:
    from opentelemetry import context, trace
    from opentelemetry.trace import SpanKind

    if side == "noop":
        tracer = trace.get_tracer("bench")
        provider = None
    elif side == "stock":
        from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter
        from opentelemetry.sdk.trace import TracerProvider
        from opentelemetry.sdk.trace.export import BatchSpanProcessor

        provider = TracerProvider(shutdown_on_exit=False)
        provider.add_span_processor(BatchSpanProcessor(OTLPSpanExporter()))
        tracer = provider.get_tracer("bench", "1.0")
    else:
        import rustotel

        provider = rustotel.TracerProvider(shutdown_on_exit=False)
        provider.add_otlp_exporter()
        tracer = provider.get_tracer("bench", "1.0")

    def bare(n):
        for _ in range(n):
            tracer.start_span("bare").end()

    def attrs5(n):
        for _ in range(n):
            s = tracer.start_span("attrs5")
            s.set_attribute("http.method", "GET")
            s.set_attribute("http.status_code", 200)
            s.set_attribute("ratio", 0.5)
            s.set_attribute("cached", True)
            s.set_attribute("http.route", "/items/{id}")
            s.end()

    def nested3(n):
        for _ in range(n):
            with tracer.start_as_current_span("a"):
                with tracer.start_as_current_span("b"):
                    with tracer.start_as_current_span("c"):
                        pass

    def event(n):
        for _ in range(n):
            s = tracer.start_span("event")
            s.add_event("e", {"k": 1})
            s.end()

    def exception(n):
        for _ in range(n):
            s = tracer.start_span("exception")
            try:
                raise ValueError("bench")
            except ValueError as e:
                s.record_exception(e)
            s.end()

    def ctx_manager(n):
        for _ in range(n):
            with tracer.start_as_current_span("cm"):
                pass

    def instrumented_style(n):
        for _ in range(n):
            s = tracer.start_span("GET /x", kind=SpanKind.SERVER, attributes={"http.method": "GET", "http.scheme": "http", "http.target": "/x"})
            token = context.attach(trace.set_span_in_context(s))
            try:
                trace.get_current_span().set_attribute("enduser.id", "u1")
            finally:
                context.detach(token)
                s.end()

    fns = dict(bare=bare, attrs5=attrs5, nested3=nested3, event=event, exception=exception, ctx_manager=ctx_manager, instrumented_style=instrumented_style)
    main_tid = os.getpid()

    def stats(reset=False):
        with urllib.request.urlopen(f"{sink}/stats" + ("?reset" if reset else ""), timeout=10) as r:
            return json.loads(r.read())

    records = []
    for case in cases:
        fn = fns[case]
        per = SPANS_PER_ITER.get(case, 1)
        iters = spans // per
        fn(min(2000, iters))  # warm up (allocator, caches, thread start)
        if provider:
            provider.force_flush(30000)
        time.sleep(0.3)
        stats(reset=True)
        gc.collect()
        before = C.read_schedstat()
        t0 = time.perf_counter()
        fn(iters)
        wall = time.perf_counter() - t0
        if provider:
            provider.force_flush(60000)
        after = C.read_schedstat()
        n = iters * per
        main_ns = after.get(main_tid, 0) - before.get(main_tid, 0)
        other_ns = sum(after.get(t, 0) - before.get(t, 0) for t in after if t != main_tid)
        time.sleep(0.2)
        delivered = stats()["spans"]
        records.append(
            dict(side=side, case=case, spans=n, wall_s=wall, spans_per_s=n / wall, main_us=main_ns / 1e3 / n, export_us=other_ns / 1e3 / n, total_us=(main_ns + other_ns) / 1e3 / n, delivered=delivered)
        )
    if provider:
        provider.shutdown()
    with open(out, "w") as f:
        json.dump(records, f)


# --------------------------------------------------------------------------------------- orchestrator
def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--worker", nargs=5, metavar=("SIDE", "CASES", "SPANS", "SINK", "OUT"))
    ap.add_argument("--reps", type=int, default=5)
    ap.add_argument("--spans", type=int, default=30000)
    ap.add_argument("--sides", default="noop,stock,rustotel")
    ap.add_argument("--cases", default=",".join(CASES))
    ap.add_argument("--out", default=str(C.HERE / "results" / "micro.json"))
    a = ap.parse_args()
    if a.worker:
        side, cases, spans, sink, out = a.worker
        worker(side, cases.split(","), int(spans), sink, out)
        return 0

    lock = C.take_lock()  # noqa: F841 (held until exit)
    C.pin_self(C.CORE_CLIENT)
    sides = a.sides.split(",")
    for side in list(sides):
        if side == "rustotel":
            r = subprocess.run([C.VENV_PY, "-c", "import rustotel"], env=C.bench_env("http://127.0.0.1:1", {}), capture_output=True, text=True)
            if r.returncode:
                print(f"SKIP rustotel: {r.stderr.strip().splitlines()[-1] if r.stderr.strip() else 'import failed'}", file=sys.stderr)
                sides.remove(side)
    raw = []
    with C.SinkProc() as sink:
        for rep in range(a.reps):
            for side in sides:
                out = f"/tmp/micro-{os.getpid()}-{side}-{rep}.json"
                env = C.bench_env(sink.endpoint, rust=side == "rustotel")
                cmd = ["taskset", "-c", C.CORES_APP, C.VENV_PY, __file__, "--worker", side, a.cases, str(a.spans), sink.endpoint, out]
                r = subprocess.run(cmd, env=env, capture_output=True, text=True)
                if r.returncode:
                    print(f"worker {side} rep {rep} failed:\n{r.stderr[-2000:]}", file=sys.stderr)
                    return 1
                for rec in json.load(open(out)):
                    rec["rep"] = rep
                    raw.append(rec)
                os.unlink(out)
                print(f"rep {rep + 1}/{a.reps} {side} done", file=sys.stderr, flush=True)
    result = dict(host=C.host_info(), args=C.run_args(a), records=raw)
    os.makedirs(os.path.dirname(a.out), exist_ok=True)
    with open(a.out, "w") as f:
        json.dump(result, f, indent=1)
    print(render(raw, sides, a.cases.split(","), a.reps, a.spans))
    return 0


def render(raw: list[dict], sides: list[str], cases: list[str], reps: int, spans: int) -> str:
    def vals(side, case, key):
        return [r[key] for r in raw if r["side"] == side and r["case"] == case]

    rows = []
    for case in cases:
        for side in sides:
            v = vals(side, case, "spans_per_s")
            if not v:
                continue
            deliv = vals(side, case, "delivered")
            spans_n = vals(side, case, "spans")
            ok = "-" if side == "noop" else ("ok" if all(d == s for d, s in zip(deliv, spans_n)) else f"{min(d / s for d, s in zip(deliv, spans_n)):.3f}")
            rows.append([case if side == sides[0] else "", side, C.fmt_stat([x / 1000 for x in v], 1), C.fmt_stat(vals(side, case, "main_us"), 2), C.fmt_stat(vals(side, case, "export_us"), 2), C.fmt_stat(vals(side, case, "total_us"), 2), ok])
    head = ["case", "side", "k spans/s (producer)", "main thread CPU µs/span", "exporter threads CPU µs/span", "total CPU µs/span", "delivered"]
    note = f"median (min..max) over {reps} reps, {spans} spans per case and rep; cores: app 20-21, sink 23, orchestrator 22"
    ratio = []
    if "stock" in sides and "rustotel" in sides:
        for case in cases:
            s, r = vals("stock", case, "total_us"), vals("rustotel", case, "total_us")
            sm, rm = vals("stock", case, "main_us"), vals("rustotel", case, "main_us")
            if s and r:
                import statistics as st

                ratio.append([case, f"{st.median(s) / st.median(r):.1f}x", f"{st.median(sm) / st.median(rm):.1f}x"])
    out = C.md_table(head, rows) + "\n\n" + note
    if ratio:
        out += "\n\nstock / rustotel (median CPU µs/span):\n\n" + C.md_table(["case", "total CPU", "main thread CPU"], ratio)
    return out


if __name__ == "__main__":
    sys.exit(main())
