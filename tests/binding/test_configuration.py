# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""Entry points, configurator and install() (run in subprocesses: they set global state)."""

import os
import subprocess
import sys
from pathlib import Path

import pytest

PYTHON_DIR = str(Path(__file__).resolve().parents[2] / "python")
VENV_BIN = Path(sys.executable).parent
INSTRUMENT = str(VENV_BIN / "opentelemetry-instrument")

PROBE = (
    "from opentelemetry import trace\n"
    "p = trace.get_tracer_provider()\n"
    "print(type(p).__module__ + '.' + type(p).__name__)\n"
)

BASE = {
    "OTEL_METRICS_EXPORTER": "none",
    "OTEL_LOGS_EXPORTER": "none",
    "OTEL_EXPORTER_OTLP_ENDPOINT": "http://127.0.0.1:1",
}


def run(args, **env_extra):
    env = dict(os.environ, PYTHONPATH=PYTHON_DIR, PYTHONDONTWRITEBYTECODE="1", **BASE)
    for k in [k for k in env if k.startswith("OTEL_PYTHON") or k in ("OTEL_TRACES_SAMPLER_ARG", "OTEL_TRACES_EXPORTER")]:
        del env[k]
    env.update(env_extra)
    return subprocess.run(args, capture_output=True, text=True, env=env, timeout=60)


def instrument(**env):
    return run([INSTRUMENT, sys.executable, "-c", PROBE], **env)


def test_entry_points_discoverable_from_pythonpath():
    out = run([
        sys.executable,
        "-c",
        "from importlib.metadata import entry_points as e;"
        "print([x.value for x in e(group='opentelemetry_configurator') if x.name=='rustotel'],"
        "[x.value for x in e(group='opentelemetry_tracer_provider') if x.name=='rustotel'])",
    ])
    assert "rustotel.configurator:RustotelConfigurator" in out.stdout
    assert "rustotel._install:tracer_provider_factory" in out.stdout


def test_configurator_installs_native_provider():
    out = instrument(
        OTEL_PYTHON_CONFIGURATOR="rustotel",
        OTEL_TRACES_EXPORTER="otlp",
        OTEL_EXPORTER_OTLP_PROTOCOL="http/protobuf",
    )
    assert out.stdout.strip() == "rustotel.provider.TracerProvider", out.stderr


def test_stock_configurator_keeps_stock_provider():
    out = instrument(OTEL_TRACES_EXPORTER="none")
    assert out.stdout.strip() == "opentelemetry.sdk.trace.TracerProvider", out.stderr


@pytest.mark.parametrize("protocol", ["grpc", "http/protobuf", None])
def test_configurator_installs_native_provider_for_every_served_protocol(protocol):
    # no protocol is the SDK default, which is gRPC
    env = {"OTEL_EXPORTER_OTLP_PROTOCOL": protocol} if protocol else {}
    out = instrument(OTEL_PYTHON_CONFIGURATOR="rustotel", OTEL_TRACES_EXPORTER="otlp", **env)
    assert out.stdout.strip() == "rustotel.provider.TracerProvider", out.stderr
    assert "falling back" not in out.stderr


@pytest.mark.parametrize(
    ("env", "reason"),
    [
        ({"OTEL_TRACES_EXPORTER": "console"}, "not natively supported"),
        ({"OTEL_EXPORTER_OTLP_PROTOCOL": "grpc", "OTEL_EXPORTER_OTLP_ENDPOINT": "https://127.0.0.1:1"}, "TLS"),
        ({"OTEL_EXPORTER_OTLP_PROTOCOL": "grpc", "OTEL_EXPORTER_OTLP_ENDPOINT": "127.0.0.1:1"}, "TLS"),
        ({"OTEL_EXPORTER_OTLP_PROTOCOL": "grpc", "OTEL_EXPORTER_OTLP_INSECURE": "false"}, "TLS"),
        ({"OTEL_EXPORTER_OTLP_PROTOCOL": "grpc", "OTEL_EXPORTER_OTLP_ENDPOINT": "unix:///tmp/x.sock", "OTEL_EXPORTER_OTLP_INSECURE": "true"}, "target syntax"),
        ({"OTEL_TRACES_EXPORTER": "otlp,otlp_proto_http", "OTEL_EXPORTER_OTLP_PROTOCOL": "grpc"}, "several"),
    ],
)
def test_configurator_falls_back_to_stock_with_warning(env, reason):
    env = {"OTEL_TRACES_EXPORTER": "otlp", **env}
    out = instrument(OTEL_PYTHON_CONFIGURATOR="rustotel", **env)
    assert out.stdout.strip() == "opentelemetry.sdk.trace.TracerProvider", out.stderr
    assert "falling back to the stock opentelemetry-sdk" in out.stderr
    assert reason in out.stderr


