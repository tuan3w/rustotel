# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: adapted to rustotel.
"""Cost of the ASGI server instrumentation: plain app, stock SDK + stock instrumentation, rustotel
SDK + stock instrumentation, rustotel SDK + rustotel instrumentation.

    python bench/asgi_bench.py [--reps 5] [--seconds 5] [--requests 10000] [--only inproc|uvicorn]

Takes /tmp/bench.lock. Allocator: set explicitly by the caller (`env -u LD_PRELOAD` for glibc,
`LD_PRELOAD=...libjemalloc.so.2` for jemalloc); it is inherited by every process started here.

Scenarios: `trivial` (/bench), `param` (/items/42), `children5` (five child spans made by the
app), `404` (no route), `routes_large` (the last route of an app with about 630 routes).

in-process: the ASGI app is called directly (hand-built scope, no sockets) in a process pinned to
cores 20-21; CPU is the process CPU (all threads, exporter included) per request.
uvicorn: the `opentelemetry-instrument uvicorn` command shape of production, a closed-loop client
on core 22, the OTLP sink on core 23; CPU from /proc/<pid>/stat over the measured window.
"""

from __future__ import annotations

import argparse
import asyncio
import json
import os
import socket
import statistics
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import _common as C  # noqa: E402

MODES = ("plain", "stock", "rust-stock", "rust-ours")
SCENARIOS = {
    "trivial": ("app", "/bench"),
    "param": ("app", "/items/42"),
    "children5": ("app", "/children"),
    "404": ("app", "/nothing-here"),
    "routes_large": ("big", "/api/v1/media/recordings/42"),
}
APP_DIR = str(C.HERE)


def mode_env(mode: str, endpoint: str) -> dict[str, str]:
    """Environment of one mode; `rust` modes see the rustotel package, the others must not."""
    env = C.bench_env(endpoint, rust=mode.startswith("rust"))
    env["PYTHONPATH"] += f":{APP_DIR}"
    env["PYTHONHASHSEED"] = "0"
    if mode.startswith("rust"):
        env["OTEL_PYTHON_CONFIGURATOR"] = "rustotel"
        if mode == "rust-stock":
            env["RUSTOTEL_ASGI_INSTRUMENTATION"] = "stock"
    return env


def only_web_instrumentations(env: dict[str, str]) -> None:
    """Every installed instrumentation except fastapi/starlette is switched off: the benchmark
    measures the ASGI ones."""
    names = subprocess.run(
        [C.VENV_PY, "-c",
         "from importlib.metadata import entry_points;"
         "print(','.join(sorted(e.name for e in entry_points(group='opentelemetry_instrumentor'))))"],
        capture_output=True, text=True, check=True,
    ).stdout.strip().split(",")
    env["OTEL_PYTHON_DISABLED_INSTRUMENTATIONS"] = ",".join(n for n in names if n not in ("fastapi", "starlette"))


# in-process ------------------------------------------------------------------------------------

