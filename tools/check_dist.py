#!/usr/bin/env python3
"""Fail the release if dist/ is not exactly what we mean to publish.

    python tools/check_dist.py DIST --version 0.1.0 \
        --wheel-platform manylinux2014_x86_64.manylinux_2_17_x86_64 [--wheel-platform ...] \
        [--forbid <path of the build checkout> --forbid ...]

DIST holds exactly one sdist and one wheel per --wheel-platform, nothing else. Checks:

* the version is the Cargo workspace version and the one in the file names, PKG-INFO, METADATA;
* members have safe names (no absolute path, `..`, backslash, duplicate, symlink);
* wheel: only `rustotel/` and the dist-info, WHEEL tag equal to the file name tag, every
  `python/rustotel/*` file of the tree byte-identical, `_native.abi3.so` of the right format and
  architecture (the only binary), `py.typed` and `_native.pyi`, LICENSE/NOTICE/THIRD-PARTY-NOTICES
  byte-identical to the tree, both entry points, `License-Expression: Apache-2.0`, the same
  dependencies as pyproject.toml, no embedded SBOM, no --forbid string (builder paths, user
  names) in any member of the wheel or the sdist;
* sdist: only root files, `crates/` and `python/rustotel/`, Cargo.lock and the licence files
  byte-identical to the tree, no binary of any kind, no tests/bench/CI files.
"""

from __future__ import annotations

import argparse
import configparser
import re
import sys
import tarfile
import tomllib
import zipfile
from email.parser import Parser
from pathlib import Path, PurePosixPath

ROOT = Path(__file__).resolve().parent.parent
LICENSE_FILES = ("LICENSE", "NOTICE", "THIRD-PARTY-NOTICES")
ELF_MAGIC = b"\x7fELF\x02\x01"  # 64-bit, little-endian
EM = {"x86_64": 62, "aarch64": 183}
MACHO_ARM64 = b"\xcf\xfa\xed\xfe\x0c\x00\x00\x01"
BINARY_SUFFIXES = (".so", ".dylib", ".dll", ".pyd", ".a", ".o", ".exe", ".whl")
MAGICS = (b"\x7fELF", b"MZ", b"\xcf\xfa\xed\xfe", b"\xfe\xed\xfa\xcf", b"\xca\xfe\xba\xbe", b"PK\x03\x04")
SDIST_ROOT_FILES = {
    "Cargo.lock",
    "Cargo.toml",
    "LICENSE",
    "NOTICE",
    "PKG-INFO",
    "README.md",
    "THIRD-PARTY-NOTICES",
    "pyproject.toml",
}
DIST_INFO_FILES = {"METADATA", "WHEEL", "RECORD", "entry_points.txt"}

errors: list[str] = []


def fail(message: str) -> None:
    errors.append(message)
    print(f"FAIL  {message}")


def ok(message: str) -> None:
    print(f"ok    {message}")


def unsafe_name(name: str) -> bool:
    path = PurePosixPath(name)
    return path.is_absolute() or ".." in path.parts or "\\" in name or name.startswith("./")


def looks_binary(name: str, data: bytes) -> bool:
    return name.endswith(BINARY_SUFFIXES) or data.startswith(MAGICS)


def check_native(label: str, platform: str, data: bytes) -> None:
    if platform.endswith("x86_64") or platform.endswith("aarch64"):
        arch = "x86_64" if platform.endswith("x86_64") else "aarch64"
        machine = int.from_bytes(data[18:20], "little")
        if not data.startswith(ELF_MAGIC) or machine != EM[arch]:
            fail(f"{label}: not a 64-bit little-endian {arch} ELF (platform {platform})")
    elif platform.endswith("arm64") and "macosx" in platform:
        if not data.startswith(MACHO_ARM64):
            fail(f"{label}: not an arm64 Mach-O (platform {platform})")
    else:
        fail(f"{label}: no format rule for platform {platform}")


def read_wheel(path: Path) -> dict[str, bytes]:
    contents: dict[str, bytes] = {}
    with zipfile.ZipFile(path) as archive:
        for info in archive.infolist():
            if info.is_dir():
                continue
            if unsafe_name(info.filename):
                fail(f"{path.name}: unsafe member name {info.filename!r}")
                continue
            if (info.external_attr >> 28) == 0xA:
                fail(f"{path.name}: symlink member {info.filename}")
                continue
            if info.filename in contents:
                fail(f"{path.name}: duplicate member {info.filename}")
            contents[info.filename] = archive.read(info)
    return contents


