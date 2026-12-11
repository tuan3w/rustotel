# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: adapted to rustotel.
"""Child of test_threads.py: 8 threads, own event loops, one shared instrumented FastAPI app."""

import asyncio
import faulthandler
import sys
import threading

faulthandler.dump_traceback_later(60, exit=True)
import rustotel
from opentelemetry import trace

p = rustotel.TracerProvider()
trace.set_tracer_provider(p)
from fastapi import FastAPI
from rustotel.instrumentation.fastapi import FastAPIInstrumentor

app = FastAPI()
for i in range(8):

    async def r(i=i):
        return {"i": i}

    app.get(f"/t{i}/x")(r)
for i in range(300):

    async def r2():
        return {}

    app.get(f"/z{i}/{{x}}")(r2)
FastAPIInstrumentor.instrument_app(app, tracer_provider=p)


async def call(path, method="GET"):
    scope = {
        "type": "http",
        "asgi": {"version": "3.0"},
        "http_version": "1.1",
        "method": method,
        "path": path,
        "raw_path": path.encode(),
        "query_string": b"",
        "root_path": "",
        "scheme": "http",
        "client": ("127.0.0.1", 1),
        "server": ("h", 80),
        "headers": [(b"host", b"h")],
    }

    async def receive():
        return {"type": "http.request", "body": b"", "more_body": False}

    async def send(m):
        pass

    await app(scope, receive, send)


def worker(i):
    async def main():
        for _ in range(int(sys.argv[1])):
            await call(f"/t{i}/x")
            await call(f"/t{i}/x", "POST")

    asyncio.run(main())


sys.setswitchinterval(1e-5)
ts = [threading.Thread(target=worker, args=(i,)) for i in range(8)]
[t.start() for t in ts]
[t.join() for t in ts]
print("done")
