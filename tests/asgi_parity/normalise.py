# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: adapted to rustotel.
"""Normalisation of what a run exported, so two implementations can be compared field by field.

Spans (decoded OTLP) become, per request ordinal (the driver embeds it in the trace id):
a flat list of nodes labelled by their position in the parent/child structure
(``server/http send#1/...``), ids replaced by those labels, times dropped, stack traces reduced to
"present + last line", attribute dicts kept in wire order (order differences are reported
separately from value differences). Metrics become dicts keyed by attribute set.
"""

from __future__ import annotations

import json
import re
from typing import Any

from sink import any_value  # noqa: F401  (re-exported for the tests)

PARENT_SPAN_ID_HEX = "b7ad6b7169203331"
# resource attributes that legitimately differ per process
RANDOM_RESOURCE_KEYS = {
    "service.instance.id",
    "process.pid",
    "process.runtime.version",
    "host.name",
    "process.owner",
}
PORT_KEYS = {
    "server.port",
    "net.peer.port",
    "http.port",
    "client.port",
    "network.peer.port",
    "net.host.port",
    "net.sock.peer.port",
    "net.sock.host.port",
    "net.sock.peer.addr",
}
_HOSTPORT = re.compile(r"(127\.0\.0\.1|localhost):\d{2,5}")
_ADDR = re.compile(r"0x[0-9a-fA-F]{6,}")
DURATION_METRICS = {"http.server.duration", "http.server.request.duration"}
# an in-process request takes microseconds to a few ms; anything above this is a hang, not noise
MAX_MEAN_DURATION_MS = 500.0  # milliseconds, whatever the unit of the histogram


def ordinal_of(trace_id_hex: str) -> int:
    return int(trace_id_hex, 16) >> 96


def typed(value: dict[str, Any], ports: bool) -> Any:
    """AnyValue as decoded (type-tagged: int 1 and double 1.0 differ)."""
    if ports and "string_value" in value:
        return {"string_value": _HOSTPORT.sub(r"\1:<port>", value["string_value"])}
    return value


def attributes(kvs: list[dict[str, Any]], ports: bool) -> dict[str, Any]:
    out: dict[str, Any] = {}
    for kv in kvs:
        key, value = kv["key"], kv.get("value", {})
        if key == "exception.stacktrace":
            lines = [x for x in str(any_value(value)).splitlines() if x.strip()]
            out[key] = {"stacktrace": True, "last_line": lines[-1] if lines else ""}
        elif ports and key in PORT_KEYS:
            out[key] = {"port": "<port>"}
        else:
            out[key] = typed(value, ports)
    return out