def read_sdist(path: Path, root: str) -> dict[str, bytes]:
    contents: dict[str, bytes] = {}
    with tarfile.open(path) as archive:
        for member in archive.getmembers():
            if member.isdir():
                continue
            if not member.isfile():
                fail(f"{path.name}: {member.name} is not a regular file (symlink or device)")
                continue
            if unsafe_name(member.name) or not member.name.startswith(root + "/"):
                fail(f"{path.name}: unsafe or foreign member name {member.name!r}")
                continue
            name = member.name[len(root) + 1 :]
            if name in contents:
                fail(f"{path.name}: duplicate member {name}")
            extracted = archive.extractfile(member)
            contents[name] = extracted.read() if extracted else b""
    return contents


def tree_python() -> dict[str, bytes]:
    base = ROOT / "python" / "rustotel"
    return {
        "rustotel/" + p.relative_to(base).as_posix(): p.read_bytes()
        for p in sorted(base.rglob("*"))
        if p.is_file() and "__pycache__" not in p.parts and p.suffix not in {".so", ".pyc"}
    }


def expected_requires() -> set[str]:
    project = tomllib.loads((ROOT / "pyproject.toml").read_text())["project"]
    expected = {re.sub(r"\s+", "", d) for d in project["dependencies"]}
    for extra, deps in project.get("optional-dependencies", {}).items():
        expected |= {re.sub(r"\s+", "", d) + f";extra==\"{extra}\"" for d in deps}
    return expected


def normalize_requires(values: list[str]) -> set[str]:
    out = set()
    for value in values:
        out.add(re.sub(r"\s+", "", value).replace("'", '"'))
    return out


def check_wheel(path: Path, version: str, platform: str, forbid: list[bytes]) -> dict[str, bytes]:
    before = len(errors)
    files = read_wheel(path)
    dist_info = f"rustotel-{version}.dist-info"
    expected_name = f"rustotel-{version}-cp310-abi3-{platform}.whl"
    if path.name != expected_name:
        fail(f"{path.name}: expected the file name {expected_name}")

    tree = tree_python()
    native = "rustotel/_native.abi3.so"
    for name, data in tree.items():
        if name not in files:
            fail(f"{path.name}: missing {name}")
        elif files[name] != data:
            fail(f"{path.name}: {name} differs from the tree")
    for required in ("rustotel/py.typed", "rustotel/_native.pyi", native):
        if required not in files:
            fail(f"{path.name}: missing {required}")
    for name in LICENSE_FILES:
        member = f"{dist_info}/licenses/{name}"
        if files.get(member) != (ROOT / name).read_bytes():
            fail(f"{path.name}: {member} missing or different from the tree's {name}")

    for name, data in files.items():
        in_package = name.startswith("rustotel/")
        in_info = name.startswith(dist_info + "/")
        if not (in_package or in_info):
            fail(f"{path.name}: member outside rustotel/ and {dist_info}/: {name}")
            continue
        if in_info:
            rest = name[len(dist_info) + 1 :]
            if not (
                rest in DIST_INFO_FILES
                or rest.startswith("licenses/")
            ):
                fail(f"{path.name}: unexpected dist-info member {rest}")
        if looks_binary(name, data) and name != native:
            fail(f"{path.name}: unexpected binary {name}")
        if name not in tree and in_package and name != native:
            fail(f"{path.name}: {name} is not in python/rustotel/ of the tree")

    if native in files:
        check_native(f"{path.name}:{native}", platform, files[native])
    for needle in forbid:
        for name, data in files.items():
            if needle in data:
                fail(f"{path.name}: {name} contains the forbidden string {needle.decode()!r}")

    wheel_meta = Parser().parsestr(files.get(f"{dist_info}/WHEEL", b"").decode())
    if wheel_meta.get("Root-Is-Purelib") != "false":
        fail(f"{path.name}: Root-Is-Purelib must be false")
    tags = wheel_meta.get_all("Tag") or []
    if tags != [f"cp310-abi3-{platform.split('.')[0]}"] + [
        f"cp310-abi3-{extra}" for extra in platform.split(".")[1:]
    ]:
        fail(f"{path.name}: WHEEL tags {tags} do not match the file name")

    meta = Parser().parsestr(files.get(f"{dist_info}/METADATA", b"").decode())
    for key, want in (
        ("Name", "rustotel"),
        ("Version", version),
        ("License-Expression", "Apache-2.0"),
        ("Requires-Python", ">=3.10"),
    ):
        if meta.get(key) != want:
            fail(f"{path.name}: METADATA {key} is {meta.get(key)!r}, expected {want!r}")
    classifiers = meta.get_all("Classifier") or []
    if "Development Status :: 3 - Alpha" not in classifiers:
        fail(f"{path.name}: the Alpha development status classifier is missing")
    if any(c.startswith("License ::") for c in classifiers):
        fail(f"{path.name}: License classifier next to License-Expression (PEP 639)")
    if normalize_requires(meta.get_all("Requires-Dist") or []) != expected_requires():
        fail(f"{path.name}: Requires-Dist differs from pyproject.toml")
    for header in ("Provides-Extra",):
        if (meta.get_all(header) or []) != ["asgi"]:
            fail(f"{path.name}: unexpected {header}")
    if not (meta.get_payload() or "").strip():
        fail(f"{path.name}: the long description is empty")

    entry_points = configparser.ConfigParser(delimiters=("=",))
    entry_points.optionxform = str
    entry_points.read_string(files.get(f"{dist_info}/entry_points.txt", b"").decode())
    for group, target in (
        ("opentelemetry_tracer_provider", "rustotel._install:tracer_provider_factory"),
        ("opentelemetry_configurator", "rustotel.configurator:RustotelConfigurator"),
    ):
        if not entry_points.has_section(group) or entry_points[group].get("rustotel") != target:
            fail(f"{path.name}: entry point {group}: rustotel = {target} missing")
    if len(errors) == before:
        ok(f"{path.name}: {len(files)} files, one binary ({native}), metadata and entry points")
    return files


