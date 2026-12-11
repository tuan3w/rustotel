# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""Run ONE scenario under ONE implementation in a clean interpreter.

    python runner.py <stock|rustotel> <scenario> <out.json>

The exporter endpoint comes from ``OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`` (set by the harness);
both sides use the env-configured OTLP/http-protobuf BatchSpanProcessor. Writes the scenario
observations plus every WARNING+ log record of the ``opentelemetry*``/``rustotel*`` loggers.
"""
from __future__ import annotations

import asyncio
import inspect
import json
import logging
import os
import sys
import traceback

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))


class _Capture(logging.Handler):
    def __init__(self) -> None:
        super().__init__(logging.DEBUG)
        self.records: list[dict] = []

    def emit(self, record: logging.LogRecord) -> None:
        if record.levelno < logging.WARNING:
            return
        self.records.append({"logger": record.name, "level": record.levelname, "message": record.getMessage()})


def make_provider(side: str, kwargs: dict):
    if side == "stock":
        from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter
        from opentelemetry.sdk.trace import TracerProvider
        from opentelemetry.sdk.trace.export import BatchSpanProcessor

        provider = TracerProvider(shutdown_on_exit=False, **kwargs)
        provider.add_span_processor(BatchSpanProcessor(OTLPSpanExporter()))
        return provider
    import rustotel

    provider = rustotel.TracerProvider(shutdown_on_exit=False, **kwargs)
    provider.add_otlp_exporter()  # native OTLP/HTTP BatchSpanProcessor from the OTEL_EXPORTER_OTLP_* / OTEL_BSP_* env
    return provider


def main() -> int:
    side, name, out_path = sys.argv[1:4]
    import scenarios

    import scenarios_instr  # noqa: F401  (registers INSTR)

    sc = {**scenarios.SCENARIOS, **scenarios.INSTR}[name]
    cap = _Capture()
    root = logging.getLogger()
    root.addHandler(cap)
    root.setLevel(logging.DEBUG)
    result: dict = {"side": side, "scenario": name}
    try:
        provider = make_provider(side, sc.kwargs() if sc.kwargs else {})
        result["provider_type"] = type(provider).__module__.split(".")[0]
        if inspect.iscoroutinefunction(sc.fn):
            obs = asyncio.run(sc.fn(provider))
        else:
            obs = sc.fn(provider)
        result["obs"] = obs
        result["flush"] = bool(provider.force_flush(30000))
        provider.shutdown()
    except BaseException:  # noqa: BLE001
        result["error"] = traceback.format_exc()
    result["logs"] = [r for r in cap.records if r["logger"].split(".")[0] in ("opentelemetry", "rustotel")]
    result["logs_other"] = [r for r in cap.records if r["logger"].split(".")[0] not in ("opentelemetry", "rustotel")]
    with open(out_path, "w") as f:
        json.dump(result, f, default=repr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
