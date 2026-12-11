# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: adapted to rustotel.
import pytest


def pytest_collection_modifyitems(config: pytest.Config, items: list[pytest.Item]) -> None:
    """Remember which scenarios are selected so the battery only runs those (in parallel)."""
    config.asgi_parity_selected = [  # type: ignore[attr-defined]
        i.callspec.params["scenario"]
        for i in items
        if hasattr(i, "callspec") and "scenario" in i.callspec.params and "uvicorn" not in i.name
    ]
