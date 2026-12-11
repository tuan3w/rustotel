# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: adapted to rustotel.
"""Registry of the differences between the stock instrumentation and rustotel that are accepted.

Every difference the battery reports and that is NOT listed here fails the test. An entry is

    (scenario_glob, key_glob): "why this cannot or must not be identical"

``key`` is what the report prints for a difference, ``"<request id> :: <span label> :: <field>"``:

* spans:     ``items :: GET /items/{item_id}#0 :: attributes.http.target``
* responses: ``boom :: response :: headers``
* metrics:   ``metrics :: http.server.duration :: {"http.method": "GET", ...}.count``
* process:   ``run :: logs :: ...``, ``run :: hooks :: ...``

Both globs use ``fnmatch`` (``*`` crosses ``::``), scenario globs match scenario names such as
``fastapi_layered-manual-http``. Keep entries as narrow as the difference: prefer one request id and
one field over ``*``. The reason must say why, not what. Starts empty; filled from real results.
"""

ALLOWED: dict[tuple[str, str], str] = {}
