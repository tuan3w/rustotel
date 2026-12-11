// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Ports `Resource` of `sdk/resources/__init__.py` (opentelemetry-python 1.45.3): `Resource`,
//! `Resource.create`, `merge` and `_get_process_dependent_resource`. The detectors live in
//! [`detectors`].
//!
//! `Resource::create(&[])` yields exactly what the stock SDK 1.45 yields without extra
//! detectors, in this order: `telemetry.sdk.language`, `telemetry.sdk.name`,
//! `telemetry.sdk.version`, `service.instance.id` (uuid4), the `OTEL_RESOURCE_ATTRIBUTES` /
//! `OTEL_SERVICE_NAME` attributes, the caller's attributes, then `service.name` (default
//! `unknown_service[:<basename of the executable>]`). The executable is [`detectors::ProcessInfo::executable`]
//! (`sys.executable` in the stock SDK), not the `process.executable.name` attribute.
//!
//! Deviation: the `telemetry.sdk.*` values are the stock SDK's (`python` / `opentelemetry` /
//! `1.45.3`, because the resource must match it on the wire); an embedder that is not that SDK
//! replaces them with [`set_telemetry_sdk`].

pub mod detectors;
mod host_id;

use crate::attributes::BoundedAttributes;
use crate::diag;
use crate::guard::{read, write};
use crate::value::Value;
use detectors::{
    basename, build_resource_detectors, get_aggregated_resources, process_dependent_resource,
    process_info, DETECTOR_TIMEOUT,
};
use std::sync::RwLock;

const LOGGER: &str = "opentelemetry.sdk.resources";

/// `service.name`.
pub const SERVICE_NAME: &str = "service.name";
/// `service.instance.id`.
pub const SERVICE_INSTANCE_ID: &str = "service.instance.id";
/// `telemetry.sdk.language`.
pub const TELEMETRY_SDK_LANGUAGE: &str = "telemetry.sdk.language";
/// `telemetry.sdk.name`.
pub const TELEMETRY_SDK_NAME: &str = "telemetry.sdk.name";
/// `telemetry.sdk.version`.
pub const TELEMETRY_SDK_VERSION: &str = "telemetry.sdk.version";

/// The `telemetry.sdk.*` attributes of `_DEFAULT_RESOURCE`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TelemetrySdk {
    /// `telemetry.sdk.language`.
    pub language: String,
    /// `telemetry.sdk.name`.
    pub name: String,
    /// `telemetry.sdk.version`.
    pub version: String,
}

impl Default for TelemetrySdk {
    /// What the stock Python SDK 1.45.3 emits.
    fn default() -> Self {
        TelemetrySdk {
            language: "python".into(),
            name: "opentelemetry".into(),
            version: "1.45.3".into(),
        }
    }
}

static TELEMETRY_SDK: RwLock<Option<TelemetrySdk>> = RwLock::new(None);

/// Overrides the `telemetry.sdk.*` attributes of every resource created afterwards.
pub fn set_telemetry_sdk(sdk: TelemetrySdk) {
    *write(&TELEMETRY_SDK) = Some(sdk);
}

fn telemetry_sdk() -> TelemetrySdk {
    read(&TELEMETRY_SDK).clone().unwrap_or_default()
}

/// Python truthiness of an attribute value (`not resource.attributes.get(...)`).
fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Int(i) => *i != 0,
        Value::Double(f) => *f != 0.0,
        Value::String(s) => !s.is_empty(),
        Value::Bytes(b) => !b.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Map(m) => !m.is_empty(),
        Value::Unsupported(_) | Value::Rejected | Value::BigInt(_) => true,
    }
}

/// `Resource`: immutable attributes (`BoundedAttributes(immutable=True)`) plus a schema URL
/// (`""` when there is none).
#[derive(Clone, Debug)]
pub struct Resource {
    attributes: BoundedAttributes,
    schema_url: String,
}

