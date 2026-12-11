# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: adapted to rustotel.
"""The applications of `asgi_bench.py`: a small FastAPI app and one with about 630 routes.

`app` (small) has `/bench` (trivial), `/items/{item_id}` (path parameter) and `/children` (five
child spans created by the application). `big` adds about 620 synthetic routes the way a production
app grows (routers with prefixes and path parameters); its measured route is the last one, so the
stock scan visits every route before it.
"""

from fastapi import APIRouter, FastAPI
from opentelemetry import trace

LAST_ROUTE = "/api/v1/media/recordings/{recording_id}"
LAST_PATH = "/api/v1/media/recordings/42"


def build(routes: int) -> FastAPI:
    application = FastAPI()
    tracer = trace.get_tracer("bench.app")

    @application.get("/bench")
    async def bench():
        return {"ok": True}

    @application.get("/items/{item_id}")
    async def item(item_id: int):
        return {"id": item_id}

    @application.get("/children")
    async def children():
        for index in range(5):
            with tracer.start_as_current_span(f"child-{index}"):
                pass
        return {"ok": True}

    extra = max(routes - 8, 0)  # FastAPI's four documentation routes and the four above
    for router_index in range(-(-extra // 15)):
        router = APIRouter(prefix=f"/api/v1/module{router_index}")
        for route_index in range(min(15, extra - router_index * 15)):

            async def handler(item_id: int = 0):
                return {"id": item_id}

            router.add_api_route(f"/resource{route_index}/{{item_id}}", handler, methods=["GET"])
        application.include_router(router)

    @application.get(LAST_ROUTE)
    async def last(recording_id: int):
        return {"id": recording_id}

    return application


app = build(8)
big = build(630)
