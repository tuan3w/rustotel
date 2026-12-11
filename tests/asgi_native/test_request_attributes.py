# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: adapted to rustotel.
"""`collect_request_attributes` of rustotel equals the stock function on generated scopes.

The scopes mix ordinary requests with the corners the stock code defines by accident: ports 0 and
80, a unix-socket server whose port is None, hosts with credentials, query strings that need
percent-decoding or contain redacted parameters, non-UTF-8 headers, odd methods.
"""

import itertools
import random

import pytest
from opentelemetry.instrumentation._semconv import _StabilityMode
from opentelemetry.instrumentation.asgi import collect_request_attributes as stock_collect

from rustotel.instrumentation.asgi import collect_request_attributes

SCHEMES = ["http", "https", "ws", "", "HTTP"]
SERVERS = [("127.0.0.1", 8000), ("::1", 80), ("example.com", 443), None, ("/tmp/s.sock", None), ("h", 0), ("", 80)]
PATHS = ["/", "", "/items/42", "/a b", "/é/ü", "/x@y", "/100%", "/a/../b", "/very/long/" + "x" * 300]
QUERIES = [
    b"",
    b"a=1&b=2",
    b"Signature=abc&x=1",
    b"sig=1",
    b"X-Goog-Signature=zz",
    b"AWSAccessKeyId=k&q=v",
    b"a=%41%20b",
    b"q=%ZZ",
    b"email=a@b.com",
    b"a=%2553ignature",
    b"p=%23frag",
    "é=ü".encode(),
    b"X-Amz-Credential=AKIA%2F2026%2Fr&X-Amz-Signature=s&X-Amz-Security-Token=t&x=1",
    b"%53ignature=a%26b%3Dc&x=b%61r",
    b"Signature=a%26Signature%3Db&x=%26y",
]
METHODS = ["GET", "get", "POST", "FOO", "", "ＧＥＴ", "delete", "QUERY", "PATCH "]
HOSTS = [None, b"localhost:8000", b"example.com", b"user:pw@evil.example", b"[::1]:80", b"a@b/c", b"caf\xe9.example", b"h\\x41"]
AGENTS = [None, b"curl/8.0", b"Mozilla/5.0 (Googlebot/2.1)", b"AlwaysOn monitor", b"bingbot", b"caf\xe9", b""]
CLIENTS = [None, ("203.0.113.7", 5555), ("::1", 0), ("", 1)]
VERSIONS = [None, "1.1", "2", ""]
MODES = [_StabilityMode.DEFAULT, _StabilityMode.HTTP, _StabilityMode.HTTP_DUP]


def make_scope(rng: random.Random) -> dict:
    scope = {"type": "http"}
    scope["scheme"] = rng.choice(SCHEMES)
    server = rng.choice(SERVERS)
    if server is not None:
        scope["server"] = server
    scope["path"] = rng.choice(PATHS)
    scope["query_string"] = rng.choice(QUERIES)
    scope["method"] = rng.choice(METHODS)
    client = rng.choice(CLIENTS)
    if client is not None:
        scope["client"] = client
    version = rng.choice(VERSIONS)
    if version is not None:
        scope["http_version"] = version
    headers = []
    host = rng.choice(HOSTS)
    if host is not None:
        headers.append((b"host", host))
        if rng.random() < 0.2:
            headers.append((b"Host", b"second.example"))
    agent = rng.choice(AGENTS)
    if agent is not None:
        headers.append((b"user-agent", agent))
    headers.append((b"x-other", b"v"))
    scope["headers"] = headers
    return scope


def outcome(function, scope, mode):
    try:
        return list(function(scope, mode).items())
    except Exception as exc:
        return (type(exc), str(exc))


@pytest.mark.parametrize("mode", MODES, ids=lambda m: m.value)
@pytest.mark.parametrize("capture_all", [False, True])
def test_generated_scopes_match_stock(mode, capture_all, monkeypatch):
    if capture_all:
        monkeypatch.setenv("OTEL_PYTHON_INSTRUMENTATION_HTTP_CAPTURE_ALL_METHODS", "1")
    rng = random.Random(1234)
    for _ in range(1500):
        scope = make_scope(rng)
        assert outcome(collect_request_attributes, scope, mode) == outcome(stock_collect, scope, mode), scope


def test_exhaustive_small_product_matches_stock():
    schemes, servers, queries, methods = SCHEMES[:2], SERVERS[:5], QUERIES[:6], METHODS[:5]
    for scheme, server, query, method in itertools.product(schemes, servers, queries, methods):
        scope = {"type": "http", "scheme": scheme, "path": "/p", "query_string": query, "method": method}
        if server is not None:
            scope["server"] = server
        for mode in MODES:
            assert outcome(collect_request_attributes, scope, mode) == outcome(stock_collect, scope, mode), scope


@pytest.mark.parametrize(
    "scope",
    [
        {"type": "http", "server": ("h", "80")},
        {"type": "http", "server": ["h", 80, 1]},
        {"type": "http", "client": "1.2.3.4:5"},
        {"type": "http", "headers": [(b"host",)]},
        {"type": "http", "headers": [("host", b"x")]},
        {"type": "http", "path": None},
        {"type": "http", "scheme": None},
        {"type": "http", "query_string": "a=b"},
        {"type": "http", "query_string": b"\xff\xfe"},
        {"type": "http", "headers": [(b"host", b"x")], "path": b"/bytes"},
    ],
)
def test_unmodelled_shapes_behave_like_stock(scope):
    for mode in MODES:
        assert outcome(collect_request_attributes, scope, mode) == outcome(stock_collect, scope, mode)
