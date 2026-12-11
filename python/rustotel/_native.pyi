"""Type stubs of the native extension module (``crates/rustotel-py``)."""

from collections.abc import Callable, Mapping, Sequence
from types import TracebackType
from typing import Any, TypeVar

from opentelemetry.context import Context
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import Event, SpanLimits, SpanProcessor, _TracerConfig
from opentelemetry.sdk.trace.sampling import Sampler as PySampler
from opentelemetry.sdk.util.instrumentation import InstrumentationInfo, InstrumentationScope
from opentelemetry.trace import Link, SpanContext, SpanKind
from opentelemetry.trace import Span as ApiSpan
from opentelemetry.trace import Tracer as ApiTracer
from opentelemetry.trace.status import Status, StatusCode
from opentelemetry.util.types import AttributeValue

_F = TypeVar("_F", bound=Callable[..., Any])

__version__: str

class Span(ApiSpan):
    """A recording span: the SDK ``Span`` and ``ReadableSpan`` API. Registered as a virtual
    subclass of ``opentelemetry.trace.Span`` by ``rustotel``."""

    name: str
    kind: SpanKind
    parent: SpanContext | None
    start_time: int
    end_time: int | None
    status: Status
    attributes: Mapping[str, AttributeValue]
    events: tuple[Event, ...]
    links: tuple[Link, ...]
    resource: Resource
    instrumentation_scope: InstrumentationScope
    instrumentation_info: InstrumentationInfo
    dropped_attributes: int
    dropped_events: int
    dropped_links: int
    context: SpanContext
    def get_span_context(self) -> SpanContext: ...
    def is_recording(self) -> bool: ...
    def set_attribute(self, key: str, value: AttributeValue) -> None: ...
    def set_attributes(self, attributes: Mapping[str, AttributeValue]) -> None: ...
    def add_event(
        self,
        name: str,
        attributes: Mapping[str, AttributeValue] | None = None,
        timestamp: int | None = None,
    ) -> None: ...
    def add_link(
        self, context: SpanContext, attributes: Mapping[str, AttributeValue] | None = None
    ) -> None: ...
    def update_name(self, name: str) -> None: ...
    def set_status(
        self, status: Status | StatusCode, description: str | None = None
    ) -> None: ...
    def record_exception(
        self,
        exception: BaseException,
        attributes: Mapping[str, AttributeValue] | None = None,
        timestamp: int | None = None,
        escaped: bool = False,
    ) -> None: ...
    def end(self, end_time: int | None = None) -> None: ...
    def __enter__(self) -> Span: ...
    def __exit__(
        self,
        exc_type: type[BaseException] | None = None,
        exc_val: BaseException | None = None,
        exc_tb: TracebackType | None = None,
    ) -> None: ...
    def to_json(self, indent: int | None = 4) -> str: ...

class SpanScope:
    """The result of ``Tracer.start_as_current_span``: a context manager and a decorator."""

    def __enter__(self) -> Span: ...
    def __exit__(
        self,
        exc_type: type[BaseException] | None = None,
        exc_val: BaseException | None = None,
        exc_tb: TracebackType | None = None,
    ) -> bool: ...
    def _recreate(self) -> SpanScope: ...
    def __call__(self, func: _F) -> _F: ...

class Tracer(ApiTracer):
    """Registered as a virtual subclass of ``opentelemetry.trace.Tracer`` by ``rustotel``."""

    resource: Resource
    sampler: PySampler
    id_generator: Any
    instrumentation_info: InstrumentationInfo
    _tracer_config: _TracerConfig
    _instrumentation_scope: InstrumentationScope
    def start_span(
        self,
        name: str,
        context: Context | None = None,
        kind: SpanKind | None = None,
        attributes: Mapping[str, AttributeValue] | None = None,
        links: Sequence[Link] | None = None,
        start_time: int | None = None,
        record_exception: bool = True,
        set_status_on_exception: bool = True,
    ) -> Any: ...
    # a context manager that is also a decorator; the API declares an `Iterator[Span]`
    def start_as_current_span(  # ty: ignore[incompatible-method-override]
        self,
        name: str,
        context: Context | None = None,
        kind: SpanKind | None = None,
        attributes: Mapping[str, AttributeValue] | None = None,
        links: Sequence[Link] | None = None,
        start_time: int | None = None,
        record_exception: bool = True,
        set_status_on_exception: bool = True,
        end_on_exit: bool = True,
    ) -> SpanScope: ...
    def _is_enabled(self) -> bool: ...
    def _set_tracer_config(self, config: _TracerConfig) -> None: ...
    def _set_resource(self, resource: Resource) -> None: ...

class Sampler:
    """A sampler tree built by the ``sampler_*`` functions; opaque."""

class OtlpExporter:
    """The native OTLP/HTTP exporter: usable only inside a native processor (no ``export()``)."""

    def __init__(
        self,
        endpoint: str | None = None,
        *,
        headers: Mapping[str, str] | None = None,
        timeout: float | None = None,
        compression: Any = None,
        protocol: str | None = None,
        insecure: bool | None = None,
        max_request_size: int | None = None,
    ) -> None: ...

class Processor:
    """A native span processor."""

    def shutdown(self) -> None: ...
    def force_flush(self, timeout_millis: float = 30000.0) -> bool: ...
    def stats(self) -> dict[str, int]: ...

class Provider:
    def __init__(
        self,
        resource_attributes: Mapping[str, AttributeValue],
        resource_schema_url: str | None,
        sampler: Sampler,
        id_generator: Any | None,
        span_limits: SpanLimits,
    ) -> None: ...
    def tracer(
        self,
        *,
        scope: InstrumentationScope,
        resource: Resource,
        config: _TracerConfig,
        sampler: PySampler,
        id_generator: Any,
    ) -> Tracer: ...
    def add_native_processor(self, processor: Processor) -> None: ...
    def add_python_processor(self, processor: SpanProcessor) -> None: ...
    def update_resource(
        self, attributes: Mapping[str, AttributeValue], schema_url: str | None
    ) -> None: ...
    def force_flush(self, timeout_millis: float) -> bool: ...
    def shutdown(self) -> None: ...
    def stats(self) -> dict[str, int]: ...

def sampler_static(*, recording: bool, sampled: bool) -> Sampler: ...
def sampler_ratio(rate: float) -> Sampler: ...
def sampler_parent_based(
    *,
    root: Sampler,
    remote_parent_sampled: Sampler,
    remote_parent_not_sampled: Sampler,
    local_parent_sampled: Sampler,
    local_parent_not_sampled: Sampler,
) -> Sampler: ...
def sampler_always_record(root: Sampler) -> Sampler: ...
def sampler_callback(obj: PySampler) -> Sampler: ...
def batch_processor(
    exporter: OtlpExporter,
    *,
    max_queue_size: int | None = None,
    schedule_delay_millis: float | None = None,
    max_export_batch_size: int | None = None,
    export_timeout_millis: float | None = None,
) -> Processor: ...
def simple_processor(exporter: OtlpExporter) -> Processor: ...
def after_fork_child() -> None: ...
def _mark_shutdown() -> None: ...
