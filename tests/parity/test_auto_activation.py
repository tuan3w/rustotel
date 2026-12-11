# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""`opentelemetry-instrument` activation matrix with the rustotel dist-info visible on sys.path."""
from __future__ import annotations

import subprocess
from pathlib import Path

import harness
import pytest

VENV_BIN = Path(harness.VENV_PY).parent
PROBE = "from opentelemetry import trace; print('PROVIDER', type(trace.get_tracer_provider()).__module__.split('.')[0])"


def probe(extra: dict[str, str]) -> tuple[str, str]:
    harness.require_rust()
    env = harness.base_env({"OTEL_METRICS_EXPORTER": "none", "OTEL_LOGS_EXPORTER": "none", "OTEL_TRACES_EXPORTER": "otlp", "OTEL_EXPORTER_OTLP_ENDPOINT": "http://127.0.0.1:9", "OTEL_EXPORTER_OTLP_PROTOCOL": "http/protobuf", **extra})
    env["PATH"] = f"{VENV_BIN}:{env.get('PATH', '')}"
    r = subprocess.run([str(VENV_BIN / "opentelemetry-instrument"), harness.VENV_PY, "-c", PROBE], env=env, capture_output=True, text=True, timeout=60)
    line = next((l for l in r.stdout.splitlines() if l.startswith("PROVIDER")), "")
    return line, r.stderr


def test_unset_env_keeps_stock_provider():
    line, err = probe({})
    assert line == "PROVIDER opentelemetry", (line, err[-500:])


def test_configurator_env_selects_rustotel():
    line, err = probe({"OTEL_PYTHON_CONFIGURATOR": "rustotel", "OTEL_PYTHON_TRACER_PROVIDER": "rustotel"})
    assert line == "PROVIDER rustotel", (line, err[-500:])


def test_default_distro_protocol_is_grpc_and_served_natively_without_the_protocol_env():
    """The distro defaults OTEL_EXPORTER_OTLP_PROTOCOL to grpc: rustotel serves it, no fallback."""
    harness.require_rust()
    env = harness.base_env({"OTEL_PYTHON_CONFIGURATOR": "rustotel", "OTEL_METRICS_EXPORTER": "none", "OTEL_LOGS_EXPORTER": "none", "OTEL_EXPORTER_OTLP_ENDPOINT": "http://127.0.0.1:9"})
    env["PATH"] = f"{VENV_BIN}:{env.get('PATH', '')}"
    r = subprocess.run([str(VENV_BIN / "opentelemetry-instrument"), harness.VENV_PY, "-c", PROBE], env=env, capture_output=True, text=True, timeout=60)
    assert "PROVIDER rustotel" in r.stdout and "falling back" not in r.stderr, (r.stdout, r.stderr[-500:])


def test_configurator_with_grpc_over_tls_falls_back_to_stock():
    """Anything the native exporter cannot do must fall back to the stock provider, not silently lose spans."""
    line, err = probe({"OTEL_PYTHON_CONFIGURATOR": "rustotel", "OTEL_EXPORTER_OTLP_PROTOCOL": "grpc", "OTEL_EXPORTER_OTLP_ENDPOINT": "https://127.0.0.1:9"})
    assert line == "PROVIDER opentelemetry", (line, err[-500:])


def test_configurator_with_console_exporter_falls_back_to_stock():
    line, err = probe({"OTEL_PYTHON_CONFIGURATOR": "rustotel", "OTEL_TRACES_EXPORTER": "console"})
    assert line == "PROVIDER opentelemetry", (line, err[-500:])
