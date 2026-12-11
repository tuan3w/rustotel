# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: adapted to rustotel.
"""Field-by-field comparison of two normalised runs; every difference is a ``Diff``.

Kinds: ``value`` (different value), ``missing``/``extra`` (present only in the stock run / only in
ours), ``order`` (same attribute names and values, different order on the wire).
"""

from __future__ import annotations

import fnmatch
import json
from dataclasses import dataclass
from typing import Any

from . import differences, normalise

MAX_SHOWN = 60


@dataclass(frozen=True)
class Diff:
    kind: str
    req: str
    span: str
    field: str
    stock: Any = None
    ours: Any = None

    @property
    def key(self) -> str:
        return f"{self.req} :: {self.span} :: {self.field}"

    def render(self) -> str:
        if self.kind == "missing":
            return f"[missing] {self.key}\n      stock: {_short(self.stock)}\n      ours : (absent)"
        if self.kind == "extra":
            return f"[extra]   {self.key}\n      stock: (absent)\n      ours : {_short(self.ours)}"
        tag = f"[{self.kind}]".ljust(10)
        return (
            f"{tag}{self.key}\n      stock: {_short(self.stock)}\n      ours : {_short(self.ours)}"
        )


def _short(value: Any, limit: int = 300) -> str:
    text = json.dumps(value, default=repr, ensure_ascii=False)
    return text if len(text) <= limit else text[:limit] + f"... ({len(text)} chars)"


def diff_values(req: str, span: str, field: str, a: Any, b: Any) -> list[Diff]:
    """Recursive structural diff of two JSON-like values."""
    if isinstance(a, dict) and isinstance(b, dict):
        out: list[Diff] = []
        for k in a:
            if k not in b:
                out.append(Diff("missing", req, span, f"{field}.{k}", a[k]))
            else:
                out += diff_values(req, span, f"{field}.{k}", a[k], b[k])
        out += [Diff("extra", req, span, f"{field}.{k}", None, b[k]) for k in b if k not in a]
        return out
    if isinstance(a, list) and isinstance(b, list):
        out = []
        if len(a) != len(b):
            out.append(Diff("value", req, span, f"{field}.len", len(a), len(b)))
        for i, (x, y) in enumerate(zip(a, b, strict=False)):
            out += diff_values(req, span, f"{field}[{i}]", x, y)
        return out
    if json.dumps(a, sort_keys=True, default=repr) != json.dumps(b, sort_keys=True, default=repr):
        return [Diff("value", req, span, field, a, b)]
    return []


def diff_attributes(
    req: str, span: str, field: str, a: dict[str, Any], b: dict[str, Any]
) -> list[Diff]:
    out: list[Diff] = []
    for k in a:
        if k not in b:
            out.append(Diff("missing", req, span, f"{field}.{k}", a[k]))
        elif json.dumps(a[k], sort_keys=True) != json.dumps(b[k], sort_keys=True):
            out.append(Diff("value", req, span, f"{field}.{k}", a[k], b[k]))
    out += [Diff("extra", req, span, f"{field}.{k}", None, b[k]) for k in b if k not in a]
    if set(a) == set(b) and list(a) != list(b):
        out.append(Diff("order", req, span, f"{field}.order", list(a), list(b)))
    return out


def diff_traces(stock: normalise.Side, ours: normalise.Side, req_ids: dict[str, str]) -> list[Diff]:
    out: list[Diff] = []
    if stock.resources != ours.resources:
        out += diff_values("run", "resources", "resources", stock.resources, ours.resources)
    for ordinal in sorted(set(stock.requests) | set(ours.requests), key=lambda o: (len(o), o)):
        req = req_ids.get(ordinal, f"ordinal {ordinal}")
        a, b = stock.requests.get(ordinal), ours.requests.get(ordinal)
        if a is None:
            out.append(Diff("extra", req, "spans", "request spans", None, list(b["spans"])))
            continue
        if b is None:
            out.append(Diff("missing", req, "spans", "request spans", list(a["spans"])))
            continue
        for label in a["spans"]:
            if label not in b["spans"]:
                out.append(Diff("missing", req, label, "span", a["spans"][label]["name"]))
        for label in b["spans"]:
            if label not in a["spans"]:
                out.append(Diff("extra", req, label, "span", None, b["spans"][label]["name"]))
        for label, x in a["spans"].items():
            y = b["spans"].get(label)
            if y is None:
                continue
            for f in ("name", "kind", "parent", "status", "scope", "resource", "extra", "links"):
                out += diff_values(req, label, f, x[f], y[f])
            out += diff_attributes(req, label, "attributes", x["attributes"], y["attributes"])
            if len(x["events"]) != len(y["events"]):
                out.append(
                    Diff(
                        "value",
                        req,
                        label,
                        "events.len",
                        [e["name"] for e in x["events"]],
                        [e["name"] for e in y["events"]],
                    )
                )
            for i, (e, f_) in enumerate(zip(x["events"], y["events"], strict=False)):
                if e["name"] != f_["name"]:
                    out.append(
                        Diff("value", req, label, f"events[{i}].name", e["name"], f_["name"])
                    )
                out += diff_attributes(
                    req, label, f"events[{i}].attributes", e["attributes"], f_["attributes"]
                )
        common_a = [x for x in a["end_order"] if x in b["spans"]]
        common_b = [x for x in b["end_order"] if x in a["spans"]]
        if common_a != common_b:
            out.append(Diff("value", req, "spans", "end_order", common_a, common_b))
    return out


