#!/usr/bin/env python3
"""Print the CHANGELOG.md section of one version (the release notes); fail if there is none.

    python tools/ci/changelog_section.py 0.1.0

A section starts at a heading `## <version>` (optionally followed by ` - date`) and ends before the
next `## ` heading.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

CHANGELOG = Path(__file__).resolve().parents[2] / "CHANGELOG.md"


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: changelog_section.py VERSION", file=sys.stderr)
        return 2
    version = sys.argv[1]
    heading = re.compile(rf"^## {re.escape(version)}(\s|$)")
    section: list[str] = []
    inside = False
    for line in CHANGELOG.read_text().splitlines():
        if line.startswith("## "):
            if inside:
                break
            inside = bool(heading.match(line))
        if inside:
            section.append(line)
    body = "\n".join(section).strip()
    if not body or len(section) < 2:
        print(f"::error::CHANGELOG.md has no section '## {version}' with content", file=sys.stderr)
        return 1
    print(body)
    return 0


if __name__ == "__main__":
    sys.exit(main())