@pytest.mark.parametrize("env", [{"OTEL_PYTHON_ID_GENERATOR": "bogus"}])
def test_invalid_config_leaves_no_provider_like_stock(env):
    out = instrument(
        OTEL_PYTHON_CONFIGURATOR="rustotel",
        OTEL_TRACES_EXPORTER="otlp",
        OTEL_EXPORTER_OTLP_PROTOCOL="http/protobuf",
        **env,
    )
    assert out.stdout.strip().endswith("ProxyTracerProvider"), (out.stdout, out.stderr)


def test_entry_point_factory_never_raises():
    out = run(
        [
            sys.executable,
            "-c",
            "import rustotel._install as i;p=i.tracer_provider_factory();print(type(p).__name__)",
        ],
        OTEL_TRACES_EXPORTER="otlp",
        OTEL_BSP_MAX_QUEUE_SIZE="10",
        OTEL_BSP_MAX_EXPORT_BATCH_SIZE="1000",
    )
    assert out.stdout.strip() == "NoOpTracerProvider", out.stderr
    out = run(
        [sys.executable, "-c", "import rustotel._install as i;p=i.tracer_provider_factory();print(type(p).__name__)"],
        OTEL_TRACES_EXPORTER="otlp",
        OTEL_EXPORTER_OTLP_ENDPOINT="http://127.0.0.1:1",
    )
    assert out.stdout.strip() == "TracerProvider"


def test_tracer_provider_entry_point_through_api_env():
    out = run(
        [sys.executable, "-c", PROBE + "print(trace.get_tracer('x').start_span('s').is_recording())"],
        OTEL_PYTHON_TRACER_PROVIDER="rustotel",
        OTEL_TRACES_EXPORTER="otlp",
        OTEL_EXPORTER_OTLP_PROTOCOL="http/protobuf",
    )
    assert out.stdout.split() == ["rustotel.provider.TracerProvider", "True"], out.stderr


def test_install_is_idempotent_and_sets_global_provider():
    code = (
        "import rustotel\n"
        "from opentelemetry import trace\n"
        "a = rustotel.install(); b = rustotel.install()\n"
        "assert a is b and trace.get_tracer_provider() is a\n"
        "with trace.get_tracer('t').start_as_current_span('x') as s: assert s.is_recording()\n"
        "print(sorted(a.stats()))\n"
    )
    out = run([sys.executable, "-c", code], OTEL_EXPORTER_OTLP_ENDPOINT="http://127.0.0.1:1")
    assert "queue_high_water" in out.stdout, out.stderr


def test_install_serves_grpc_natively_and_rejects_what_needs_tls():
    code = "import rustotel; p = rustotel.install(); print(sorted(p.stats()))"
    out = run([sys.executable, "-c", code], OTEL_EXPORTER_OTLP_PROTOCOL="grpc")
    assert out.returncode == 0 and "queue_high_water" in out.stdout, out.stderr
    for endpoint in ("https://127.0.0.1:1", "127.0.0.1:1"):
        out = run(
            [sys.executable, "-c", "import rustotel; rustotel.install()"],
            OTEL_EXPORTER_OTLP_PROTOCOL="grpc",
            OTEL_EXPORTER_OTLP_ENDPOINT=endpoint,
        )
        assert out.returncode != 0 and "TLS" in out.stderr, (endpoint, out.stderr)