def worker(mode: str, a) -> None:
    """Runs in its own process: prints one JSON object {scenario: [record per rep]}."""
    from opentelemetry import trace

    import asgi_bench_app

    provider = None
    if mode == "stock":
        from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter
        from opentelemetry.sdk.trace import TracerProvider
        from opentelemetry.sdk.trace.export import BatchSpanProcessor

        provider = TracerProvider(shutdown_on_exit=False)
        provider.add_span_processor(BatchSpanProcessor(OTLPSpanExporter(), max_queue_size=262144))
    elif mode.startswith("rust"):
        import rustotel

        provider = rustotel.TracerProvider(shutdown_on_exit=False)
        provider.add_otlp_exporter()
    if provider is not None:
        trace.set_tracer_provider(provider)
        if mode == "rust-ours":
            from rustotel.instrumentation.fastapi import FastAPIInstrumentor
        else:
            from opentelemetry.instrumentation.fastapi import FastAPIInstrumentor
        for application in (asgi_bench_app.app, asgi_bench_app.big):
            FastAPIInstrumentor.instrument_app(application, tracer_provider=provider)

    async def receive():
        return {"type": "http.request", "body": b"", "more_body": False}

    async def send(_message):
        return None

    def scope_for(path: str) -> dict:
        return {
            "type": "http", "asgi": {"version": "3.0"}, "http_version": "1.1", "method": "GET",
            "path": path, "raw_path": path.encode(), "query_string": b"", "root_path": "",
            "scheme": "http", "client": ("127.0.0.1", 5000), "server": ("127.0.0.1", 8000),
            "headers": [(b"host", b"127.0.0.1"), (b"user-agent", b"bench"), (b"accept", b"*/*")],
        }

    async def drive(app, path: str, count: int, latencies: list[int] | None) -> None:
        base = scope_for(path)
        clock = time.perf_counter_ns
        for _ in range(count):
            started = clock()
            await app(dict(base), receive, send)
            if latencies is not None:
                latencies.append(clock() - started)

    async def run() -> dict:
        out = {}
        for name, (which, path) in SCENARIOS.items():
            app = getattr(asgi_bench_app, which)
            await drive(app, path, 3000, None)
            records = []
            for _ in range(a.reps):
                lat: list[int] = []
                cpu0, thr0, t0 = time.process_time(), time.thread_time(), time.perf_counter()
                await drive(app, path, a.requests, lat)
                wall = time.perf_counter() - t0
                cpu1, thr1 = time.process_time(), time.thread_time()
                lat.sort()
                records.append({
                    "cpu_us": (cpu1 - cpu0) / a.requests * 1e6,
                    "main_thread_us": (thr1 - thr0) / a.requests * 1e6,
                    "rps": a.requests / wall,
                    "p50_us": lat[len(lat) // 2] / 1e3,
                    "p99_us": lat[int(len(lat) * 0.99)] / 1e3,
                })
            out[name] = records
        return out

    result = asyncio.run(run())
    if provider is not None:
        provider.shutdown()
    print(json.dumps(result))


def inproc(a, sink: C.SinkProc) -> dict:
    results: dict = {}
    for mode in a.modes:
        proc = subprocess.run(
            ["taskset", "-c", C.CORES_APP, C.VENV_PY, os.path.abspath(__file__), "--worker", mode,
             "--reps", str(a.reps), "--requests", str(a.requests)],
            env=mode_env(mode, sink.endpoint), capture_output=True, text=True, timeout=1800,
        )
        if proc.returncode:
            raise RuntimeError(f"in-process worker {mode} failed:\n{proc.stderr[-3000:]}")
        results[mode] = json.loads(proc.stdout.strip().splitlines()[-1])
        print(f"in-process {mode} done", file=sys.stderr, flush=True)
    return results


# uvicorn ---------------------------------------------------------------------------------------

async def connection(port: int, path: str, stop_at: float, lat: list[float], errors: list[int]) -> None:
    request = f"GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nUser-Agent: bench\r\nAccept: */*\r\n\r\n".encode()
    reader, writer = await asyncio.open_connection("127.0.0.1", port)
    ok = b"HTTP/1.1 404" if path == "/nothing-here" else b"HTTP/1.1 200"
    while (now := time.perf_counter()) < stop_at:
        writer.write(request)
        head = await reader.readuntil(b"\r\n\r\n")
        at = head.lower().find(b"content-length:")
        length = int(head[at + 15 : head.index(b"\r\n", at)])
        if length:
            await reader.readexactly(length)
        errors[0] += not head.startswith(ok)
        lat.append(time.perf_counter() - now)
    writer.close()


async def load(port: int, path: str, seconds: float, conns: int):
    lat: list[float] = []
    errors = [0]
    t0 = time.perf_counter()
    await asyncio.gather(*(connection(port, path, t0 + seconds, lat, errors) for _ in range(conns)))
    return lat, errors[0], time.perf_counter() - t0


def uvicorn_run(mode: str, which: str, scenarios: list[str], a, sink: C.SinkProc) -> dict:
    listener = socket.socket()
    listener.bind(("127.0.0.1", 0))
    listener.listen(512)
    listener.set_inheritable(True)
    port = listener.getsockname()[1]
    env = mode_env(mode, sink.endpoint)
    cmd = [os.path.join(os.path.dirname(C.VENV_PY), "uvicorn"), "--fd", str(listener.fileno()),
           "--log-level", "warning", "--no-access-log", f"asgi_bench_app:{which}"]
    if mode != "plain":
        only_web_instrumentations(env)
        cmd = [os.path.join(os.path.dirname(C.VENV_PY), "opentelemetry-instrument")] + cmd
    env["PATH"] = f"{os.path.dirname(C.VENV_PY)}:{env.get('PATH', '')}"
    proc = subprocess.Popen(["taskset", "-c", C.CORES_APP] + cmd, env=env, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, text=True, pass_fds=[listener.fileno()])
    out: dict = {}
    try:
        deadline = time.time() + 90
        while True:
            try:
                probe = socket.create_connection(("127.0.0.1", port), timeout=2)
                probe.sendall(b"GET /bench HTTP/1.1\r\nHost: x\r\n\r\n")
                probe.settimeout(5)
                if probe.recv(16).startswith(b"HTTP/1.1"):
                    probe.close()
                    break
            except OSError:
                pass
            if proc.poll() is not None or time.time() > deadline:
                raise RuntimeError(f"server {mode}/{which} did not start:\n{proc.stdout.read()[-3000:]}")
            time.sleep(0.2)
        for name in scenarios:
            path = SCENARIOS[name][1]
            asyncio.run(load(port, path, a.warmup, a.conns))
            time.sleep(1.0)
            cpu0 = C.proc_cpu_seconds(proc.pid)
            lat, errors, wall = asyncio.run(load(port, path, a.seconds, a.conns))
            cpu1 = C.proc_cpu_seconds(proc.pid)
            lat.sort()
            out[name] = {
                "cpu_us": (cpu1 - cpu0) / len(lat) * 1e6, "rps": len(lat) / wall, "errors": errors,
                "p50_us": lat[len(lat) // 2] * 1e6, "p99_us": lat[int(len(lat) * 0.99)] * 1e6,
            }
        return out
    finally:
        proc.terminate()
        try:
            proc.wait(15)
        except subprocess.TimeoutExpired:
            proc.kill()
        listener.close()


def uvicorn_all(a, sink: C.SinkProc) -> dict:
    results: dict = {m: {s: [] for s in SCENARIOS} for m in a.modes}
    small = [s for s, (w, _) in SCENARIOS.items() if w == "app"]
    big = [s for s, (w, _) in SCENARIOS.items() if w == "big"]
    for rep in range(a.reps):
        for mode in a.modes:
            for which, names in (("app", small), ("big", big)):
                for name, record in uvicorn_run(mode, which, names, a, sink).items():
                    results[mode][name].append(record)
            print(f"uvicorn rep {rep + 1}/{a.reps} {mode} done", file=sys.stderr, flush=True)
    return results


# report ----------------------------------------------------------------------------------------

def table(results: dict, key: str, modes: list[str], digits: int = 1) -> str:
    header = ["scenario"] + modes
    rows = []
    for scenario in SCENARIOS:
        row = [scenario]
        for mode in modes:
            values = [r[key] for r in results[mode][scenario]]
            row.append(C.fmt_stat(values, digits) if values else "n/a")
        rows.append(row)
    return C.md_table(header, rows)


def overhead_table(results: dict, modes: list[str]) -> str:
    rows = []
    for scenario in SCENARIOS:
        base = statistics.median(r["cpu_us"] for r in results["plain"][scenario])
        row = [scenario, f"{base:.1f}"]
        for mode in modes:
            if mode != "plain":
                row.append(f"+{statistics.median(r['cpu_us'] for r in results[mode][scenario]) - base:.1f}")
        rows.append(row)
    return C.md_table(["scenario", "plain CPU µs/req"] + [m for m in modes if m != "plain"], rows)


def render(name: str, results: dict, modes: list[str]) -> str:
    return "\n\n".join([
        f"### {name}: CPU µs per request, all threads, median (min..max)", table(results, "cpu_us", modes),
        f"### {name}: overhead over plain, CPU µs per request (median)", overhead_table(results, modes),
        f"### {name}: requests per second", table(results, "rps", modes, 0),
        f"### {name}: latency p50 / p99 µs (median of reps)",
        C.md_table(["scenario"] + modes, [
            [s] + [f"{statistics.median(r['p50_us'] for r in results[m][s]):.0f} / "
                   f"{statistics.median(r['p99_us'] for r in results[m][s]):.0f}" for m in modes]
            for s in SCENARIOS
        ]),
    ])


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--reps", type=int, default=5)
    ap.add_argument("--requests", type=int, default=10000, help="requests per rep (in-process)")
    ap.add_argument("--seconds", type=float, default=5, help="seconds per rep (uvicorn)")
    ap.add_argument("--warmup", type=float, default=2)
    ap.add_argument("--conns", type=int, default=8)
    ap.add_argument("--modes", default=",".join(MODES))
    ap.add_argument("--only", choices=["inproc", "uvicorn"])
    ap.add_argument("--worker", help="internal: run the in-process scenarios of one mode")
    ap.add_argument("--out", default=str(C.HERE / "results" / "asgi.json"))
    a = ap.parse_args()
    if a.worker:
        worker(a.worker, a)
        return 0
    a.modes = a.modes.split(",")
    lock = C.take_lock()  # noqa: F841
    C.pin_self(C.CORE_CLIENT)
    report = {"host": C.host_info(), "allocator": os.environ.get("LD_PRELOAD", "glibc"), "args": C.run_args(a)}
    text = []
    with C.SinkProc() as sink:
        if a.only != "uvicorn":
            report["inproc"] = inproc(a, sink)
            text.append(render("in-process", report["inproc"], a.modes))
        if a.only != "inproc":
            report["uvicorn"] = uvicorn_all(a, sink)
            text.append(render("uvicorn", report["uvicorn"], a.modes))
    os.makedirs(os.path.dirname(a.out), exist_ok=True)
    with open(a.out, "w") as f:
        json.dump(report, f, indent=1)
    print("\n\n".join(text))
    return 0


if __name__ == "__main__":
    sys.exit(main())
