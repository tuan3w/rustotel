// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! `rustotel-otlp`: hand-written OTLP/HTTP protobuf encoding of spans and an HTTP/1.1 exporter
//! on `std::net`, with no dependencies besides `rustotel-core`.
//!
//! * [`encode`]: `ExportTraceServiceRequest` bytes, byte-identical to the opentelemetry-python
//!   1.45.3 OTLP trace encoder serialised by the protobuf runtime.
//! * [`config`]: the `OTEL_EXPORTER_OTLP_*` environment rules of the Python HTTP exporter.
//! * [`gzip`]: a gzip/zlib writer for `OTEL_EXPORTER_OTLP_COMPRESSION=gzip|deflate`.
//! * [`exporter`]: the `SpanExporter` implementation: keep-alive connection, retry with
//!   backoff, deadline, headers, optional compression.
//!
//! What differs from the Python exporter, and why, is listed in `porting/otlp.md`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod config;
pub mod encode;
mod endpoint;
pub mod exporter;
pub mod grpc;
pub mod gzip;
mod net;

pub use config::{Compression, ConfigError, OtlpConfig, UnsupportedFeature};
pub use exporter::OtlpHttpExporter;
pub use grpc::{Code, CodeSet, GrpcConfig, OtlpGrpcExporter};
