# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""End-to-end HTTP benchmark: uvicorn + FastAPI + the real FastAPI instrumentation.

    python bench/http_bench.py [--reps 5] [--seconds 10] [--warmup 3] [--conns 8] [--children 5] [--modes plain,stock,rustotel] [--activation explicit|auto]

(takes /tmp/bench.lock itself). Server (one uvicorn worker, all of its threads) on cores 20-21, closed-loop asyncio
raw-socket client on core 22, OTLP sink on core 23. Route /bench creates --children child spans. Server CPU per
request = (utime+stime of the server process, all threads, from /proc/<pid>/stat deltas over the measured window)
/ requests completed in that window; a ns-resolution cross-check comes from /proc/<pid>/task/*/schedstat.
plain = no SDK and no instrumentation (the API's no-op tracer); stock / rustotel = instrumented + OTLP/http-protobuf
export to the sink (queue sized so neither SDK drops spans; the sink's span count is reported).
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

REQ = b"GET /bench HTTP/1.1\r\nHost: 127.0.0.1\r\nUser-Agent: bench\r\nAccept: */*\r\n\r\n"


async def conn_loop(port: int, stop_at: float, lat: list[float], counter: list[int]) -> None:
    reader, writer = await asyncio.open_connection("127.0.0.1", port)
    while True:
        now = time.perf_counter()
        if now >= stop_at:
            break
        writer.write(REQ)
        head = await reader.readuntil(b"\r\n\r\n")
        i = head.lower().find(b"content-length:")
        n = int(head[i + 15 : head.index(b"\r\n", i)])
        if n:
            await reader.readexactly(n)
        if not head.startswith(b"HTTP/1.1 200"):
            counter[1] += 1
        lat.append(time.perf_counter() - now)
        counter[0] += 1
    writer.close()


async def drive(port: int, seconds: float, conns: int) -> tuple[list[float], list[int], float]:
    lat: list[float] = []
    counter = [0, 0]
    t0 = time.perf_counter()
    await asyncio.gather(*(conn_loop(port, t0 + seconds, lat, counter) for _ in range(conns)))
    return lat, counter, time.perf_counter() - t0


