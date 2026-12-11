// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! Selection of the request attributes that become metric attributes.

use crate::attrs::{AttrValue, Attributes};
use crate::semconv::{key, StabilityMode};

/// Stock `_server_duration_attrs_old`.
pub const DURATION_KEYS_OLD: &[&str] = &[
    key::HTTP_METHOD,
    key::HTTP_HOST,
    key::HTTP_SCHEME,
    key::HTTP_STATUS_CODE,
    key::HTTP_FLAVOR,
    key::HTTP_SERVER_NAME,
    key::NET_HOST_NAME,
    key::NET_HOST_PORT,
];

/// Stock `_server_duration_attrs_new`.
pub const DURATION_KEYS_NEW: &[&str] = &[
    key::ERROR_TYPE,
    key::HTTP_REQUEST_METHOD,
    key::HTTP_RESPONSE_STATUS_CODE,
    key::HTTP_ROUTE,
    key::NETWORK_PROTOCOL_VERSION,
    key::URL_SCHEME,
];

/// Stock `_server_active_requests_count_attrs_old`.
pub const ACTIVE_REQUESTS_KEYS_OLD: &[&str] = &[
    key::HTTP_METHOD,
    key::HTTP_HOST,
    key::HTTP_SCHEME,
    key::HTTP_FLAVOR,
    key::HTTP_SERVER_NAME,
];

/// Stock `_server_active_requests_count_attrs_new`.
pub const ACTIVE_REQUESTS_KEYS_NEW: &[&str] = &[key::HTTP_REQUEST_METHOD, key::URL_SCHEME];

/// The attributes of `attrs` whose key is in `keys`, in `attrs` order.
pub fn filter<'a, 'v>(
    attrs: &'a Attributes<'v>,
    keys: &[&str],
) -> Vec<(&'static str, &'a AttrValue<'v>)> {
    attrs
        .iter()
        .filter(|(name, _)| keys.contains(name))
        .map(|(name, value)| (*name, value))
        .collect()
}

/// Stock `_filter_semconv_duration_attrs`: the duration histogram is one metric per convention,
/// so the key list is chosen, not merged. `new` selects the new keys and is true only for
/// [`StabilityMode::Http`]; the duplicating mode keeps the old metric.
pub fn duration_attributes<'a, 'v>(
    attrs: &'a Attributes<'v>,
    new: bool,
) -> Vec<(&'static str, &'a AttrValue<'v>)> {
    filter(
        attrs,
        if new {
            DURATION_KEYS_NEW
        } else {
            DURATION_KEYS_OLD
        },
    )
}

/// Stock `_filter_semconv_active_request_count_attr`: the old-key matches (when the old
/// convention is reported) followed by the new-key matches (when the new one is), each in
/// `attrs` order.
pub fn active_requests_attributes<'a, 'v>(
    attrs: &'a Attributes<'v>,
    mode: StabilityMode,
) -> Vec<(&'static str, &'a AttrValue<'v>)> {
    let mut selected = Vec::new();
    if mode.report_old() {
        selected.extend(filter(attrs, ACTIVE_REQUESTS_KEYS_OLD));
    }
    if mode.report_new() {
        selected.extend(filter(attrs, ACTIVE_REQUESTS_KEYS_NEW));
    }
    selected
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Attributes<'static> {
        let mut attrs = Attributes::new();
        for name in [
            key::URL_SCHEME,
            key::HTTP_SCHEME,
            key::HTTP_TARGET,
            key::HTTP_REQUEST_METHOD,
            key::HTTP_METHOD,
            key::HTTP_ROUTE,
            key::HTTP_SERVER_NAME,
            key::HTTP_STATUS_CODE,
            key::ERROR_TYPE,
            key::CLIENT_ADDRESS,
        ] {
            attrs.push(name, name);
        }
        attrs
    }

    fn names(selected: &[(&'static str, &AttrValue<'_>)]) -> Vec<&'static str> {
        selected.iter().map(|(name, _)| *name).collect()
    }

    #[test]
    fn filter_keeps_attribute_order_not_key_order() {
        let attrs = sample();
        assert_eq!(
            names(&filter(&attrs, &[key::HTTP_METHOD, key::URL_SCHEME])),
            [key::URL_SCHEME, key::HTTP_METHOD]
        );
        assert_eq!(names(&filter(&attrs, &[])), Vec::<&str>::new());
        assert_eq!(
            names(&filter(&Attributes::new(), DURATION_KEYS_OLD)),
            Vec::<&str>::new()
        );
    }

    #[test]
    fn duration_uses_one_key_list() {
        let attrs = sample();
        assert_eq!(
            names(&duration_attributes(&attrs, false)),
            [
                key::HTTP_SCHEME,
                key::HTTP_METHOD,
                key::HTTP_SERVER_NAME,
                key::HTTP_STATUS_CODE
            ]
        );
        assert_eq!(
            names(&duration_attributes(&attrs, true)),
            [
                key::URL_SCHEME,
                key::HTTP_REQUEST_METHOD,
                key::HTTP_ROUTE,
                key::ERROR_TYPE
            ]
        );
    }

    #[test]
    fn active_requests_follow_the_reported_conventions() {
        let attrs = sample();
        let old = [key::HTTP_SCHEME, key::HTTP_METHOD, key::HTTP_SERVER_NAME];
        let new = [key::URL_SCHEME, key::HTTP_REQUEST_METHOD];
        assert_eq!(
            names(&active_requests_attributes(&attrs, StabilityMode::Default)),
            old
        );
        assert_eq!(
            names(&active_requests_attributes(&attrs, StabilityMode::Http)),
            new
        );
        let both: Vec<_> = old.iter().chain(&new).copied().collect();
        assert_eq!(
            names(&active_requests_attributes(&attrs, StabilityMode::HttpDup)),
            both
        );
    }

    #[test]
    fn key_lists_are_the_stock_ones() {
        assert_eq!(DURATION_KEYS_OLD.len(), 8);
        assert_eq!(DURATION_KEYS_NEW.len(), 6);
        assert_eq!(ACTIVE_REQUESTS_KEYS_OLD.len(), 5);
        assert_eq!(ACTIVE_REQUESTS_KEYS_NEW.len(), 2);
    }
}
