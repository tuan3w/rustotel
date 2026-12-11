# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: adapted to rustotel.
"""Regenerates ``INVENTORY.md``: every upstream test and what became of it.

    <python> tests/asgi_conformance/gen_inventory.py > tests/asgi_conformance/INVENTORY.md

Upstream (read-only checkout, ``$RUSTOTEL_ASGI_UPSTREAM``, default
``/tmp/otel-upstream/opentelemetry-python-contrib``) and the ported modules are both parsed with
``ast``; nothing is imported or run. A test is *ported* when the ported module defines the same
``Class::test``. Its body is compared with the upstream one after the import aliases are
rewritten the way the port rewrote them (``otel_asgi.X`` -> ``target.asgi.X`` ...): any other
difference must be explained in ``DIFFERENCES`` below, and an explanation for a function that did
not change is an error, so the table can neither hide a modification nor go stale. Helpers that
are not tests (``setUp``, ``_create_app``, ...) are held to the same rule and listed separately.
"""

from __future__ import annotations

import ast
import os
import sys
from collections import Counter
from pathlib import Path

UPSTREAM = Path(
    os.environ.get("RUSTOTEL_ASGI_UPSTREAM", "/tmp/otel-upstream/opentelemetry-python-contrib")
)
HERE = Path(__file__).resolve().parent

# upstream instrumentation/<package>/tests/<module>.py -> ported module in this directory
MODULES = {
    "test_asgi_middleware": "opentelemetry-instrumentation-asgi",
    "test_asgi_custom_headers": "opentelemetry-instrumentation-asgi",
    "test_getter": "opentelemetry-instrumentation-asgi",
    "test_fastapi_instrumentation": "opentelemetry-instrumentation-fastapi",
    "test_fastapi_instrumentation_custom_headers": "opentelemetry-instrumentation-fastapi",
    "test_fastapi_instrumentation_wrapped": "opentelemetry-instrumentation-fastapi",
    "test_starlette_instrumentation": "opentelemetry-instrumentation-starlette",
}

# Upstream tests that are not ported: ``(module, Class, test) -> reason``.
SKIPPED: dict[tuple[str, str, str], str] = {}

_ENTRY_POINT = (
    "the stock test runs where its instrumentation is the only one installed, so it unpacks "
    "``entry_points(group='opentelemetry_instrumentor')`` / counts loaded instrumentors; here "
    "every instrumentor is registered, so the lookup is narrowed to the target's own entry point "
    "(``target.instrumentor_entry_points``, ``target.restrict_instrumentors_to``)"
)
_EXCLUDED = (
    "the patched name is a module attribute of the target's module, patched with "
    "``patch.object(target.<module>, ...)`` instead of by the stock dotted path"
)

# Functions whose body differs from upstream: ``(module, qualname) -> reason``.
DIFFERENCES: dict[tuple[str, str], str] = {
    (
        "test_asgi_middleware",
        "TestAsgiAttributes.test_collect_target_attribute_missing",
    ): "private `_collect_target_attribute` replaced by the `http.target` metric attribute it feeds (see `_duration_http_target`)",
    (
        "test_asgi_middleware",
        "TestAsgiAttributes.test_collect_target_attribute_fastapi",
    ): "private `_collect_target_attribute` replaced by the `http.target` metric attribute it feeds (see `_duration_http_target`)",
    (
        "test_asgi_middleware",
        "TestAsgiAttributes.test_collect_target_attribute_fastapi_mounted",
    ): "private `_collect_target_attribute` replaced by the `http.target` metric attribute it feeds (see `_duration_http_target`)",
    (
        "test_asgi_middleware",
        "TestAsgiAttributes.test_collect_target_attribute_fastapi_starlette_invalid",
    ): "private `_collect_target_attribute` replaced by the `http.target` metric attribute it feeds (see `_duration_http_target`)",
    (
        "test_fastapi_instrumentation",
        "TestFastAPIManualInstrumentation.test_uninstrument_app_restores_background_task_call",
    ): "the stock-only `BackgroundTask._otel_original_call` marker is replaced by what it guards: no `BackgroundTask` span after `uninstrument_app`",
    (
        "test_fastapi_instrumentation",
        "TestBaseManualFastAPI.test_custom_route_preserves_templated_path",
    ): "`iter_route_contexts` is patched in the stock module by its dotted path: the target's own module has none, its route lookup falls back to the stock `_get_route_details`",
    (
        "test_fastapi_instrumentation",
        "TestAutoInstrumentation.test_entry_point_exists",
    ): _ENTRY_POINT,
    (
        "test_fastapi_instrumentation",
        "TestAutoInstrumentation.test_instruments_with_fastapi_installed",
    ): _ENTRY_POINT,
    (
        "test_fastapi_instrumentation",
        "TestAutoInstrumentation.test_instruments_with_old_fastapi_installed",
    ): _ENTRY_POINT,
    (
        "test_fastapi_instrumentation",
        "TestAutoInstrumentation.test_instruments_without_fastapi_installed",
    ): _ENTRY_POINT,
    (
        "test_fastapi_instrumentation",
        "TestWrappedApplication.test_mark_span_internal_in_presence_of_span_from_other_framework",
    ): "debug `print(span.__dict__)` dropped: native spans have no `__dict__`",
    (
        "test_fastapi_instrumentation_wrapped",
        "TestWrappedApplication.test_mark_span_internal_in_presence_of_span_from_other_framework",
    ): "debug `print(span.__dict__)` dropped: native spans have no `__dict__`",
    (
        "test_fastapi_instrumentation",
        "TestBaseFastAPI.setUp",
    ): f"`_excluded_urls_from_env`: {_EXCLUDED}",
    (
        "test_starlette_instrumentation",
        "TestStarletteManualInstrumentation.setUp",
    ): f"`_excluded_urls`: {_EXCLUDED}",
    (
        "test_starlette_instrumentation",
        "TestBaseWithCustomHeaders.create_starlette_app",
    ): "starlette 1.x removed the `@app.route`/`@app.websocket_route` decorators; same routes through `routes=[...]`",
}