def one_run(mode: str, a, sink: "C.SinkProc") -> dict:
    lsock = socket.socket()
    lsock.bind(("127.0.0.1", 0))
    lsock.listen(512)
    lsock.set_inheritable(True)
    port = lsock.getsockname()[1]
    extra = {"PARITY_FD": str(lsock.fileno()), "BENCH_CHILDREN": str(a.children), "PARITY_LOOP": a.loop}
    if mode == "plain":
        extra["PARITY_MODE"] = "plain"
    elif a.activation == "explicit":
        extra.update(PARITY_MODE="explicit", PARITY_SIDE=mode)
    else:
        extra["PARITY_MODE"] = "auto"
        if mode == "rustotel":
            extra.update(OTEL_PYTHON_CONFIGURATOR="rustotel", OTEL_PYTHON_TRACER_PROVIDER="rustotel")
    env = C.bench_env(sink.endpoint, extra, rust=mode == "rustotel")
    env["PATH"] = f"{os.path.dirname(C.VENV_PY)}:{env.get('PATH', '')}"
    srv = [C.VENV_PY, str(C.REPO / "tests/parity/fastapi_server.py")]
    if mode != "plain" and a.activation == "auto":
        srv = [os.path.join(os.path.dirname(C.VENV_PY), "opentelemetry-instrument")] + srv
    proc = subprocess.Popen(["taskset", "-c", C.CORES_APP] + srv, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, pass_fds=[lsock.fileno()])
    try:
        # wait for the server: first request is answered only once uvicorn runs
        deadline = time.time() + 90
        while True:
            try:
                s = socket.create_connection(("127.0.0.1", port), timeout=2)
                s.sendall(REQ)
                s.settimeout(5)
                if s.recv(64).startswith(b"HTTP/1.1"):
                    s.close()
                    break
            except OSError:
                pass
            if proc.poll() is not None or time.time() > deadline:
                raise RuntimeError(f"server failed to start:\n{proc.stdout.read()[-3000:]}")
            time.sleep(0.2)
        pid = proc.pid  # taskset execs: same pid as the python process
        asyncio.run(drive(port, a.warmup, a.conns))
        time.sleep(1.5)  # let the exporter drain the warm-up spans
        sink.stats(reset=True)
        cpu0, ns0 = C.proc_cpu_seconds(pid), C.proc_cpu_ns_precise(pid)
        thr0 = C.read_schedstat(pid)
        lat, counter, wall = asyncio.run(drive(port, a.seconds, a.conns))
        cpu1, ns1 = C.proc_cpu_seconds(pid), C.proc_cpu_ns_precise(pid)
        thr1 = C.read_schedstat(pid)
        time.sleep(3)  # exporter tail
        delivered = sink.stats()["spans"]
        cpu2 = C.proc_cpu_seconds(pid)
        n = counter[0]
        lat.sort()
        main_tid = pid
        sums = lambda d: sum(d.values())  # noqa: E731
        main_ns = thr1.get(main_tid, 0) - thr0.get(main_tid, 0)
        rec = dict(
            mode=mode, requests=n, errors=counter[1], wall_s=wall, rps=n / wall,
            cpu_us_per_req=(cpu1 - cpu0) / n * 1e6,
            cpu_us_per_req_schedstat=(ns1 - ns0) / n / 1e3,
            main_thread_us_per_req=main_ns / n / 1e3,
            other_threads_us_per_req=(sums(thr1) - sums(thr0) - main_ns) / n / 1e3,
            cpu_us_per_req_incl_tail=(cpu2 - cpu0) / n * 1e6,
            p50_ms=lat[len(lat) // 2] * 1e3, p99_ms=lat[int(len(lat) * 0.99)] * 1e3,
            delivered_spans=delivered, spans_per_req_expected=(1 + 2 + a.children) if mode != "plain" else 0,
        )
        return rec
    finally:
        proc.terminate()
        try:
            proc.wait(15)
        except subprocess.TimeoutExpired:
            proc.kill()
        lsock.close()


def render(records: list[dict], modes: list[str], a) -> str:
    def v(mode, key):
        return [r[key] for r in records if r["mode"] == mode]

    rows = []
    for m in modes:
        if not v(m, "rps"):
            continue
        exp = [r["delivered_spans"] / (r["requests"] * r["spans_per_req_expected"]) for r in records if r["mode"] == m and r["spans_per_req_expected"]]
        rows.append([
            m, C.fmt_stat(v(m, "rps"), 0), C.fmt_stat(v(m, "cpu_us_per_req"), 1), C.fmt_stat(v(m, "main_thread_us_per_req"), 1), C.fmt_stat(v(m, "other_threads_us_per_req"), 1),
            C.fmt_stat(v(m, "p50_ms"), 2), C.fmt_stat(v(m, "p99_ms"), 2), (f"{min(exp):.3f}" if exp else "-"),
        ])
    head = ["mode", "req/s", "server CPU µs/req (all threads)", "main thread µs/req", "other threads µs/req", "p50 ms", "p99 ms", "spans delivered / expected"]
    out = C.md_table(head, rows) + f"\n\nmedian (min..max) over {a.reps} reps x {a.seconds}s (+{a.warmup}s warm-up), {a.conns} keep-alive connections, {a.children} child spans/request, activation={a.activation}; server cores 20-21, client 22, sink 23"
    if "plain" in modes:
        base = statistics.median(v("plain", "cpu_us_per_req"))
        extra = [[m, f"{statistics.median(v(m, 'cpu_us_per_req')) - base:.1f}", f"{statistics.median(v(m, 'cpu_us_per_req')) / base:.2f}x"] for m in modes if m != "plain" and v(m, "cpu_us_per_req")]
        out += "\n\noverhead vs plain (median):\n\n" + C.md_table(["mode", "extra server CPU µs/req", "CPU ratio"], extra)
    return out


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--reps", type=int, default=5)
    ap.add_argument("--seconds", type=float, default=10)
    ap.add_argument("--warmup", type=float, default=3)
    ap.add_argument("--conns", type=int, default=8)
    ap.add_argument("--children", type=int, default=5)
    ap.add_argument("--modes", default="plain,stock,rustotel")
    ap.add_argument("--activation", default="explicit", choices=["explicit", "auto"])
    ap.add_argument("--loop", default="auto")
    ap.add_argument("--out", default=str(C.HERE / "results" / "http.json"))
    a = ap.parse_args()
    lock = C.take_lock()  # noqa: F841
    C.pin_self(C.CORE_CLIENT)
    modes = a.modes.split(",")
    if "rustotel" in modes:
        r = subprocess.run([C.VENV_PY, "-c", "import rustotel"], env=C.bench_env("http://127.0.0.1:1"), capture_output=True, text=True)
        if r.returncode:
            print(f"SKIP rustotel: {r.stderr.strip().splitlines()[-1] if r.stderr.strip() else 'import failed'}", file=sys.stderr)
            modes.remove("rustotel")
    records = []
    with C.SinkProc() as sink:
        for rep in range(a.reps):
            for m in modes:
                rec = one_run(m, a, sink)
                rec["rep"] = rep
                records.append(rec)
                print(f"rep {rep + 1}/{a.reps} {m}: {rec['rps']:.0f} req/s, {rec['cpu_us_per_req']:.0f} us cpu/req, errors={rec['errors']}", file=sys.stderr, flush=True)
    os.makedirs(os.path.dirname(a.out), exist_ok=True)
    with open(a.out, "w") as f:
        json.dump(dict(host=C.host_info(), args=C.run_args(a), records=records), f, indent=1)
    print(render(records, modes, a))
    return 0


if __name__ == "__main__":
    sys.exit(main())
