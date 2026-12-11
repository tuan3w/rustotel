# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: adapted to rustotel.
"""Mutation harness: does the test battery notice a deliberate bug in our ASGI instrumentation?

    python tests/asgi_parity/mutants/run_mutants.py [--specs specs.py] [--only a,b] [--jobs 2]

For every ``Mutant`` (name, file, exact old text, new text) of the specs module it

1. copies the worktree sources (``crates``, ``python``, ``tests``, manifests; no target dirs, no
   caches, no built ``.so``) to ``/tmp/asgi-mutants/<name>``,
2. applies the edit, failing loudly unless ``old`` occurs exactly once in ``file``,
3. builds the native module in DEBUG (``taskset -c 14-19 cargo build -p rustotel-py -j 3`` with the
   shared ``CARGO_TARGET_DIR=/tmp/otel-target-mutants``) and copies ``lib_native.so`` to the
   scratch ``python/rustotel/_native.abi3.so``. A mutant that touches only ``python/`` and
   ``tests/`` reuses the module built from the unmutated tree (built once, ``_baseline``),
4. runs the suites against the scratch tree (``PYTHONPATH=<scratch>/python``, ``ROTEL_PYDIR`` for
   the subprocess battery) and reports ``KILLED`` (a test failed: which ones), ``SURVIVED``
   (everything passed: the battery has a hole), ``BUILD_FAILED`` (the mutant does not compile:
   fix the spec, it proves nothing) or ``KILLED (timeout)``.

The baseline (unmutated tree) is run first and must be green: otherwise every mutant would look
killed. Results are also written to ``/tmp/asgi-mutants/report.json``.
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from dataclasses import asdict, dataclass, field
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
SCRATCH = Path(os.environ.get("ASGI_MUTANTS_DIR", "/tmp/asgi-mutants"))
TARGET_DIR = os.environ.get("ASGI_MUTANTS_TARGET_DIR", "/tmp/otel-target-mutants")
CARGO_HOME = os.environ.get("CARGO_HOME", "/tmp/cargo-otel")
CPUSET = os.environ.get("ASGI_MUTANTS_CPUSET", "14-19")
PYTHON = os.environ.get("PARITY_PYTHON", sys.executable)
SOURCES = ("crates", "python", "tests", "Cargo.toml", "Cargo.lock", "pyproject.toml", "clippy.toml")
IGNORE = shutil.ignore_patterns("target", "__pycache__", "*.so", "*.pyc", ".git", ".pytest_cache")
DEFAULT_SUITES = ("tests/asgi_native", "tests/asgi_conformance", "tests/asgi_parity")
NAME = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.-]*$")
SUITE_TIMEOUT_S = 1800
BUILD_TIMEOUT_S = 3600

_build_lock = threading.Lock()  # one cargo at a time: they share a target dir (and its lock) anyway


@dataclass(frozen=True)
class Mutant:
    """One deliberate bug. ``file`` is relative to the repository root; ``old`` must occur exactly
    once in it. ``symptom`` and ``catcher`` document what must notice it (see ``IDEAS.md``)."""

    name: str
    file: str
    old: str
    new: str
    symptom: str = ""
    catcher: str = ""


@dataclass
class Outcome:
    name: str
    status: str  # KILLED | SURVIVED | BUILD_FAILED | KILLED (timeout) | BASELINE_FAILED
    failed_tests: list[str] = field(default_factory=list)
    seconds: float = 0.0
    detail: str = ""


class SpecError(SystemExit):
    pass


def copy_sources(dest: Path) -> None:
    if dest.exists():
        shutil.rmtree(dest)
    dest.mkdir(parents=True)
    for item in SOURCES:
        src = REPO / item
        # fresh modification times: cargo shares the artifacts of path crates between scratch trees
        # and rebuilds only what looks newer than them, so copies that keep the old times of the
        # sources would reuse the build of another mutant
        if src.is_dir():
            shutil.copytree(src, dest / item, ignore=IGNORE, copy_function=shutil.copy)
        elif src.exists():
            shutil.copy(src, dest / item)


def apply_mutant(root: Path, mutant: Mutant) -> None:
    target = root / mutant.file
    if not NAME.match(mutant.name):
        raise SpecError(f"mutant name {mutant.name!r} must match {NAME.pattern}")
    if not mutant.file.startswith(("crates/", "python/", "tests/")) or ".." in mutant.file:
        raise SpecError(
            f"{mutant.name}: file {mutant.file!r} must be inside crates/, python/ or tests/"
        )
    if not target.is_file():
        raise SpecError(f"{mutant.name}: {mutant.file} does not exist in the worktree")
    if mutant.old == mutant.new:
        raise SpecError(f"{mutant.name}: old and new are identical: not a mutation")
    text = target.read_text()
    count = text.count(mutant.old)
    if count != 1:
        raise SpecError(
            f"{mutant.name}: old text found {count} times in {mutant.file} (need exactly 1):\n"
            f"{mutant.old!r}"
        )
    target.write_text(text.replace(mutant.old, mutant.new))


def touches_native(mutant: Mutant | None) -> bool:
    return (
        mutant is None
        or mutant.file.startswith("crates/")
        or mutant.file in ("Cargo.toml", "Cargo.lock")
    )


def build_native(root: Path, log: Path, dry_run: bool = False) -> str | None:
    """Debug-build the extension of ``root``; returns None or the tail of the compiler output."""
    env = {**os.environ, "CARGO_HOME": CARGO_HOME, "CARGO_TARGET_DIR": TARGET_DIR}
    taskset = shutil.which("taskset")
    cmd = [
        *(["taskset", "-c", CPUSET] if taskset else []),
        "cargo",
        "build",
        "-p",
        "rustotel-py",
        "-j",
        "3",
        "--message-format=json-render-diagnostics",
    ]
    if dry_run:
        print(
            f"[dry-run] (cd {root} && {' '.join(cmd)}) && cp {TARGET_DIR}/debug/lib_native.so ..."
        )
        return None
    with _build_lock:
        proc = subprocess.run(
            cmd, cwd=root, env=env, capture_output=True, text=True, timeout=BUILD_TIMEOUT_S
        )
        log.write_text(proc.stdout + proc.stderr)
        if proc.returncode != 0:
            return "\n".join((proc.stderr or proc.stdout).strip().splitlines()[-25:])
        artifact = built_module(proc.stdout)
        if artifact is None:
            return "cargo did not report the _native module"
        shutil.copy2(artifact, root / "python/rustotel/_native.abi3.so")
    return None


def built_module(cargo_json: str) -> Path | None:
    """The ``_native`` cdylib cargo reports for this build. ``debug/lib_native.so`` is shared by
    every scratch tree and is not refreshed when a tree is already up to date, so it is not used."""
    found = None
    for line in cargo_json.splitlines():
        try:
            message = json.loads(line)
        except ValueError:
            continue
        if message.get("reason") == "compiler-artifact" and message["target"]["name"] == "_native":
            found = next((Path(f) for f in message["filenames"] if f.endswith(".so")), found)
    return found


def run_suites(
    root: Path, suites: tuple[str, ...], extra: list[str], all_failures: bool
) -> tuple[list[str], str, bool]:
    """(failed test ids, output tail, timed out). The suites run in separate pytest processes so one
    broken suite does not hide the others."""
    env = {k: v for k, v in os.environ.items() if not re.match(r"^(OTEL_|PYTHONPATH$)", k)}
    env.update(
        PYTHONPATH=os.pathsep.join([str(root / "python"), str(root / "tests")]),
        ROTEL_PYDIR=str(root / "python"),
        PARITY_PYTHON=PYTHON,
        PYTHONDONTWRITEBYTECODE="1",
        RUSTOTEL_ASGI_TARGET="rustotel",
    )
    failed: list[str] = []
    tail = ""
    for suite in suites:
        if not (root / suite).exists():
            continue
        cmd = [
            PYTHON,
            "-m",
            "pytest",
            suite,
            "-q",
            "-p",
            "no:cacheprovider",
            "-rf",
            "--no-header",
            *([] if all_failures else ["-x"]),
            *extra,
        ]
        try:
            proc = subprocess.run(
                cmd, cwd=root, env=env, capture_output=True, text=True, timeout=SUITE_TIMEOUT_S
            )
        except subprocess.TimeoutExpired:
            return failed + [f"{suite}: timeout after {SUITE_TIMEOUT_S}s"], tail, True
        out = proc.stdout + proc.stderr
        tail = "\n".join(out.strip().splitlines()[-30:])
        suite_failed = [m.group(1) for m in re.finditer(r"^(?:FAILED|ERROR) (\S+)", out, re.M)]
        if not suite_failed and proc.returncode not in (0, 5):  # 5: nothing collected
            suite_failed = [f"{suite}: pytest exited {proc.returncode}"]
        failed += suite_failed
        if suite_failed and not all_failures:
            break
    return failed, tail, False


def baseline(suites: tuple[str, ...], extra: list[str], so: Path | None, dry_run: bool) -> Path:
    """Unmutated copy, built once; returns the path of its native module. Must pass its suites."""
    root = SCRATCH / "_baseline"
    if dry_run:
        build_native(root, root / "build.log", dry_run=True)
        return root / "python/rustotel/_native.abi3.so"
    copy_sources(root)
    module = root / "python/rustotel/_native.abi3.so"
    if so is not None:
        shutil.copy2(so, module)
    elif error := build_native(root, SCRATCH / "baseline-build.log"):
        raise SystemExit(f"the unmutated tree does not build:\n{error}")
    failed, tail, timed_out = run_suites(root, suites, extra, all_failures=False)
    if failed or timed_out:
        raise SystemExit(
            "baseline (unmutated) tree fails its own suites, every mutant would look killed:\n"
            + "\n".join(failed)
            + f"\n{tail}"
        )
    return module


def run_one(mutant: Mutant, args: argparse.Namespace, base_so: Path) -> Outcome:
    started = time.monotonic()
    root = SCRATCH / mutant.name
    copy_sources(root)
    apply_mutant(root, mutant)
    module = root / "python/rustotel/_native.abi3.so"
    if touches_native(mutant):
        error = build_native(root, root / "build.log", args.dry_run)
        if error:
            return Outcome(
                mutant.name, "BUILD_FAILED", seconds=time.monotonic() - started, detail=error
            )
    elif not args.dry_run:
        shutil.copy2(base_so, module)
    if args.dry_run:
        return Outcome(mutant.name, "DRY_RUN", seconds=time.monotonic() - started)
    failed, tail, timed_out = run_suites(
        root, tuple(args.suites), args.pytest_args, args.all_failures
    )
    status = "KILLED (timeout)" if timed_out else "KILLED" if failed else "SURVIVED"
    if not args.keep:
        shutil.rmtree(root, ignore_errors=True)
    return Outcome(mutant.name, status, failed, time.monotonic() - started, "" if failed else tail)


def load_specs(path: Path) -> list[Mutant]:
    spec = importlib.util.spec_from_file_location("mutant_specs", path)
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    sys.modules["mutant_specs"] = module
    spec.loader.exec_module(module)
    mutants = list(module.MUTANTS)
    names = [m.name for m in mutants]
    if len(set(names)) != len(names):
        raise SpecError(
            f"duplicate mutant names: {sorted({n for n in names if names.count(n) > 1})}"
        )
    return mutants


def parse_args(argv: list[str]) -> argparse.Namespace:
    p = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    p.add_argument("--specs", type=Path, default=HERE / "specs.py", help="module defining MUTANTS")
    p.add_argument("--only", default="", help="comma separated mutant names")
    p.add_argument(
        "--jobs", type=int, default=2, help="mutants tested in parallel (builds are serial)"
    )
    p.add_argument(
        "--suites",
        nargs="+",
        default=list(DEFAULT_SUITES),
        help="pytest paths, relative to the repo",
    )
    p.add_argument(
        "--pytest-args",
        nargs=argparse.REMAINDER,
        default=[],
        help="extra pytest arguments (last option)",
    )
    p.add_argument(
        "--all-failures", action="store_true", help="do not stop at the first failing test"
    )
    p.add_argument(
        "--so", type=Path, help="prebuilt native module for the baseline and python-only mutants"
    )
    p.add_argument("--keep", action="store_true", help="keep the scratch trees of finished mutants")
    p.add_argument(
        "--no-baseline", action="store_true", help="skip the green-baseline check (needs --so)"
    )
    p.add_argument(
        "--dry-run",
        action="store_true",
        help="validate the specs, copy and apply, print the commands",
    )
    return p.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    mutants = load_specs(args.specs)
    if args.only:
        wanted = set(args.only.split(","))
        unknown = wanted - {m.name for m in mutants}
        if unknown:
            raise SpecError(f"unknown mutants: {sorted(unknown)}")
        mutants = [m for m in mutants if m.name in wanted]
    if not mutants:
        print(f"no mutants in {args.specs}: nothing to do (specs are written once the code exists)")
        return 2
    SCRATCH.mkdir(parents=True, exist_ok=True)
    suites = tuple(args.suites)
    if args.no_baseline:
        if not args.so:
            raise SpecError("--no-baseline needs --so")
        base_so = args.so
    else:
        base_so = baseline(suites, args.pytest_args, args.so, args.dry_run)
    with ThreadPoolExecutor(max_workers=max(args.jobs, 1)) as pool:
        outcomes = list(pool.map(lambda m: run_one(m, args, base_so), mutants))
    report(outcomes, mutants)
    (SCRATCH / "report.json").write_text(json.dumps([asdict(o) for o in outcomes], indent=1))
    survivors = [o for o in outcomes if o.status in ("SURVIVED", "BUILD_FAILED")]
    return 1 if survivors else 0


def report(outcomes: list[Outcome], mutants: list[Mutant]) -> None:
    by_name = {m.name: m for m in mutants}
    width = max(len(o.name) for o in outcomes)
    for o in outcomes:
        print(
            f"{o.name:<{width}}  {o.status:<17} {o.seconds:6.0f}s  {', '.join(o.failed_tests[:3])}"
        )
        if o.status in ("SURVIVED", "BUILD_FAILED"):
            m = by_name[o.name]
            print(
                f"    symptom expected: {m.symptom or '-'}; should be caught by: {m.catcher or '-'}"
            )
            print("    " + o.detail.replace("\n", "\n    ")[-1500:])
    killed = sum(o.status.startswith("KILLED") for o in outcomes)
    print(
        f"\n{killed}/{len(outcomes)} killed; survivors: "
        f"{[o.name for o in outcomes if o.status == 'SURVIVED'] or 'none'}; "
        f"build failures: {[o.name for o in outcomes if o.status == 'BUILD_FAILED'] or 'none'}"
    )


if __name__ == "__main__":
    raise SystemExit(main())
