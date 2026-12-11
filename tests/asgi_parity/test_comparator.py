# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: adapted to rustotel.
"""The comparator must see what it claims to compare: tampering with a stock run shows up.

Runs the stock side only (one in-process scenario), tampers with a deep copy of what it exported
and checks that ``compare_runs`` reports exactly that kind of difference.
"""

from __future__ import annotations

import copy
import dataclasses
from collections.abc import Callable
from typing import Any

import pytest

from . import battery, compare, matrix

SCENARIO = "fastapi_layered-manual-default"


@pytest.fixture(scope="module")
def stock() -> battery.SideRun:
    run = battery.run_in_process("stock", matrix.SCENARIOS[SCENARIO])
    assert "error" not in run.result, run.result.get("error")
    return run


def tampered(run: battery.SideRun, mutate: Callable[[SideRun_], None]) -> battery.SideRun:
    clone = dataclasses.replace(
        run, decoded=copy.deepcopy(run.decoded), result=copy.deepcopy(run.result)
    )
    mutate(clone)
    return clone


SideRun_ = battery.SideRun


def spans(run: battery.SideRun, name: str | None = None, kind: str | None = None):
    for d in run.decoded:
        for rs in d["resource_spans"]:
            for ss in rs["scope_spans"]:
                for sp in ss["spans"]:
                    if (name is None or sp.get("name") == name) and (
                        kind is None or sp["kind"] == kind
                    ):
                        yield rs, ss, sp


def kv(sp: dict[str, Any], key: str) -> dict[str, Any]:
    return next(a for a in sp["attributes"] if a["key"] == key)


def first_server(run: battery.SideRun, name: str = "GET /items/{item_id}") -> dict[str, Any]:
    return next(sp for _, _, sp in spans(run, name, "SERVER"))


def test_identical_runs_have_no_difference(stock: battery.SideRun) -> None:
    assert compare.compare_runs(stock, tampered(stock, lambda r: None)) == []


def _server(change: Callable[[dict[str, Any]], None]) -> Callable[[battery.SideRun], None]:
    return lambda r: change(first_server(r))


def _attr_removed(r: battery.SideRun) -> None:
    sp = first_server(r)
    sp["attributes"] = [a for a in sp["attributes"] if a["key"] != "http.route"]


def _attr_reordered(r: battery.SideRun) -> None:
    sp = first_server(r)
    sp["attributes"].reverse()


def _attr_type(r: battery.SideRun) -> None:
    kv(first_server(r), "net.host.port")["value"] = {"string_value": "8000"}


def _scope_version(r: battery.SideRun) -> None:
    for _, ss, _ in spans(r, "GET /items/{item_id}", "SERVER"):
        ss["scope"]["version"] = "0.0"


def _span_dropped(r: battery.SideRun) -> None:
    for d in r.decoded:
        for rs in d["resource_spans"]:
            for ss in rs["scope_spans"]:
                ss["spans"] = [
                    s for s in ss["spans"] if s.get("name") != "GET /items/{item_id} http send"
                ]


def _event_added(r: battery.SideRun) -> None:
    first_server(r).setdefault("events", []).append({"name": "exception"})


def _link_added(r: battery.SideRun) -> None:
    first_server(r).setdefault("links", []).append({"trace_id": "00" * 16, "span_id": "11" * 8})


def _reparented(r: battery.SideRun) -> None:
    child = next(sp for _, _, sp in spans(r, "item.load"))
    child["parent_span_id"] = "ab" * 8


def _status(r: battery.SideRun) -> None:
    first_server(r, "GET /boom")["status"] = {"code": "UNSET"}


def _status_message(r: battery.SideRun) -> None:
    first_server(r, "GET /boom")["status"]["message"] = "x"


def _stacktrace_gone(r: battery.SideRun) -> None:
    ev = first_server(r, "GET /boom")["events"][0]
    ev["attributes"] = [a for a in ev["attributes"] if a["key"] != "exception.stacktrace"]


def _metric(change: Callable[[dict[str, Any]], None]) -> Callable[[battery.SideRun], None]:
    def mutate(r: battery.SideRun) -> None:
        for sm in r.result["metrics"]["resource_metrics"][0]["scope_metrics"]:
            for m in sm["metrics"]:
                change(m)

    return mutate


