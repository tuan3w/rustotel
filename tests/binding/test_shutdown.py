"""Tests of the rustotel Python bindings at interpreter exit (not ported from upstream)."""

import os
import subprocess
import sys
import textwrap

# `_mark_shutdown` is irreversible, so it runs in a child process.
_WORKER_LOGS_WHILE_SHUTDOWN_IS_MARKED = textwrap.dedent(
    """
    import logging
    import threading
    import time

    import rustotel
    from rustotel import _native, export


    class SlowHandler(logging.Handler):
        \"\"\"Blocks the first record logged by a thread that is not the main one.\"\"\"

        def __init__(self):
            super().__init__()
            self.entered = threading.Event()
            self.finished_at = None

        def emit(self, record):
            if threading.current_thread() is threading.main_thread() or self.entered.is_set():
                return
            self.entered.set()
            time.sleep(0.6)
            self.finished_at = time.monotonic()


    handler = SlowHandler()
    logging.getLogger().addHandler(handler)
    logging.getLogger().setLevel(logging.DEBUG)

    provider = rustotel.TracerProvider(shutdown_on_exit=False)
    exporter = export.OTLPSpanExporter(endpoint="http://127.0.0.1:1/v1/traces", timeout=1)
    provider.add_span_processor(export.BatchSpanProcessor(exporter, schedule_delay_millis=10))
    provider.get_tracer("t").start_span("s").end()

    assert handler.entered.wait(10), "the batch worker never logged"
    _native._mark_shutdown()
    returned_at = time.monotonic()
    assert handler.finished_at is not None, "_mark_shutdown returned during the worker's log call"
    assert handler.finished_at <= returned_at
    print("ok")
    """
)


def test_mark_shutdown_waits_for_a_worker_thread_inside_logging():
    env = {**os.environ, "PYTHONPATH": os.pathsep.join(sys.path)}
    out = subprocess.run(
        [sys.executable, "-c", _WORKER_LOGS_WHILE_SHUTDOWN_IS_MARKED],
        capture_output=True,
        text=True,
        env=env,
        timeout=60,
    )
    assert out.stdout.strip() == "ok", out.stderr
