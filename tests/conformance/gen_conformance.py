# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""Generate ``CONFORMANCE.md`` from mechanical sources (no hand counting).

* upstream inventory: ``inventory.json`` (``inventory.py``: AST walk of the upstream tests)
* ported to pytest: the same ``Class::test`` id exists (AST) in the mapped file under
  ``tests/conformance`` (``classification.MAPPING``)
* ported to Rust: ``// ported from <file>::<Class>::<test>`` comments under ``crates/`` that belong to a
  ``#[test]`` fn (above it, or in the first lines of its body; ``rust_ports.py``); other markers are
  listed, not counted
* stock code under test: ported pytest tests whose subject is a stock SDK class re-exported by
  rustotel (``classification.STOCK_CODE_UNDER_TEST``), shown apart from native coverage
* skipped / n.a.: ``classification.CLASSIFICATION`` (with reasons)
* optional ``--junit results.xml``: pass/fail/xfail/skip counts of the pytest files

Usage (from the repo root):
    python tests/conformance/gen_conformance.py [--junit junit.xml] > CONFORMANCE.md
Exit status 1 (and a message on stderr) when an upstream test has no disposition
or a classification entry is stale.
"""

from __future__ import annotations

import argparse
import ast
import collections
import fnmatch
import json
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
sys.path.insert(0, str(HERE))
import classification  # noqa: E402
import rust_ports  # noqa: E402


def pytest_ids(path: Path) -> set[str]:
    tree = ast.parse(path.read_text())
    ids = set()
    for node in tree.body:
        if isinstance(node, ast.ClassDef):
            for item in node.body:
                if isinstance(item, (ast.FunctionDef, ast.AsyncFunctionDef)) and item.name.startswith("test"):
                    ids.add(f"{node.name}::{item.name}")
        elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name.startswith("test"):
            ids.add(node.name)
    return ids


failures: list[tuple[str, str, str]] = []
xfails: list[tuple[str, str, str]] = []


def junit_counts(path: Path) -> dict[str, collections.Counter]:
    """pytest file (relative to tests/conformance) -> Counter(passed/failed/xfailed/skipped)."""
    files = sorted(
        (p.relative_to(HERE).as_posix() for p in HERE.rglob("test_*.py")), key=len, reverse=True
    )
    modules = {f: f[: -len(".py")].replace("/", ".") for f in files}
    counts: dict[str, collections.Counter] = collections.defaultdict(collections.Counter)
    failures.clear()
    xfails.clear()
    for case in ET.parse(path).getroot().iter("testcase"):
        classname = case.get("classname", "")
        key = next(
            (
                f
                for f, mod in modules.items()
                if classname.startswith((mod + ".", "conformance." + mod + "."))
                or classname in (mod, "conformance." + mod)
            ),
            None,
        )
        if key is None:
            continue
        if case.find("failure") is not None or case.find("error") is not None:
            counts[key]["failed"] += 1
            node = case.find("failure") if case.find("failure") is not None else case.find("error")
            test_id = classname.rsplit(".", 1)[-1] + "::" + case.get("name", "")
            failures.append((key, test_id, (node.get("message") or "").splitlines()[0][:160] if node.get("message") else ""))
        elif (sk := case.find("skipped")) is not None:
            is_xfail = sk.get("type") == "pytest.xfail"
            counts[key]["xfailed" if is_xfail else "skipped"] += 1
            if is_xfail:
                xfails.append((key, classname.rsplit(".", 1)[-1] + "::" + case.get("name", ""), (sk.get("message") or "")))
        else:
            counts[key]["passed"] += 1
    return counts


def classify(up_file: str, test_id: str, ported: bool):
    for pattern, status, reason in classification.CLASSIFICATION.get(up_file, []):
        if fnmatch.fnmatchcase(test_id, pattern):
            return pattern, status, reason
    return None


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--junit")
    args = ap.parse_args()
    inventory = json.loads((HERE / "inventory.json").read_text())
    ports = rust_ports.rust_ports(ROOT, inventory)
    rust = ports.found
    junit = junit_counts(Path(args.junit)) if args.junit else None

    errors = []
    rows = []
    reasons = collections.defaultdict(list)  # (status, reason) -> ids
    extras = {}
    totals = collections.Counter()
    for up_file, ids in inventory.items():
        mapped = classification.MAPPING.get(up_file)
        py_ids = pytest_ids(HERE / mapped) if mapped else set()
        c = collections.Counter()
        for test_id in ids:
            in_py = test_id in py_ids
            in_rust = test_id in rust.get(up_file, set())
            cl = classify(up_file, test_id, in_py)
            if in_py:
                c["py"] += 1
                if classification.stock_code_under_test(up_file, test_id):
                    c["stock"] += 1
                if in_rust:
                    c["py_and_rust"] += 1
                continue
            if in_rust:
                c["rust_only"] += 1
                continue
            if cl is None:
                errors.append(f"unclassified upstream test: {up_file}::{test_id}")
                continue
            c[cl[1]] += 1
            reasons[(cl[1], cl[2])].append(f"{Path(up_file).name}::{test_id}")
        # classification of tests that do not exist upstream / explicit entries that are ported
        for pattern, status, _ in classification.CLASSIFICATION.get(up_file, []):
            if "*" not in pattern:
                if pattern not in ids:
                    errors.append(f"stale classification (no such upstream test): {up_file}::{pattern}")
                elif pattern in py_ids:
                    errors.append(f"classified but ported to pytest: {up_file}::{pattern}")
        for pattern, _ in classification.STOCK_CODE_UNDER_TEST.get(up_file, []):
            if not any(fnmatch.fnmatchcase(i, pattern) for i in py_ids & set(ids)):
                errors.append(f"stale stock-code entry (matches no ported test): {up_file}::{pattern}")
        if mapped:
            extra = sorted(py_ids - set(ids))
            if extra:
                extras[mapped] = extra
        c["rust_total"] = len(rust.get(up_file, set()) & set(ids))
        c["rust_legacy"] = len(ports.legacy_found.get(up_file, set()) & set(ids))
        c["total"] = len(ids)
        rows.append((up_file, mapped, c))
        totals.update(c)
    if errors:
        print("\n".join(errors), file=sys.stderr)
        return 1

    out = []
    w = out.append
    w("# CONFORMANCE\n")
    w("Generated by `tests/conformance/gen_conformance.py` from `tests/conformance/inventory.json` "
      "(AST walk of the upstream test files, `inventory.py`), the pytest files in `tests/conformance/` "
      "(same `Class::test` id = ported), the `// ported from <file>::<Class>::<test>` comments under "
      "`crates/` (Rust ports) and `tests/conformance/classification.py` (skipped / not applicable, with "
      "reasons). Do not edit by hand.\n")
    w("Upstream: `opentelemetry-python` tag `v1.45.3` (`0d6a1375`), see `PORTING.md`.\n")
    w("Columns: **total** upstream tests; **pytest** ported to Python and run against the `rustotel` "
      "package (kept name; adapted where the test pokes SDK internals, each adaptation is commented in "
      "the file); **of which stock code** the pytest tests whose subject is a stock SDK class that "
      "`rustotel` re-exports (they do not measure the native code, see below); **Rust** ported to Rust "
      "(a `// ported from` marker above a `#[test]` fn or in the first lines of its body; of which also in pytest); "
      "**skipped** in scope but not covered (reason below); **n.a.** not applicable by design (reason below). "
      "Every upstream test falls in exactly one of pytest / Rust-only / skipped / n.a.; "
      "`total = pytest + Rust-only + skipped + n.a.`. Native coverage in pytest is "
      "`pytest - of which stock code`.\n")
    hdr = "| upstream file | total | pytest | of which stock code | Rust (also pytest) | Rust only | skipped | n.a. |"
    if junit is not None:
        hdr += " pytest result (passed/failed/xfailed/skipped) |"
    w(hdr)
    w("|" + "---|" * (hdr.count("|") - 1))
    for up_file, mapped, c in rows:
        line = (f"| `{up_file}` | {c['total']} | {c['py']} | {c['stock']} | {c['rust_total']} ({c['py_and_rust']}) | "
                f"{c['rust_only']} | {c['skipped']} | {c['n.a.']} |")
        if junit is not None:
            jc = junit.get(mapped, collections.Counter()) if mapped else collections.Counter()
            line += f" {jc['passed']}/{jc['failed']}/{jc['xfailed']}/{jc['skipped']} |" if mapped else " - |"
        w(line)
    t = totals
    line = (f"| **total** | **{t['total']}** | **{t['py']}** | **{t['stock']}** | **{t['rust_total']} ({t['py_and_rust']})** | "
            f"**{t['rust_only']}** | **{t['skipped']}** | **{t['n.a.']}** |")
    if junit is not None:
        agg = collections.Counter()
        for f, k in junit.items():
            if f in {m for m in classification.MAPPING.values() if m}:
                agg.update(k)
        line += f" {agg['passed']}/{agg['failed']}/{agg['xfailed']}/{agg['skipped']} |"
    w(line + "\n")
    w("Rust counts come from `// ported from` markers that sit "
      f"above a `#[test]` fn (or in its first {rust_ports.MAX_BODY_DISTANCE} body lines) in `crates/` (mechanical, "
      "`rust_ports.py`; `rustotel_specific/test_rust_port_markers.py` checks the scanner and, with "
      "`RUSTOTEL_CARGO_LIST=1`, that every counted fn is listed by `cargo test -- --list`). The owners' own "
      "classification tables (`## Tests` sections, including their not-applicable / deviation notes) are in:\n")
    for name in ("core-a", "core-b", "otlp"):
        path = ROOT / "porting" / f"{name}.md"
        n_rows = None
        if path.exists() and "\n## Tests" in path.read_text():
            section = path.read_text().split("\n## Tests", 1)[1].split("\n## ", 1)[0]
            n_rows = sum(1 for line in section.splitlines() if line.startswith("| `"))
        w(f"- `porting/{name}.md`: " + (f"`## Tests` present ({n_rows} table rows)" if n_rows is not None else "`## Tests` section not written yet"))
    w("")
    legacy = totals["rust_legacy"]
    w("### Rust marker accounting\n")
    w(f"- `// ported from` comments under `crates/`: {ports.marker_comments}")
    w(f"- credited (marker belongs to a `#[test]` fn, matches an upstream test): **{totals['rust_total']}** "
      f"distinct upstream tests")
    w(f"- credited when every marker comment counted, as earlier versions of this file did: {legacy}; "
      f"the difference, **{legacy - totals['rust_total']}**, is markers with no `#[test]` fn behind them")
    w(f"- unanchored markers (not counted): {len(ports.unanchored)}")
    for u in ports.unanchored:
        w(f"  - `{u}`")
    w(f"- anchored markers that match no upstream test of the inventory (not counted): {len(ports.unresolved)}")
    for u in ports.unresolved:
        w(f"  - `{u}`")
    w("")

    w("## Ported pytest tests whose subject is stock code\n")
    w("These pytest tests pass independently of the native code by construction; they pin what users get from "
      "`rustotel.*` and show that the native objects feed stock classes correctly, but they are not evidence "
      "about the native implementation (`classification.STOCK_CODE_UNDER_TEST`):\n")
    for up_file, entries in classification.STOCK_CODE_UNDER_TEST.items():
        ported = pytest_ids(HERE / classification.MAPPING[up_file])
        for pattern, reason in entries:
            n = sum(1 for i in ported & set(inventory[up_file]) if fnmatch.fnmatchcase(i, pattern))
            w(f"- `{Path(up_file).name}` `{pattern}` ({n}): {reason}")
    w("")
    w("## pytest files (where each upstream file went)\n")
    w("| upstream file | pytest file |\n|---|---|")
    for up_file, mapped, _ in rows:
        w(f"| `{up_file}` | {'`tests/conformance/' + mapped + '`' if mapped else '-'} |")
    w("")

    w("## Skipped and not applicable: reasons\n")
    for status, title in (("skipped", "skipped (in scope, not covered)"), ("n.a.", "not applicable")):
        w(f"### {title}\n")
        for (st, reason), tests in sorted(reasons.items(), key=lambda kv: (-len(kv[1]), kv[0][1])):
            if st != status:
                continue
            w(f"- **{len(tests)}** - {reason}")
            names = ", ".join(f"`{n}`" for n in tests)
            if len(tests) <= 12:
                w(f"  - {names}")
            else:
                w(f"  - {', '.join('`' + n + '`' for n in tests[:6])}, ... ({len(tests) - 6} more)")
        w("")

    mapped_files = {m for m in classification.MAPPING.values() if m}
    unmapped = sorted(
        p.relative_to(HERE).as_posix() for p in HERE.rglob("test_*.py")
        if p.relative_to(HERE).as_posix() not in mapped_files
    )
    if unmapped:
        w("## rustotel-specific pytest files (no upstream counterpart)\n")
        w("Contract tests of the parts rustotel adds or replaces (native sampler / id-generator conversion "
          "parity with the stock SDK, the native BatchSpanProcessor + OTLP exporter pipeline). "
          "Not counted in the upstream matrix above.\n")
        w("| file | tests |" + (" passed/failed/xfailed/skipped |" if junit is not None else ""))
        w("|---|---|" + ("---|" if junit is not None else ""))
        for f in unmapped:
            n = len(pytest_ids(HERE / f))
            row = f"| `tests/conformance/{f}` | {n} |"
            if junit is not None:
                jc = junit.get(f, collections.Counter())
                row += f" {jc['passed']}/{jc['failed']}/{jc['xfailed']}/{jc['skipped']} |"
            w(row)
        w("")
    if junit is not None:
        unexplained = [f for f in failures if f[1].split("[")[0] not in classification.FINDINGS]
        w("## Open findings (failing pytest tests: rustotel deviates from the stock SDK)\n")
        if not failures:
            w("None: every ported test passes (documented skips/xfails aside).\n")
        else:
            w("| test | what differs | status |\n|---|---|---|")
            for f, tid, msg in sorted(failures):
                note = classification.FINDINGS.get(tid.split("[")[0], "")
                w(f"| `{f}::{tid}` | {note or msg} | {'reported' if note else 'UNTRIAGED'} |")
            w("")
        w("## Documented deviations (`xfail(strict=True)`)\n")
        if not xfails:
            w("None.\n")
        else:
            w("Failing by design: the deviation is intentional and documented by the owner (`porting/py.md`); "
              "strict xfail makes the suite fail when the deviation disappears.\n")
            w("| test | reason |\n|---|---|")
            for f, tid, msg in sorted(xfails):
                w(f"| `{f}::{tid}` | {msg.removeprefix('reason: ')} |")
            w("")
        if unexplained:
            print("untriaged failures: " + ", ".join(f[1] for f in unexplained), file=sys.stderr)
    if extras:
        w("## Additional pytest tests (not upstream names)\n")
        w("Tests present in the ported files that do not exist upstream under that id.\n")
        for f, names in extras.items():
            w(f"- `{f}`: " + ", ".join(f"`{n}`" for n in names))
        w("")
    asgi = ROOT / "tests" / "asgi_conformance" / "INVENTORY.md"
    if asgi.exists():
        w("## ASGI, FastAPI and Starlette instrumentation (`opentelemetry-python-contrib` 0.66b3)\n")
        w("Upstream: tag `v0.66b3` (`39c8e192`). The ported tests are in `tests/asgi_conformance/` "
          "(`RUSTOTEL_ASGI_TARGET=stock` runs them against the stock instrumentation, the oracle); "
          "`INVENTORY.md` there lists every upstream test with its status and is generated by "
          "`gen_inventory.py` (AST walk, same name = ported). Totals:\n")
        summary = asgi.read_text().split("\n## ", 1)[0].splitlines()
        start = next(n for n, ln in enumerate(summary) if ln.startswith("| module |"))
        out.extend([*summary[start:], ""])
    sys.stdout.write("\n".join(out) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
