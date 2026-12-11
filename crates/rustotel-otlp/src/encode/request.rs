// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! `ExportTraceServiceRequest`: grouping spans by resource and scope
//! (`_encode_resource_spans`) and the `ResourceSpans` / `ScopeSpans` / `Resource` /
//! `InstrumentationScope` messages.

use super::any_value::put_attributes;
use super::span::{put_span, SPAN_SIZE_HINT};
use super::wire::{len_u64, open, put_str_field, varint_len};
use rustotel_core::{InstrumentationScope, Resource, SpanData, Value};
use std::sync::Arc;

mod request_field {
    pub(super) const RESOURCE_SPANS: u32 = 1;
}

mod resource_spans_field {
    pub(super) const RESOURCE: u32 = 1;
    pub(super) const SCOPE_SPANS: u32 = 2;
    pub(super) const SCHEMA_URL: u32 = 3;
}

mod scope_spans_field {
    pub(super) const SCOPE: u32 = 1;
    pub(super) const SPANS: u32 = 2;
    pub(super) const SCHEMA_URL: u32 = 3;
}

mod resource_field {
    pub(super) const ATTRIBUTES: u32 = 1;
}

mod scope_field {
    pub(super) const NAME: u32 = 1;
    pub(super) const VERSION: u32 = 2;
    pub(super) const ATTRIBUTES: u32 = 3;
}

/// Python `dict` equality of two attribute mappings: same keys with equal values, whatever the
/// insertion order.
fn attrs_equal(a: &[(String, Value)], b: &[(String, Value)]) -> bool {
    a.len() == b.len()
        && a.iter()
            .all(|(k, v)| b.iter().any(|(k2, v2)| k == k2 && v == v2))
}

/// `Resource.__eq__`: attributes (order-insensitive) and schema URL.
fn resource_equal(a: &Arc<Resource>, b: &Arc<Resource>) -> bool {
    Arc::ptr_eq(a, b)
        || (a.schema_url() == b.schema_url()
            && attrs_equal(a.attributes().entries(), b.attributes().entries()))
}

/// `InstrumentationScope.__eq__`: name, version, schema URL (`None` == `""`) and attributes.
fn scope_equal(a: &Arc<InstrumentationScope>, b: &Arc<InstrumentationScope>) -> bool {
    Arc::ptr_eq(a, b)
        || (a.name == b.name
            && a.version == b.version
            && a.schema_url() == b.schema_url()
            && attrs_equal(&a.attributes, &b.attributes))
}

/// Guessed width of the length prefix of a message holding `span_count` spans.
fn prefix_width(span_count: usize) -> usize {
    varint_len(len_u64(span_count.saturating_mul(SPAN_SIZE_HINT)))
}

/// `_encode_resource`: `Resource { attributes }`, always written.
fn put_resource(out: &mut Vec<u8>, field: u32, resource: &Resource) {
    let prefix = open(out, field, 2);
    put_attributes(
        out,
        resource_field::ATTRIBUTES,
        resource.attributes().iter(),
    );
    prefix.close(out);
}

/// `_encode_instrumentation_scope`: name, version and attributes (no schema URL, no dropped
/// count), always written.
fn put_scope(out: &mut Vec<u8>, field: u32, scope: &InstrumentationScope) {
    let prefix = open(out, field, 1);
    put_str_field(out, scope_field::NAME, &scope.name);
    put_str_field(out, scope_field::VERSION, &scope.version);
    put_attributes(out, scope_field::ATTRIBUTES, &scope.attributes);
    prefix.close(out);
}

fn put_scope_spans<'a>(
    out: &mut Vec<u8>,
    scope: &InstrumentationScope,
    span_count: usize,
    spans: impl Iterator<Item = &'a SpanData>,
) {
    let width = prefix_width(span_count);
    let prefix = open(out, resource_spans_field::SCOPE_SPANS, width);
    put_scope(out, scope_spans_field::SCOPE, scope);
    for span in spans {
        put_span(out, scope_spans_field::SPANS, span);
    }
    put_str_field(out, scope_spans_field::SCHEMA_URL, scope.schema_url());
    prefix.close(out);
}

