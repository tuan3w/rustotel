"""The native gRPC exporter across ``fork`` and under the simple processor (subprocesses: they
fork and own global state). The sink is the grpcio server of the Rust interop tests."""

import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
SINK = ROOT / "crates" / "rustotel-otlp" / "tests" / "grpc_interop" / "grpc_server.py"
ENV = dict(os.environ, PYTHONPATH=str(ROOT / "python"), PYTHONDONTWRITEBYTECODE="1")

FORK_SCRIPT = """
import os, sys, time
import rustotel

p = rustotel.TracerProvider(shutdown_on_exit=False)
p.add_otlp_exporter(endpoint=sys.argv[1], protocol="grpc", timeout=10, schedule_delay_millis=50)
tracer = p.get_tracer("t")
tracer.start_span("parent").end()
time.sleep(0.4)  # the export of "parent" is now in flight: the sink holds it for a while
pid = os.fork()
if pid == 0:
    tracer.start_span("child").end()
    os._exit(0 if p.force_flush(8000) else 3)
_, status = os.waitpid(pid, 0)
p.force_flush(8000)
sys.exit(os.waitstatus_to_exitcode(status))
"""

GIL_SCRIPT = """
import sys, threading, time
import rustotel

p = rustotel.TracerProvider(shutdown_on_exit=False)
p.add_span_processor(rustotel.export.SimpleSpanProcessor(
    rustotel.export.OTLPSpanExporter(endpoint=sys.argv[1], protocol="grpc", timeout=10)))
ticks = [0]
stop = threading.Event()

def tick():
    while not stop.is_set():
        ticks[0] += 1
        time.sleep(0.001)

threading.Thread(target=tick, daemon=True).start()
time.sleep(0.05)
before = ticks[0]
start = time.monotonic()
p.get_tracer("t").start_span("slow").end()  # the sink answers after a second
elapsed = time.monotonic() - start
stop.set()
print(elapsed, ticks[0] - before)
"""


class Sink:
    def __init__(self, directory):
        self.directory = Path(directory)
        self.process = subprocess.Popen(
            [sys.executable, str(SINK), str(directory), "0"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
        )
        self.port = int(self.process.stdout.readline().split()[1])
        self.url = f"http://127.0.0.1:{self.port}"

    def behave(self, **behaviour):
        self.process.stdin.write(json.dumps({"default": behaviour}) + "\n")
        self.process.stdin.flush()

    def spans(self):
        names = []
        for record in sorted(self.directory.glob("*.txt")):
            names += [line.split("\t")[1] for line in record.read_text().splitlines() if line.startswith("span\t")]
        return names

    def close(self):
        self.process.kill()
        self.process.wait()


@pytest.fixture
def sink():
    with tempfile.TemporaryDirectory() as directory:
        sink = Sink(directory)
        yield sink
        sink.close()


def test_a_forked_child_exports_over_its_own_connection(sink):
    sink.behave(sleep=1.5)
    out = subprocess.run([sys.executable, "-c", FORK_SCRIPT, sink.url], env=ENV, capture_output=True, text=True, timeout=60)
    assert out.returncode == 0, out.stderr
    deadline = time.monotonic() + 10
    while sorted(sink.spans()) != ["child", "parent"] and time.monotonic() < deadline:
        time.sleep(0.05)
    assert sorted(sink.spans()) == ["child", "parent"], out.stderr


def test_the_simple_processor_does_not_hold_the_gil_while_it_waits_for_the_sink(sink):
    sink.behave(sleep=1.0)
    out = subprocess.run([sys.executable, "-c", GIL_SCRIPT, sink.url], env=ENV, capture_output=True, text=True, timeout=60)
    assert out.returncode == 0, out.stderr
    elapsed, ticks = (float(x) for x in out.stdout.split())
    assert elapsed >= 0.9
    assert ticks > 200, f"another thread ran only {ticks} times in {elapsed:.2f}s: the GIL was held"
