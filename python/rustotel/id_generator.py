"""Id generators. The stock classes are re-exported; the exact stock ``RandomIdGenerator`` is
replaced by the native one, any other ``IdGenerator`` is called back from Rust."""

from opentelemetry.sdk.trace.id_generator import IdGenerator, RandomIdGenerator

__all__ = ["IdGenerator", "RandomIdGenerator"]