def diff_metrics(a: normalise.Metrics, b: normalise.Metrics) -> list[Diff]:
    out: list[Diff] = []
    for scope in sorted(set(a.scopes) | set(b.scopes)):
        sa, sb = a.scopes.get(scope), b.scopes.get(scope)
        if sa is None or sb is None:
            out.append(
                Diff(
                    "extra" if sa is None else "missing",
                    "metrics",
                    scope,
                    "scope",
                    None if sa is None else sorted(sa),
                    sorted(sb) if sa is None else None,
                )
            )
            continue
        for name in sorted(set(sa) | set(sb)):
            x, y = sa.get(name), sb.get(name)
            where = f"{scope.split('#')[0]} {name}"
            if x is None or y is None:
                out.append(Diff("extra" if x is None else "missing", "metrics", where, "metric"))
                continue
            out += diff_values("metrics", where, "meta", x["meta"], y["meta"])
            for attrs in sorted(set(x["points"]) | set(y["points"])):
                px, py = x["points"].get(attrs), y["points"].get(attrs)
                if px is None or py is None:
                    out.append(
                        Diff(
                            "extra" if px is None else "missing",
                            "metrics",
                            where,
                            f"{attrs}",
                            px,
                            py,
                        )
                    )
                    continue
                out += diff_values("metrics", where, attrs, px, py)
            for side, m in (("stock", x), ("ours", y)):
                out += [
                    Diff(
                        "value",
                        "metrics",
                        where,
                        f"{attrs}.mean_duration",
                        f"{side}: {mean:.1f} per request",
                    )
                    for attrs, mean in m["mean_durations"].items()
                    if mean > normalise.MAX_MEAN_DURATION_MS
                ]
    return out


def classify(scenario: str, diffs: list[Diff]) -> tuple[list[Diff], list[tuple[Diff, str]]]:
    """Split into (unexplained, [(allowed, reason)])."""
    unexplained, explained = [], []
    for d in diffs:
        reason = next(
            (
                why
                for (scn, key), why in differences.ALLOWED.items()
                if fnmatch.fnmatchcase(scenario, scn) and fnmatch.fnmatchcase(d.key, key)
            ),
            None,
        )
        (explained.append((d, reason)) if reason else unexplained.append(d))
    return unexplained, explained


def report(scenario: str, unexplained: list[Diff], explained: list[tuple[Diff, str]]) -> str:
    """Readable failure text, grouped by kind: value differences first, order differences last."""
    lines = [
        f"{scenario}: {len(unexplained)} unexplained difference(s), {len(explained)} explained"
    ]
    for kind in ("missing", "extra", "value", "order"):
        group = [d for d in unexplained if d.kind == kind]
        if not group:
            continue
        lines.append(f"\n--- {kind} ({len(group)}) ---")
        lines += [d.render() for d in group[:MAX_SHOWN]]
        if len(group) > MAX_SHOWN:
            lines.append(f"... and {len(group) - MAX_SHOWN} more {kind} differences")
    return "\n".join(lines)


def compare_runs(stock: Any, ours: Any, *, ports: bool = False) -> list[Diff]:
    """Everything observable of two ``battery.SideRun``s, as differences stock -> ours."""
    out: list[Diff] = []
    for label, run in (("stock", stock), ("ours", ours)):
        if "error" in run.result:
            out.append(Diff("value", "run", label, "driver crashed", run.result["error"][-1500:]))
    if out:
        return out
    a, b = normalise.Side(stock.decoded, ports=ports), normalise.Side(ours.decoded, ports=ports)
    for label, side in (("stock", a), ("ours", b)):
        out += [Diff("value", "run", label, "timestamps", t) for t in side.bad_times]
    ra, rb = stock.result["responses"], ours.result["responses"]
    req_ids = {str(r["ordinal"]): r["id"] for r in ra if "id" in r}
    for i, (x, y) in enumerate(zip(ra, rb, strict=False)):
        name = x.get("id", f"#{i}")
        out += diff_values(name, "response", "response", x, y)
    if len(ra) != len(rb):
        out.append(Diff("value", "run", "responses", "count", len(ra), len(rb)))
    out += diff_traces(a, b, req_ids)
    if "metrics" in stock.result:
        out += diff_metrics(
            normalise.Metrics(stock.result["metrics"], a),
            normalise.Metrics(ours.result["metrics"], b),
        )
        out += diff_values("run", "hooks", "hooks", stock.result["hooks"], ours.result["hooks"])
        out += diff_values(
            "run", "lifespan", "events", stock.result["lifespan"], ours.result["lifespan"]
        )
        out += diff_values(
            "run", "instrumentation", "events", stock.result["events"], ours.result["events"]
        )
        out += diff_values("run", "flush", "flush", stock.result["flush"], ours.result["flush"])
        out += diff_values(
            "run",
            "logs",
            "logs",
            sorted(map(normalise.normalise_log, stock.result["logs"])),
            sorted(map(normalise.normalise_log, ours.result["logs"])),
        )
    return out