_ALIASES = {
    "otel_asgi": ("target", "asgi"),
    "otel_fastapi": ("target", "fastapi"),
    "otel_starlette": ("target", "starlette"),
}
_FROM_ASGI = {"OpenTelemetryMiddleware", "ASGIGetter"}


def _chain(*names: str) -> ast.expr:
    node: ast.expr = ast.Name(names[0], ast.Load())
    for name in names[1:]:
        node = ast.Attribute(node, name, ast.Load())
    return node


class _Port(ast.NodeTransformer):
    """The rewrite the port applied to references to the instrumentation under test."""

    def visit_Attribute(self, node: ast.Attribute) -> ast.AST:
        node = self.generic_visit(node)  # type: ignore[assignment]
        if isinstance(node.value, ast.Name) and node.value.id in _ALIASES:
            return ast.copy_location(
                ast.Attribute(_chain(*_ALIASES[node.value.id]), node.attr, node.ctx), node
            )
        return node

    def visit_Name(self, node: ast.Name) -> ast.AST:
        if node.id in _FROM_ASGI and isinstance(node.ctx, ast.Load):
            return ast.copy_location(
                ast.Attribute(_chain("target", "asgi"), node.id, node.ctx), node
            )
        return node


def _functions(tree: ast.Module) -> dict[str, ast.FunctionDef | ast.AsyncFunctionDef]:
    """Module level functions and class methods by qualified name."""
    found: dict[str, ast.FunctionDef | ast.AsyncFunctionDef] = {}
    for node in tree.body:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            found[node.name] = node
        elif isinstance(node, ast.ClassDef):
            for item in node.body:
                if isinstance(item, (ast.FunctionDef, ast.AsyncFunctionDef)):
                    found[f"{node.name}.{item.name}"] = item
    return found


def _dump(node: ast.AST) -> str:
    return ast.dump(node, include_attributes=False)


def _skips_itself(function: ast.FunctionDef | ast.AsyncFunctionDef) -> bool:
    return any(
        isinstance(n, ast.Call)
        and isinstance(n.func, ast.Attribute)
        and n.func.attr == "skipTest"
        and isinstance(n.func.value, ast.Name)
        and n.func.value.id == "self"
        for n in ast.walk(function)
    )


def build() -> tuple[list[tuple[str, str, str, str, str]], list[tuple[str, str, str]], list[str]]:
    """``(rows, helper_differences, errors)``; a row is ``(module, class, test, status, note)``."""
    rows: list[tuple[str, str, str, str, str]] = []
    helpers: list[tuple[str, str, str]] = []
    errors: list[str] = []
    used: set[tuple[str, str]] = set()
    for module, package in MODULES.items():
        upstream_path = UPSTREAM / "instrumentation" / package / "tests" / f"{module}.py"
        ported_path = HERE / f"{module}.py"
        upstream = _functions(ast.parse(upstream_path.read_text()))
        ported = _functions(ast.parse(ported_path.read_text())) if ported_path.exists() else {}
        for qualname, function in upstream.items():
            is_test = "." in qualname and function.name.startswith("test_")
            cls, _, name = qualname.rpartition(".")
            key = (module, qualname)
            reason = DIFFERENCES.get(key)
            skip = SKIPPED.get((module, cls, name))
            if is_test and skip is not None:
                rows.append((module, cls, name, "skipped", skip))
                continue
            if qualname not in ported:
                errors.append(f"{module}::{qualname} is neither ported nor in SKIPPED")
                continue
            same = _dump(_Port().visit(function)) == _dump(ported[qualname])
            if same and reason is not None:
                errors.append(f"{module}::{qualname} is unchanged but has a DIFFERENCES entry")
            if not same and reason is None:
                errors.append(
                    f"{module}::{qualname} differs from upstream without a DIFFERENCES entry"
                )
            if reason is not None:
                used.add(key)
            if not is_test:
                if reason is not None:
                    helpers.append((module, qualname, reason))
                continue
            if _skips_itself(function):
                rows.append(
                    (module, cls, name, "n.a.", "upstream skips this test itself (`skipTest`)")
                )
            elif reason is not None:
                rows.append((module, cls, name, "ported", f"retargeted: {reason}"))
            else:
                rows.append((module, cls, name, "ported", ""))
        for qualname, function in ported.items():
            if qualname not in upstream and function.name.startswith("test_"):
                errors.append(f"{module}::{qualname} is a test that does not exist upstream")
    for key in DIFFERENCES.keys() - used:
        errors.append(f"DIFFERENCES entry {key} matches no upstream function")
    return rows, helpers, errors