impl PartialEq for Resource {
    /// `Resource.__eq__`: attribute mappings compare like Python dicts (order-insensitive).
    fn eq(&self, other: &Self) -> bool {
        self.schema_url == other.schema_url
            && self.attributes.len() == other.attributes.len()
            && self
                .attributes
                .iter()
                .all(|(k, v)| other.attributes.get(k) == Some(v))
    }
}

impl Resource {
    /// `Resource(attributes, schema_url)`: cleans the attributes like the SDK, runs no
    /// detection.
    pub fn new(attributes: Vec<(String, Value)>, schema_url: Option<&str>) -> Self {
        Resource {
            attributes: BoundedAttributes::from_items(None, None, attributes).frozen(),
            schema_url: schema_url.unwrap_or("").to_owned(),
        }
    }

    /// `Resource.get_empty()`.
    pub fn empty() -> Self {
        Resource::new(Vec::new(), None)
    }

    /// `_DEFAULT_RESOURCE`.
    fn default_resource() -> Self {
        let sdk = telemetry_sdk();
        Resource::new(
            vec![
                (TELEMETRY_SDK_LANGUAGE.into(), Value::String(sdk.language)),
                (TELEMETRY_SDK_NAME.into(), Value::String(sdk.name)),
                (TELEMETRY_SDK_VERSION.into(), Value::String(sdk.version)),
            ],
            None,
        )
    }

    /// `Resource.create(attributes, schema_url)`: the default `telemetry.sdk.*` attributes, the
    /// detected ones and `attributes`, later ones winning, plus a default `service.name` when
    /// none of them is non-empty.
    pub fn create(attributes: Vec<(String, Value)>, schema_url: Option<&str>) -> Self {
        // The built-in detectors never `raise_on_error`, so aggregation cannot fail here.
        let aggregated = get_aggregated_resources(
            &build_resource_detectors(),
            Some(Resource::default_resource()),
            DETECTOR_TIMEOUT,
        )
        .unwrap_or_else(|_| Resource::default_resource());
        let resource = aggregated.merge(&Resource::new(attributes, schema_url));
        if resource.get(SERVICE_NAME).is_some_and(is_truthy) {
            return resource;
        }
        let executable = process_info().executable;
        let service_name = if executable.is_empty() {
            "unknown_service".to_owned()
        } else {
            format!("unknown_service:{}", basename(&executable))
        };
        resource.merge(&Resource::new(
            vec![(SERVICE_NAME.into(), Value::String(service_name))],
            schema_url,
        ))
    }

    /// `merge(other)`: `other` wins; the merged mapping keeps the position of keys that
    /// already existed (`dict.update`). Schema URLs: an empty one is replaced, equal ones are
    /// kept, different non-empty ones log an error and return a copy of `self`.
    pub fn merge(&self, other: &Resource) -> Resource {
        let mut merged: Vec<(String, Value)> = self.attributes.iter().cloned().collect();
        for (key, value) in other.attributes.iter() {
            match merged.iter_mut().find(|(k, _)| k == key) {
                Some(slot) => slot.1 = value.clone(),
                None => merged.push((key.clone(), value.clone())),
            }
        }
        let schema_url = if self.schema_url.is_empty() {
            &other.schema_url
        } else if other.schema_url.is_empty() || self.schema_url == other.schema_url {
            &self.schema_url
        } else {
            diag::error(
                LOGGER,
                &format!(
                    "Failed to merge resources: The two schemas {} and {} are incompatible",
                    self.schema_url, other.schema_url
                ),
            );
            return self.clone();
        };
        Resource::new(merged, Some(schema_url))
    }

    /// The frozen attributes.
    pub fn attributes(&self) -> &BoundedAttributes {
        &self.attributes
    }

    /// The schema URL, `""` when there is none.
    pub fn schema_url(&self) -> &str {
        &self.schema_url
    }

    /// `resource.attributes.get(key)`.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.attributes.get(key)
    }

    /// `_get_process_dependent_resource()`: the attributes that must be refreshed in a forked
    /// child (the output of the process dependent detectors).
    pub fn process_dependent() -> Resource {
        process_dependent_resource(&build_resource_detectors())
    }
}

#[cfg(test)]
mod tests;
