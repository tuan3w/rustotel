# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""Real (offline-capable) instrumentations: stock SDK vs rustotel, decoded OTLP compared."""
from __future__ import annotations

import harness
import pytest
import scenarios_instr  # noqa: F401  (registers INSTR)
from harness import assert_same
from scenarios import INSTR

NAMES = sorted(INSTR)


def run(side: str, name: str) -> harness.Run:
    if side == "rustotel":
        harness.require_rust()
    return harness.cached_run(side, INSTR[name])


@pytest.mark.parametrize("name", NAMES)
def test_runs_cleanly_and_exports(name):
    for side in ("stock", "rustotel"):
        r = run(side, name)
        assert "error" not in r.result, f"{side}: {r.result.get('error')}"
        assert r.result.get("flush") is True
        assert r.spans(), f"{side}: nothing exported"
        exp = INSTR[name].expect_spans
        if exp is not None:
            assert len(r.spans()) == exp, f"{side}: {len(r.spans())} spans, expected {exp}"


@pytest.mark.parametrize("name", NAMES)
def test_instrumentation_shape_parity(name):
    s, r = run("stock", name), run("rustotel", name)
    assert_same(harness.normalise_run(s), harness.normalise_run(r), "normalised OTLP spans")


@pytest.mark.parametrize("name", NAMES)
def test_instrumentation_observations_and_logs_parity(name):
    s, r = run("stock", name), run("rustotel", name)
    assert_same(s.result.get("obs"), r.result.get("obs"), "observations")
    assert_same(harness.norm_logs(s.result["logs"]), harness.norm_logs(r.result["logs"]), "WARNING+ logs")
