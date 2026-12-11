// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Ports of the configuration tests of `test_otlp_exporter_mixin.py` and
//! `test_otlp_trace_exporter.py` (opentelemetry-python 1.45.3).

use super::*;
use std::collections::HashMap;

fn env(vars: &[(&str, &str)]) -> Result<GrpcConfig, ConfigError> {
    let map: HashMap<String, String> = vars
        .iter()
        .map(|&(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    GrpcConfig::from_lookup(|name| Ok(map.get(name).cloned()))
}

fn tls(endpoint: &str) -> ConfigError {
    ConfigError::Unsupported {
        endpoint: endpoint.to_owned(),
        feature: UnsupportedFeature::Tls,
    }
}

#[test]
fn defaults_are_the_stock_ones() {
    let config = env(&[]).unwrap();
    assert_eq!(config.endpoint, "http://localhost:4317");
    assert_eq!(config.insecure, None);
    assert!(config.headers.is_empty());
    assert_eq!(config.timeout, Duration::from_secs(10));
    assert_eq!(config.compression, Compression::None);
    assert_eq!(config.retryable_codes, CodeSet::RETRYABLE);
    let target = config.validate().unwrap();
    assert_eq!(
        (target.host.as_str(), target.port, target.authority.as_str()),
        ("localhost", 4317, "localhost:4317")
    );
}

/// `test_otlp_exporter_endpoint`: which endpoint and `insecure` combinations open a plaintext
/// channel to `localhost:4317`, and which a TLS one.
#[test]
fn endpoint_and_insecure_decide_the_channel() {
    let cases = [
        ("http://localhost:4317", None, true),
        ("localhost:4317", None, false),
        ("http://localhost:4317", Some(true), true),
        ("localhost:4317", Some(true), true),
        ("http://localhost:4317", Some(false), false),
        ("localhost:4317", Some(false), false),
        ("https://localhost:4317", Some(false), false),
        ("https://localhost:4317", None, false),
        ("https://localhost:4317", Some(true), false),
    ];
    for (endpoint, insecure, plaintext) in cases {
        let config = GrpcConfig {
            endpoint: endpoint.to_owned(),
            insecure,
            ..GrpcConfig::default()
        };
        match config.validate() {
            Ok(target) => {
                assert!(plaintext, "{endpoint} {insecure:?}");
                assert_eq!(target.authority, "localhost:4317");
            }
            Err(error) => {
                assert!(!plaintext, "{endpoint} {insecure:?}");
                assert_eq!(error, tls(endpoint));
            }
        }
    }
}

#[test]
fn targets_are_resolved_like_the_stock_exporter_would_dial_them() {
    let ok = |endpoint: &str| {
        let t = GrpcConfig {
            endpoint: endpoint.to_owned(),
            ..GrpcConfig::default()
        }
        .validate()
        .unwrap();
        (t.host, t.port, t.authority)
    };
    let owned = |h: &str, p: u16, a: &str| (h.to_owned(), p, a.to_owned());
    assert_eq!(
        ok("http://agent:4317/ignored/path?q=1"),
        owned("agent", 4317, "agent:4317")
    );
    assert_eq!(ok("HTTP://[::1]:4317"), owned("::1", 4317, "[::1]:4317"));
    assert_eq!(ok("http://agent"), owned("agent", 443, "agent"));
    let insecure = |endpoint: &str| {
        GrpcConfig {
            endpoint: endpoint.to_owned(),
            insecure: Some(true),
            ..GrpcConfig::default()
        }
        .validate()
    };
    assert_eq!(
        insecure("10.0.0.1:4317").unwrap().authority,
        "10.0.0.1:4317"
    );
    assert_eq!(insecure("//agent:4317").unwrap().host, "agent");
    for target in [
        "unix:///tmp/agent.sock",
        "dns:///agent:4317",
        "ipv4:127.0.0.1:4317",
        "http://user:pw@agent:4317",
        "http://",
        "http://agent:port",
        "http://[::1",
    ] {
        assert_eq!(
            insecure(target).map(|_| ()),
            Err(ConfigError::Unsupported {
                endpoint: target.to_owned(),
                feature: UnsupportedFeature::TargetSyntax
            }),
            "{target}"
        );
    }
}

#[test]
fn environment_variables_with_traces_precedence() {
    let config = env(&[
        (
            "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
            "http://collector:4317",
        ),
        ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://general:4317"),
        (
            "OTEL_EXPORTER_OTLP_TRACES_HEADERS",
            " key1=value1,KEY2 = value=2",
        ),
        ("OTEL_EXPORTER_OTLP_HEADERS", "ignored=1"),
        ("OTEL_EXPORTER_OTLP_TRACES_TIMEOUT", "2.5"),
        ("OTEL_EXPORTER_OTLP_TIMEOUT", "30"),
        ("OTEL_EXPORTER_OTLP_TRACES_COMPRESSION", "gzip"),
        ("OTEL_EXPORTER_OTLP_COMPRESSION", "nonsense"),
    ])
    .unwrap();
    assert_eq!(config.endpoint, "http://collector:4317");
    assert_eq!(
        config.headers,
        [
            ("key1".to_owned(), "value1".to_owned()),
            ("key2".to_owned(), "value=2".to_owned())
        ]
    );
    assert_eq!(config.timeout, Duration::from_millis(2500));
    assert_eq!(config.compression, Compression::Gzip);
}

#[test]
fn the_general_variables_apply_without_the_traces_ones() {
    let config = env(&[
        ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://general:4317/"),
        ("OTEL_EXPORTER_OTLP_HEADERS", "a=b"),
        ("OTEL_EXPORTER_OTLP_TIMEOUT", "30"),
        ("OTEL_EXPORTER_OTLP_COMPRESSION", "gzip"),
        ("OTEL_EXPORTER_OTLP_INSECURE", "TRUE"),
    ])
    .unwrap();
    assert_eq!(config.endpoint, "http://general:4317/");
    assert_eq!(config.headers, [("a".to_owned(), "b".to_owned())]);
    assert_eq!(config.timeout, Duration::from_secs(30));
    assert_eq!(config.compression, Compression::Gzip);
    assert_eq!(config.insecure, Some(true));
}

/// Python's `value or fallback` skips an empty traces endpoint and headers, and a zero traces
/// timeout; a traces `INSECURE` beats the general one.
#[test]
fn empty_and_zero_traces_values_fall_through() {
    let config = env(&[
        ("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", ""),
        ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://general:4317"),
        ("OTEL_EXPORTER_OTLP_TRACES_HEADERS", ""),
        ("OTEL_EXPORTER_OTLP_HEADERS", "a=b"),
        ("OTEL_EXPORTER_OTLP_TRACES_TIMEOUT", "0"),
        ("OTEL_EXPORTER_OTLP_TIMEOUT", "7"),
        ("OTEL_EXPORTER_OTLP_TRACES_INSECURE", "false"),
        ("OTEL_EXPORTER_OTLP_INSECURE", "true"),
    ])
    .unwrap();
    assert_eq!(config.endpoint, "http://general:4317");
    assert_eq!(config.headers.len(), 1);
    assert_eq!(config.timeout, Duration::from_secs(7));
    assert_eq!(config.insecure, Some(false));
}

#[test]
fn only_gzip_is_a_compression_value() {
    for raw in ["gzip", " GzIp "] {
        assert_eq!(
            env(&[("OTEL_EXPORTER_OTLP_COMPRESSION", raw)])
                .unwrap()
                .compression,
            Compression::Gzip
        );
    }
    for raw in ["some invalid compression", "none", "deflate", ""] {
        assert!(
            matches!(
                env(&[("OTEL_EXPORTER_OTLP_COMPRESSION", raw)]),
                Err(ConfigError::InvalidCompression { .. })
            ),
            "{raw:?}"
        );
    }
    let deflate = GrpcConfig {
        compression: Compression::Deflate,
        ..GrpcConfig::default()
    };
    assert!(matches!(
        deflate.validate(),
        Err(ConfigError::InvalidCompression { .. })
    ));
}

#[test]
fn timeouts_must_be_numbers() {
    assert!(matches!(
        env(&[("OTEL_EXPORTER_OTLP_TIMEOUT", "soon")]),
        Err(ConfigError::InvalidTimeout {
            problem: crate::config::TimeoutProblem::NotANumber,
            ..
        })
    ));
    assert!(matches!(
        env(&[("OTEL_EXPORTER_OTLP_TIMEOUT", "-1")]),
        Err(ConfigError::InvalidTimeout { .. })
    ));
    let zero = GrpcConfig {
        timeout: Duration::ZERO,
        ..GrpcConfig::default()
    };
    assert!(matches!(
        zero.validate(),
        Err(ConfigError::InvalidTimeout { .. })
    ));
}

/// `test_retryable_error_codes_initialization_from_env`.
#[test]
fn retryable_codes_come_from_the_environment() {
    let config = env(&[(
        "OTEL_PYTHON_EXPORTER_OTLP_GRPC_RETRYABLE_ERROR_CODES",
        ",INTERNAL, unknown,,,dEAdline_Exceeded ",
    )])
    .unwrap();
    assert_eq!(
        config.retryable_codes,
        CodeSet::of(&[Code::Internal, Code::Unknown, Code::DeadlineExceeded])
    );
    let none = env(&[("OTEL_PYTHON_EXPORTER_OTLP_GRPC_RETRYABLE_ERROR_CODES", "")]).unwrap();
    assert_eq!(none.retryable_codes, CodeSet::of(&[]));
    assert_eq!(
        env(&[(
            "OTEL_PYTHON_EXPORTER_OTLP_GRPC_RETRYABLE_ERROR_CODES",
            "BOGUS"
        )])
        .unwrap_err(),
        ConfigError::InvalidStatusCode {
            name: "BOGUS".to_owned()
        }
    );
}

#[test]
fn metadata_must_be_valid_for_grpc() {
    let with = |name: &str, value: &str| {
        GrpcConfig {
            headers: vec![(name.to_owned(), value.to_owned())],
            ..GrpcConfig::default()
        }
        .validate()
        .map(|_| ())
    };
    assert_eq!(with("x-api-key", "abc 123"), Ok(()));
    assert_eq!(with("trace-bin", "\u{0}\u{1}\u{ff}"), Ok(()));
    for reserved in [
        "content-type",
        "te",
        "user-agent",
        "grpc-timeout",
        "grpc-encoding",
        "grpc-accept-encoding",
    ] {
        assert_eq!(with(reserved, "v"), Ok(()), "{reserved:?}");
    }
    for name in ["", "Upper", "has space", "a=b", ":path"] {
        assert_eq!(
            with(name, "v"),
            Err(ConfigError::InvalidHeaderName {
                name: name.to_owned()
            }),
            "{name:?}"
        );
    }
    for value in ["a\nb", "tab\t", "\u{7f}", "caf\u{e9}"] {
        assert_eq!(
            with("x-k", value),
            Err(ConfigError::InvalidHeaderValue {
                name: "x-k".to_owned()
            }),
            "{value:?}"
        );
    }
}