class Side:
    """Normalised traces of one run. ``ports=True`` is the real-server mode: ephemeral ports are
    masked and spans outside a request (lifespan: exporting the shutdown ones is a race) ignored."""

    def __init__(self, decoded: list[dict[str, Any]], *, ports: bool = False) -> None:
        self.ports = ports
        self.resources: list[dict[str, Any]] = []
        self.requests: dict[
            str, dict[str, Any]
        ] = {}  # ordinal (or "?trace") -> {"spans": {label: node}, "end_order": [...]}
        self.span_labels: dict[str, tuple[str, str]] = {}  # span id hex -> (ordinal, label)
        self.bad_times: list[str] = []
        self._build(decoded)

    def _resource_index(self, resource: dict[str, Any] | None, schema_url: str | None) -> int:
        attrs = {
            a["key"]: typed(a.get("value", {}), False)
            for a in (resource or {}).get("attributes", [])
            if a["key"] not in RANDOM_RESOURCE_KEYS
        }
        entry = {"attributes": dict(sorted(attrs.items())), "schema_url": schema_url or ""}
        if entry not in self.resources:
            self.resources.append(entry)
        return self.resources.index(entry)

    def _build(self, decoded: list[dict[str, Any]]) -> None:
        flat: list[tuple[int, dict[str, Any], dict[str, Any], int]] = []
        for request in decoded:
            for rs in request.get("resource_spans", []):
                for ss in rs.get("scope_spans", []):
                    for span in ss.get("spans", []):
                        res = self._resource_index(rs.get("resource"), rs.get("schema_url"))
                        flat.append((len(flat), span, ss, res))
        by_trace: dict[str, list[tuple[int, dict[str, Any], dict[str, Any], int]]] = {}
        for item in flat:
            by_trace.setdefault(item[1]["trace_id"], []).append(item)
        for trace_id, items in by_trace.items():
            ordinal = ordinal_of(trace_id)
            if ordinal < 100000:
                self._request(str(ordinal), items)
            elif (
                not self.ports
            ):  # random ids: spans of no request (a real server's startup/shutdown)
                self._request(f"?{trace_id}", items)
        # resources are matched by content, not by export order
        order = sorted(
            range(len(self.resources)), key=lambda i: json.dumps(self.resources[i], sort_keys=True)
        )
        remap = {old: new for new, old in enumerate(order)}
        self.resources = [self.resources[i] for i in order]
        for req in self.requests.values():
            for node in req["spans"].values():
                node["resource"] = remap[node["resource"]]

    def _request(
        self, key: str, items: list[tuple[int, dict[str, Any], dict[str, Any], int]]
    ) -> None:
        # creation order: start time, then span id (the driver's id generator counts up)
        items.sort(
            key=lambda t: (int(t[1].get("start_time_unix_nano", 0)), int(t[1]["span_id"], 16))
        )
        by_id = {t[1]["span_id"]: t[1] for t in items}
        labels: dict[str, str] = {}
        seen: dict[tuple[str, str], int] = {}
        for _, span, _, _ in items:
            parent = span.get("parent_span_id")
            parent_label = labels.get(parent, "") if parent in by_id else ""
            name = span.get("name") or "<empty name>"  # proto3 omits the empty string
            n = seen.get((parent_label, name), 0)
            seen[(parent_label, name)] = n + 1
            labels[span["span_id"]] = (
                f"{parent_label}/{name}#{n}" if parent_label else f"{name}#{n}"
            )
        spans: dict[str, dict[str, Any]] = {}
        ends: list[tuple[int, int, str]] = []
        for _, span, scope_spans, res in items:
            label = labels[span["span_id"]]
            parent = span.get("parent_span_id")
            if parent in by_id:
                parent_value: Any = labels[parent]
            elif parent:
                parent_value = "remote-parent" if parent == PARENT_SPAN_ID_HEX else "unknown-parent"
            else:
                parent_value = None
            start, end = (
                int(span.get("start_time_unix_nano", 0)),
                int(span.get("end_time_unix_nano", 0)),
            )
            if not start or not end or end < start:
                self.bad_times.append(f"{key}:{label}: start={start} end={end}")
            node = {
                "name": span.get("name", ""),
                "kind": span.get("kind"),
                "parent": parent_value,
                "status": span.get("status", {}),
                "attributes": attributes(span.get("attributes", []), self.ports),
                "events": [
                    {
                        "name": e["name"],
                        "attributes": attributes(e.get("attributes", []), self.ports),
                        **{k: v for k, v in e.items() if k.startswith("dropped")},
                    }
                    for e in span.get("events", [])
                ],
                "links": [
                    {
                        "target": labels.get(link["span_id"], f"external:{link['span_id']}"),
                        "attributes": attributes(link.get("attributes", []), self.ports),
                        **{
                            k: v
                            for k, v in link.items()
                            if k in ("trace_state", "flags") or k.startswith("dropped")
                        },
                    }
                    for link in span.get("links", [])
                ],
                "extra": {
                    k: v
                    for k, v in span.items()
                    if k in ("flags", "trace_state") or k.startswith("dropped")
                },
                "scope": scope_spans.get("scope", {})
                | {"schema_url": scope_spans.get("schema_url", "")},
                "resource": res,
            }
            spans[label] = node
            ends.append((end, int(span["span_id"], 16), label))
            self.span_labels[span["span_id"]] = (key, label)
        ends.sort()
        self.requests[key] = {"spans": spans, "end_order": [e[2] for e in ends]}


