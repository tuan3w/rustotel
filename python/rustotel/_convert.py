"""Conversion of the stock SDK sampler and id generator objects into native ones."""

from __future__ import annotations

from opentelemetry.sdk.trace import sampling
from opentelemetry.sdk.trace.id_generator import IdGenerator, RandomIdGenerator

from rustotel import _native


def _inherits(obj: object, base: type, *methods: str) -> bool:
    """True when ``type(obj)`` uses the ``methods`` of ``base`` unchanged."""
    cls = type(obj)
    return all(getattr(cls, m, None) is getattr(base, m) for m in methods)


def sampler_to_native(sampler: sampling.Sampler) -> _native.Sampler:
    """Exact stock samplers (and subclasses that keep ``should_sample``/``get_description``)
    become native; anything else is called back from Rust."""
    if isinstance(sampler, _native.Sampler):
        return sampler
    methods = ("should_sample", "get_description")
    if isinstance(sampler, sampling.StaticSampler) and _inherits(
        sampler, sampling.StaticSampler, *methods
    ):
        decision = sampler._decision
        return _native.sampler_static(
            recording=decision.is_recording(), sampled=decision.is_sampled()
        )
    if isinstance(sampler, sampling.TraceIdRatioBased) and _inherits(
        sampler, sampling.TraceIdRatioBased, *methods
    ):
        return _native.sampler_ratio(sampler.rate)
    if isinstance(sampler, sampling.ParentBased) and _inherits(
        sampler, sampling.ParentBased, *methods
    ):
        return _native.sampler_parent_based(
            root=sampler_to_native(sampler._root),
            remote_parent_sampled=sampler_to_native(sampler._remote_parent_sampled),
            remote_parent_not_sampled=sampler_to_native(sampler._remote_parent_not_sampled),
            local_parent_sampled=sampler_to_native(sampler._local_parent_sampled),
            local_parent_not_sampled=sampler_to_native(sampler._local_parent_not_sampled),
        )
    if isinstance(sampler, sampling.AlwaysRecordSampler) and _inherits(
        sampler, sampling.AlwaysRecordSampler, *methods
    ):
        return _native.sampler_always_record(sampler_to_native(sampler._root))
    return _native.sampler_callback(sampler)


def id_generator_to_native(id_generator: IdGenerator) -> IdGenerator | None:
    """``None`` selects the native RandomIdGenerator (exact stock class), else a callback."""
    if type(id_generator) is RandomIdGenerator:
        return None
    return id_generator