fn put_resource_spans(
    out: &mut Vec<u8>,
    resource: &Resource,
    span_count: usize,
    scopes: impl FnOnce(&mut Vec<u8>),
) {
    let width = prefix_width(span_count);
    let prefix = open(out, request_field::RESOURCE_SPANS, width);
    put_resource(out, resource_spans_field::RESOURCE, resource);
    scopes(out);
    put_str_field(out, resource_spans_field::SCHEMA_URL, resource.schema_url());
    prefix.close(out);
}

struct ScopeGroup<'a> {
    scope: &'a Arc<InstrumentationScope>,
    spans: Vec<&'a SpanData>,
}

struct ResourceGroup<'a> {
    resource: &'a Arc<Resource>,
    span_count: usize,
    scopes: Vec<ScopeGroup<'a>>,
}

/// Index of the first item satisfying `is_match`, appending `new()` when there is none.
fn position_or_push<T>(
    items: &mut Vec<T>,
    is_match: impl Fn(&T) -> bool,
    new: impl FnOnce() -> T,
) -> usize {
    items.iter().position(is_match).unwrap_or_else(|| {
        items.push(new());
        items.len() - 1
    })
}

/// Groups spans resource -> scope in order of first appearance (a `defaultdict`'s insertion
/// order). The previous span's group is tried first: batches are runs of the same scope.
fn group_spans(spans: &[Arc<SpanData>]) -> Vec<ResourceGroup<'_>> {
    let mut groups: Vec<ResourceGroup<'_>> = Vec::new();
    let mut last: Option<(usize, usize)> = None;
    for span in spans {
        let cached = last.filter(|&(g, s)| {
            groups.get(g).is_some_and(|group| {
                resource_equal(group.resource, &span.resource)
                    && group
                        .scopes
                        .get(s)
                        .is_some_and(|sg| scope_equal(sg.scope, &span.scope))
            })
        });
        let (g, s) = cached.unwrap_or_else(|| {
            let g = position_or_push(
                &mut groups,
                |group| resource_equal(group.resource, &span.resource),
                || ResourceGroup {
                    resource: &span.resource,
                    span_count: 0,
                    scopes: Vec::new(),
                },
            );
            let s = position_or_push(
                &mut groups[g].scopes,
                |sg| scope_equal(sg.scope, &span.scope),
                || ScopeGroup {
                    scope: &span.scope,
                    spans: Vec::new(),
                },
            );
            (g, s)
        });
        last = Some((g, s));
        groups[g].span_count += 1;
        groups[g].scopes[s].spans.push(&**span);
    }
    groups
}

/// Appends the serialised `ExportTraceServiceRequest` of `spans` to `out`. Spans are grouped
/// resource -> scope in order of first appearance; an empty slice appends nothing (an empty
/// request serialises to zero bytes).
pub fn encode_export_request(spans: &[Arc<SpanData>], out: &mut Vec<u8>) {
    let Some((first, rest)) = spans.split_first() else {
        return;
    };
    out.reserve(
        spans
            .len()
            .saturating_mul(SPAN_SIZE_HINT)
            .saturating_add(512),
    );
    let uniform = rest.iter().all(|s| {
        resource_equal(&s.resource, &first.resource) && scope_equal(&s.scope, &first.scope)
    });
    if uniform {
        // One resource and one scope for the whole batch, the common case: no grouping at all.
        put_resource_spans(out, &first.resource, spans.len(), |out| {
            put_scope_spans(out, &first.scope, spans.len(), spans.iter().map(|s| &**s));
        });
        return;
    }
    for group in group_spans(spans) {
        put_resource_spans(out, group.resource, group.span_count, |out| {
            for scope in &group.scopes {
                put_scope_spans(
                    out,
                    scope.scope,
                    scope.spans.len(),
                    scope.spans.iter().copied(),
                );
            }
        });
    }
}