def used_names() -> dict[str, set[str]]:
    """``module -> names`` the ported tests use from ``target.<module>``, incl. patched ones."""
    names: dict[str, set[str]] = {"asgi": set(), "fastapi": set(), "starlette": set()}
    for module in MODULES:
        for node in ast.walk(ast.parse((HERE / f"{module}.py").read_text())):
            if (
                isinstance(node, ast.Attribute)
                and isinstance(node.value, ast.Attribute)
                and isinstance(node.value.value, ast.Name)
                and node.value.value.id == "target"
                and node.value.attr in names
            ):
                names[node.value.attr].add(node.attr)
            # patch.object(target.<module>, "<name>", ...)
            if (
                isinstance(node, ast.Call)
                and isinstance(node.func, ast.Attribute)
                and node.func.attr == "object"
                and len(node.args) >= 2
                and isinstance(node.args[0], ast.Attribute)
                and isinstance(node.args[0].value, ast.Name)
                and node.args[0].value.id == "target"
                and isinstance(node.args[1], ast.Constant)
            ):
                names[node.args[0].attr].add(node.args[1].value)
    return names


def render(rows, helpers) -> str:
    by_module: dict[str, Counter[str]] = {m: Counter() for m in MODULES}
    retargeted: Counter[str] = Counter()
    for module, _cls, _name, status, note in rows:
        by_module[module][status] += 1
        if note.startswith("retargeted"):
            retargeted[module] += 1
    out = [
        "# ASGI conformance: upstream test inventory",
        "",
        "Generated by `gen_inventory.py` (AST based, nothing is run); do not edit by hand.",
        "Upstream: `opentelemetry-python-contrib` @ `39c8e192ff768e5d6d09406ded6a9ba4b079f06c`",
        "(`instrumentation/opentelemetry-instrumentation-{asgi,fastapi,starlette}/tests`).",
        "",
        "Status: **ported** = same class and test name, same body up to the module aliasing of",
        "`target.py` (`retargeted` marks the bodies that needed more, with the reason);",
        "**skipped** = not ported (reason); **n.a.** = upstream does not run it either.",
        "A ported test also runs once per subclass that inherits it, so pytest collects more",
        "items than there are rows here.",
        "",
        "| module | tests | ported | of which retargeted | skipped | n.a. |",
        "|---|---:|---:|---:|---:|---:|",
    ]
    total: Counter[str] = Counter()
    for module, counts in by_module.items():
        n = sum(counts.values())
        out.append(
            f"| `{module}` | {n} | {counts['ported']} | {retargeted[module]} "
            f"| {counts['skipped']} | {counts['n.a.']} |"
        )
        total.update(counts)
    out.append(
        f"| **total** | **{sum(total.values())}** | **{total['ported']}** "
        f"| **{sum(retargeted.values())}** | **{total['skipped']}** | **{total['n.a.']}** |"
    )
    for module in MODULES:
        out += ["", f"## `{module}`", "", "| test | status | note |", "|---|---|---|"]
        for mod, cls, name, status, note in rows:
            if mod == module:
                out.append(f"| `{cls}::{name}` | {status} | {note} |")
    out += [
        "",
        "## Changed helpers (not tests)",
        "",
        "| helper | reason |",
        "|---|---|",
    ]
    for module, qualname, reason in helpers:
        out.append(f"| `{module}::{qualname}` | {reason} |")
    out += [
        "",
        "## Names the tests need from the target",
        "",
        "Used as `target.<module>.<name>` (`target.asgi` is `rustotel.instrumentation.asgi` or",
        "`opentelemetry.instrumentation.asgi`, ...). Underscore names are private upstream and are",
        "patched (`patch.object`) or read by the tests; ``target.instrumentor_entry_points`` also",
        "needs an `opentelemetry_instrumentor` entry point named `fastapi` loading from the target.",
        "",
        "| module | names |",
        "|---|---|",
    ]
    for module, names in used_names().items():
        out.append(f"| `{module}` | {', '.join(f'`{n}`' for n in sorted(names))} |")
    return "\n".join(out) + "\n"


def main() -> int:
    rows, helpers, errors = build()
    if errors:
        print("\n".join(errors), file=sys.stderr)
        return 1
    sys.stdout.write(render(rows, helpers))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
