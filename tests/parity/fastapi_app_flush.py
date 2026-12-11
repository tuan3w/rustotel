"""The parity FastAPI app wrapped by rustotel.flush_on_shutdown (served as `fastapi_app_flush:app`)."""
import rustotel
from fastapi_app import app as _app

app = rustotel.flush_on_shutdown(_app)
