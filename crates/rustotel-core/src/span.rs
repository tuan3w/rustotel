// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! `ReadableSpan` and `Span` of `sdk/trace/__init__.py`.
//!
//! A [`Span`] is owned by one holder and mutated through `&mut self`: the Python SDK's
//! `self._lock` is replaced by Rust ownership (wrap the span in a `Mutex` to share it). Its data
//! lives in an `Arc<SpanData>` that is uniquely owned until [`Span::finish`], which shares it
//! with the span processors without copying; afterwards it stays readable through
//! [`Span::data`] and [`Span::ended_data`].

use crate::attributes::{BoundedAttributes, BoundedVec};
use crate::diag;
use crate::limits::SpanLimits;
use crate::processor::SpanProcessor;
use crate::provider::{ProviderShared, LOGGER};
use crate::resource::Resource;
use crate::scope::InstrumentationScope;
use crate::types::{Event, Link, SpanContext, SpanKind, Status, StatusCode};
use crate::value::Value;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// `time.time_ns()`: nanoseconds since the Unix epoch; `0` if the clock is before it.
pub fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

/// `ReadableSpan`: everything a span processor or exporter may read.
#[derive(Clone, Debug)]
pub struct SpanData {
    /// Span name.
    pub name: String,
    /// The span's own context.
    pub context: SpanContext,
    /// The parent's context, `None` for a root span.
    pub parent: Option<SpanContext>,
    /// Span kind.
    pub kind: SpanKind,
    /// Start time, nanoseconds since the Unix epoch.
    pub start_time: u64,
    /// End time; `None` while the span is recording.
    pub end_time: Option<u64>,
    /// Attributes; frozen once the span ends.
    pub attributes: BoundedAttributes,
    /// Events, bounded by `SpanLimits::max_events`.
    pub events: BoundedVec<Event>,
    /// Links, bounded by `SpanLimits::max_links`.
    pub links: BoundedVec<Link>,
    /// Status.
    pub status: Status,
    /// The provider's resource when the span started.
    pub resource: Arc<Resource>,
    /// The instrumentation scope of the tracer that created the span.
    pub scope: Arc<InstrumentationScope>,
}

impl SpanData {
    /// `ReadableSpan.dropped_attributes`.
    pub fn dropped_attributes(&self) -> usize {
        self.attributes.dropped()
    }

    /// `ReadableSpan.dropped_events`.
    pub fn dropped_events(&self) -> usize {
        self.events.dropped()
    }

    /// `ReadableSpan.dropped_links`.
    pub fn dropped_links(&self) -> usize {
        self.links.dropped()
    }
}

/// What `record_exception` needs from the host language's exception object
/// (`sdk/trace/__init__.py`); the Python bindings fill it using `traceback`.
#[derive(Clone, Debug, Default)]
pub struct ExceptionInfo {
    /// `module.qualname`, or `qualname` when the module is empty or `builtins`.
    pub type_name: String,
    /// `type(exc).__name__`, used in the ERROR status description `"{name}: {message}"`.
    pub short_type_name: String,
    /// `str(exception)`.
    pub message: String,
    /// `"".join(traceback.format_exception(exception))`.
    pub stacktrace: String,
}

impl ExceptionInfo {
    /// `"{short type}: {message}"`, the description of the ERROR status set for an escaping
    /// exception.
    pub fn error_description(&self) -> String {
        format!("{}: {}", self.short_type_name, self.message)
    }
}

/// A span that has ended, waiting for its processors' `on_end`: returned by [`Span::finish`].
#[must_use = "the processors see the span only once it is dispatched"]
pub struct EndedSpan {
    data: Arc<SpanData>,
    processors: Arc<Vec<Arc<dyn SpanProcessor>>>,
}

impl EndedSpan {
    /// The frozen data the processors receive.
    pub fn data(&self) -> &Arc<SpanData> {
        &self.data
    }

    /// Runs `on_end` of every processor, in registration order, on the calling thread. A
    /// processor may block here (`SimpleSpanProcessor` exports synchronously).
    pub fn dispatch(self) {
        for processor in self.processors.iter() {
            processor.on_end(Arc::clone(&self.data));
        }
    }
}

