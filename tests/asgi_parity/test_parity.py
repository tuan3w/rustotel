# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: adapted to rustotel.
"""The ASGI parity battery: the stock instrumentation (oracle) against rustotel's.

``RUSTOTEL_ASGI_TARGET=stock pytest tests/asgi_parity`` compares stock with stock and must report
no difference at all: it is the proof that the apps are deterministic and the normaliser sound.
Unexplained differences fail with a grouped report; explained ones live in ``differences.py``.
"""

from __future__ import annotations

import pytest

from . import battery, compare, matrix, normalise


def _require_target() -> None:
    error = battery.target_import_error(battery.targets()[1])
    if error:
        pytest.skip(f"{battery.targets()[1]} instrumentation not importable: {error}")


@pytest.fixture(scope="session")
def runs(request: pytest.FixtureRequest) -> battery.Battery:
    b = battery.Battery()
    for name in getattr(request.config, "asgi_parity_selected", []):
        b.submit(name)
    return b


def _non_vacuous(scenario: matrix.Scenario, run: battery.SideRun) -> None:
    server = [
        s
        for d in run.decoded
        for rs in d["resource_spans"]
        for ss in rs["scope_spans"]
        for s in ss["spans"]
        if s["kind"] == "SERVER"
    ]
    sampled_out = scenario.env.get("OTEL_TRACES_SAMPLER", "").endswith("always_off")
    if sampled_out:
        assert not server or scenario.env["OTEL_TRACES_SAMPLER"] == "parentbased_always_off"
    else:
        assert len(server) >= 20 or scenario.requests == "cycle", (
            f"{run.target}: only {len(server)} server spans exported"
        )


@pytest.mark.parametrize("scenario", sorted(matrix.SCENARIOS))
def test_scenario_parity(scenario: str, runs: battery.Battery) -> None:
    _require_target()
    stock, ours = runs.pair(scenario)
    scn = matrix.SCENARIOS[scenario]
    unexplained, explained = compare.classify(scenario, compare.compare_runs(stock, ours))
    assert not unexplained, compare.report(scenario, unexplained, explained)
    for run in (stock, ours):
        _non_vacuous(scn, run)


# ---------------------------------------------------------------- anchors on the oracle
# "Equal to stock" only means something if the behaviour is the intended one: assert it.

ANCHOR = "fastapi_layered-manual-default"


@pytest.fixture(scope="module", params=[0, 1], ids=["stock", "ours"])
def anchor(
    request: pytest.FixtureRequest, runs: battery.Battery
) -> tuple[battery.SideRun, normalise.Side]:
    if request.param == 1:
        _require_target()
    run = runs.pair(ANCHOR)[request.param]
    assert "error" not in run.result, run.result["error"]
    return run, normalise.Side(run.decoded)


def _servers(side: normalise.Side, ordinals: dict[str, str], req_id: str) -> dict[str, dict]:
    ordinal = next(o for o, i in ordinals.items() if i == req_id)
    return side.requests[ordinal]["spans"]


def test_anchor_late_attributes_never_reach_the_exported_span(anchor) -> None:
    """Attributes set after ``await self.app(...)`` (LateAttributesMiddleware) arrive after the
    server span ended with the last response body: stock drops them, so must ours."""
    run, side = anchor
    ordinals = {str(r["ordinal"]): r["id"] for r in run.result["responses"]}
    spans = _servers(side, ordinals, "api-tagged-order")
    server = spans["GET /api/v1/tagged/orders/{order_id}#0"]
    assert not [k for k in server["attributes"] if k.startswith("app.")], server["attributes"]
    assert list(server["attributes"])[-2:] == ["probe.early", "http.status_code"], list(
        server["attributes"]
    )


def test_anchor_middleware_sees_the_server_span(anchor) -> None:
    run, side = anchor
    ordinals = {str(r["ordinal"]): r["id"] for r in run.result["responses"]}
    for response in run.result["responses"]:
        headers = dict(response.get("headers") or [])
        if response["id"] != "items":
            continue
        server = next(
            s
            for s in side.requests[str(response["ordinal"])]["spans"].values()
            if s["kind"] == "SERVER"
        )
        trace_id = f"{(response['ordinal'] << 96) | 0xCAFE:032x}"
        assert headers["x-trace-id"] == trace_id
        span_id, recording, kind = headers["x-probe-span"].split(";")
        assert (recording, kind) == ("True", "SERVER")
        assert side.span_labels[span_id][0] == str(response["ordinal"])
        assert side.span_labels[span_id][1] == "GET /items/{item_id}#0", server["name"]
    assert ordinals


def test_anchor_status_mapping(anchor) -> None:
    run, side = anchor
    ordinals = {str(r["ordinal"]): r["id"] for r in run.result["responses"]}
    expectations = {
        "not-found": "UNSET",  # 4xx is not an error on a server span
        "http-error": "UNSET",
        "boom": "ERROR",
        "raw-status-500": "ERROR",
        "raw-status-499": "UNSET",
    }
    for req_id, code in expectations.items():
        spans = _servers(side, ordinals, req_id)
        server = next(s for s in spans.values() if s["kind"] == "SERVER")
        got = server["status"].get("code", "UNSET")
        assert got == code, f"{req_id}: {server['status']}"
    boom = next(s for s in _servers(side, ordinals, "boom").values() if s["kind"] == "SERVER")
    assert [e["name"] for e in boom["events"]] == ["exception"]
    assert boom["events"][0]["attributes"]["exception.type"] == {"string_value": "RuntimeError"}


# ------------------------------------------------------------------------ real uvicorn


@pytest.mark.parametrize("server", sorted(matrix.SERVER_SCENARIOS))
def test_uvicorn_parity(server: str) -> None:
    """``opentelemetry-instrument uvicorn app:app`` activation: the patched classes come from the
    implementation under test and what a real server exports over real sockets is equal."""
    _require_target()
    scn = matrix.SERVER_SCENARIOS[server]
    stock_t, ours_t = battery.targets()
    stock = battery.run_uvicorn(stock_t, scn)
    ours = battery.run_uvicorn(ours_t, scn)
    for run in (stock, ours):
        want = (
            "opentelemetry.instrumentation" if run.target == "stock" else "rustotel.instrumentation"
        )
        banner = next((x for x in run.stderr.splitlines() if x.startswith("INSTRUMENTOR")), "")
        assert f"fastapi={want}." in banner, (run.target, banner, run.stderr[-1500:])
        assert f"starlette={want}." in banner, (run.target, banner, run.stderr[-1500:])
        assert run.requests, f"{run.target}: nothing exported\n{run.stderr[-2000:]}"
    diffs = compare.compare_runs(stock, ours, ports=True)
    if battery.server_errors(stock.stderr) != battery.server_errors(ours.stderr):
        diffs.append(
            compare.Diff(
                "value",
                "run",
                "server output",
                "error lines",
                battery.server_errors(stock.stderr),
                battery.server_errors(ours.stderr),
            )
        )
    unexplained, explained = compare.classify(server, diffs)
    assert not unexplained, compare.report(server, unexplained, explained)


def test_registry_is_wellformed() -> None:
    from . import differences

    for (scn, key), reason in differences.ALLOWED.items():
        assert reason.strip() and len(reason.split()) >= 3, (scn, key, "an explanation is required")
        assert " :: " in key, (scn, key, "keys look like '<request> :: <span> :: <field>'")
