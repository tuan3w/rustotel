//! OTLP/gRPC trace export on `std::net`, with no dependencies besides `rustotel-core`.
//!
//! A gRPC call is an HTTP/2 request, so this module contains the small part of HTTP/2 and
//! HPACK a plaintext (h2c, prior knowledge) unary client needs:
//!
//! * `conn`: the connection as a state machine without I/O: preface, SETTINGS, flow control,
//!   frames in and out. Everything the peer controls is bounded.
//! * `frame`, `hpack`, `huffman`: RFC 9113 frames, RFC 7541 header compression.
//! * `client`: the blocking driver on a `TcpStream`, the gRPC request and response rules
//!   (`PROTOCOL-HTTP2.md`).
//! * `status`: status codes, `RetryInfo`.
//! * `config`, `exporter`: the environment rules and the `SpanExporter` of the stock
//!   `opentelemetry-exporter-otlp-proto-grpc`.
//!
//! TLS is not supported: an endpoint that needs it is [`ConfigError::Unsupported`], so the
//! caller can fall back to the stock exporter. What differs from the stock exporter, and why,
//! is listed in `porting/otlp.md`.
//!
//! [`ConfigError::Unsupported`]: crate::ConfigError::Unsupported

mod client;
mod config;
mod conn;
mod exporter;
mod frame;
mod hpack;
mod huffman;
mod status;

pub use config::GrpcConfig;
pub use exporter::OtlpGrpcExporter;
pub use status::{Code, CodeSet};
