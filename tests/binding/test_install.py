"""`rustotel.install()` and the entry-point factory leave nothing behind when they fail (run in
subprocesses: they set the global tracer provider)."""

import os
import subprocess
import sys
import textwrap
from pathlib import Path

PYTHON_DIR = str(Path(__file__).resolve().parents[2] / "python")

# `atexit._ncallbacks()` does not shrink on `unregister`, so the live hooks are tracked here
PRELUDE = textwrap.dedent(
    """
    import atexit
    import os
    import time

    live_hooks = []
    _register, _unregister = atexit.register, atexit.unregister


    def register(func, *args, **kwargs):
        live_hooks.append(func)
        return _register(func, *args, **kwargs)


    def unregister(func):
        live_hooks[:] = [hook for hook in live_hooks if hook != func]
        return _unregister(func)


    atexit.register, atexit.unregister = register, unregister

    import rustotel
    from opentelemetry import trace


    def native_threads():
        return len(os.listdir("/proc/self/task"))


    def settled_threads(expected):
        for _ in range(200):
            if native_threads() <= expected:
                return True
            time.sleep(0.01)
        return False


    baseline_hooks = len(live_hooks)
    baseline_threads = native_threads()
    """
)


def run(code, **env):
    env = {
        **os.environ,
        "PYTHONPATH": PYTHON_DIR,
        "PYTHONDONTWRITEBYTECODE": "1",
        "OTEL_EXPORTER_OTLP_ENDPOINT": "http://127.0.0.1:1",
        **env,
    }
    return subprocess.run(
        [sys.executable, "-c", PRELUDE + textwrap.dedent(code)],
        capture_output=True,
        text=True,
        env=env,
        timeout=60,
    )


def test_install_refuses_when_another_provider_is_global_and_leaves_nothing():
    out = run(
        """
        from opentelemetry.sdk.trace import TracerProvider as StockProvider

        stock = StockProvider()
        trace.set_tracer_provider(stock)
        hooks = len(live_hooks)
        try:
            rustotel.install()
        except RuntimeError as error:
            print("refused:", "already the global one" in str(error))
        assert trace.get_tracer_provider() is stock
        assert len(live_hooks) == hooks, "the rejected provider left its atexit hook"
        assert settled_threads(baseline_threads), "the rejected provider left its worker thread"
        print("clean")
        """
    )
    assert out.stdout.split("\n")[-3:-1] == ["refused: True", "clean"], out.stderr


def test_install_with_an_invalid_exporter_registers_no_hook_and_can_be_retried():
    out = run(
        """
        hooks = len(live_hooks)
        for bad in ({"endpoint": "https://collector:4318"}, {"max_queue_sizee": 1}):
            try:
                rustotel.install(**bad)
            except (ValueError, TypeError) as error:
                print(type(error).__name__)
            assert len(live_hooks) == hooks
        assert settled_threads(baseline_threads)
        provider = rustotel.install(endpoint="http://127.0.0.1:1/v1/traces")
        assert trace.get_tracer_provider() is provider
        print("retried")
        """
    )
    assert out.stdout.split() == ["ValueError", "TypeError", "retried"], out.stderr


def test_install_rejects_otlp_options_without_an_exporter():
    out = run(
        """
        try:
            rustotel.install(exporter=False, endpoint="http://127.0.0.1:1")
        except TypeError:
            print("rejected")
        """
    )
    assert out.stdout.strip() == "rejected", out.stderr


def test_factory_failure_registers_no_hook():
    code = """
        import rustotel._install as install

        provider = install.tracer_provider_factory()
        assert len(live_hooks) == baseline_hooks, "the failed provider left its atexit hook"
        assert settled_threads(baseline_threads), "the failed provider left its worker thread"
        print(type(provider).__name__)
        """
    invalid_batch = {"OTEL_BSP_MAX_QUEUE_SIZE": "10", "OTEL_BSP_MAX_EXPORT_BATCH_SIZE": "1000"}
    invalid_exporter = {"OTEL_EXPORTER_OTLP_PROTOCOL": "http/protobuf", "OTEL_EXPORTER_OTLP_ENDPOINT": "https://collector:4318"}
    for env in (invalid_batch, invalid_exporter):
        out = run(code, **env)
        assert out.stdout.strip() == "NoOpTracerProvider", out.stderr


def test_add_otlp_exporter_rejects_unknown_options():
    out = run(
        """
        provider = rustotel.TracerProvider(shutdown_on_exit=False)
        for call in (
            lambda: provider.add_otlp_exporter(max_queue_sizee=1),
            lambda: rustotel.export.BatchSpanProcessor(rustotel.OTLPSpanExporter(), bogus=1),
            lambda: rustotel.export.SimpleSpanProcessor(rustotel.OTLPSpanExporter(), bogus=1),
            lambda: rustotel.OTLPSpanExporter("http://127.0.0.1:1", {"k": "v"}),
        ):
            try:
                call()
            except TypeError:
                print("TypeError")
        """
    )
    assert out.stdout.split() == ["TypeError"] * 4, out.stderr