/// `_is_valid_link(context, attributes)`: a link is kept when its context is valid, or it
/// carries attributes (`attributes_len > 0`) or a non-empty trace state.
pub(crate) fn is_valid_link(context: &SpanContext, attributes_len: usize) -> bool {
    context.is_valid() || attributes_len > 0 || !context.trace_state.is_empty()
}

/// A recording span, started by [`Tracer::start_span`](crate::Tracer::start_span).
pub struct Span {
    data: Arc<SpanData>,
    shared: Arc<ProviderShared>,
    record_exception: bool,
    set_status_on_exception: bool,
}

/// The parameters `Tracer.start_span` hands to `Span.__init__`, after sampling.
pub(crate) struct NewSpan {
    pub name: String,
    pub context: SpanContext,
    pub parent: Option<SpanContext>,
    pub kind: SpanKind,
    pub start_time: u64,
    pub attributes: Vec<(String, Value)>,
    pub links: Vec<Link>,
    pub resource: Arc<Resource>,
    pub scope: Arc<InstrumentationScope>,
    pub record_exception: bool,
    pub set_status_on_exception: bool,
}

impl Span {
    /// `Span.__init__`; the tracer runs the processors' `on_start` afterwards.
    pub(crate) fn new(shared: Arc<ProviderShared>, new: NewSpan) -> Span {
        let limits = &shared.limits;
        let data = SpanData {
            name: new.name,
            context: new.context,
            parent: new.parent,
            kind: new.kind,
            start_time: new.start_time,
            end_time: None,
            attributes: BoundedAttributes::from_items(
                limits.max_span_attributes,
                limits.max_span_attribute_length,
                new.attributes,
            ),
            events: BoundedVec::new(limits.max_events),
            links: new_links(limits, new.links),
            status: Status::unset(),
            resource: new.resource,
            scope: new.scope,
        };
        Span {
            data: Arc::new(data),
            shared,
            record_exception: new.record_exception,
            set_status_on_exception: new.set_status_on_exception,
        }
    }

