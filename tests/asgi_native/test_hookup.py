# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: adapted to rustotel.
"""The hook-up of the rustotel instrumentors under `opentelemetry-instrument`."""

import importlib

import pytest
from opentelemetry.util._importlib_metadata import entry_points

from rustotel.instrumentation import hookup


@pytest.fixture
def restore_stock():
    modules = {
        "opentelemetry.instrumentation.fastapi": "FastAPIInstrumentor",
        "opentelemetry.instrumentation.starlette": "StarletteInstrumentor",
    }
    saved = {
        name: getattr(importlib.import_module(name), attr) for name, attr in modules.items()
    }
    yield saved
    for name, attr in modules.items():
        setattr(importlib.import_module(name), attr, saved[name])


@pytest.mark.parametrize("name", ["fastapi", "starlette"])
def test_the_stock_entry_point_resolves_to_the_rustotel_instrumentor(name, restore_stock):
    (entry_point,) = entry_points(group="opentelemetry_instrumentor", name=name)
    assert entry_point.value.startswith("opentelemetry.instrumentation.")
    stock_class = entry_point.load()
    assert stock_class.__module__.startswith("opentelemetry.instrumentation.")

    assert hookup.swap_instrumentors() == [
        "opentelemetry.instrumentation.fastapi",
        "opentelemetry.instrumentation.starlette",
    ]

    own_class = entry_point.load()
    assert own_class is not stock_class
    assert own_class.__module__ == f"rustotel.instrumentation.{name}"


def test_switch_keeps_the_stock_instrumentors(monkeypatch, restore_stock):
    import rustotel

    from opentelemetry import trace

    provider = rustotel.TracerProvider()
    monkeypatch.setattr(trace, "get_tracer_provider", lambda: provider)
    monkeypatch.setenv(hookup.ENV_SWITCH, "stock")
    assert hookup.install_instrumentors() == []
    monkeypatch.delenv(hookup.ENV_SWITCH)
    assert hookup.install_instrumentors() == [
        "opentelemetry.instrumentation.fastapi",
        "opentelemetry.instrumentation.starlette",
    ]


def test_a_failing_hookup_does_not_abort_the_configurator(monkeypatch, caplog, restore_stock):
    import logging
    import sys

    from rustotel.configurator import RustotelConfigurator

    def broken():
        raise ImportError("simulated import failure")

    monkeypatch.setenv("OTEL_PYTHON_CONFIGURATOR", "rustotel")
    monkeypatch.setenv("OTEL_TRACES_EXPORTER", "none")
    monkeypatch.setenv("OTEL_METRICS_EXPORTER", "none")
    monkeypatch.setenv("OTEL_LOGS_EXPORTER", "none")
    monkeypatch.setattr(hookup, "install_instrumentors", broken)
    with caplog.at_level(logging.WARNING, logger="rustotel.configurator"):
        RustotelConfigurator()._configure()
    assert any("could not be installed" in r.getMessage() for r in caplog.records)
    assert sys.modules["opentelemetry.instrumentation.fastapi"].FastAPIInstrumentor.__module__ == (
        "opentelemetry.instrumentation.fastapi"
    )