def check_sdist(
    path: Path, version: str, wheel_files: dict[str, bytes] | None, forbid: list[bytes]
) -> None:
    before = len(errors)
    files = read_sdist(path, f"rustotel-{version}")
    if path.name != f"rustotel-{version}.tar.gz":
        fail(f"{path.name}: expected rustotel-{version}.tar.gz")
    for name, data in files.items():
        top = name.split("/")[0]
        if "/" not in name:
            if name not in SDIST_ROOT_FILES:
                fail(f"{path.name}: unexpected root file {name}")
        elif top == "crates":
            if not re.match(r"crates/rustotel-(core|http|otlp|py)/", name):
                fail(f"{path.name}: unexpected crate path {name}")
        elif top == "python":
            if not name.startswith("python/rustotel/") or "dist-info" in name:
                fail(f"{path.name}: unexpected python path {name}")
        else:
            fail(f"{path.name}: unexpected path {name}")
        if looks_binary(name, data):
            fail(f"{path.name}: binary in the sdist: {name}")
        for needle in forbid:
            if needle in data:
                fail(f"{path.name}: {name} contains the forbidden string {needle.decode()!r}")
    for name in ("Cargo.lock", *LICENSE_FILES):
        if files.get(name) != (ROOT / name).read_bytes():
            fail(f"{path.name}: {name} missing or different from the tree")
    for name in ("pyproject.toml", "Cargo.toml", "PKG-INFO", "README.md"):
        if name not in files:
            fail(f"{path.name}: missing {name}")
    for crate in ("core", "http", "otlp", "py"):
        if f"crates/rustotel-{crate}/Cargo.toml" not in files:
            fail(f"{path.name}: missing crates/rustotel-{crate}/Cargo.toml")
    tree = tree_python()
    for name, data in tree.items():
        if files.get("python/" + name) != data:
            fail(f"{path.name}: python/{name} missing or different from the tree")
    pkg_info = Parser().parsestr(files.get("PKG-INFO", b"").decode())
    if pkg_info.get("Version") != version:
        fail(f"{path.name}: PKG-INFO Version is {pkg_info.get('Version')!r}")
    if wheel_files is not None:
        for name in tree:
            if wheel_files.get(name) != files.get("python/" + name):
                fail(f"{path.name}: python/{name} differs from the wheel's copy")
    if len(errors) == before:
        ok(f"{path.name}: {len(files)} files, allowlisted, no binaries")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("dist", type=Path)
    parser.add_argument("--version", required=True)
    parser.add_argument("--wheel-platform", action="append", default=[], required=True)
    parser.add_argument("--forbid", action="append", default=[])
    args = parser.parse_args()

    cargo = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]
    if cargo != args.version:
        fail(f"Cargo.toml workspace version is {cargo}, expected {args.version}")
    if "version" in tomllib.loads((ROOT / "pyproject.toml").read_text())["project"]:
        fail("pyproject.toml must not declare a static version (Cargo.toml is the source)")

    expected = {f"rustotel-{args.version}.tar.gz"} | {
        f"rustotel-{args.version}-cp310-abi3-{p}.whl" for p in args.wheel_platform
    }
    present = {p.name for p in args.dist.iterdir() if p.is_file()}
    for name in sorted(present - expected):
        fail(f"unexpected file in {args.dist}: {name}")
    for name in sorted(expected - present):
        fail(f"missing from {args.dist}: {name}")

    forbid = [value.encode() for value in args.forbid]
    first_wheel: dict[str, bytes] | None = None
    for platform in args.wheel_platform:
        wheel = args.dist / f"rustotel-{args.version}-cp310-abi3-{platform}.whl"
        if wheel.is_file():
            files = check_wheel(wheel, args.version, platform, forbid)
            first_wheel = first_wheel or files
    sdist = args.dist / f"rustotel-{args.version}.tar.gz"
    if sdist.is_file():
        check_sdist(sdist, args.version, first_wheel, forbid)
    print("check_dist: FAILED" if errors else "check_dist: ok")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
