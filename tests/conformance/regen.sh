#!/bin/sh
# Re-run the conformance suite and regenerate CONFORMANCE.md (run from the repo root; needs
# python/rustotel/_native.abi3.so built, see porting/py.md).
#   PY=<python with opentelemetry-sdk/proto/pytest> sh tests/conformance/regen.sh
# The upstream checkout for the inventory is $RUSTOTEL_UPSTREAM (default /tmp/otel-upstream/opentelemetry-python);
# set INVENTORY=0 to keep the committed inventory.json. CONFORMANCE.md is written even when a test
# fails (the failure is the content), and the script then exits with pytest's status.
set -eu
PY="${PY:-python}"
export PYTHONDONTWRITEBYTECODE=1
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

if [ "${INVENTORY:-1}" != 0 ]; then
    "$PY" tests/conformance/inventory.py > "$work/inventory.json"
    mv "$work/inventory.json" tests/conformance/inventory.json
fi

status=0
PYTHONPATH=python "$PY" -m pytest tests/conformance -q -p no:cacheprovider --junitxml="$work/junit.xml" || status=$?
"$PY" tests/conformance/gen_conformance.py --junit "$work/junit.xml" > "$work/CONFORMANCE.md"
mv "$work/CONFORMANCE.md" CONFORMANCE.md
exit "$status"
