# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: adapted to rustotel.
"""The indexed route lookup returns what the stock scan over every route returns."""

import random

import fastapi
import pytest
from opentelemetry.instrumentation import fastapi as stock_fastapi
from opentelemetry.instrumentation import starlette as stock_starlette
from starlette.applications import Starlette
from starlette.responses import PlainTextResponse
from starlette.routing import Host, Mount, Route, WebSocketRoute

from rustotel.instrumentation import fastapi as own_fastapi
from rustotel.instrumentation import starlette as own_starlette

SEGMENTS = ["api", "v1", "items", "users", "files", "x", "a-b", "é", "ping", "health"]
CONVERTORS = ["", ":int", ":str", ":path", ":uuid", ":float"]


async def endpoint(request):
    return PlainTextResponse("ok")


async def socket(websocket):
    await websocket.close()


def random_path(rng: random.Random) -> str:
    parts = []
    for _ in range(rng.randint(0, 4)):
        if rng.random() < 0.3:
            parts.append("{p%d%s}" % (len(parts), rng.choice(CONVERTORS)))
        else:
            parts.append(rng.choice(SEGMENTS))
    path = "/" + "/".join(parts)
    if rng.random() < 0.15 and "{" not in path:
        path += "/"
    return path


def random_routes(rng: random.Random) -> list:
    routes = []
    for _ in range(rng.randint(1, 40)):
        kind = rng.random()
        path = random_path(rng)
        if kind < 0.6:
            routes.append(Route(path, endpoint, methods=rng.choice([["GET"], ["POST"], ["GET", "POST"], None])))
        elif kind < 0.75:
            routes.append(WebSocketRoute(path, socket))
        elif kind < 0.9:
            routes.append(Mount(path.rstrip("/") or "/sub", routes=[Route("/inner", endpoint)]))
        else:
            routes.append(Host("example.com", app=Starlette(routes=[Route("/h", endpoint)])))
    return routes


def random_request(rng: random.Random) -> tuple[str, str, str]:
    kind = rng.choice(["http", "http", "http", "websocket"])
    parts = []
    for _ in range(rng.randint(0, 5)):
        parts.append(rng.choice(SEGMENTS + ["42", "3.5", "123e4567-e89b-12d3-a456-426614174000"]))
    path = "/" + "/".join(parts) + rng.choice(["", "", "/"])
    return kind, rng.choice(["GET", "POST", "PUT", "HEAD"]), path


def scope_for(app, kind, method, path, root_path=""):
    host = b"example.com" if len(path) % 2 else b"other.test"
    scope = {"type": kind, "path": path, "root_path": root_path, "app": app, "headers": [(b"host", host)]}
    if kind == "http":
        scope["method"] = method
    return scope


def check(app, own, stock, rng, rounds=400, root_path=""):
    for _ in range(rounds):
        kind, method, path = random_request(rng)
        scope = scope_for(app, kind, method, path, root_path)
        assert own(dict(scope)) == stock(dict(scope)), scope


@pytest.mark.parametrize("seed", range(25))
def test_starlette_routes(seed):
    rng = random.Random(seed)
    app = Starlette(routes=random_routes(rng))
    check(app, own_starlette._get_route_details, stock_starlette._get_route_details, rng)


@pytest.mark.parametrize("seed", range(25))
def test_fastapi_routes(seed):
    rng = random.Random(1000 + seed)
    app = fastapi.FastAPI(routes=random_routes(rng))
    check(app, own_fastapi._get_route_details, stock_fastapi._get_route_details, rng)


def test_root_path_uses_every_route():
    rng = random.Random(7)
    app = Starlette(routes=random_routes(rng))
    check(app, own_starlette._get_route_details, stock_starlette._get_route_details, rng, 200, "/api")


def test_routes_added_after_the_first_request_are_seen():
    app = Starlette(routes=[Route("/a", endpoint)])
    scope = scope_for(app, "http", "GET", "/b")
    assert own_starlette._get_route_details(dict(scope)) is None
    app.router.routes.append(Route("/b", endpoint))
    assert own_starlette._get_route_details(dict(scope)) == "/b"
    app.router.routes[:] = [Route("/c", endpoint)]
    assert own_starlette._get_route_details(dict(scope)) is None
    assert own_starlette._get_route_details(dict(scope_for(app, "http", "GET", "/c"))) == "/c"


def test_a_route_class_with_its_own_matching_is_always_asked():
    class AnyPath(Route):
        def matches(self, scope):
            from starlette.routing import Match

            return Match.FULL, {}

    app = Starlette(routes=[Route("/a", endpoint), AnyPath("/never", endpoint)])
    scope = scope_for(app, "http", "GET", "/anything")
    assert own_starlette._get_route_details(dict(scope)) == stock_starlette._get_route_details(dict(scope)) == "/never"


def test_default_span_details_match_stock():
    rng = random.Random(3)
    app = fastapi.FastAPI(routes=random_routes(rng))
    for _ in range(200):
        kind, method, path = random_request(rng)
        scope = scope_for(app, kind, method, path)
        assert own_fastapi._get_default_span_details(dict(scope)) == stock_fastapi._get_default_span_details(dict(scope))
        assert own_starlette._get_default_span_details(dict(scope)) == stock_starlette._get_default_span_details(dict(scope))


def test_the_last_partial_match_names_the_route_when_nothing_matches_fully():
    # a 405: three routes match the path but not the method; the stock scan keeps the last one
    app = Starlette(
        routes=[
            Route("/items/{item_id}", endpoint, methods=["GET"]),
            Route("/items/{name:str}", endpoint, methods=["POST"]),
            Route("/{kind}/{item_id}", endpoint, methods=["PUT"]),
        ]
    )
    scope = scope_for(app, "http", "DELETE", "/items/42")
    expected = stock_starlette._get_route_details(dict(scope))
    assert expected == "/{kind}/{item_id}"
    assert own_starlette._get_route_details(dict(scope)) == expected
    api = fastapi.FastAPI()
    for path, method in (("/a/{x}", "get"), ("/a/{y}", "post"), ("/{z}/{w}", "put")):
        getattr(api, method)(path)(endpoint)
    scope = scope_for(api, "http", "DELETE", "/a/1")
    assert own_fastapi._get_route_details(dict(scope)) == stock_fastapi._get_route_details(dict(scope))
