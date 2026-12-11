# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""Which upstream tests the Rust code ports, read from ``// ported from`` markers.

A marker counts only when it belongs to a ``#[test]`` function: it is in the unbroken comment
block directly above the ``#[test]`` attribute (no blank line or code in between, attributes may
follow it), or among the first ``MAX_BODY_DISTANCE`` lines of the function body. A marker with no
such function (a comment next to a helper, an item that is not a test, a test that was deleted)
is reported as unanchored and not counted.
"""

from __future__ import annotations

import collections
import re
from dataclasses import dataclass, replace
from pathlib import Path

MAX_BODY_DISTANCE = 3

PORTED_FROM = re.compile(r"ported from\s+(\S+?\.py)::(?:(\w+)::)?(\w+)")
# `// ported from ...::test_x`: same upstream file and class as the previous full reference
PORTED_FROM_SHORT = re.compile(r"ported from\s+\.\.\.::(\w+)")
TEST_ATTRIBUTE = re.compile(r"#\[(?:test|tokio::test)\]")
FN_NAME = re.compile(r"\bfn\s+(\w+)")


@dataclass(frozen=True)
class Marker:
    line: int
    upstream_file: str
    upstream_class: str | None
    upstream_test: str
    rust_fn: str | None = None

    @property
    def test_id(self) -> str:
        if self.upstream_class:
            return f"{self.upstream_class}::{self.upstream_test}"
        return self.upstream_test


def _parse_marker(line: str, last: tuple[str, str | None] | None, number: int):
    """The marker on ``line`` (None when there is none) and the new "last full reference"."""
    if m := PORTED_FROM.search(line):
        upstream_file, upstream_class, test = m.groups()
        last = (upstream_file, upstream_class)
    elif (short := PORTED_FROM_SHORT.search(line)) and last:
        (upstream_file, upstream_class), test = last, short.group(1)
    else:
        return None, last
    if test.startswith("Test"):  # a class header, not a test
        return None, last
    return Marker(number, upstream_file, upstream_class, test), last


def scan(source: str) -> tuple[list[Marker], list[Marker]]:
    """``(anchored, unanchored)`` markers of one Rust source; anchored ones carry the fn name."""
    anchored: list[Marker] = []
    unanchored: list[Marker] = []
    pending: list[Marker] = []  # markers in the comment block above the next item
    armed = False  # a `#[test]` attribute is waiting for its `fn`
    open_fn: tuple[int, str, int] | None = None  # (line, name, indent) of the `#[test]` fn being read
    last = None
    for number, raw in enumerate(source.splitlines(), start=1):
        line = raw.strip()
        indent = len(raw) - len(raw.lstrip())
        if open_fn and line == "}" and indent == open_fn[2]:
            open_fn = None
            continue
        marker, last = _parse_marker(line, last, number)
        if marker:
            if open_fn and number - open_fn[0] <= MAX_BODY_DISTANCE:
                anchored.append(replace(marker, rust_fn=open_fn[1]))
            else:
                pending.append(marker)
            continue
        if TEST_ATTRIBUTE.fullmatch(line):
            armed = True
            continue
        if armed and (fn := FN_NAME.search(line)):
            anchored += [replace(m, rust_fn=fn.group(1)) for m in pending]
            pending, armed = [], False
            open_fn = None if line.endswith("}") else (number, fn.group(1), indent)
            continue
        if line.startswith("//") or line.startswith("#["):
            continue
        unanchored += pending  # a blank line or code ends the comment block
        pending, armed = [], False
    unanchored += pending
    return anchored, unanchored


def _resolve(marker: Marker, inventory: dict[str, list[str]], by_base: dict[str, list[str]]):
    """``(upstream file, test id)`` of ``marker`` in the inventory, or None."""
    test_id = marker.test_id
    files = by_base.get(Path(marker.upstream_file).name, [])
    candidates = [u for u in files if test_id in inventory[u]]
    if not candidates:  # class guessed wrong by a short `...::test` reference: unique name match
        alt = [(u, i) for u in files for i in inventory[u] if i.split("::")[-1] == marker.upstream_test]
        if len(alt) == 1:
            return alt[0]
    if len(candidates) > 1:
        hinted = [u for u in candidates if marker.upstream_file.endswith(u) or u.endswith(marker.upstream_file)]
        candidates = hinted or candidates
    return (candidates[0], test_id) if candidates else None


@dataclass
class RustPorts:
    """Result of scanning ``crates/``."""

    found: dict[str, set[str]]  # upstream file -> test ids with a `#[test]` fn behind the marker
    functions: dict[tuple[str, str], list[tuple[str, str]]]  # (file, id) -> [(rust file, fn)]
    unresolved: list[str]  # anchored markers that match no inventory entry
    unanchored: list[str]  # markers with no `#[test]` fn within reach
    marker_comments: int  # every marker, anchored or not (what a plain comment regex counts)
    legacy_found: dict[str, set[str]]  # what counting every marker would have credited


def rust_ports(root: Path, inventory: dict[str, list[str]]) -> RustPorts:
    by_base: dict[str, list[str]] = collections.defaultdict(list)
    for up in inventory:
        by_base[Path(up).name].append(up)
    result = RustPorts(collections.defaultdict(set), collections.defaultdict(list), [], [], 0,
                       collections.defaultdict(set))
    for rs in sorted((root / "crates").rglob("*.rs")):
        rel = rs.relative_to(root).as_posix()
        anchored, unanchored = scan(rs.read_text())
        result.marker_comments += len(anchored) + len(unanchored)
        for marker in unanchored:
            if hit := _resolve(marker, inventory, by_base):
                result.legacy_found[hit[0]].add(hit[1])
            result.unanchored.append(f"{rel}:{marker.line}: {marker.upstream_file}::{marker.test_id}")
        for marker in anchored:
            hit = _resolve(marker, inventory, by_base)
            if hit is None:
                result.unresolved.append(f"{rel}:{marker.line}: {marker.upstream_file}::{marker.test_id}")
                continue
            result.found[hit[0]].add(hit[1])
            result.legacy_found[hit[0]].add(hit[1])
            result.functions[hit].append((rel, marker.rust_fn))
    return result