    /// Mutable view, only taken while the span is recording: `end` is the only place that
    /// shares the `Arc`, so until then this `Span` is its sole holder.
    #[allow(
        clippy::expect_used,
        reason = "`end` is the only place that shares the Arc"
    )]
    fn data_mut(&mut self) -> &mut SpanData {
        Arc::get_mut(&mut self.data).expect("span data is uniquely owned until the span ends")
    }

    /// `_check_span_ended`: when the span has ended, warns
    /// `Tried calling {func} on an ended span.` and returns `true`.
    fn reject_if_ended(&self, func: &str) -> bool {
        if self.is_recording() {
            return false;
        }
        diag::warn(LOGGER, &format!("Tried calling {func} on an ended span."));
        true
    }

    /// The span's data, readable while recording and after the end.
    pub fn data(&self) -> &SpanData {
        &self.data
    }

    /// The span's context, to propagate or to parent children with.
    pub fn span_context(&self) -> &SpanContext {
        &self.data.context
    }

    /// Whether the span has not ended yet (`self._end_time is None`).
    pub fn is_recording(&self) -> bool {
        self.data.end_time.is_none()
    }

    /// `set_attribute`: cleans and stores the attribute. Warns "Setting attribute on ended
    /// span." and does nothing once the span ended.
    pub fn set_attribute(&mut self, key: &str, value: Value) {
        if !self.is_recording() {
            diag::warn(LOGGER, "Setting attribute on ended span.");
            return;
        }
        let _ = self.data_mut().attributes.set(key, value);
    }

    /// `set_attributes` (`_set_items`); the ended-span rule of [`set_attribute`](Self::set_attribute).
    pub fn set_attributes(&mut self, items: impl IntoIterator<Item = (String, Value)>) {
        if !self.is_recording() {
            diag::warn(LOGGER, "Setting attribute on ended span.");
            return;
        }
        let _ = self.data_mut().attributes.set_items(items);
    }

    /// `add_event`: the event attributes are bounded by `max_event_attributes` and
    /// `max_attribute_length` and frozen; `timestamp == None` is now. The attributes are cleaned
    /// (and their warnings emitted) even on an ended span, like Python; the event is then
    /// refused with the ended-span warning.
    pub fn add_event(
        &mut self,
        name: impl Into<String>,
        attributes: Vec<(String, Value)>,
        timestamp: Option<u64>,
    ) {
        let limits = &self.shared.limits;
        let attributes = BoundedAttributes::from_items(
            limits.max_event_attributes,
            limits.max_attribute_length,
            attributes,
        )
        .frozen();
        if self.reject_if_ended("_add_event") {
            return;
        }
        self.data_mut().events.push(Event {
            name: name.into(),
            timestamp: timestamp.unwrap_or_else(now_ns),
            attributes,
        });
    }

    /// `add_link`: ignored when the link is not valid (`_is_valid_link`: a valid context, or any
    /// attributes, or a non-empty trace state); the attributes are bounded by
    /// `max_link_attributes` and `max_attribute_length` and frozen.
    pub fn add_link(&mut self, context: SpanContext, attributes: Vec<(String, Value)>) {
        if !is_valid_link(&context, attributes.len()) {
            return;
        }
        let limits = &self.shared.limits;
        let attributes = BoundedAttributes::from_items(
            limits.max_link_attributes,
            limits.max_attribute_length,
            attributes,
        )
        .frozen();
        if self.reject_if_ended("_add_link") {
            return;
        }
        self.data_mut().links.push(Link {
            context,
            attributes,
        });
    }

    /// `update_name`; refused with a warning once the span ended.
    pub fn update_name(&mut self, name: &str) {
        if self.reject_if_ended("update_name") {
            return;
        }
        let data = self.data_mut();
        data.name.clear();
        data.name.push_str(name);
    }

    /// The `set_status` guard shared by every overload: refused on an ended span (warning),
    /// once the status is OK, and for an UNSET request.
    fn accepts_status(&self, requested: StatusCode) -> bool {
        !self.reject_if_ended("set_status")
            && self.data.status.code != StatusCode::Ok
            && requested != StatusCode::Unset
    }

    /// `set_status(Status)`.
    pub fn set_status(&mut self, status: Status) {
        if self.accepts_status(status.code) {
            self.data_mut().status = status;
        }
    }

    /// `set_status(Status, description)`: the description is ignored with the warning
    /// ``Description %s ignored. Use either `Status` or `(StatusCode, Description)` ``.
    pub fn set_status_ignoring_description(&mut self, status: Status, description: &str) {
        if self.accepts_status(status.code) {
            diag::warn(
                LOGGER,
                &format!("Description {description} ignored. Use either `Status` or `(StatusCode, Description)`"),
            );
            self.data_mut().status = status;
        }
    }

    /// `set_status(StatusCode, description)`: see [`Status::new`] for the description rule.
    pub fn set_status_code(&mut self, code: StatusCode, description: Option<&str>) {
        if self.accepts_status(code) {
            self.data_mut().status = Status::new(code, description);
        }
    }

    /// `record_exception`: adds an `exception` event with `exception.type`, `.message`,
    /// `.stacktrace` and `.escaped` (rendered `"True"`/`"False"`), then `attributes` merged over
    /// them (`dict.update`: an existing key keeps its position).
    pub fn record_exception(
        &mut self,
        exception: &ExceptionInfo,
        attributes: Vec<(String, Value)>,
        timestamp: Option<u64>,
        escaped: bool,
    ) {
        let text = |s: &str| Value::String(s.to_owned());
        let mut merged: Vec<(String, Value)> = vec![
            ("exception.type".to_owned(), text(&exception.type_name)),
            ("exception.message".to_owned(), text(&exception.message)),
            (
                "exception.stacktrace".to_owned(),
                text(&exception.stacktrace),
            ),
            (
                "exception.escaped".to_owned(),
                text(if escaped { "True" } else { "False" }),
            ),
        ];
        for (key, value) in attributes {
            match merged.iter_mut().find(|(k, _)| *k == key) {
                Some(slot) => slot.1 = value,
                None => merged.push((key, value)),
            }
        }
        self.add_event("exception", merged, timestamp);
    }

    /// The mutation half of `end`: sets the end time (now when `None`), freezes the attributes
    /// and runs `on_ending` of every processor. Returns the span to hand to
    /// [`EndedSpan::dispatch`], which runs the `on_end` of every processor (the SDK's
    /// multi-processor loops twice). Warns "Calling end() on an ended span." and returns `None`
    /// when the span already ended.
    ///
    /// Hosts that guard the span with a borrow or a lock call this under it and dispatch after
    /// releasing it: `on_end` may block (a synchronous exporter) or call back into the host.
    pub fn finish(&mut self, end_time: Option<u64>) -> Option<EndedSpan> {
        if !self.is_recording() {
            diag::warn(LOGGER, "Calling end() on an ended span.");
            return None;
        }
        let end_time = end_time.unwrap_or_else(now_ns);
        let data = self.data_mut();
        data.end_time = Some(end_time);
        data.attributes.freeze();
        let processors = self.shared.processors();
        if self.shared.lifecycle_hooks.load(Ordering::Acquire) {
            for processor in processors.iter() {
                processor.on_ending(self);
            }
        }
        Some(EndedSpan {
            data: Arc::clone(&self.data),
            processors,
        })
    }

    /// `end`: [`finish`](Self::finish) followed by [`EndedSpan::dispatch`].
    pub fn end(&mut self, end_time: Option<u64>) {
        if let Some(ended) = self.finish(end_time) {
            ended.dispatch();
        }
    }

    /// Whether [`handle_exception`](Self::handle_exception) would do anything: the span is
    /// recording and was started with `record_exception` or `set_status_on_exception`. Lets a
    /// host skip building an [`ExceptionInfo`] nobody will use.
    pub fn handles_exceptions(&self) -> bool {
        self.is_recording() && (self.record_exception || self.set_status_on_exception)
    }

    /// What `Span.__exit__` and `use_span` do with an exception leaving the span's block, for a
    /// recording span: records it (`escaped` as given) if the span was started with
    /// `record_exception`, and sets the ERROR status
    /// [`ExceptionInfo::error_description`] if it was started with `set_status_on_exception`.
    /// Does nothing once the span ended.
    pub fn handle_exception(&mut self, exception: &ExceptionInfo, escaped: bool) {
        if !self.handles_exceptions() {
            return;
        }
        if self.record_exception {
            self.record_exception(exception, Vec::new(), None, escaped);
        }
        if self.set_status_on_exception {
            self.set_status(Status::new(
                StatusCode::Error,
                Some(&exception.error_description()),
            ));
        }
    }

    /// `Span.__exit__`: [`handle_exception`](Self::handle_exception) with `escaped = true`,
    /// then [`end`](Self::end).
    pub fn exit(&mut self, exception: Option<&ExceptionInfo>) {
        if let Some(exception) = exception {
            self.handle_exception(exception, true);
        }
        self.end(None);
    }

    /// The frozen data after [`end`](Self::end): the same `Arc` the processors received.
    pub fn ended_data(&self) -> Option<&Arc<SpanData>> {
        (!self.is_recording()).then_some(&self.data)
    }

    /// `on_start` of every processor, run once by the tracer right after construction.
    pub(crate) fn run_on_start(&mut self, parent: Option<&SpanContext>) {
        if !self.shared.lifecycle_hooks.load(Ordering::Acquire) {
            return;
        }
        let processors = self.shared.processors();
        for processor in processors.iter() {
            processor.on_start(self, parent);
        }
    }
}

