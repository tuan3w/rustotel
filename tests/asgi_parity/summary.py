# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: adapted to rustotel.
"""Differences of the whole matrix grouped by cause, for triage:

    python -m asgi_parity.summary [scenario-glob ...] [--samples N]

Runs the scenarios (stock vs ``RUSTOTEL_ASGI_TARGET``, default rustotel) like the pytest wrapper
and groups the unexplained differences by (kind, field shape): request ids, attribute sets and
indexes are folded away, so "http.route missing on 40 requests in 12 scenarios" is one line.
"""

from __future__ import annotations

import argparse
import fnmatch
import re
from collections import defaultdict

from . import battery, compare, matrix


def shape(diff: compare.Diff) -> str:
    field = re.sub(r"\[\d+\]", "[]", diff.field)
    field = re.sub(r"^\{.*?\}\.", "{attrs}.", field)
    span = re.sub(r"#\d+", "", diff.span)
    span = re.sub(r"/items/\{\w+\}|/\{\w+\}", "/{p}", span) if diff.req != "metrics" else span
    if diff.req == "metrics":
        span = span.split("@")[-1]
        return f"metrics {span} {field}"
    if diff.req == "run":
        return f"run {diff.span} {field}"
    return f"{field}" if diff.span == "response" else f"span[{span.split('/')[-1]}] {field}"


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("globs", nargs="*", default=["*"])
    ap.add_argument("--samples", type=int, default=2)
    args = ap.parse_args()
    names = [
        n for n in sorted(matrix.SCENARIOS) if any(fnmatch.fnmatchcase(n, g) for g in args.globs)
    ]
    runs = battery.Battery()
    for n in names:
        runs.submit(n)
    groups: dict[tuple[str, str], list[tuple[str, compare.Diff]]] = defaultdict(list)
    clean = []
    for n in names:
        stock, ours = runs.pair(n)
        unexplained, _ = compare.classify(n, compare.compare_runs(stock, ours))
        if not unexplained:
            clean.append(n)
        for d in unexplained:
            groups[(d.kind, shape(d))].append((n, d))
    print(f"{len(names)} scenarios, {len(clean)} without difference: {clean}\n")
    for (kind, key), items in sorted(groups.items(), key=lambda kv: (-len(kv[1]), kv[0])):
        scenarios = sorted({n for n, _ in items})
        print(f"[{kind}] {key}: {len(items)} diffs in {len(scenarios)} scenarios")
        for n, d in items[: args.samples]:
            print(f"    e.g. {n}: {d.render()}")


if __name__ == "__main__":
    main()
