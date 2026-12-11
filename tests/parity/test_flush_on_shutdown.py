"""rustotel.flush_on_shutdown under the production command `opentelemetry-instrument uvicorn app:app` (60 s schedule delay).

uvicorn handles SIGTERM, shuts down gracefully (lifespan shutdown included) and then re-raises the signal, so
`atexit` never runs. Without the wrapper the queued tail is lost; with it the lifespan-shutdown flush exports it."""
from __future__ import annotations

import signal

from test_grpc_e2e import N_REQUESTS, _all_spans, run_side

WRAPPED = "fastapi_app_flush:app"


def test_unwrapped_sigterm_loses_the_tail():
    full, lost = run_side("rustotel", "sigint"), run_side("rustotel", "sigterm-noflush")
    assert lost["returncode"] == -signal.SIGTERM, lost["returncode"]
    assert len(_all_spans(lost["run"])) < len(_all_spans(full["run"]))


def test_flush_on_shutdown_delivers_every_span_under_sigterm():
    full, kept = run_side("rustotel", "sigint"), run_side("rustotel", "sigterm-noflush", WRAPPED)
    assert kept["returncode"] == -signal.SIGTERM, (kept["returncode"], kept["output"][-3000:])  # still dies by the re-raised signal
    assert "Finished server process" in kept["output"], kept["output"][-3000:]
    spans = _all_spans(kept["run"])
    assert len([sp for sp in spans if sp["kind"] == "SERVER"]) == N_REQUESTS
    assert len(spans) == len(_all_spans(full["run"]))
    assert len({sp["span_id"] for sp in spans}) == len(spans), "duplicate span ids"