def normalise_log(record: dict[str, str]) -> str:
    """Warnings of the instrumentation loggers compare equal across the two packages
    (``opentelemetry.instrumentation.fastapi`` vs ``rustotel.instrumentation.fastapi``)."""
    logger = re.sub(
        r"^(?:opentelemetry|rustotel)\.instrumentation\.", "instrumentation.", record["logger"]
    )
    return f"{record['level']} {logger}: {_ADDR.sub('0xADDR', record['message'])}"


# --------------------------------------------------------------------------- metrics


def _attrs_key(attrs: dict[str, Any] | None) -> str:
    return json.dumps(attrs or {}, sort_keys=True)


class Metrics:
    """``{scope: {metric: {"meta", "points": {attrs: ...}}}}`` of an InMemoryMetricReader dump."""

    def __init__(self, dump: dict[str, Any], side: Side | None = None) -> None:
        self.scopes: dict[str, dict[str, Any]] = {}
        for rm in dump.get("resource_metrics", []):
            for sm in rm.get("scope_metrics", []):
                scope = sm["scope"]
                key = f"{scope['name']}@{scope.get('version')}#{scope.get('schema_url')}"
                bucket = self.scopes.setdefault(key, {})
                for metric in sm["metrics"]:
                    bucket[metric["name"]] = self._metric(metric, side)

    @staticmethod
    def _exemplar(ex: dict[str, Any], side: Side | None) -> dict[str, Any]:
        ordinal = ordinal_of(f"{ex['trace_id']:032x}") if ex.get("trace_id") else None
        span_hex = f"{ex['span_id']:016x}" if ex.get("span_id") else None
        if span_hex == PARENT_SPAN_ID_HEX:
            span: Any = "remote-parent"
        elif side is not None and span_hex in side.span_labels:
            span = side.span_labels[span_hex][1]
        else:
            span = span_hex
        return {
            "request": ordinal,
            "span": span,
            "value": ex["value"],
            "filtered": ex.get("filtered_attributes"),
        }

    def _metric(self, metric: dict[str, Any], side: Side | None) -> dict[str, Any]:
        data = metric["data"]
        meta = {"unit": metric["unit"], "description": metric["description"]}
        meta.update({k: v for k, v in data.items() if k != "data_points"})
        duration = metric["name"] in DURATION_METRICS
        points: dict[str, Any] = {}
        sums: dict[str, float] = {}  # durations: only sanity-checked, never compared
        for dp in data["data_points"]:
            point: dict[str, Any] = {}
            exemplars = [self._exemplar(e, side) for e in dp.get("exemplars", [])]
            if "bucket_counts" in dp:
                point.update(count=dp["count"], explicit_bounds=dp["explicit_bounds"])
                if duration:
                    scale = 1000 if metric["unit"] == "s" else 1
                    sums[_attrs_key(dp.get("attributes"))] = scale * dp["sum"] / max(dp["count"], 1)
                else:
                    point.update(
                        sum=dp["sum"],
                        bucket_counts=dp["bucket_counts"],
                        min=dp["min"],
                        max=dp["max"],
                    )
            else:
                point["value"] = dp["value"]
            if duration or "bucket_counts" not in dp:
                # which measurement a reservoir keeps depends on timing / random replacement
                point["has_exemplars"] = bool(exemplars)
            else:
                point["exemplars"] = sorted(exemplars, key=lambda e: json.dumps(e, sort_keys=True))
            points[_attrs_key(dp.get("attributes"))] = point
        return {"meta": meta, "points": points, "mean_durations": sums}
