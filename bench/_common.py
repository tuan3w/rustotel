# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""Shared helpers for the human-facing benchmarks: lock, pinning, sink process, /proc CPU accounting, tables."""
from __future__ import annotations

import fcntl
import json
import os
import platform
import re
import statistics
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent
VENV_PY = os.environ.get("BENCH_PYTHON", sys.executable)
PYDIR = os.environ.get("ROTEL_PYDIR", str(REPO / "python"))  # dir holding the `rustotel` package (+ _native.abi3.so)
LOCK = "/tmp/bench.lock"
CORES_APP = "20,21"  # process under test
CORE_CLIENT = "22"  # load generator / orchestrator
CORE_SINK = "23"  # OTLP sink
CLK_TCK = os.sysconf("SC_CLK_TCK")


def take_lock():
    """Blocking exclusive flock on /tmp/bench.lock (same lock `flock /tmp/bench.lock <cmd>` uses). Keep the fd open."""
    f = open(LOCK, "w")
    t0 = time.time()
    fcntl.flock(f, fcntl.LOCK_EX)
    if time.time() - t0 > 1:
        print(f"(waited {time.time() - t0:.0f}s for {LOCK})", file=sys.stderr)
    return f


def pin_self(core: str) -> None:
    os.sched_setaffinity(0, {int(c) for c in core.split(",")})


def bench_env(sink_endpoint: str, extra: dict[str, str] | None = None, rust: bool = True) -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if not re.match(r"^(OTEL_|PYTHONPATH$)", k)}
    env.update(
        # stock/plain runs must not see the rustotel dist-info: its opentelemetry_configurator entry point would be picked up
        PYTHONPATH=f"{PYDIR}:{REPO / 'tests/parity'}" if rust else str(REPO / "tests/parity"),
        PYTHONDONTWRITEBYTECODE="1",
        TMPDIR="/tmp",
        OTEL_EXPORTER_OTLP_TRACES_ENDPOINT=f"{sink_endpoint}/v1/traces",
        OTEL_TRACES_EXPORTER="otlp",
        OTEL_EXPORTER_OTLP_PROTOCOL="http/protobuf",
        OTEL_METRICS_EXPORTER="none",
        OTEL_LOGS_EXPORTER="none",
        OTEL_SERVICE_NAME="bench",
        # big queue: neither SDK may drop spans, otherwise the exporter CPU/span is understated
        OTEL_BSP_MAX_QUEUE_SIZE="262144",
        OTEL_BSP_SCHEDULE_DELAY="1000",
    )
    if extra:
        env.update(extra)
    return env


class SinkProc:
    """tests/parity/sink.py in its own process pinned to CORE_SINK."""

    def __enter__(self):
        self.p = subprocess.Popen(
            ["taskset", "-c", CORE_SINK, VENV_PY, str(REPO / "tests/parity/sink.py"), "0"],
            stdout=subprocess.PIPE, text=True, env={**os.environ, "PYTHONPATH": str(REPO / "tests/parity"), "PYTHONDONTWRITEBYTECODE": "1"},
        )
        line = self.p.stdout.readline()
        self.port = int(line.split()[-1])
        self.endpoint = f"http://127.0.0.1:{self.port}"
        return self

    def stats(self, reset: bool = False) -> dict:
        with urllib.request.urlopen(f"{self.endpoint}/stats" + ("?reset" if reset else ""), timeout=10) as r:
            return json.loads(r.read())

    def __exit__(self, *a):
        self.p.terminate()
        self.p.wait(10)


def read_schedstat(pid: int | str = "self") -> dict[int, int]:
    """tid -> on-cpu nanoseconds (/proc/<pid>/task/<tid>/schedstat field 1; user+system)."""
    out = {}
    for tid in os.listdir(f"/proc/{pid}/task"):
        try:
            with open(f"/proc/{pid}/task/{tid}/schedstat") as f:
                out[int(tid)] = int(f.read().split()[0])
        except (FileNotFoundError, ProcessLookupError):
            pass
    return out


def proc_cpu_seconds(pid: int) -> float:
    """utime+stime of the whole process (all threads, incl. exited ones) from /proc/<pid>/stat."""
    with open(f"/proc/{pid}/stat") as f:
        data = f.read()
    fields = data[data.rindex(")") + 2 :].split()
    return (int(fields[11]) + int(fields[12])) / CLK_TCK  # utime, stime


def proc_cpu_ns_precise(pid: int) -> float:
    """Sum of per-thread schedstat for live threads (ns resolution); complements the 10 ms tick of /proc/stat."""
    return float(sum(read_schedstat(pid).values()))


def host_info() -> dict:
    rev = subprocess.run(["git", "-C", str(REPO), "rev-parse", "--short", "HEAD"], capture_output=True, text=True).stdout.strip()
    model = ""
    try:
        model = next(l.split(":", 1)[1].strip() for l in open("/proc/cpuinfo") if l.startswith("model name"))
    except StopIteration:
        pass
    py = subprocess.run([VENV_PY, "-c", "import sys,opentelemetry.sdk.version as v;print(sys.version.split()[0], v.__version__)"], capture_output=True, text=True).stdout.split()
    return {"git": rev, "cpu": model, "kernel": platform.release(), "python": py[0] if py else "", "otel_sdk": py[1] if len(py) > 1 else "", "cores": {"app": CORES_APP, "client": CORE_CLIENT, "sink": CORE_SINK}}


def run_args(args) -> dict:
    """The command line of a run for the results file, without the output path."""
    return {k: v for k, v in vars(args).items() if k != "out"}


def fmt_stat(vals: list[float], digits: int = 1) -> str:
    if not vals:
        return "n/a"
    med = statistics.median(vals)
    return f"{med:.{digits}f} ({min(vals):.{digits}f}..{max(vals):.{digits}f})"


def md_table(header: list[str], rows: list[list[str]]) -> str:
    out = ["| " + " | ".join(header) + " |", "|" + "|".join("---" for _ in header) + "|"]
    out += ["| " + " | ".join(r) + " |" for r in rows]
    return "\n".join(out)
