# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""Mechanical inventory of the upstream tests (AST walk, no hand counting).

Usage: python inventory.py [upstream_root] > inventory.json
The upstream checkout (tag v1.45.3, see PORTING.md) is ``upstream_root``, else
``$RUSTOTEL_UPSTREAM``, else ``/tmp/otel-upstream/opentelemetry-python``.
Lists every ``Class::test_name`` (or ``test_name`` for module-level functions)
of the upstream test files rustotel is measured against.
"""

import ast
import json
import os
import sys
from pathlib import Path

DEFAULT_UPSTREAM = "/tmp/otel-upstream/opentelemetry-python"

FILES = [
    "opentelemetry-sdk/tests/trace/test_trace.py",
    "opentelemetry-sdk/tests/trace/test_sampling.py",
    "opentelemetry-sdk/tests/trace/test_span_processor.py",
    "opentelemetry-sdk/tests/trace/test_implementation.py",
    "opentelemetry-sdk/tests/trace/test_globals.py",
    "opentelemetry-sdk/tests/trace/test_sdk_metrics.py",
    "opentelemetry-sdk/tests/trace/export/test_export.py",
    "opentelemetry-sdk/tests/trace/export/test_in_memory_span_exporter.py",
    "opentelemetry-sdk/tests/resources/test_resources.py",
    "opentelemetry-sdk/tests/resources/test_resource_bytes_attributes.py",
    "opentelemetry-sdk/tests/test_util.py",
    "opentelemetry-sdk/tests/shared_internal/test_batch_processor.py",
    "opentelemetry-api/tests/util/test_re.py",
    "exporter/opentelemetry-exporter-otlp-proto-common/tests/test_trace_encoder.py",
    "exporter/opentelemetry-exporter-otlp-proto-common/tests/test_attribute_encoder.py",
    "exporter/opentelemetry-exporter-otlp-proto-common/tests/test_bytes_resource.py",
    "exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py",
    "exporter/opentelemetry-exporter-otlp-proto-http/tests/test_common.py",
    "exporter/opentelemetry-exporter-otlp-common/tests/test_http_client.py",
    "exporter/opentelemetry-exporter-http-transport/tests/test_requests_transport.py",
    "exporter/opentelemetry-exporter-http-transport/tests/test_urllib3_transport.py",
    "exporter/opentelemetry-exporter-http-transport/tests/test_load_transport.py",
    "opentelemetry-api/tests/trace/test_defaultspan.py",
    "opentelemetry-api/tests/trace/test_globals.py",
    "opentelemetry-api/tests/trace/test_immutablespancontext.py",
    "opentelemetry-api/tests/trace/test_proxy.py",
    "opentelemetry-api/tests/trace/test_span_context.py",
    "opentelemetry-api/tests/trace/test_status.py",
    "opentelemetry-api/tests/trace/test_tracer.py",
    "opentelemetry-api/tests/trace/test_tracestate.py",
    "opentelemetry-api/tests/trace/propagation/test_textmap.py",
    "opentelemetry-api/tests/trace/propagation/test_tracecontexthttptextformat.py",
    "opentelemetry-api/tests/attributes/test_attributes.py",
]


def _is_test(name):
    return name.startswith("test")


def inventory(root):
    out = {}
    for rel in FILES:
        tree = ast.parse((root / rel).read_text())
        tests = []
        for node in tree.body:
            if isinstance(node, ast.ClassDef):
                for item in node.body:
                    if isinstance(item, (ast.FunctionDef, ast.AsyncFunctionDef)) and _is_test(item.name):
                        tests.append(f"{node.name}::{item.name}")
            elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and _is_test(node.name):
                tests.append(node.name)
        out[rel] = tests
    return out


if __name__ == "__main__":
    root = Path(sys.argv[1] if len(sys.argv) > 1 else os.environ.get("RUSTOTEL_UPSTREAM", DEFAULT_UPSTREAM))
    if not (root / FILES[0]).is_file():
        sys.exit(
            f"upstream opentelemetry-python checkout not found at {root}: clone tag v1.45.3 there, "
            "pass the path as the first argument or set RUSTOTEL_UPSTREAM"
        )
    json.dump(inventory(root), sys.stdout, indent=1, sort_keys=True)
    sys.stdout.write("\n")
