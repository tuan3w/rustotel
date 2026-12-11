# Security policy

## Supported versions

rustotel is alpha. Only the latest release receives security fixes.

| Version | Supported |
|---|---|
| latest 0.x release | yes |
| older | no |

## Reporting a vulnerability

Do not open a public issue for a security problem.

Use GitHub's private vulnerability reporting: on `github.com/tuan3w/rustotel` open **Security**, then **Report a vulnerability**. Include what you found, how to reproduce it (the exact command or a small program), the affected version and platform, and the impact you see.

You will get an acknowledgement within 7 days. A fix for a confirmed, reachable memory-safety or remote-code-execution problem is aimed at within 7 days, other confirmed problems within 30 days. Fixes are released as a new version with a GitHub Security Advisory; reporters are credited unless they prefer otherwise.

## Dependencies

rustotel requires `opentelemetry-api` and `opentelemetry-sdk` `>=1.45.2,<1.46`. Inbound trace context is parsed by the stock propagator of `opentelemetry-api`, which was quadratic on crafted `tracestate` (GHSA-xcq7-p3pf-p88h, fixed in 1.45.1) and `traceparent` (GHSA-mf5v-w3w3-f6cg, fixed in 1.45.2) headers; the lower bound excludes the affected releases. Apply security updates of the `opentelemetry-*` packages within that range; a fix that needs a newer series is released as a new rustotel version.

## What to expect from the code

rustotel runs inside your application process and exports spans to a collector or agent you configure.

- **Input from the collector.** The native OTLP/gRPC client speaks HTTP/2 and HPACK itself (no HTTP library), and the OTLP/HTTP client speaks HTTP/1.1. The design bounds everything the peer controls (frame sizes, header lists, dynamic table size, window updates, response bodies; `porting/otlp.md`). A malicious or broken collector that can crash the process, exhaust memory or hang the exporter thread beyond its timeouts is a vulnerability: report it.
- **No TLS.** There is no TLS client: spans travel in clear text to `http://` endpoints (gRPC: plaintext HTTP/2). Intended for a collector on localhost or a sidecar. Configurations that need TLS fall back to the stock exporter (gRPC) or are rejected (HTTP); see `CONTRACT.md`. Not a vulnerability, but do not send spans over an untrusted network with this exporter.
- **Memory safety.** `rustotel-core`, `rustotel-otlp`, `rustotel-http` and `rustotel-py` forbid `unsafe` in their own source (`#![forbid(unsafe_code)]`); the `unsafe` of the Python binding is PyO3's. The only dependency compiled into the module is `pyo3` and its tree (`THIRD-PARTY-NOTICES`).
- **Trusted configuration.** The `OTEL_*` and `RUSTOTEL_*` environment variables are trusted input. Span names, attributes and the ASGI scope of requests come from your application and your clients and are treated as data.

## Supply chain

Releases are built by `.github/workflows/release.yml` from a tag on `main`: pinned actions, pinned compiler, hash-locked build tools, `cargo build --locked`. Each release carries a GitHub build-provenance attestation, `SHA256SUMS` and a CycloneDX SBOM; the workflow is described in `RELEASING.md`. `cargo deny` and `pip-audit` run weekly (`.github/workflows/audit.yml`).