/// `Span._new_links`: invalid links are dropped, the others get their attributes re-bounded
/// with the span's link limits.
fn new_links(limits: &SpanLimits, links: Vec<Link>) -> BoundedVec<Link> {
    BoundedVec::from_seq(
        limits.max_links,
        links
            .into_iter()
            .filter(|l| is_valid_link(&l.context, l.attributes.attempted()))
            .map(|l| Link {
                context: l.context,
                attributes: BoundedAttributes::from_items(
                    limits.max_link_attributes,
                    limits.max_attribute_length,
                    l.attributes.into_entries(),
                )
                .frozen(),
            }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::InMemorySpanExporter;
    use crate::processor::SimpleSpanProcessor;
    use crate::provider::TracerProvider;
    use crate::tracer::{SpanBuilder, StartedSpan};
    use std::sync::Mutex;

    #[derive(Default)]
    struct Order(Mutex<Vec<&'static str>>);

    impl SpanProcessor for Arc<Order> {
        fn on_ending(&self, _span: &Span) {
            self.0.lock().unwrap().push("on_ending");
        }

        fn on_end(&self, _span: Arc<SpanData>) {
            self.0.lock().unwrap().push("on_end");
        }
    }

    fn started(provider: &TracerProvider, builder: SpanBuilder<'_>) -> Span {
        let tracer = provider.tracer(InstrumentationScope::new("t", None, None));
        match tracer.start_span(builder) {
            StartedSpan::Recording(span) => span,
            StartedSpan::NonRecording(_) => panic!("the default sampler records"),
        }
    }

    fn exception() -> ExceptionInfo {
        ExceptionInfo {
            type_name: "pkg.Boom".into(),
            short_type_name: "Boom".into(),
            message: "bad".into(),
            stacktrace: "trace".into(),
        }
    }

    fn event_attribute<'a>(data: &'a SpanData, key: &str) -> Option<&'a Value> {
        data.events.get(0)?.attributes.get(key)
    }

    #[test]
    fn finish_runs_on_ending_but_leaves_on_end_to_dispatch() {
        let order = Arc::new(Order::default());
        let provider = TracerProvider::builder()
            .span_processor(Arc::new(Arc::clone(&order)))
            .build()
            .unwrap();
        let mut span = started(&provider, SpanBuilder::new("s"));

        let ended = span.finish(Some(7)).expect("the span was recording");

        assert_eq!(*order.0.lock().unwrap(), ["on_ending"]);
        assert!(!span.is_recording());
        assert_eq!(ended.data().end_time, Some(7));
        assert!(Arc::ptr_eq(ended.data(), span.ended_data().unwrap()));
        ended.dispatch();
        assert_eq!(*order.0.lock().unwrap(), ["on_ending", "on_end"]);
    }

    #[test]
    fn finishing_an_ended_span_yields_nothing_to_dispatch() {
        let order = Arc::new(Order::default());
        let provider = TracerProvider::builder()
            .span_processor(Arc::new(Arc::clone(&order)))
            .build()
            .unwrap();
        let mut span = started(&provider, SpanBuilder::new("s"));
        span.end(None);

        assert!(span.finish(None).is_none());
        span.end(None);
        assert_eq!(*order.0.lock().unwrap(), ["on_ending", "on_end"]);
    }

    #[test]
    fn end_delivers_the_frozen_data_to_exporters() {
        let exporter = InMemorySpanExporter::new();
        let provider = TracerProvider::builder()
            .span_processor(Arc::new(SimpleSpanProcessor::new(Box::new(
                exporter.clone(),
            ))))
            .build()
            .unwrap();
        let mut span = started(&provider, SpanBuilder::new("s"));
        span.end(Some(9));

        let finished = exporter.get_finished_spans();
        assert_eq!(finished.len(), 1);
        assert!(Arc::ptr_eq(&finished[0], span.ended_data().unwrap()));
    }

    #[test]
    fn handle_exception_follows_the_span_flags() {
        let provider = TracerProvider::builder().build().unwrap();
        for (record, set_status) in [(true, true), (true, false), (false, true), (false, false)] {
            let mut builder = SpanBuilder::new("s");
            builder.record_exception = record;
            builder.set_status_on_exception = set_status;
            let mut span = started(&provider, builder);

            span.handle_exception(&exception(), false);

            let data = span.data();
            assert_eq!(
                data.events.len(),
                usize::from(record),
                "{record} {set_status}"
            );
            if record {
                assert_eq!(
                    event_attribute(data, "exception.escaped"),
                    Some(&Value::from("False"))
                );
            }
            let expected = if set_status {
                Status::new(StatusCode::Error, Some("Boom: bad"))
            } else {
                Status::unset()
            };
            assert_eq!(data.status, expected);
            assert!(
                span.is_recording(),
                "handling an exception does not end the span"
            );
        }
    }

    #[test]
    fn handle_exception_ignores_an_ended_span_silently() {
        let provider = TracerProvider::builder().build().unwrap();
        let mut span = started(&provider, SpanBuilder::new("s"));
        span.end(None);

        let (_, warnings) = crate::diag::capture(|| span.handle_exception(&exception(), true));

        assert!(warnings.is_empty());
        assert!(span.data().events.is_empty());
        assert_eq!(span.data().status, Status::unset());
    }

    #[test]
    fn exit_marks_the_exception_escaped_and_ends() {
        let provider = TracerProvider::builder().build().unwrap();
        let mut span = started(&provider, SpanBuilder::new("s"));

        span.exit(Some(&exception()));

        assert!(!span.is_recording());
        assert_eq!(
            event_attribute(span.data(), "exception.escaped"),
            Some(&Value::from("True"))
        );
        assert_eq!(span.data().status.description.as_deref(), Some("Boom: bad"));
    }
}
