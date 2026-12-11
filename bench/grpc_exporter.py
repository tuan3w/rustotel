# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""OTLP exporter cost per 512-span batch: stock gRPC vs rustotel gRPC vs rustotel HTTP/protobuf.

    python bench/grpc_exporter.py [--reps 5] [--batches 200] [--out /tmp/grpc-perf-result.md]

(takes /tmp/bench.lock itself). Each batch is 512 spans with 5 attributes; every run is measured after a
warm-up, under glibc malloc (LD_PRELOAD unset) and under jemalloc (LD_PRELOAD set explicitly, --jemalloc).

* exporter CPU: on-cpu ns (/proc/self/task/*/schedstat) of every thread of the client process except the
  span-producing main thread. Stock: the calling thread of OTLPSpanExporter.export() (its own thread time)
  plus the grpc core background threads. rustotel: the native batch worker, which encodes and sends;
  the main thread creates 512 spans (which wakes the worker) and sleeps until the batch is exported.
* request bytes: client-to-server TCP bytes counted by a loopback proxy in front of the sink, per batch
  in steady state (the connection set-up is before the counters are reset).
* the sinks (grpcio TraceService / tests/parity/sink.py), the proxy and the client sit on separate cores.

Producer-path check against another build (span start/end/attribute cost, unchanged by the exporter):

    ROTEL_PYDIR=<dir with rustotel + _native.abi3.so of the base build> python bench/micro.py --sides rustotel --cases bare,attrs5
"""
from __future__ import annotations

import argparse
import json
import os
import socket
import statistics
import subprocess
import sys
import threading
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import _common as C  # noqa: E402

SPANS = 512
SIDES = ["stock-grpc", "rustotel-grpc", "rustotel-http"]
JEMALLOC = "/usr/lib/x86_64-linux-gnu/libjemalloc.so.2"


# --------------------------------------------------------------------------------------- sink and proxy
def grpc_sink() -> None:
    """Minimal TraceService on stdout "PORT n"; a line on stdin ("reset" or anything) prints and zeroes the counters."""
    from concurrent import futures

    import grpc
    from opentelemetry.proto.collector.trace.v1 import trace_service_pb2 as pb

    lock = threading.Lock()
    counts = dict(requests=0, spans=0)

    def export(request_bytes, context):
        request = pb.ExportTraceServiceRequest.FromString(request_bytes)
        n = sum(len(ss.spans) for rs in request.resource_spans for ss in rs.scope_spans)
        with lock:
            counts["requests"] += 1
            counts["spans"] += n
        return pb.ExportTraceServiceResponse().SerializeToString()

    handler = grpc.method_handlers_generic_handler(
        "opentelemetry.proto.collector.trace.v1.TraceService", {"Export": grpc.unary_unary_rpc_method_handler(export)}
    )
    server = grpc.server(futures.ThreadPoolExecutor(max_workers=2))
    server.add_generic_rpc_handlers((handler,))
    port = server.add_insecure_port("127.0.0.1:0")
    server.start()
    print(f"PORT {port}", flush=True)
    for _ in sys.stdin:
        with lock:
            print(json.dumps(counts), flush=True)
            counts.update(requests=0, spans=0)


class GrpcSinkProc:
    def __enter__(self):
        env = {**os.environ, "PYTHONPATH": str(C.REPO / "tests/parity"), "PYTHONDONTWRITEBYTECODE": "1"}
        self.p = subprocess.Popen(
            ["taskset", "-c", C.CORE_SINK, C.VENV_PY, __file__, "--grpc-sink"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=env
        )
        self.port = int(self.p.stdout.readline().split()[-1])
        return self

    def stats(self, reset: bool = False) -> dict:
        self.p.stdin.write("\n")
        self.p.stdin.flush()
        return json.loads(self.p.stdout.readline())

    def __exit__(self, *a):
        self.p.terminate()
        self.p.wait(10)


class CountingProxy:
    """127.0.0.1 TCP forwarder that counts the bytes the client sends."""

    def __init__(self, upstream_port: int) -> None:
        self.upstream = upstream_port
        self.sent = 0
        self.lock = threading.Lock()
        self.srv = socket.socket()
        self.srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.srv.bind(("127.0.0.1", 0))
        self.srv.listen(16)
        self.port = self.srv.getsockname()[1]
        threading.Thread(target=self._accept, daemon=True).start()

    def reset(self) -> int:
        with self.lock:
            sent, self.sent = self.sent, 0
        return sent

    def _accept(self) -> None:
        while True:
            client, _ = self.srv.accept()
            up = socket.create_connection(("127.0.0.1", self.upstream))
            for s in (client, up):
                s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            threading.Thread(target=self._pump, args=(client, up, True), daemon=True).start()
            threading.Thread(target=self._pump, args=(up, client, False), daemon=True).start()

    def _pump(self, src: socket.socket, dst: socket.socket, count: bool) -> None:
        try:
            while data := src.recv(1 << 16):
                dst.sendall(data)
                if count:
                    with self.lock:
                        self.sent += len(data)
        except OSError:
            pass
        finally:
            for s in (src, dst):
                try:
                    s.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass


# --------------------------------------------------------------------------------------- client side
def emit(tracer) -> None:
    for _ in range(SPANS):
        s = tracer.start_span("attrs5")
        s.set_attribute("http.method", "GET")
        s.set_attribute("http.status_code", 200)
        s.set_attribute("ratio", 0.5)
        s.set_attribute("cached", True)
        s.set_attribute("http.route", "/items/{id}")
        s.end()


def worker(side: str, port: int, batches: int, warmup: int) -> None:
    main_tid = os.getpid()
    if side == "stock-grpc":
        from opentelemetry.exporter.otlp.proto.grpc.trace_exporter import OTLPSpanExporter
        from opentelemetry.sdk.trace import TracerProvider
        from opentelemetry.sdk.trace.export import SimpleSpanProcessor
        from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter

        memory = InMemorySpanExporter()
        provider = TracerProvider(shutdown_on_exit=False)
        provider.add_span_processor(SimpleSpanProcessor(memory))
        emit(provider.get_tracer("bench", "1.0"))
        spans = memory.get_finished_spans()
        exporter = OTLPSpanExporter(endpoint=f"127.0.0.1:{port}", insecure=True)

        def step() -> int:
            t0 = time.thread_time_ns()
            exporter.export(spans)
            return time.thread_time_ns() - t0

        close = exporter.shutdown
    else:
        import rustotel
        from rustotel.export import NativeBatchSpanProcessor, OTLPSpanExporter

        if side == "rustotel-grpc":
            exporter = OTLPSpanExporter(endpoint=f"http://127.0.0.1:{port}", protocol="grpc", insecure=True)
        else:
            exporter = OTLPSpanExporter(endpoint=f"http://127.0.0.1:{port}/v1/traces", protocol="http/protobuf")
        provider = rustotel.TracerProvider(shutdown_on_exit=False)
        provider.add_span_processor(NativeBatchSpanProcessor(exporter, max_queue_size=1 << 16, max_export_batch_size=SPANS, schedule_delay_millis=60000))
        tracer = provider.get_tracer("bench", "1.0")

        exported = [0]

        def step() -> int:
            emit(tracer)
            exported[0] += SPANS
            while provider.stats()["exported"] < exported[0]:
                time.sleep(0.0001)
            return 0

        close = provider.shutdown

    for _ in range(warmup):
        step()
    print("WARM", flush=True)
    sys.stdin.readline()
    before = C.read_schedstat()
    caller_ns = 0
    for _ in range(batches):
        caller_ns += step()
    after = C.read_schedstat()
    delta = {t: after[t] - before.get(t, 0) for t in after}
    if side == "stock-grpc":
        exporter_ns = caller_ns + sum(v for t, v in delta.items() if t != main_tid)
    else:
        exporter_ns = sum(v for t, v in delta.items() if t != main_tid)
    print(json.dumps(dict(exporter_ns=exporter_ns, threads=sum(1 for t, v in delta.items() if t != main_tid and v))), flush=True)
    sys.stdin.readline()
    close()


# --------------------------------------------------------------------------------------- orchestrator
def run_one(side: str, alloc: str, jemalloc: str, endpoint_port: int, proxy: CountingProxy, sink, batches: int, warmup: int) -> dict:
    env = C.bench_env("http://127.0.0.1:1", rust=side != "stock-grpc")
    env.pop("LD_PRELOAD", None)
    if alloc == "jemalloc":
        env["LD_PRELOAD"] = jemalloc
    cmd = ["taskset", "-c", C.CORES_APP, C.VENV_PY, __file__, "--worker", side, str(endpoint_port), str(batches), str(warmup)]
    p = subprocess.Popen(cmd, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    try:
        if p.stdout.readline().strip() != "WARM":
            raise RuntimeError(f"{side} worker failed to warm up")
        time.sleep(0.2)
        proxy.reset()
        sink.stats(reset=True)
        p.stdin.write("\n")
        p.stdin.flush()
        result = json.loads(p.stdout.readline())
        time.sleep(0.2)
        sent = proxy.reset()
        got = sink.stats()
        p.stdin.write("\n")
        p.stdin.flush()
        p.wait(30)
    finally:
        if p.poll() is None:
            p.kill()
    ok = got["requests"] == batches and got["spans"] == batches * SPANS
    return dict(
        side=side,
        alloc=alloc,
        cpu_us_batch=result["exporter_ns"] / 1e3 / batches,
        bytes_batch=sent / batches,
        threads=result["threads"],
        delivered_ok=ok,
        requests=got["requests"],
        spans=got["spans"],
    )


def render(raw: list[dict], allocs: list[str], reps: int, batches: int) -> str:
    def med(alloc, side, key):
        return [r[key] for r in raw if r["alloc"] == alloc and r["side"] == side]

    header = ["allocator", "exporter", "CPU µs/batch", "CPU µs/span", "vs stock CPU", "wire bytes/batch", "wire bytes/span", "vs stock bytes", "delivered"]
    rows = []
    for alloc in allocs:
        base_cpu = statistics.median(med(alloc, "stock-grpc", "cpu_us_batch"))
        base_bytes = statistics.median(med(alloc, "stock-grpc", "bytes_batch"))
        for side in SIDES:
            cpu, wire = med(alloc, side, "cpu_us_batch"), med(alloc, side, "bytes_batch")
            ok = all(r["delivered_ok"] for r in raw if r["alloc"] == alloc and r["side"] == side)
            rows.append(
                [
                    alloc,
                    side,
                    C.fmt_stat(cpu, 1),
                    f"{statistics.median(cpu) / SPANS:.3f}",
                    f"{statistics.median(cpu) / base_cpu:.2f}x",
                    C.fmt_stat(wire, 0),
                    f"{statistics.median(wire) / SPANS:.1f}",
                    f"{statistics.median(wire) / base_bytes:.3f}x",
                    "ok" if ok else "MISSING",
                ]
            )
    note = f"{SPANS}-span batches with 5 attributes per span, {batches} batches per run after warm-up, median (min..max) of {reps} runs; no compression"
    return C.md_table(header, rows) + "\n\n" + note


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--worker", nargs=4, metavar=("SIDE", "PORT", "BATCHES", "WARMUP"))
    ap.add_argument("--grpc-sink", action="store_true")
    ap.add_argument("--reps", type=int, default=5)
    ap.add_argument("--batches", type=int, default=200)
    ap.add_argument("--warmup", type=int, default=30)
    ap.add_argument("--jemalloc", default=JEMALLOC)
    ap.add_argument("--allocs", default="glibc,jemalloc")
    ap.add_argument("--out", default=str(C.HERE / "results" / "grpc_exporter.md"))
    a = ap.parse_args()
    if a.grpc_sink:
        grpc_sink()
        return 0
    if a.worker:
        side, port, batches, warmup = a.worker
        worker(side, int(port), int(batches), int(warmup))
        return 0

    lock = C.take_lock()  # noqa: F841 (held until exit)
    C.pin_self(C.CORE_CLIENT)
    allocs = a.allocs.split(",")
    raw = []
    with GrpcSinkProc() as grpc_sink_proc, C.SinkProc() as http_sink:
        grpc_proxy, http_proxy = CountingProxy(grpc_sink_proc.port), CountingProxy(http_sink.port)
        for alloc in allocs:
            for rep in range(a.reps):
                for side in SIDES:
                    proxy, sink = (http_proxy, http_sink) if side == "rustotel-http" else (grpc_proxy, grpc_sink_proc)
                    r = run_one(side, alloc, a.jemalloc, proxy.port, proxy, sink, a.batches, a.warmup)
                    r["rep"] = rep
                    raw.append(r)
                    print(f"{alloc} rep {rep + 1}/{a.reps} {side}: {r['cpu_us_batch']:.1f} µs/batch, {r['bytes_batch']:.0f} B/batch", file=sys.stderr, flush=True)
    table = render(raw, allocs, a.reps, a.batches)
    os.makedirs(os.path.dirname(a.out), exist_ok=True)
    with open(a.out, "w") as f:
        f.write(table + "\n")
    with open(os.path.splitext(a.out)[0] + ".json", "w") as f:
        json.dump(dict(host=C.host_info(), args=C.run_args(a), records=raw), f, indent=1)
    print(table)
    return 0


if __name__ == "__main__":
    sys.exit(main())
