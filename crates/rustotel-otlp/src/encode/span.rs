// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! The `Span` message: `_encode_span` and the helpers of
//! `common/_internal/trace_encoder/__init__.py`.

use super::any_value::put_attributes;
use super::wire::{
    open, put_bytes_field, put_fixed32_field, put_fixed64_field, put_len_header, put_str_field,
    put_varint_field, str_field_len, tag_len, varint_len,
};
use rustotel_core::{Event, Link, SpanContext, SpanData, Status};

/// `SPAN_FLAGS_CONTEXT_HAS_IS_REMOTE_MASK`.
const HAS_IS_REMOTE: u32 = 0x100;
/// `SPAN_FLAGS_CONTEXT_IS_REMOTE_MASK`.
const IS_REMOTE: u32 = 0x200;

/// Rough size of an encoded span: pre-sizes the output and guesses the width of the enclosing
/// length prefixes.
pub(super) const SPAN_SIZE_HINT: usize = 256;

mod span_field {
    pub(super) const TRACE_ID: u32 = 1;
    pub(super) const SPAN_ID: u32 = 2;
    pub(super) const TRACE_STATE: u32 = 3;
    pub(super) const PARENT_SPAN_ID: u32 = 4;
    pub(super) const NAME: u32 = 5;
    pub(super) const KIND: u32 = 6;
    pub(super) const START_TIME: u32 = 7;
    pub(super) const END_TIME: u32 = 8;
    pub(super) const ATTRIBUTES: u32 = 9;
    pub(super) const DROPPED_ATTRIBUTES: u32 = 10;
    pub(super) const EVENTS: u32 = 11;
    pub(super) const DROPPED_EVENTS: u32 = 12;
    pub(super) const LINKS: u32 = 13;
    pub(super) const DROPPED_LINKS: u32 = 14;
    pub(super) const STATUS: u32 = 15;
    pub(super) const FLAGS: u32 = 16;
}

mod event_field {
    pub(super) const TIME: u32 = 1;
    pub(super) const NAME: u32 = 2;
    pub(super) const ATTRIBUTES: u32 = 3;
    pub(super) const DROPPED_ATTRIBUTES: u32 = 4;
}

mod link_field {
    pub(super) const TRACE_ID: u32 = 1;
    pub(super) const SPAN_ID: u32 = 2;
    pub(super) const ATTRIBUTES: u32 = 4;
    pub(super) const DROPPED_ATTRIBUTES: u32 = 5;
    pub(super) const FLAGS: u32 = 6;
}

mod status_field {
    pub(super) const MESSAGE: u32 = 2;
    pub(super) const CODE: u32 = 3;
}

/// `_span_flags`: always `HAS_IS_REMOTE`, plus `IS_REMOTE` for a remote parent (or link); never
/// the W3C trace flags.
#[inline]
fn span_flags(parent: Option<&SpanContext>) -> u32 {
    if parent.is_some_and(|p| p.is_remote) {
        HAS_IS_REMOTE | IS_REMOTE
    } else {
        HAS_IS_REMOTE
    }
}

/// A `dropped_*_count` (`uint32`): the Python protobuf runtime rejects larger values, so
/// saturate.
#[inline]
fn dropped(count: usize) -> u64 {
    u64::from(u32::try_from(count).unwrap_or(u32::MAX))
}

/// Opens an event/link/span element of a repeated field, closes it after `body`.
#[inline]
fn put_element(out: &mut Vec<u8>, field: u32, width: usize, body: impl FnOnce(&mut Vec<u8>)) {
    let prefix = open(out, field, width);
    body(out);
    prefix.close(out);
}

fn put_event(out: &mut Vec<u8>, event: &Event) {
    put_element(out, span_field::EVENTS, 2, |out| {
        put_fixed64_field(out, event_field::TIME, event.timestamp);
        put_str_field(out, event_field::NAME, &event.name);
        put_attributes(out, event_field::ATTRIBUTES, event.attributes.iter());
        put_varint_field(
            out,
            event_field::DROPPED_ATTRIBUTES,
            dropped(event.attributes.dropped()),
        );
    });
}

