// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Ports of `opentelemetry-sdk/tests/resources/test_resources.py` plus Rust-only checks.

use super::detectors::*;
use super::host_id::*;
use super::*;
use crate::diag::Level;
use std::cell::RefCell;
use std::io;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

const PYTHON3: &str = "/usr/bin/python3";

/// Tests that read or write the process environment / global overrides run one at a time.
static ENV_LOCK: StdMutex<()> = StdMutex::new(());

struct Env {
    _guard: std::sync::MutexGuard<'static, ()>,
    saved: Vec<(String, Option<String>)>,
    saved_instance_id: Option<(String, u32)>,
}

impl Env {
    /// `patch.dict(environ, vars, clear=True)` for the variables this module reads.
    fn with(vars: &[(&str, &str)]) -> Env {
        let guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let names = [
            OTEL_RESOURCE_ATTRIBUTES,
            OTEL_SERVICE_NAME,
            OTEL_EXPERIMENTAL_RESOURCE_DETECTORS,
        ];
        let saved = names
            .iter()
            .map(|n| (n.to_string(), std::env::var(n).ok()))
            .collect();
        for n in names {
            std::env::remove_var(n);
        }
        for (k, v) in vars {
            std::env::set_var(k, v);
        }
        let saved_instance_id = SERVICE_INSTANCE_ID_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        Env {
            _guard: guard,
            saved,
            saved_instance_id,
        }
    }
    /// `patch("sys.executable", executable)`.
    fn executable(self, executable: &str) -> Env {
        set_process_info(ProcessInfo {
            executable: executable.to_owned(),
            ..ProcessInfo::from_std()
        });
        self
    }
    fn set(&self, k: &str, v: &str) {
        std::env::set_var(k, v);
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        for (k, v) in &self.saved {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        *SERVICE_INSTANCE_ID_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = self.saved_instance_id.take();
        *PROCESS_INFO.write().unwrap_or_else(|e| e.into_inner()) = None;
        *TELEMETRY_SDK.write().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

fn s(v: &str) -> Value {
    Value::String(v.to_owned())
}
fn res(pairs: &[(&str, Value)]) -> Resource {
    Resource::new(
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect(),
        None,
    )
}
fn res_url(pairs: &[(&str, Value)], url: &str) -> Resource {
    Resource::new(
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect(),
        Some(url),
    )
}
fn keys(r: &Resource) -> Vec<String> {
    r.attributes().iter().map(|(k, _)| k.clone()).collect()
}
fn names(ds: &[Arc<dyn ResourceDetector>]) -> Vec<String> {
    ds.iter().map(|d| d.name().to_owned()).collect()
}
fn uuid_version(id: &str) -> Option<u8> {
    let parts: Vec<&str> = id.split('-').collect();
    let well_formed = parts.iter().map(|p| p.len()).collect::<Vec<_>>() == [8, 4, 4, 4, 12]
        && id
            .bytes()
            .all(|c| c == b'-' || c.is_ascii_digit() || (b'a'..=b'f').contains(&c));
    well_formed.then(|| u8::from_str_radix(&parts[2][..1], 16).unwrap())
}

/// `_DEFAULT_RESOURCE.merge(Resource({SERVICE_INSTANCE_ID: id, SERVICE_NAME: "unknown_service:python3"}, ""))`
/// (`sys.executable` patched to `/usr/bin/python3`)
fn expected_default(instance_id: &Value) -> Resource {
    Resource::default_resource().merge(&res(&[
        (SERVICE_INSTANCE_ID, instance_id.clone()),
        (SERVICE_NAME, s("unknown_service:python3")),
    ]))
}

fn service_instance_id() -> Value {
    ServiceInstanceIdResourceDetector
        .detect()
        .unwrap()
        .get(SERVICE_INSTANCE_ID)
        .unwrap()
        .clone()
}

/// `Mock(spec=ResourceDetector)` with a canned `detect` outcome.
struct Canned {
    outcome: Result<Resource, DetectionError>,
    raise_on_error: bool,
    process_dependent: bool,
}
impl Canned {
    fn ok(r: Resource) -> Arc<dyn ResourceDetector> {
        Arc::new(Canned {
            outcome: Ok(r),
            raise_on_error: false,
            process_dependent: false,
        })
    }
    fn failing(raise_on_error: bool) -> Arc<dyn ResourceDetector> {
        Arc::new(Canned {
            outcome: Err("boom".into()),
            raise_on_error,
            process_dependent: false,
        })
    }
    fn pd(r: Resource, process_dependent: bool) -> Arc<dyn ResourceDetector> {
        Arc::new(Canned {
            outcome: Ok(r),
            raise_on_error: false,
            process_dependent,
        })
    }
}
impl ResourceDetector for Canned {
    fn detect(&self) -> Result<Resource, DetectionError> {
        self.outcome.clone()
    }
    fn raise_on_error(&self) -> bool {
        self.raise_on_error
    }
    fn is_process_dependent(&self) -> bool {
        self.process_dependent
    }
}
/// `DefaultResourceDetector`
struct DefaultResourceDetector;
impl ResourceDetector for DefaultResourceDetector {
    fn detect(&self) -> Result<Resource, DetectionError> {
        Ok(Resource::empty())
    }
}

fn user_attributes() -> Vec<(String, Value)> {
    vec![
        ("service".into(), s("ui")),
        ("version".into(), Value::Int(1)),
        ("has_bugs".into(), Value::Bool(true)),
        ("cost".into(), Value::Double(112.12)),
    ]
}

// ported from tests/resources/test_resources.py::TestResources::test_create
#[test]
fn test_create() {
    let env = Env::with(&[(OTEL_RESOURCE_ATTRIBUTES, "")]).executable(PYTHON3);
    let instance_id = service_instance_id();
    let attributes = user_attributes();
    let mut expected: Vec<(String, Value)> = attributes.clone();
    expected.extend([
        (TELEMETRY_SDK_NAME.to_string(), s("opentelemetry")),
        (TELEMETRY_SDK_LANGUAGE.to_string(), s("python")),
        (TELEMETRY_SDK_VERSION.to_string(), s("1.45.3")),
        (SERVICE_INSTANCE_ID.to_string(), instance_id.clone()),
        (SERVICE_NAME.to_string(), s("unknown_service:python3")),
    ]);
    let expected_attributes = Resource::new(expected.clone(), None);

    let resource = Resource::create(attributes.clone(), None);
    assert_eq!(resource, expected_attributes);
    assert_eq!(resource.schema_url(), "");

    let schema_url = "https://opentelemetry.io/schemas/1.3.0";
    let resource = Resource::create(attributes.clone(), Some(schema_url));
    assert_eq!(resource.attributes().len(), expected.len());
    assert!(expected.iter().all(|(k, v)| resource.get(k) == Some(v)));
    assert_eq!(resource.schema_url(), schema_url);

    env.set(OTEL_RESOURCE_ATTRIBUTES, "key=value");
    let resource = Resource::create(attributes.clone(), None);
    let mut expected_with_envar = expected.clone();
    expected_with_envar.push(("key".into(), s("value")));
    assert_eq!(resource, Resource::new(expected_with_envar, None));
    env.set(OTEL_RESOURCE_ATTRIBUTES, "");

    assert_eq!(Resource::empty(), Resource::new(Vec::new(), None));

    let expected_default = expected_default(&instance_id);
    for resource in [
        Resource::create(Vec::new(), None),
        Resource::create(Vec::new(), None),
        Resource::create(Vec::new(), None),
        Resource::create(Vec::new(), None),
    ] {
        assert_eq!(resource, expected_default);
        assert_eq!(resource.schema_url(), "");
    }
    // the order the stock SDK 1.45 yields (checked against the installed 1.45.3 SDK)
    assert_eq!(
        keys(&Resource::create(Vec::new(), None)),
        [
            "telemetry.sdk.language",
            "telemetry.sdk.name",
            "telemetry.sdk.version",
            "service.instance.id",
            "service.name"
        ]
    );
}

// ported from ...::test_resource_merge
#[test]
fn test_resource_merge() {
    let _env = Env::with(&[(OTEL_RESOURCE_ATTRIBUTES, "")]);
    let left = res(&[("service", s("ui"))]);
    let right = res(&[("host", s("service-host"))]);
    assert_eq!(
        left.merge(&right),
        res(&[("service", s("ui")), ("host", s("service-host"))])
    );
    let schema_urls = [
        "https://opentelemetry.io/schemas/1.2.0",
        "https://opentelemetry.io/schemas/1.3.0",
    ];

    let left = Resource::create(Vec::new(), None);
    let right = Resource::create(Vec::new(), None);
    assert_eq!(left.merge(&right).schema_url(), "");

    let left = Resource::create(Vec::new(), None);
    let right = Resource::create(Vec::new(), Some(schema_urls[0]));
    assert_eq!(left.merge(&right).schema_url(), schema_urls[0]);

    let left = Resource::create(Vec::new(), Some(schema_urls[0]));
    let right = Resource::create(Vec::new(), None);
    assert_eq!(left.merge(&right).schema_url(), schema_urls[0]);

    let left = Resource::create(Vec::new(), Some(schema_urls[0]));
    let right = Resource::create(Vec::new(), Some(schema_urls[0]));
    assert_eq!(left.merge(&right).schema_url(), schema_urls[0]);

    let left = Resource::create(Vec::new(), Some(schema_urls[0]));
    let right = Resource::create(Vec::new(), Some(schema_urls[1]));
    let (merged, logs) = crate::diag::capture(|| left.merge(&right));
    assert_eq!(merged, left);
    let first = &logs[0];
    assert_eq!(first.level, Level::Error);
    assert!(
        first.message.contains(schema_urls[0]) && first.message.contains(schema_urls[1]),
        "{}",
        first.message
    );
}

// ported from ...::test_resource_merge_empty_string
#[test]
fn test_resource_merge_empty_string() {
    // Attributes from the source Resource take precedence, with the exception of the empty string.
    let left = res(&[("service", s("ui")), ("host", s(""))]);
    let right = res(&[("host", s("service-host")), ("service", s("not-ui"))]);
    assert_eq!(
        left.merge(&right),
        res(&[("service", s("not-ui")), ("host", s("service-host"))])
    );
}

// ported from ...::test_immutability
#[test]
fn test_immutability() {
    let _env = Env::with(&[(OTEL_RESOURCE_ATTRIBUTES, "")]).executable(PYTHON3);
    let instance_id = service_instance_id();
    let mut attributes = user_attributes();
    let mut attributes_copy = attributes.clone();
    attributes_copy.extend([
        (TELEMETRY_SDK_NAME.to_string(), s("opentelemetry")),
        (TELEMETRY_SDK_LANGUAGE.to_string(), s("python")),
        (TELEMETRY_SDK_VERSION.to_string(), s("1.45.3")),
        (SERVICE_INSTANCE_ID.to_string(), instance_id),
        (SERVICE_NAME.to_string(), s("unknown_service:python3")),
    ]);
    let expected = Resource::new(attributes_copy, None);

    let resource = Resource::create(attributes.clone(), None);
    assert_eq!(resource, expected);

    // `resource.attributes["has_bugs"] = False` raises TypeError: the attributes are frozen
    let mut view = resource.attributes().clone();
    assert!(view.set("has_bugs", Value::Bool(false)).is_err());
    assert_eq!(resource, expected);

    // `attributes["cost"] = 999.91` does not reach the resource (it owns a copy)
    attributes[3].1 = Value::Double(999.91);
    assert_eq!(resource, expected);

    // `resource.schema_url = "bug"` raises AttributeError: only `&str` is exposed
    assert_eq!(resource.schema_url(), "");
}

// 1.45 removed `test_service_name_using_process_name`: the default service name comes from the
// executable, not from a `process.executable.name` attribute
#[test]
fn process_executable_name_attribute_does_not_feed_the_service_name() {
    let _env = Env::with(&[(OTEL_RESOURCE_ATTRIBUTES, "")]).executable(PYTHON3);
    let resource = Resource::create(vec![(PROCESS_EXECUTABLE_NAME.into(), s("test"))], None);
    assert_eq!(
        resource.get(SERVICE_NAME),
        Some(&s("unknown_service:python3"))
    );
}

// ported from ...::test_invalid_resource_attribute_values
#[test]
fn test_invalid_resource_attribute_values() {
    let (resource, logs) = crate::diag::capture(|| {
        Resource::new(
            vec![
                (SERVICE_NAME.into(), s("test")),
                (
                    "bad-type".into(),
                    Value::Unsupported(crate::Opaque {
                        type_repr: "<class 'NoStrNoRepr'>".into(),
                        text: None,
                    }),
                ),
                ("".into(), s("empty-key-value")),
            ],
            None,
        )
    });
    assert!(logs.iter().any(|r| r.level == Level::Warning));
    assert_eq!(
        resource,
        res(&[(SERVICE_NAME, s("test")), ("bad-type", Value::Null)])
    );
    assert_eq!(resource.attributes().len(), 2);
}

// ported from ...::test_aggregated_resources_no_detectors
#[test]
fn test_aggregated_resources_no_detectors() {
    let _env = Env::with(&[(OTEL_RESOURCE_ATTRIBUTES, "")]).executable(PYTHON3);
    let instance_id = service_instance_id();
    let aggregated = get_aggregated_resources(&[], None, DETECTOR_TIMEOUT).unwrap();
    assert_eq!(aggregated, expected_default(&instance_id));
}

// ported from ...::test_aggregated_resources_with_default_destroying_static_resource
#[test]
fn test_aggregated_resources_with_default_destroying_static_resource() {
    let static_resource = res(&[("static_key", s("static_value"))]);
    assert_eq!(
        get_aggregated_resources(&[], Some(static_resource.clone()), DETECTOR_TIMEOUT).unwrap(),
        static_resource
    );

    let detector = Canned::ok(res(&[
        ("static_key", s("try_to_overwrite_existing_value")),
        ("key", s("value")),
    ]));
    assert_eq!(
        get_aggregated_resources(&[detector], Some(static_resource), DETECTOR_TIMEOUT).unwrap(),
        res(&[
            ("static_key", s("try_to_overwrite_existing_value")),
            ("key", s("value"))
        ])
    );
}

// ported from ...::test_aggregated_resources_multiple_detectors
#[test]
fn test_aggregated_resources_multiple_detectors() {
    let _env = Env::with(&[(OTEL_RESOURCE_ATTRIBUTES, "")]).executable(PYTHON3);
    let instance_id = service_instance_id();
    let d1 = Canned::ok(res(&[("key1", s("value1"))]));
    let d2 = Canned::ok(res(&[("key2", s("value2")), ("key3", s("value3"))]));
    let d3 = Canned::ok(res(&[
        ("key2", s("try_to_overwrite_existing_value")),
        ("key3", s("try_to_overwrite_existing_value")),
        ("key4", s("value4")),
    ]));
    assert_eq!(
        get_aggregated_resources(&[d1, d2, d3], None, DETECTOR_TIMEOUT).unwrap(),
        expected_default(&instance_id).merge(&res(&[
            ("key1", s("value1")),
            ("key2", s("try_to_overwrite_existing_value")),
            ("key3", s("try_to_overwrite_existing_value")),
            ("key4", s("value4")),
        ]))
    );
}

// ported from ...::test_aggregated_resources_different_schema_urls
#[test]
fn test_aggregated_resources_different_schema_urls() {
    let _env = Env::with(&[(OTEL_RESOURCE_ATTRIBUTES, "")]).executable(PYTHON3);
    let instance_id = service_instance_id();
    let d1 = Canned::ok(res_url(&[("key1", s("value1"))], ""));
    let d2 = Canned::ok(res_url(
        &[("key2", s("value2")), ("key3", s("value3"))],
        "url1",
    ));
    let d3 = Canned::ok(res_url(
        &[
            ("key2", s("try_to_overwrite_existing_value")),
            ("key3", s("try_to_overwrite_existing_value")),
            ("key4", s("value4")),
        ],
        "url2",
    ));
    let d4 = Canned::ok(res_url(
        &[
            ("key2", s("try_to_overwrite_existing_value")),
            ("key3", s("try_to_overwrite_existing_value")),
            ("key4", s("value4")),
        ],
        "url1",
    ));
    let base = expected_default(&instance_id);

    assert_eq!(
        get_aggregated_resources(&[d1.clone(), d2.clone()], None, DETECTOR_TIMEOUT).unwrap(),
        base.merge(&res_url(
            &[
                ("key1", s("value1")),
                ("key2", s("value2")),
                ("key3", s("value3"))
            ],
            "url1"
        ))
    );

    let (out, logs) = crate::diag::capture(|| {
        get_aggregated_resources(&[d2.clone(), d3.clone()], None, DETECTOR_TIMEOUT).unwrap()
    });
    assert_eq!(
        out,
        base.merge(&res_url(
            &[("key2", s("value2")), ("key3", s("value3"))],
            "url1"
        ))
    );
    let first = logs
        .iter()
        .find(|r| r.level == Level::Error)
        .expect("an error is logged");
    assert!(first.message.contains("url1") && first.message.contains("url2"));

    let (out, logs) = crate::diag::capture(|| {
        get_aggregated_resources(&[d2, d3, d4, d1], None, DETECTOR_TIMEOUT).unwrap()
    });
    assert_eq!(
        out,
        base.merge(&res_url(
            &[
                ("key1", s("value1")),
                ("key2", s("try_to_overwrite_existing_value")),
                ("key3", s("try_to_overwrite_existing_value")),
                ("key4", s("value4")),
            ],
            "url1"
        ))
    );
    assert!(logs.iter().any(|r| r.level == Level::Error));
}

// ported from ...::test_resource_detector_ignore_error
#[test]
fn test_resource_detector_ignore_error() {
    let _env = Env::with(&[(OTEL_RESOURCE_ATTRIBUTES, "")]).executable(PYTHON3);
    let instance_id = service_instance_id();
    let (out, logs) = crate::diag::capture(|| {
        get_aggregated_resources(&[Canned::failing(false)], None, DETECTOR_TIMEOUT).unwrap()
    });
    assert!(logs.iter().any(|r| r.level == Level::Warning));
    assert_eq!(out, expected_default(&instance_id));
}

// ported from ...::test_aggregated_resources_joins_detector_threads (the worker thread is
// observed through a flag that the detector sets as its last act)
#[test]
fn test_aggregated_resources_joins_detector_threads() {
    struct Flagged(Arc<std::sync::atomic::AtomicBool>);
    impl ResourceDetector for Flagged {
        fn detect(&self) -> Result<Resource, DetectionError> {
            std::thread::sleep(Duration::from_millis(500));
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(Resource::empty())
        }
    }
    let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let detector: Arc<dyn ResourceDetector> = Arc::new(Flagged(finished.clone()));
    let initial = Resource::default_resource();
    let (out, logs) = crate::diag::capture(|| {
        get_aggregated_resources(
            &[detector],
            Some(initial.clone()),
            Duration::from_millis(100),
        )
        .unwrap()
    });
    assert_eq!(out, initial);
    assert!(
        logs.iter()
            .any(|r| r.level == Level::Warning && r.message.contains("took longer than")),
        "{logs:?}"
    );
    assert!(finished.load(std::sync::atomic::Ordering::SeqCst));
}

// ported from ...::test_resource_detector_raise_error
#[test]
fn test_resource_detector_raise_error() {
    let _env = Env::with(&[(OTEL_RESOURCE_ATTRIBUTES, "")]);
    assert!(get_aggregated_resources(&[Canned::failing(true)], None, DETECTOR_TIMEOUT).is_err());
}

// ported from ...::test_resource_detector_is_not_process_dependent_by_default
#[test]
fn test_resource_detector_is_not_process_dependent_by_default() {
    assert!(!DefaultResourceDetector.is_process_dependent());
}

// ported from ...::test_process_resource_detector_is_process_dependent
#[test]
fn test_process_resource_detector_is_process_dependent() {
    assert!(ProcessResourceDetector::default().is_process_dependent());
}

// ported from ...::test_get_process_dependent_resource (`_build_resource_detectors` patched:
// `process_dependent_resource` is the same merge over an explicit detector list)
#[test]
fn test_get_process_dependent_resource() {
    let detectors = [
        Canned::pd(res(&[("ignored", s("ignored"))]), false),
        Canned::pd(res(&[("one", s("one")), ("two", s("old"))]), true),
        Canned::pd(res(&[("two", s("new")), ("three", s("three"))]), true),
    ];
    assert_eq!(
        process_dependent_resource(&detectors),
        res(&[("one", s("one")), ("two", s("new")), ("three", s("three"))])
    );
    // and the real thing: with the default detectors only `service_instance` is process dependent
    let _env = Env::with(&[]);
    assert_eq!(
        keys(&Resource::process_dependent()),
        ["service.instance.id"]
    );
}

// ported from ...::test_get_process_dependent_resource_empty
#[test]
fn test_get_process_dependent_resource_empty() {
    let detectors = [Canned::pd(res(&[("ignored", s("ignored"))]), false)];
    assert_eq!(process_dependent_resource(&detectors), Resource::empty());
}

struct Slow(Duration);
impl ResourceDetector for Slow {
    fn detect(&self) -> Result<Resource, DetectionError> {
        std::thread::sleep(self.0);
        Ok(res(&[("slow", s("yes"))]))
    }
}

// ported from ...::test_resource_detector_timeout (a detector that exceeds the timeout is
// skipped with the SDK's warning "Detector %s took longer than %s seconds, skipping")
#[test]
fn test_resource_detector_timeout() {
    let detectors: Vec<Arc<dyn ResourceDetector>> =
        vec![Arc::new(Slow(Duration::from_millis(400)))];
    let (out, logs) = crate::diag::capture(|| {
        get_aggregated_resources(
            &detectors,
            Some(res(&[("a", s("b"))])),
            Duration::from_secs(0),
        )
        .unwrap()
    });
    assert_eq!(out, res(&[("a", s("b"))]));
    assert!(
        logs.iter().any(|r| r.level == Level::Warning
            && r.message.ends_with("took longer than 0 seconds, skipping")),
        "{logs:?}"
    );
    let out = get_aggregated_resources(&detectors, Some(res(&[("a", s("b"))])), DETECTOR_TIMEOUT)
        .unwrap();
    assert_eq!(out.get("slow"), Some(&s("yes")));
}

// ported from ...::test_env_priority
#[test]
fn test_env_priority() {
    let _env = Env::with(&[(OTEL_RESOURCE_ATTRIBUTES, "key1=env_value1,key2=env_value2")]);
    let resource_env = Resource::create(Vec::new(), None);
    assert_eq!(resource_env.get("key1"), Some(&s("env_value1")));
    assert_eq!(resource_env.get("key2"), Some(&s("env_value2")));

    let resource_env_override = Resource::create(
        vec![("key1".into(), s("value1")), ("key2".into(), s("value2"))],
        None,
    );
    assert_eq!(resource_env_override.get("key1"), Some(&s("value1")));
    assert_eq!(resource_env_override.get("key2"), Some(&s("value2")));
}

// ported from ...::test_service_name_env
#[test]
fn test_service_name_env() {
    let _env = Env::with(&[
        (OTEL_SERVICE_NAME, "test-srv-name"),
        (
            OTEL_RESOURCE_ATTRIBUTES,
            "service.name=svc-name-from-resource",
        ),
    ]);
    let resource = Resource::create(Vec::new(), None);
    assert_eq!(resource.get("service.name"), Some(&s("test-srv-name")));
    let resource = Resource::create(vec![("service.name".into(), s("from-code"))], None);
    assert_eq!(resource.get("service.name"), Some(&s("from-code")));
}

fn detect_with(vars: &[(&str, &str)]) -> (Resource, Vec<crate::diag::Record>) {
    let _env = Env::with(vars);
    crate::diag::capture(|| OtelResourceDetector.detect().unwrap())
}

// ported from tests/resources/test_resources.py::TestOTELResourceDetector::test_empty
#[test]
fn test_empty() {
    assert_eq!(
        detect_with(&[(OTEL_RESOURCE_ATTRIBUTES, "")]).0,
        Resource::empty()
    );
}

// ported from ...::test_one
#[test]
fn test_one() {
    assert_eq!(
        detect_with(&[(OTEL_RESOURCE_ATTRIBUTES, "k=v")]).0,
        res(&[("k", s("v"))])
    );
}

// ported from ...::test_one_with_whitespace
#[test]
fn test_one_with_whitespace() {
    assert_eq!(
        detect_with(&[(OTEL_RESOURCE_ATTRIBUTES, "    k  = v   ")]).0,
        res(&[("k", s("v"))])
    );
}

// ported from ...::test_multiple
#[test]
fn test_multiple() {
    assert_eq!(
        detect_with(&[(OTEL_RESOURCE_ATTRIBUTES, "k=v,k2=v2")]).0,
        res(&[("k", s("v")), ("k2", s("v2"))])
    );
}

// ported from ...::test_multiple_with_whitespace
#[test]
fn test_multiple_with_whitespace() {
    assert_eq!(
        detect_with(&[(OTEL_RESOURCE_ATTRIBUTES, "    k  = v  , k2   = v2 ")]).0,
        res(&[("k", s("v")), ("k2", s("v2"))])
    );
}

// ported from ...::test_invalid_key_value_pairs
#[test]
fn test_invalid_key_value_pairs() {
    let (resource, logs) =
        detect_with(&[(OTEL_RESOURCE_ATTRIBUTES, "k=v,k2=v2,invalid,,foo=bar=baz,")]);
    assert_eq!(
        resource,
        res(&[("k", s("v")), ("k2", s("v2")), ("foo", s("bar=baz"))])
    );
    let warnings: Vec<&str> = logs
        .iter()
        .filter(|r| r.level == Level::Warning)
        .map(|r| r.message.as_str())
        .collect();
    assert_eq!(
        warnings,
        [
            "Invalid key value resource attribute pair invalid: not enough values to unpack (expected 2, got 1)",
            "Invalid key value resource attribute pair : not enough values to unpack (expected 2, got 1)",
            "Invalid key value resource attribute pair : not enough values to unpack (expected 2, got 1)",
        ]
    );
}

// ported from ...::test_multiple_with_url_decode
#[test]
fn test_multiple_with_url_decode() {
    let (resource, _) = detect_with(&[(
        OTEL_RESOURCE_ATTRIBUTES,
        "key=value%20test%0A, key2=value+%202",
    )]);
    assert_eq!(
        resource,
        res(&[("key", s("value test\n")), ("key2", s("value+ 2"))])
    );
    assert_eq!(
        resource,
        res(&[
            ("key", s(&unquote("value%20test%0A"))),
            ("key2", s(&unquote("value+%202")))
        ])
    );
}

// ported from ...::TestOTELResourceDetector::test_service_name_env
#[test]
fn test_otel_detector_service_name_env() {
    assert_eq!(
        detect_with(&[(OTEL_SERVICE_NAME, "test-srv-name")]).0,
        res(&[("service.name", s("test-srv-name"))])
    );
}

// ported from ...::test_service_name_env_precedence
#[test]
fn test_service_name_env_precedence() {
    let (resource, _) = detect_with(&[
        (OTEL_SERVICE_NAME, "from-service-name"),
        (OTEL_RESOURCE_ATTRIBUTES, "service.name=from-resource-attrs"),
    ]);
    assert_eq!(resource, res(&[("service.name", s("from-service-name"))]));
}

fn orig_argv(executable: &str, args: &[&str]) -> ProcessInfo {
    ProcessInfo {
        runtime_description: "3.13.0 (main) [GCC]".into(),
        runtime_name: "cpython".into(),
        runtime_version: "3.13.0".into(),
        executable: executable.into(),
        command: args.first().map(|a| a.to_string()).unwrap_or_default(),
        command_args: args.iter().map(|a| a.to_string()).collect(),
    }
}

fn process_resource(include_command_args: bool, executable: &str, argv: &[&str]) -> Resource {
    set_process_info(orig_argv(executable, argv));
    let initial = res(&[("foo", s("bar"))]);
    let detector: Arc<dyn ResourceDetector> = Arc::new(ProcessResourceDetector {
        include_command_args,
    });
    get_aggregated_resources(&[detector], Some(initial), DETECTOR_TIMEOUT).unwrap()
}

// ported from ...::test_process_detector (`sys.orig_argv` patched via `set_process_info`)
#[test]
fn test_process_detector() {
    let _env = Env::with(&[]);
    let argv = ["uvicorn", "main:app", "--host", "0.0.0.0", "--port", "8000"];
    let aggregated = process_resource(false, "/usr/bin/uvicorn", &argv);
    for key in [
        PROCESS_RUNTIME_NAME,
        PROCESS_RUNTIME_DESCRIPTION,
        PROCESS_RUNTIME_VERSION,
    ] {
        assert!(aggregated.get(key).is_some(), "{key}");
    }
    assert_eq!(
        aggregated.get(PROCESS_PID),
        Some(&Value::Int(i64::from(std::process::id())))
    );
    #[cfg(unix)]
    {
        use std::os::unix::process::parent_id;
        assert_eq!(
            aggregated.get(PROCESS_PARENT_PID),
            Some(&Value::Int(i64::from(parent_id())))
        );
    }
    #[cfg(target_os = "linux")]
    assert_eq!(
        aggregated.get(PROCESS_OWNER),
        current_username().map(Value::String).as_ref()
    );
    assert_eq!(aggregated.get(PROCESS_EXECUTABLE_NAME), Some(&s("uvicorn")));
    assert_eq!(
        aggregated.get(PROCESS_EXECUTABLE_PATH),
        Some(&s("/usr/bin/uvicorn"))
    );
    assert_eq!(aggregated.get(PROCESS_COMMAND), Some(&s("uvicorn")));
    assert!(aggregated.get(PROCESS_COMMAND_LINE).is_none());
    assert!(aggregated.get(PROCESS_COMMAND_ARGS).is_none());
    assert_eq!(aggregated.get("foo"), Some(&s("bar")));
}

// ported from ...::test_process_detector_handles_missing_executable (`sys.executable` is None)
#[test]
fn test_process_detector_handles_missing_executable() {
    let _env = Env::with(&[]);
    let aggregated = process_resource(false, "", &["uvicorn"]);
    assert_eq!(aggregated.get(PROCESS_EXECUTABLE_NAME), Some(&s("")));
    assert_eq!(aggregated.get(PROCESS_EXECUTABLE_PATH), Some(&s("")));
}

// ported from ...::test_process_detector_includes_command_args_on_opt_in
#[test]
fn test_process_detector_includes_command_args_on_opt_in() {
    let _env = Env::with(&[]);
    let argv = ["uvicorn", "main:app", "--host", "0.0.0.0", "--port", "8000"];
    let aggregated = process_resource(true, PYTHON3, &argv);
    assert_eq!(
        aggregated.get(PROCESS_COMMAND_LINE),
        Some(&s(&argv.join(" ")))
    );
    assert_eq!(
        aggregated.get(PROCESS_COMMAND_ARGS),
        Some(&Value::Array(argv.iter().map(|a| s(a)).collect()))
    );
}

// ported from ...::test_process_detector_uses_orig_argv_for_python_m
#[test]
fn test_process_detector_uses_orig_argv_for_python_m() {
    let _env = Env::with(&[]);
    let aggregated = process_resource(false, PYTHON3, &["/usr/bin/python", "-m", "myapp"]);
    assert_eq!(aggregated.get(PROCESS_COMMAND), Some(&s("/usr/bin/python")));
    assert!(aggregated.get(PROCESS_COMMAND_LINE).is_none());
    assert!(aggregated.get(PROCESS_COMMAND_ARGS).is_none());
}

// ported from ...::test_process_detector_uses_orig_argv_for_python_m_on_opt_in
#[test]
fn test_process_detector_uses_orig_argv_for_python_m_on_opt_in() {
    let _env = Env::with(&[]);
    let aggregated = process_resource(true, PYTHON3, &["/usr/bin/python", "-m", "myapp"]);
    assert_eq!(aggregated.get(PROCESS_COMMAND), Some(&s("/usr/bin/python")));
    assert_eq!(
        aggregated.get(PROCESS_COMMAND_LINE),
        Some(&s("/usr/bin/python -m myapp"))
    );
    assert_eq!(
        aggregated.get(PROCESS_COMMAND_ARGS),
        Some(&Value::Array(vec![
            s("/usr/bin/python"),
            s("-m"),
            s("myapp")
        ]))
    );
}

// ported from ...::test_resource_detector_entry_points_default
#[test]
fn test_resource_detector_entry_points_default() {
    let _env = Env::with(&[]).executable(PYTHON3);
    let resource = Resource::create(Vec::new(), None);
    assert_eq!(resource.get("telemetry.sdk.language"), Some(&s("python")));
    assert_eq!(
        resource.get("telemetry.sdk.name"),
        Some(&s("opentelemetry"))
    );
    assert_eq!(
        resource.get("service.name"),
        Some(&s("unknown_service:python3"))
    );
    assert_eq!(resource.schema_url(), "");

    let resource = Resource::create(vec![("a".into(), s("b")), ("c".into(), s("d"))], None);
    assert_eq!(resource.get("telemetry.sdk.language"), Some(&s("python")));
    assert_eq!(
        resource.get("telemetry.sdk.name"),
        Some(&s("opentelemetry"))
    );
    assert_eq!(
        resource.get("service.name"),
        Some(&s("unknown_service:python3"))
    );
    assert_eq!(resource.get("a"), Some(&s("b")));
    assert_eq!(resource.get("c"), Some(&s("d")));
    assert_eq!(resource.schema_url(), "");
}

// ported from ...::test_resource_detector_entry_points_non_default (Python entry points of
// third-party packages do not exist here: an unknown name is logged and skipped, the defaults stay)
#[test]
fn test_resource_detector_entry_points_non_default() {
    let _env = Env::with(&[(OTEL_EXPERIMENTAL_RESOURCE_DETECTORS, "mock")]).executable(PYTHON3);
    let (resource, logs) = crate::diag::capture(|| Resource::create(Vec::new(), None));
    assert_eq!(resource.get("telemetry.sdk.language"), Some(&s("python")));
    assert_eq!(
        resource.get("telemetry.sdk.name"),
        Some(&s("opentelemetry"))
    );
    assert_eq!(
        resource.get("service.name"),
        Some(&s("unknown_service:python3"))
    );
    assert_eq!(resource.schema_url(), "");
    assert!(logs.iter().any(|r| r.level == Level::Error
        && r.message == "Failed to load resource detector 'mock', skipping"));
}

// ported from ...::test_resource_detector_entry_points_empty
#[test]
fn test_resource_detector_entry_points_empty() {
    let _env = Env::with(&[(OTEL_EXPERIMENTAL_RESOURCE_DETECTORS, "")]);
    let resource = Resource::create(Vec::new(), None);
    assert_eq!(resource.get("telemetry.sdk.language"), Some(&s("python")));
}

// ported from ...::test_resource_detector_entry_points_os
#[test]
fn test_resource_detector_entry_points_os() {
    let _env = Env::with(&[(OTEL_EXPERIMENTAL_RESOURCE_DETECTORS, "os")]);
    let resource = Resource::create(Vec::new(), None);
    assert!(resource.get(OS_TYPE).is_some());
    #[cfg(unix)]
    assert!(resource.get(OS_VERSION).is_some());
}

// ported from ...::test_resource_detector_entry_points_all
#[test]
fn test_resource_detector_entry_points_all() {
    let _env = Env::with(&[(OTEL_EXPERIMENTAL_RESOURCE_DETECTORS, "*")]);
    let resource = Resource::create(Vec::new(), None);
    assert!(
        resource.get(TELEMETRY_SDK_NAME).is_some(),
        "'otel' resource detector not enabled"
    );
    assert!(
        resource.get(OS_TYPE).is_some(),
        "'os' resource detector not enabled"
    );
    assert!(
        resource.get(HOST_ARCH).is_some(),
        "'host' resource detector not enabled"
    );
    assert!(
        resource.get(PROCESS_RUNTIME_NAME).is_some(),
        "'process' resource detector not enabled"
    );
    // `*` expands to the registered detectors other than `otel` and the default `service_instance`,
    // sorted, between `service_instance` and `otel`
    assert_eq!(
        names(&build_resource_detectors()),
        [
            "ServiceInstanceIdResourceDetector",
            "HostResourceDetector",
            "OsResourceDetector",
            "ProcessResourceDetector",
            "OtelResourceDetector"
        ]
    );
}

// ported from ...::test_resource_detector_entry_points_otel
#[test]
fn test_resource_detector_entry_points_otel() {
    // OTELResourceDetector-generated attributes are always being added
    {
        let _env =
            Env::with(&[(OTEL_RESOURCE_ATTRIBUTES, "a=b,c=d")]).executable("/usr/bin/python4");
        let resource = Resource::create(Vec::new(), None);
        assert_eq!(resource.get("telemetry.sdk.language"), Some(&s("python")));
        assert_eq!(
            resource.get("telemetry.sdk.name"),
            Some(&s("opentelemetry"))
        );
        assert_eq!(
            resource.get("service.name"),
            Some(&s("unknown_service:python4"))
        );
        assert_eq!(resource.get("a"), Some(&s("b")));
        assert_eq!(resource.get("c"), Some(&s("d")));
        assert_eq!(resource.schema_url(), "");
    }
    {
        let _env = Env::with(&[
            (OTEL_RESOURCE_ATTRIBUTES, "a=b,c=d"),
            (OTEL_EXPERIMENTAL_RESOURCE_DETECTORS, "process"),
        ])
        .executable("/usr/bin/python4");
        let resource = Resource::create(Vec::new(), None);
        assert_eq!(resource.get("telemetry.sdk.language"), Some(&s("python")));
        assert_eq!(
            resource.get("telemetry.sdk.name"),
            Some(&s("opentelemetry"))
        );
        assert_eq!(
            resource.get("service.name"),
            Some(&s("unknown_service:python4"))
        );
        assert_eq!(resource.get("a"), Some(&s("b")));
        assert_eq!(resource.get("c"), Some(&s("d")));
        for key in [
            PROCESS_RUNTIME_NAME,
            PROCESS_RUNTIME_DESCRIPTION,
            PROCESS_RUNTIME_VERSION,
        ] {
            assert!(resource.get(key).is_some(), "{key}");
        }
        assert_eq!(resource.schema_url(), "");
    }
}

// ported from ...::test_resource_detector_ordering_last_wins: the last detector of
// OTEL_EXPERIMENTAL_RESOURCE_DETECTORS wins on a conflict (`os` then `host` both set
// nothing in common here, so the ordering is checked on the detector list and on `otel`)
#[test]
fn test_resource_detector_ordering_last_wins() {
    let _env = Env::with(&[(OTEL_EXPERIMENTAL_RESOURCE_DETECTORS, "host,os")]);
    assert_eq!(
        names(&build_resource_detectors()),
        [
            "ServiceInstanceIdResourceDetector",
            "HostResourceDetector",
            "OsResourceDetector",
            "OtelResourceDetector"
        ]
    );
    drop(_env);
    let detectors = [
        Canned::ok(res(&[("conflict_key", s("from_a"))])),
        Canned::ok(res(&[("conflict_key", s("from_b"))])),
    ];
    let out =
        get_aggregated_resources(&detectors, Some(Resource::empty()), DETECTOR_TIMEOUT).unwrap();
    assert_eq!(out.get("conflict_key"), Some(&s("from_b")));
}

// ported from ...::test_otel_detector_appended_last: 'otel' is appended last, so its
// attributes win over earlier detectors (here: the process detector's `process.pid`)
#[test]
fn test_otel_detector_appended_last() {
    let _env = Env::with(&[
        (OTEL_EXPERIMENTAL_RESOURCE_DETECTORS, "process"),
        (OTEL_RESOURCE_ATTRIBUTES, "process.pid=otel_value"),
    ]);
    let resource = Resource::create(Vec::new(), None);
    assert_eq!(resource.get(PROCESS_PID), Some(&s("otel_value")));
    // an explicit position of `otel` is respected: later detectors win
}

// ported from ...::test_os_detector_linux (`platform.system/release` patched: the pure part)
#[test]
fn test_os_detector_linux() {
    let resource = Resource::new(
        os_attributes("Linux", "666.5.0-35-generic", "#35 SMP"),
        None,
    );
    assert_eq!(resource.get(OS_TYPE), Some(&s("linux")));
    assert_eq!(resource.get(OS_VERSION), Some(&s("666.5.0-35-generic")));
}

// ported from ...::test_os_detector_windows
#[test]
fn test_os_detector_windows() {
    let resource = Resource::new(os_attributes("Windows", "2022Server", "10.0.666"), None);
    assert_eq!(resource.get(OS_TYPE), Some(&s("windows")));
    assert_eq!(resource.get(OS_VERSION), Some(&s("10.0.666")));
}

// ported from ...::test_os_detector_solaris
#[test]
fn test_os_detector_solaris() {
    let resource = Resource::new(os_attributes("SunOS", "5.11", "666.4.0.15.0"), None);
    assert_eq!(resource.get(OS_TYPE), Some(&s("solaris")));
    assert_eq!(resource.get(OS_VERSION), Some(&s("666.4.0.15.0")));
}

#[cfg(target_os = "linux")]
#[test]
fn os_detector_reads_proc_on_linux() {
    let r = OsResourceDetector.detect().unwrap();
    assert_eq!(r.get(OS_TYPE), Some(&s("linux")));
    let release = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap();
    assert_eq!(r.get(OS_VERSION), Some(&s(release.trim_end())));
}

// ported from tests/resources/test_resources.py::TestHostResourceDetector::test_host_resource_detector
// (`socket.gethostname` / `platform.machine` patched: the pure part, then the real detector)
#[test]
fn test_host_resource_detector() {
    let resource = Resource::new(host_attributes("foo", "AMD64"), None);
    assert_eq!(resource.get(HOST_NAME), Some(&s("foo")));
    assert_eq!(resource.get(HOST_ARCH), Some(&s("AMD64")));
    let real = HostResourceDetector::default().detect().unwrap();
    assert!(matches!(real.get(HOST_NAME), Some(Value::String(n)) if !n.is_empty()));
    assert!(matches!(real.get(HOST_ARCH), Some(Value::String(a)) if !a.is_empty()));
}

// `uname` is how the detectors learn the system, release and node name where there is no /proc
// (macOS); on Linux it must agree with the /proc values the Linux detectors read.
#[cfg(target_os = "linux")]
#[test]
fn test_uname_agrees_with_proc() {
    if !std::path::Path::new("/usr/bin/uname").exists() {
        return;
    }
    let proc_value = |path: &str| std::fs::read_to_string(path).unwrap().trim_end().to_owned();
    assert_eq!(uname("-s").unwrap(), "Linux");
    assert_eq!(
        uname("-r").unwrap(),
        proc_value("/proc/sys/kernel/osrelease")
    );
    assert_eq!(uname("-v").unwrap(), proc_value("/proc/sys/kernel/version"));
    assert_eq!(
        uname("-n").unwrap(),
        proc_value("/proc/sys/kernel/hostname")
    );
    assert!(uname("--no-such-flag").is_none());
}

// stock on macOS: `platform.system().lower()` is `darwin`, `os.version` is `platform.release()`
// (`uname -r`), `host.name` is `socket.gethostname()`, `host.arch` is `platform.machine()`
// (`arm64` on Apple silicon).
#[cfg(target_os = "macos")]
#[test]
fn test_os_and_host_detectors_on_macos() {
    let os = OsResourceDetector.detect().unwrap();
    assert_eq!(os.get(OS_TYPE), Some(&s("darwin")));
    assert_eq!(os.get(OS_VERSION), Some(&s(&uname("-r").unwrap())));
    let host = HostResourceDetector::default().detect().unwrap();
    assert_eq!(host.get(HOST_NAME), Some(&s(&uname("-n").unwrap())));
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x86_64"
    };
    assert_eq!(host.get(HOST_ARCH), Some(&s(arch)));
}

// ported from ...::test_resource_detector_entry_points_host (`_get_host_id` patched: the
// detector runs on a `FakeHost`, then the real one)
#[test]
fn test_resource_detector_entry_points_host() {
    let _env = Env::with(&[(OTEL_EXPERIMENTAL_RESOURCE_DETECTORS, "host")]);
    let resource = Resource::create(Vec::new(), None);
    assert!(resource.get(HOST_NAME).is_some());
    assert!(resource.get(HOST_ARCH).is_some());
    let patched = HostResourceDetector::default()
        .detect_on(&FakeHost::linux("host-id"))
        .unwrap();
    assert_eq!(patched.get(HOST_ID), Some(&s("host-id")));
}

// ported from ...::test_resource_detector_entry_points_tolerate_missing_detector
#[test]
fn test_resource_detector_entry_points_tolerate_missing_detector() {
    let _env = Env::with(&[(OTEL_EXPERIMENTAL_RESOURCE_DETECTORS, "doesnotexist,host")]);
    let resource = Resource::create(Vec::new(), None);
    assert_eq!(resource.get("telemetry.sdk.language"), Some(&s("python")));
    assert!(resource.get(HOST_NAME).is_some());
}

fn set_instance_cache(value: Option<(&str, u32)>) {
    *SERVICE_INSTANCE_ID_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = value.map(|(id, pid)| (id.to_owned(), pid));
}
fn detect_id() -> String {
    match ServiceInstanceIdResourceDetector
        .detect()
        .unwrap()
        .get(SERVICE_INSTANCE_ID)
    {
        Some(Value::String(id)) => id.clone(),
        other => panic!("{other:?}"),
    }
}

// ported from tests/resources/test_resources.py::TestServiceInstanceIdResourceDetector::test_is_process_dependent
#[test]
fn test_is_process_dependent() {
    assert!(ServiceInstanceIdResourceDetector.is_process_dependent());
}

// ported from ...::test_detect_value_is_valid_uuid4
#[test]
fn test_detect_value_is_valid_uuid4() {
    let _env = Env::with(&[]);
    set_instance_cache(None);
    assert_eq!(uuid_version(&detect_id()), Some(4));
    let id = detect_id();
    assert!(
        matches!(id.as_bytes()[19], b'8' | b'9' | b'a' | b'b'),
        "RFC 4122 variant: {id}"
    );
}

// ported from ...::test_detect_stable_within_instance
#[test]
fn test_detect_stable_within_instance() {
    let _env = Env::with(&[]);
    set_instance_cache(None);
    assert_eq!(detect_id(), detect_id());
}

// ported from ...::test_detect_shared_across_instances
#[test]
fn test_detect_shared_across_instances() {
    let _env = Env::with(&[]);
    set_instance_cache(None);
    let id1 = detect_id();
    let id2 = detect_id();
    assert_eq!(id1, id2);
}

// ported from ...::test_detect_pid_change_generates_new_id
#[test]
fn test_detect_pid_change_generates_new_id() {
    let _env = Env::with(&[]);
    set_instance_cache(Some(("old-id", std::process::id().wrapping_sub(1))));
    let new_id = detect_id();
    assert_ne!(new_id, "old-id");
    assert_eq!(
        SERVICE_INSTANCE_ID_CACHE
            .lock()
            .unwrap()
            .as_ref()
            .map(|c| c.1),
        Some(std::process::id())
    );
    assert!(uuid_version(&new_id).is_some());
}

// ported from ...::test_detect_pid_unchanged_returns_same_id
#[test]
fn test_detect_pid_unchanged_returns_same_id() {
    let _env = Env::with(&[]);
    set_instance_cache(Some(("known-stable-id", std::process::id())));
    assert_eq!(detect_id(), "known-stable-id");
}

// ported from ...::test_resource_attributes_override_service_instance_id
#[test]
fn test_resource_attributes_override_service_instance_id() {
    let _env = Env::with(&[]);
    let resource = Resource::create(
        vec![(SERVICE_INSTANCE_ID.into(), s("resource-instance-id"))],
        None,
    );
    assert_eq!(
        resource.get(SERVICE_INSTANCE_ID),
        Some(&s("resource-instance-id"))
    );
}

// ported from ...::test_environment_resource_attributes_override_service_instance_id
#[test]
fn test_environment_resource_attributes_override_service_instance_id() {
    let _env = Env::with(&[(
        OTEL_RESOURCE_ATTRIBUTES,
        "service.instance.id=environment-instance-id",
    )]);
    let resource = Resource::create(Vec::new(), None);
    assert_eq!(
        resource.get(SERVICE_INSTANCE_ID),
        Some(&s("environment-instance-id"))
    );
}

// ported from ...::test_service_instance_detector_ordering (entry points of third-party packages
// do not exist: the detector named `mock` is a canned detector spliced into the list that
// `detector_names` yields, the aggregation is the real one)
#[test]
fn test_service_instance_detector_ordering() {
    let cases = [
        ("", false, true),
        ("mock", true, false),
        ("mock,service_instance", true, true),
    ];
    for (detector_names_env, includes_custom_detector, expects_generated_id) in cases {
        let _env = Env::with(&[(OTEL_EXPERIMENTAL_RESOURCE_DETECTORS, detector_names_env)]);
        let custom = res(&[
            (SERVICE_INSTANCE_ID, s("configured-instance-id")),
            ("custom.detector", s("value")),
        ]);
        let detectors: Vec<Arc<dyn ResourceDetector>> = detector_names(detector_names_env)
            .iter()
            .map(|name| match name.as_str() {
                "mock" => Canned::ok(custom.clone()),
                name => detector_by_name(name).unwrap(),
            })
            .collect();
        let resource =
            get_aggregated_resources(&detectors, Some(Resource::empty()), DETECTOR_TIMEOUT)
                .unwrap();
        assert_eq!(
            resource.get("custom.detector").is_some(),
            includes_custom_detector,
            "{detector_names_env}"
        );
        let Some(Value::String(id)) = resource.get(SERVICE_INSTANCE_ID) else {
            panic!("no instance id")
        };
        if expects_generated_id {
            assert_eq!(uuid_version(id), Some(4), "{detector_names_env}");
        } else {
            assert_eq!(id, "configured-instance-id", "{detector_names_env}");
        }
    }
}

// ported from ...::test_detect_fork_generates_new_id: a real fork needs `unsafe`; the pid check
// it relies on is `test_detect_pid_change_generates_new_id`; the fork itself is exercised by the
// pytest conformance suite

// ported from ...::test_resource_detector_entry_points_service_instance
#[test]
fn test_resource_detector_entry_points_service_instance() {
    let _env = Env::with(&[(OTEL_EXPERIMENTAL_RESOURCE_DETECTORS, "service_instance")]);
    let resource = Resource::create(Vec::new(), None);
    let Some(Value::String(id)) = resource.get(SERVICE_INSTANCE_ID) else {
        panic!("no instance id")
    };
    assert!(uuid_version(id).is_some());
}

// urllib.parse.unquote parity (expected strings produced by CPython 3.13)
#[test]
fn unquote_matches_python() {
    assert_eq!(unquote("value%20test%0A"), "value test\n");
    assert_eq!(unquote("a+b"), "a+b");
    assert_eq!(unquote("100%"), "100%");
    assert_eq!(unquote("%zz%4"), "%zz%4");
    assert_eq!(unquote("%C3%A9"), "é");
    assert_eq!(unquote("%c3%a9x"), "éx");
    assert_eq!(unquote("é%41"), "éA");
    assert_eq!(unquote("%ff"), "\u{fffd}");
    assert_eq!(unquote("%E2%82"), "\u{fffd}");
    assert_eq!(unquote("%25"), "%");
    assert_eq!(unquote("%2525"), "%25");
}

#[test]
fn detector_list_follows_build_resource_detectors() {
    {
        let _env = Env::with(&[]);
        assert_eq!(
            names(&build_resource_detectors()),
            ["ServiceInstanceIdResourceDetector", "OtelResourceDetector"]
        );
    }
    {
        let _env = Env::with(&[(OTEL_EXPERIMENTAL_RESOURCE_DETECTORS, " os , ,")]);
        assert_eq!(
            names(&build_resource_detectors()),
            [
                "ServiceInstanceIdResourceDetector",
                "OsResourceDetector",
                "OtelResourceDetector"
            ]
        );
    }
    {
        // an explicit position of `otel` / `service_instance` is respected
        let _env = Env::with(&[(OTEL_EXPERIMENTAL_RESOURCE_DETECTORS, "otel,os")]);
        assert_eq!(
            names(&build_resource_detectors()),
            [
                "ServiceInstanceIdResourceDetector",
                "OtelResourceDetector",
                "OsResourceDetector"
            ]
        );
    }
    {
        // an explicit position of `service_instance` replaces the default first position
        let _env = Env::with(&[(OTEL_EXPERIMENTAL_RESOURCE_DETECTORS, "os,service_instance")]);
        assert_eq!(
            names(&build_resource_detectors()),
            [
                "OsResourceDetector",
                "ServiceInstanceIdResourceDetector",
                "OtelResourceDetector"
            ]
        );
    }
    {
        let _env = Env::with(&[(OTEL_EXPERIMENTAL_RESOURCE_DETECTORS, "host,host,os")]);
        assert_eq!(
            build_resource_detectors().len(),
            4,
            "duplicates are collapsed"
        );
    }
}

#[test]
fn default_service_name_follows_the_executable() {
    let _env = Env::with(&[(OTEL_EXPERIMENTAL_RESOURCE_DETECTORS, "process")]);
    set_process_info(orig_argv(
        "/opt/app/bin/server",
        &["server", "--port", "80"],
    ));
    let created = Resource::create(Vec::new(), None);
    assert_eq!(
        created.get(SERVICE_NAME),
        Some(&s("unknown_service:server"))
    );
    assert_eq!(created.get(PROCESS_EXECUTABLE_NAME), Some(&s("server")));
    *PROCESS_INFO.write().unwrap() = None;
    let default = process_info();
    assert_eq!(default.runtime_name, "rust");
    assert!(!default.executable.is_empty());
    let exe = std::env::current_exe().unwrap();
    assert_eq!(
        basename(&default.executable),
        exe.file_name().unwrap().to_str().unwrap()
    );
}

#[test]
fn basename_is_os_path_basename() {
    assert_eq!(basename("/usr/bin/python3"), "python3");
    assert_eq!(basename("python3"), "python3");
    assert_eq!(basename("/usr/bin/"), "");
    assert_eq!(basename(""), "");
}

#[test]
fn telemetry_sdk_override() {
    let _env = Env::with(&[]);
    set_telemetry_sdk(TelemetrySdk {
        language: "python".into(),
        name: "opentelemetry".into(),
        version: "9.9.9".into(),
    });
    assert_eq!(
        Resource::create(Vec::new(), None).get(TELEMETRY_SDK_VERSION),
        Some(&s("9.9.9"))
    );
    *TELEMETRY_SDK.write().unwrap() = None;
    assert_eq!(
        Resource::create(Vec::new(), None).get(TELEMETRY_SDK_VERSION),
        Some(&s("1.45.3"))
    );
}

#[test]
fn merge_keeps_the_position_of_existing_keys() {
    let left = res(&[("a", s("1")), ("b", s("2"))]);
    let right = res(&[("c", s("3")), ("a", s("9"))]);
    let merged = left.merge(&right);
    assert_eq!(keys(&merged), ["a", "b", "c"]);
    assert_eq!(merged.get("a"), Some(&s("9")));
}

#[test]
fn service_name_default_replaces_empty_and_keeps_explicit() {
    let _env = Env::with(&[(OTEL_EXPERIMENTAL_RESOURCE_DETECTORS, "")]).executable(PYTHON3);
    let r = Resource::create(vec![(SERVICE_NAME.into(), s("svc"))], None);
    assert_eq!(r.get(SERVICE_NAME), Some(&s("svc")));
    let r = Resource::create(vec![(SERVICE_NAME.into(), s(""))], None);
    assert_eq!(r.get(SERVICE_NAME), Some(&s("unknown_service:python3")));
}

// ported from tests/resources/test_resources.py::TestResources::test_service_name_without_sys_executable
#[test]
fn test_service_name_without_sys_executable() {
    let _env = Env::with(&[]).executable("");
    let resource = Resource::create(Vec::new(), None);
    assert_eq!(resource.get(SERVICE_NAME), Some(&s("unknown_service")));
}

#[test]
fn panicking_detector_is_ignored_unless_raise_on_error() {
    struct Panics(bool);
    impl ResourceDetector for Panics {
        fn detect(&self) -> Result<Resource, DetectionError> {
            panic!("detector panicked")
        }
        fn raise_on_error(&self) -> bool {
            self.0
        }
    }
    let initial = res(&[("a", s("b"))]);
    let (out, logs) = crate::diag::capture(|| {
        get_aggregated_resources(
            &[Arc::new(Panics(false))],
            Some(initial.clone()),
            DETECTOR_TIMEOUT,
        )
        .unwrap()
    });
    assert_eq!(out, initial);
    assert!(logs
        .iter()
        .any(|r| r.level == Level::Warning && r.message.contains("detector panicked")));
    assert_eq!(
        get_aggregated_resources(&[Arc::new(Panics(true))], Some(initial), DETECTOR_TIMEOUT),
        Err(DetectionError::new("detector panicked"))
    );
}

const IOREG_OUTPUT: &str = "+-o IOPlatformExpertDevice  <class IOPlatformExpertDevice>\n    {\n      \"IOPlatformUUID\" = \"AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE\"\n      \"IOPlatformSerialNumber\" = \"C02XXXXXXXXX\"\n    }\n";

/// What reading a file or running a command does on a `FakeHost`.
#[derive(Clone)]
enum Outcome {
    Ok(&'static str),
    Os(io::ErrorKind),
    Undecodable,
    CalledProcessError,
    NotFound,
    TimedOut,
}

/// `platform.system` / `open` / `subprocess.run` / `winreg` patched.
struct FakeHost {
    system: &'static str,
    files: Vec<(&'static str, Outcome)>,
    command: Outcome,
    machine_guid: Result<Option<&'static str>, &'static str>,
    reads: RefCell<Vec<String>>,
    runs: RefCell<Vec<Vec<String>>>,
}

impl FakeHost {
    fn on(system: &'static str) -> FakeHost {
        FakeHost {
            system,
            files: Vec::new(),
            command: Outcome::NotFound,
            machine_guid: Ok(None),
            reads: RefCell::default(),
            runs: RefCell::default(),
        }
    }
    fn linux(machine_id: &'static str) -> FakeHost {
        FakeHost::on("Linux").file("/etc/machine-id", Outcome::Ok(machine_id))
    }
    fn file(mut self, path: &'static str, outcome: Outcome) -> FakeHost {
        self.files.push((path, outcome));
        self
    }
    fn command(mut self, outcome: Outcome) -> FakeHost {
        self.command = outcome;
        self
    }
    fn reads(&self) -> Vec<String> {
        self.reads.borrow().clone()
    }
    fn runs(&self) -> Vec<Vec<String>> {
        self.runs.borrow().clone()
    }
}

impl Host for FakeHost {
    fn system(&self) -> &str {
        self.system
    }
    fn read_file(&self, path: &str) -> io::Result<String> {
        self.reads.borrow_mut().push(path.to_owned());
        match self.files.iter().find(|(p, _)| *p == path).map(|(_, o)| o) {
            Some(Outcome::Ok(text)) => Ok((*text).to_owned()),
            Some(Outcome::Os(kind)) => Err(io::Error::from(*kind)),
            Some(Outcome::Undecodable) => Err(io::Error::from(io::ErrorKind::InvalidData)),
            _ => Err(io::Error::from(io::ErrorKind::NotFound)),
        }
    }
    fn run(&self, command: &[&str]) -> Result<String, CommandFailure> {
        self.runs
            .borrow_mut()
            .push(command.iter().map(|c| (*c).to_owned()).collect());
        match &self.command {
            Outcome::Ok(text) => Ok((*text).to_owned()),
            Outcome::CalledProcessError => Err(CommandFailure::Unavailable("exit status 1".into())),
            Outcome::TimedOut => Err(CommandFailure::Failed(DetectionError::new(
                "Command timed out after 2 seconds",
            ))),
            _ => Err(CommandFailure::Unavailable("No such file".into())),
        }
    }
    fn windows_machine_guid(&self) -> Result<Option<String>, DetectionError> {
        self.machine_guid
            .map(|guid| guid.map(str::to_owned))
            .map_err(DetectionError::new)
    }
}

/// `_detect()`: the host detector on `host`, with the warnings it logged.
fn detect_host(host: &FakeHost) -> (Resource, Vec<crate::diag::Record>) {
    crate::diag::capture(|| HostResourceDetector::default().detect_on(host).unwrap())
}

/// A failed host.id lookup must not cost the other two attributes.
fn assert_host_name_and_arch_survive(resource: &Resource) {
    assert!(resource.get(HOST_ID).is_none());
    assert!(resource.get(HOST_NAME).is_some());
    assert!(resource.get(HOST_ARCH).is_some());
}

fn warnings(logs: &[crate::diag::Record]) -> Vec<&crate::diag::Record> {
    logs.iter()
        .filter(|r| matches!(r.level, Level::Warning | Level::Error))
        .collect()
}

// ported from tests/resources/test_resources.py::TestHostResourceDetector::test_host_id_linux_prefers_primary_machine_id
#[test]
fn test_host_id_linux_prefers_primary_machine_id() {
    let host = FakeHost::linux("  primary-machine-id\n")
        .file("/var/lib/dbus/machine-id", Outcome::Ok("other"));
    assert_eq!(
        detect_host(&host).0.get(HOST_ID),
        Some(&s("primary-machine-id"))
    );
    assert_eq!(host.reads(), ["/etc/machine-id"]);
}

// ported from ...::test_host_id_linux_falls_back_to_dbus_machine_id
#[test]
fn test_host_id_linux_falls_back_to_dbus_machine_id() {
    let host =
        FakeHost::linux(" \n").file("/var/lib/dbus/machine-id", Outcome::Ok("dbus-machine-id\n"));
    assert_eq!(
        detect_host(&host).0.get(HOST_ID),
        Some(&s("dbus-machine-id"))
    );
    assert_eq!(
        host.reads(),
        ["/etc/machine-id", "/var/lib/dbus/machine-id"]
    );
}

// ported from ...::test_host_id_linux_no_machine_id
#[test]
fn test_host_id_linux_no_machine_id() {
    let host = FakeHost::on("Linux")
        .file(
            "/etc/machine-id",
            Outcome::Os(io::ErrorKind::PermissionDenied),
        )
        .file("/var/lib/dbus/machine-id", Outcome::Ok(""));
    let (resource, logs) = detect_host(&host);
    assert!(warnings(&logs).is_empty());
    assert_host_name_and_arch_survive(&resource);
}

// a file that is not UTF-8 is a `UnicodeDecodeError` in Python, not an `OSError`: it is not
// swallowed by `_read_machine_id_file`, so the detector warns
#[test]
fn host_id_undecodable_machine_id_warns() {
    let host = FakeHost::on("Linux").file("/etc/machine-id", Outcome::Undecodable);
    let (resource, logs) = detect_host(&host);
    assert_eq!(warnings(&logs).len(), 1);
    assert_host_name_and_arch_survive(&resource);
}

// ported from ...::test_host_id_macos_parses_ioreg_platform_uuid
#[test]
fn test_host_id_macos_parses_ioreg_platform_uuid() {
    let host = FakeHost::on("Darwin").command(Outcome::Ok(IOREG_OUTPUT));
    assert_eq!(
        detect_host(&host).0.get(HOST_ID),
        Some(&s("AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE"))
    );
    assert_eq!(
        host.runs(),
        [["/usr/sbin/ioreg", "-rd1", "-c", "IOPlatformExpertDevice"]]
    );
}

// ported from ...::test_host_id_macos_no_platform_uuid
#[test]
fn test_host_id_macos_no_platform_uuid() {
    let host = FakeHost::on("Darwin").command(Outcome::Ok("no uuid here"));
    assert_host_name_and_arch_survive(&detect_host(&host).0);
}

// ported from ...::test_host_id_windows_reads_machine_guid_from_registry (the registry is the
// `windows_machine_guid` of the fake host: `System` cannot read it)
#[test]
fn test_host_id_windows_reads_machine_guid_from_registry() {
    let mut host = FakeHost::on("Windows");
    host.machine_guid = Ok(Some("registry-machine-guid"));
    assert_eq!(
        detect_host(&host).0.get(HOST_ID),
        Some(&s("registry-machine-guid"))
    );
}

// ported from ...::test_host_id_windows_registry_read_fails
#[test]
fn test_host_id_windows_registry_read_fails() {
    let mut host = FakeHost::on("Windows");
    host.machine_guid = Err("no such key");
    let (resource, logs) = detect_host(&host);
    assert_eq!(warnings(&logs).len(), 1);
    assert_host_name_and_arch_survive(&resource);
}

// ported from ...::test_host_id_windows_without_winreg: what `System` does on Windows
#[test]
fn test_host_id_windows_without_winreg() {
    let (id, logs) = crate::diag::capture(|| System.windows_machine_guid().unwrap());
    assert_eq!(id, None);
    assert!(warnings(&logs).is_empty());
    assert_host_name_and_arch_survive(&detect_host(&FakeHost::on("Windows")).0);
}

// ported from ...::test_host_id_bsd_reads_etc_hostid
#[test]
fn test_host_id_bsd_reads_etc_hostid() {
    let host = FakeHost::on("FreeBSD").file("/etc/hostid", Outcome::Ok("bsd-host-id\n"));
    assert_eq!(detect_host(&host).0.get(HOST_ID), Some(&s("bsd-host-id")));
    assert_eq!(host.reads(), ["/etc/hostid"]);
    assert!(host.runs().is_empty());
}

// ported from ...::test_host_id_bsd_falls_back_to_kenv
#[test]
fn test_host_id_bsd_falls_back_to_kenv() {
    let host = FakeHost::on("NetBSD").command(Outcome::Ok("bsd-kenv-uuid\n"));
    assert_eq!(detect_host(&host).0.get(HOST_ID), Some(&s("bsd-kenv-uuid")));
    assert_eq!(host.runs(), [["/bin/kenv", "-q", "smbios.system.uuid"]]);
}

// ported from ...::test_host_id_bsd_no_host_id
#[test]
fn test_host_id_bsd_no_host_id() {
    let host = FakeHost::on("FreeBSD").command(Outcome::CalledProcessError);
    let (resource, logs) = detect_host(&host);
    assert!(warnings(&logs).is_empty());
    assert_host_name_and_arch_survive(&resource);
}

// ported from ...::test_host_id_bsd_without_kenv
#[test]
fn test_host_id_bsd_without_kenv() {
    let host = FakeHost::on("FreeBSD").command(Outcome::NotFound);
    let (resource, logs) = detect_host(&host);
    assert!(warnings(&logs).is_empty());
    assert_host_name_and_arch_survive(&resource);
}

#[test]
fn host_id_dragonfly_and_openbsd_use_the_bsd_lookup() {
    for system in ["DragonFly", "OpenBSD"] {
        let host = FakeHost::on(system).file("/etc/hostid", Outcome::Ok("id"));
        assert_eq!(
            detect_host(&host).0.get(HOST_ID),
            Some(&s("id")),
            "{system}"
        );
    }
}

// ported from ...::test_host_id_unsupported_os
#[test]
fn test_host_id_unsupported_os() {
    let (resource, logs) = detect_host(&FakeHost::on("Java"));
    assert!(warnings(&logs).is_empty());
    assert_host_name_and_arch_survive(&resource);
}

// ported from ...::test_host_id_command_timeout
#[test]
fn test_host_id_command_timeout() {
    let host = FakeHost::on("Darwin").command(Outcome::TimedOut);
    let (resource, logs) = detect_host(&host);
    assert_eq!(warnings(&logs).len(), 1);
    assert_host_name_and_arch_survive(&resource);
}

// ported from ...::test_host_id_error_swallowed_by_default (`_get_host_id` raising `ValueError`)
#[test]
fn test_host_id_error_swallowed_by_default() {
    let host = FakeHost::on("Darwin").command(Outcome::TimedOut);
    let (resource, logs) = detect_host(&host);
    assert_eq!(
        warnings(&logs)[0].message,
        "Failed to detect host.id: Command timed out after 2 seconds"
    );
    assert_host_name_and_arch_survive(&resource);
}

// ported from ...::test_host_id_raise_on_error
#[test]
fn test_host_id_raise_on_error() {
    let host = FakeHost::on("Darwin").command(Outcome::TimedOut);
    let detector = HostResourceDetector {
        raise_on_error: true,
    };
    let (outcome, logs) = crate::diag::capture(|| detector.detect_on(&host));
    assert_eq!(
        outcome.err(),
        Some(DetectionError::new("Command timed out after 2 seconds"))
    );
    assert_eq!(warnings(&logs).len(), 1);
    assert!(detector.raise_on_error());
}

// ported from tests/resources/test_resources.py::TestHostResourceDetectorIntegration::test_host_id_matches_machine_id_file
// (the Windows registry twin, `test_host_id_matches_windows_machine_guid`, is not ported: see
// `host_id`)
#[cfg(target_os = "linux")]
#[test]
fn test_host_id_matches_machine_id_file() {
    for path in ["/etc/machine-id", "/var/lib/dbus/machine-id"] {
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        let expected = text.trim();
        if !expected.is_empty() {
            let resource = HostResourceDetector::default().detect().unwrap();
            assert_eq!(resource.get(HOST_ID), Some(&s(expected)));
            return;
        }
    }
    eprintln!("no readable, nonempty machine-id file on this host");
}

#[cfg(unix)]
#[test]
fn run_command_captures_stdout_and_classifies_failures() {
    let run = |command: &[&str], timeout| run_command(command, timeout);
    let second = Duration::from_secs(2);
    assert!(matches!(run(&["/bin/sh", "-c", "echo out"], second), Ok(out) if out == "out\n"));
    assert!(matches!(
        run(&["/bin/sh", "-c", "exit 3"], second),
        Err(CommandFailure::Unavailable(_))
    ));
    assert!(matches!(
        run(&["/nonexistent/rustotel-command"], second),
        Err(CommandFailure::Unavailable(_))
    ));
    let started = std::time::Instant::now();
    assert!(matches!(
        run(&["/bin/sh", "-c", "sleep 5"], Duration::from_millis(100)),
        Err(CommandFailure::Failed(_))
    ));
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(matches!(
        run(&["/bin/sh", "-c", "printf '\\377'"], second),
        Err(CommandFailure::Failed(_))
    ));
}
