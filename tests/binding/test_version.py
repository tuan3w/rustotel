"""The package version has one source, the Cargo workspace; every copy must follow it."""

import re
import tomllib
from pathlib import Path

import rustotel

ROOT = Path(__file__).resolve().parents[2]


def first_match(path, pattern):
    match = re.search(pattern, (ROOT / path).read_text(), re.MULTILINE)
    assert match, f"{path} has no match for {pattern}"
    return match.group(1)


def test_pyproject_takes_the_version_from_cargo():
    project = tomllib.loads((ROOT / "pyproject.toml").read_text())["project"]

    assert "version" not in project
    assert "version" in project["dynamic"]


def test_every_declared_version_is_the_workspace_version():
    cargo = first_match("Cargo.toml", r'^version = "([^"]+)"')

    assert rustotel.__version__ == cargo
    assert first_match("python/rustotel-0.1.0.dist-info/METADATA", r"^Version: (.+)$") == cargo
    assert (ROOT / f"python/rustotel-{cargo}.dist-info").is_dir()


def test_the_dev_dist_info_declares_the_entry_points_of_pyproject():
    project = tomllib.loads((ROOT / "pyproject.toml").read_text())["project"]
    shim = (ROOT / "python/rustotel-0.1.0.dist-info/entry_points.txt").read_text()

    for group, entries in project["entry-points"].items():
        for name, target in entries.items():
            assert f"[{group}]" in shim
            assert f"{name} = {target}" in shim


def test_the_dev_dist_info_declares_the_dependencies_of_pyproject():
    project = tomllib.loads((ROOT / "pyproject.toml").read_text())["project"]
    wanted = {re.sub(r"\s+", "", d) for d in project["dependencies"]}
    for extra, deps in project["optional-dependencies"].items():
        wanted |= {re.sub(r"\s+", "", d) + f';extra=="{extra}"' for d in deps}
    metadata = (ROOT / "python/rustotel-0.1.0.dist-info/METADATA").read_text()
    shim = {re.sub(r"\s+", "", m) for m in re.findall(r"^Requires-Dist: (.+)$", metadata, re.MULTILINE)}

    assert shim == wanted
    assert first_match("python/rustotel-0.1.0.dist-info/METADATA", r"^Requires-Python: (.+)$") == project["requires-python"]