fn put_link(out: &mut Vec<u8>, link: &Link) {
    put_element(out, span_field::LINKS, 1, |out| {
        put_bytes_field(
            out,
            link_field::TRACE_ID,
            &link.context.trace_id.to_be_bytes(),
        );
        put_bytes_field(
            out,
            link_field::SPAN_ID,
            &link.context.span_id.to_be_bytes(),
        );
        put_attributes(out, link_field::ATTRIBUTES, link.attributes.iter());
        put_varint_field(
            out,
            link_field::DROPPED_ATTRIBUTES,
            dropped(link.attributes.dropped()),
        );
        put_fixed32_field(out, link_field::FLAGS, span_flags(Some(&link.context)));
    });
}

/// `_encode_trace_state` (`k=v,k=v`), omitted when empty.
fn put_trace_state(out: &mut Vec<u8>, context: &SpanContext) {
    let state = &*context.trace_state;
    if state.is_empty() {
        return;
    }
    let entries_len: usize = state.iter().map(|(k, v)| k.len() + 1 + v.len()).sum();
    put_len_header(
        out,
        span_field::TRACE_STATE,
        entries_len + state.len().saturating_sub(1),
    );
    for (i, (key, value)) in state.iter().enumerate() {
        if i != 0 {
            out.push(b',');
        }
        out.extend_from_slice(key.as_bytes());
        out.push(b'=');
        out.extend_from_slice(value.as_bytes());
    }
}

/// `_encode_status`: `Span.status` is always set, even for an unset status.
fn put_status(out: &mut Vec<u8>, status: &Status) {
    let message = status.description.as_deref().unwrap_or("");
    let code = status.code as u64;
    let code_len = if code == 0 {
        0
    } else {
        tag_len(status_field::CODE) + varint_len(code)
    };
    put_len_header(
        out,
        span_field::STATUS,
        str_field_len(status_field::MESSAGE, message) + code_len,
    );
    put_str_field(out, status_field::MESSAGE, message);
    put_varint_field(out, status_field::CODE, code);
}

/// `_encode_span`: the `Span` message body, fields in field-number order.
pub(super) fn put_span_body(out: &mut Vec<u8>, span: &SpanData) {
    put_bytes_field(
        out,
        span_field::TRACE_ID,
        &span.context.trace_id.to_be_bytes(),
    );
    put_bytes_field(
        out,
        span_field::SPAN_ID,
        &span.context.span_id.to_be_bytes(),
    );
    put_trace_state(out, &span.context);
    if let Some(parent) = &span.parent {
        put_bytes_field(
            out,
            span_field::PARENT_SPAN_ID,
            &parent.span_id.to_be_bytes(),
        );
    }
    put_str_field(out, span_field::NAME, &span.name);
    // OTLP `SpanKind` is the Python kind plus one (`SPAN_KIND_UNSPECIFIED` is 0).
    put_varint_field(out, span_field::KIND, span.kind as u64 + 1);
    put_fixed64_field(out, span_field::START_TIME, span.start_time);
    if let Some(end) = span.end_time {
        put_fixed64_field(out, span_field::END_TIME, end);
    }
    put_attributes(out, span_field::ATTRIBUTES, span.attributes.iter());
    put_varint_field(
        out,
        span_field::DROPPED_ATTRIBUTES,
        dropped(span.attributes.dropped()),
    );
    for event in span.events.iter() {
        put_event(out, event);
    }
    put_varint_field(
        out,
        span_field::DROPPED_EVENTS,
        dropped(span.events.dropped()),
    );
    for link in span.links.iter() {
        put_link(out, link);
    }
    put_varint_field(
        out,
        span_field::DROPPED_LINKS,
        dropped(span.links.dropped()),
    );
    put_status(out, &span.status);
    put_fixed32_field(out, span_field::FLAGS, span_flags(span.parent.as_ref()));
}

/// A `Span` as an element of the repeated field `field` of `ScopeSpans`.
pub(super) fn put_span(out: &mut Vec<u8>, field: u32, span: &SpanData) {
    put_element(out, field, 2, |out| put_span_body(out, span));
}

/// Appends the serialised `opentelemetry.proto.trace.v1.Span` message of `span` (no tag, no
/// length prefix), as `Span.SerializeToString()` of the Python exporter would.
pub fn encode_span(span: &SpanData, out: &mut Vec<u8>) {
    out.reserve(SPAN_SIZE_HINT);
    put_span_body(out, span);
}
