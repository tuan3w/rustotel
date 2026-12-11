# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: adapted to rustotel.
"""Entry point of the real-uvicorn variant (``opentelemetry-instrument uvicorn ...:app``).

Nothing is instrumented here: the auto-instrumentation patches ``fastapi.FastAPI`` and
``starlette.applications.Starlette`` before this module is imported. The banner says whose classes
those are, so the harness can check the intended implementation really was activated.
"""

import os

import fastapi
from starlette import applications

from . import apps

print(
    f"INSTRUMENTOR fastapi={fastapi.FastAPI.__module__}"
    f" starlette={applications.Starlette.__module__}",
    flush=True,
)
app = apps.app_factory(os.environ["PARITY_APP"])
