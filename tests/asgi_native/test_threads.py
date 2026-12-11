# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: adapted to rustotel.
"""Threads, each with its own event loop, calling one instrumented app at the same time.

The native code must never wait for a lock while holding the GIL: a thread that owned a lock and
then ran Python code (which can switch threads) would block every other thread that waits for the
lock with the GIL held. The scenario ran in a subprocess because the failure is a hang: it is
bounded by a watchdog that dumps the stacks and kills the process.
"""

import subprocess
import sys
from pathlib import Path

import pytest

SCRIPT = Path(__file__).with_name("threads_script.py")


@pytest.mark.parametrize("run", range(6))
def test_threads_with_their_own_event_loops_share_an_app(run):
    done = subprocess.run(
        [sys.executable, str(SCRIPT), "250"], capture_output=True, text=True, timeout=120
    )
    assert done.returncode == 0 and done.stdout.strip() == "done", done.stderr[-3000:]
