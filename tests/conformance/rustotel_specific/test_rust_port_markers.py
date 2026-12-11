# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""The Rust column of CONFORMANCE.md counts real ``#[test]`` functions, not comments.

Not an upstream file. ``conformance/rust_ports.py`` credits a ``// ported from`` marker only when it
belongs to a ``#[test]`` fn; these tests pin that rule on small sources, check it against the real
sources under ``crates/`` and, when ``RUSTOTEL_CARGO_LIST=1``, against the test names cargo lists.
"""

import json
import os
import re
import shutil
import subprocess
import unittest
from pathlib import Path

from conformance import rust_ports

ROOT = Path(__file__).resolve().parents[3]
INVENTORY = json.loads((ROOT / "tests" / "conformance" / "inventory.json").read_text())

HEAD = "// ported from test_trace.py::TestTracer::"


def scan(source):
    anchored, unanchored = rust_ports.scan(source)
    return [(m.upstream_test, m.rust_fn) for m in anchored], [m.upstream_test for m in unanchored]


class TestScanner(unittest.TestCase):
    def test_marker_above_a_test_is_credited(self):
        self.assertEqual(
            scan(f"{HEAD}test_a\n#[test]\nfn check_a() {{}}\n"),
            ([("test_a", "check_a")], []),
        )

    def test_comment_block_and_attributes_between_marker_and_test(self):
        source = f"{HEAD}test_a\n// a long\n// deviation note\n// over three lines\n#[test]\n#[ignore]\nfn long_one() {{}}\n"
        self.assertEqual(scan(source), ([("test_a", "long_one")], []))

    def test_marker_in_the_first_body_lines_is_credited(self):
        source = f"#[test]\nfn inside() {{\n    {HEAD}test_a\n    assert!(true);\n}}\n"
        self.assertEqual(scan(source), ([("test_a", "inside")], []))

    def test_marker_deep_in_a_body_is_not_credited(self):
        body = "\n".join(f"    let _{i} = {i};" for i in range(6))
        source = f"#[test]\nfn deep() {{\n{body}\n    {HEAD}test_a\n}}\n"
        self.assertEqual(scan(source), ([], ["test_a"]))

    def test_marker_above_a_helper_is_not_credited(self):
        self.assertEqual(scan(f"{HEAD}test_a\nfn helper() {{}}\n"), ([], ["test_a"]))

    def test_marker_above_a_non_test_item_after_a_test_is_not_credited(self):
        source = f"#[test]\nfn first() {{}}\n\n{HEAD}test_a\nstruct NotATest;\n"
        self.assertEqual(scan(source), ([], ["test_a"]))

    def test_marker_separated_by_a_blank_line_is_not_credited(self):
        self.assertEqual(scan(f"{HEAD}test_a\n\n#[test]\nfn later() {{}}\n"), ([], ["test_a"]))

    def test_marker_with_no_function_at_all_is_not_credited(self):
        self.assertEqual(scan(f"{HEAD}test_a\n"), ([], ["test_a"]))

    def test_adjacent_tests_each_keep_their_own_marker(self):
        source = (
            f"{HEAD}test_a\n#[test]\nfn a() {{}}\n"
            f"{HEAD}test_b\n#[test]\nfn b() {{ assert!(true); }}\n"
            f"{HEAD}test_c\n#[test]\nfn c() {{\n}}\n"
        )
        self.assertEqual(scan(source), ([("test_a", "a"), ("test_b", "b"), ("test_c", "c")], []))

    def test_short_reference_reuses_the_previous_file_and_class(self):
        source = f"{HEAD}test_a\n#[test]\nfn a() {{}}\n// ported from ...::test_b\n#[test]\nfn b() {{}}\n"
        anchored, _ = rust_ports.scan(source)
        self.assertEqual([m.test_id for m in anchored], ["TestTracer::test_a", "TestTracer::test_b"])

    def test_class_headers_are_not_tests(self):
        self.assertEqual(scan("// ported from test_trace.py::TestTracer\n#[test]\nfn a() {}\n"), ([], []))

    def test_commented_out_test_attribute_is_not_a_test(self):
        self.assertEqual(scan(f"{HEAD}test_a\n// #[test]\nfn a() {{}}\n"), ([], ["test_a"]))


class TestRealSources(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.ports = rust_ports.rust_ports(ROOT, INVENTORY)

    def test_every_credited_fn_carries_a_test_attribute(self):
        checked = 0
        for hits in self.ports.functions.values():
            for rel, name in hits:
                lines = (ROOT / rel).read_text().splitlines()
                at = next(i for i, line in enumerate(lines) if re.search(rf"\bfn {re.escape(name)}\b", line))
                above = [line.strip() for line in lines[max(0, at - 6) : at]]
                self.assertIn("#[test]", above, f"{rel}: fn {name} has no #[test] above it")
                checked += 1
        self.assertGreater(checked, 200)

    def test_credit_never_exceeds_the_marker_comments(self):
        credited = sum(len(ids) for ids in self.ports.found.values())
        self.assertLessEqual(credited, self.ports.marker_comments)
        self.assertLessEqual(credited, sum(len(ids) for ids in self.ports.legacy_found.values()))

    def test_no_test_fn_is_credited_for_two_upstream_tests_by_accident(self):
        per_fn = {}
        for (up_file, test_id), hits in self.ports.functions.items():
            for hit in hits:
                per_fn.setdefault(hit, []).append(test_id)
        shared = {hit: ids for hit, ids in per_fn.items() if len(ids) > 1}
        self.assertEqual(shared, {})

    @unittest.skipUnless(
        os.environ.get("RUSTOTEL_CARGO_LIST") == "1",
        "set RUSTOTEL_CARGO_LIST=1 to compare with `cargo test -- --list` (compiles the Rust tests)",
    )
    def test_credited_fns_are_listed_by_cargo(self):
        self.assertIsNotNone(shutil.which("cargo"), "RUSTOTEL_CARGO_LIST=1 needs cargo on PATH")
        listing = subprocess.run(
            ["cargo", "test", "--locked", "-p", "rustotel-core", "-p", "rustotel-otlp", "--", "--list"],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=True,
        ).stdout
        listed = {
            line.removesuffix(": test").rsplit("::", 1)[-1] for line in listing.splitlines() if line.endswith(": test")
        }
        missing = sorted(
            f"{rel}: {name}" for hits in self.ports.functions.values() for rel, name in hits if name not in listed
        )
        self.assertEqual(missing, [])


if __name__ == "__main__":
    unittest.main()