def _duration_bounds(m: dict[str, Any]) -> None:
    if m["name"] == "http.server.duration":
        m["data"]["data_points"][0]["explicit_bounds"][1] += 1


def _size_sum(m: dict[str, Any]) -> None:
    if m["name"] == "http.server.response.size":
        m["data"]["data_points"][0]["sum"] += 1


def _active_requests(m: dict[str, Any]) -> None:
    if m["name"] == "http.server.active_requests":
        m["data"]["data_points"][0]["value"] += 1


def _metric_attr(m: dict[str, Any]) -> None:
    if m["name"] == "http.server.duration":
        m["data"]["data_points"][0]["attributes"]["http.route"] = "x"


def _metric_unit(m: dict[str, Any]) -> None:
    if m["name"] == "http.server.duration":
        m["unit"] = "s"


def _metric_dropped(m: dict[str, Any]) -> None:
    if m["name"] == "http.server.request.size":
        m["data"]["data_points"].pop()


def _slow(m: dict[str, Any]) -> None:
    if m["name"] == "http.server.duration":
        dp = m["data"]["data_points"][0]
        dp["sum"] = dp["count"] * 10_000


def _header(r: battery.SideRun) -> None:
    r.result["responses"][0]["headers"].append(["x-extra", "1"])


def _hooks(r: battery.SideRun) -> None:
    r.result["hooks"].append({"hook": "server_request"})


CASES: list[tuple[str, Callable[[battery.SideRun], None], str, str]] = [
    ("attribute removed", _attr_removed, "missing", "attributes.http.route"),
    ("attribute order", _attr_reordered, "order", "attributes.order"),
    ("attribute type", _attr_type, "value", "attributes.net.host.port"),
    ("scope version", _scope_version, "value", "scope.version"),
    ("span dropped", _span_dropped, "missing", "span"),
    ("event added", _event_added, "value", "events.len"),
    ("link added", _link_added, "value", "links.len"),
    ("reparented", _reparented, "missing", "span"),
    ("status code", _status, "value", "status"),
    ("status message", _status_message, "extra", "status.message"),
    (
        "stacktrace attribute gone",
        _stacktrace_gone,
        "missing",
        "events[0].attributes.exception.stacktrace",
    ),
    ("duration bounds", _metric(_duration_bounds), "value", "explicit_bounds"),
    ("size sum", _metric(_size_sum), "value", ".sum"),
    ("active requests value", _metric(_active_requests), "value", ".value"),
    ("metric attribute", _metric(_metric_attr), "missing", ""),
    ("metric unit", _metric(_metric_unit), "value", "meta.unit"),
    ("metric point dropped", _metric(_metric_dropped), "missing", ""),
    ("hung request", _metric(_slow), "value", "mean_duration"),
    ("response header", _header, "value", "headers"),
    ("hook call", _hooks, "value", "hooks"),
]


@pytest.mark.parametrize("what,mutate,kind,field", CASES, ids=[c[0] for c in CASES])
def test_tampering_is_reported(stock, what, mutate, kind, field) -> None:
    diffs = compare.compare_runs(stock, tampered(stock, mutate))
    assert any(d.kind == kind and field in d.field for d in diffs), (
        what,
        [d.render() for d in diffs[:5]],
    )


def test_duration_values_are_not_compared(stock: battery.SideRun) -> None:
    def nudge(m: dict[str, Any]) -> None:
        if m["name"] == "http.server.duration":
            dp = m["data"]["data_points"][0]
            dp["sum"] += 3
            dp["min"] += 1
            dp["max"] += 1

    assert compare.compare_runs(stock, tampered(stock, _metric(nudge))) == []


def test_registry_entries_suppress_only_what_they_name(stock: battery.SideRun, monkeypatch) -> None:
    from . import differences

    diffs = compare.compare_runs(stock, tampered(stock, _attr_removed))
    unexplained, explained = compare.classify("fastapi_layered-manual-default", diffs)
    assert unexplained and not explained
    key = "items :: GET /items/{item_id}#0 :: attributes.http.route"
    monkeypatch.setitem(differences.ALLOWED, ("fastapi_layered-*", key), "tampering done by this test")
    unexplained, explained = compare.classify("fastapi_layered-manual-default", diffs)
    assert not unexplained and len(explained) == 1
    unexplained, _ = compare.classify("starlette-manual-default", diffs)
    assert unexplained
