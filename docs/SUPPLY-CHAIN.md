# Supply chain


* Rust: `rustotel-core` and `rustotel-otlp` have **no** dependencies. `rustotel-py` adds exactly
  one: `pyo3 =0.29.3` (`default-features = false`, `abi3-py310`, `extension-module`, `macros`),
  which pulls 12 more crates (heck, libc, once_cell, proc-macro2, pyo3-build-config, pyo3-ffi,
  pyo3-macros, pyo3-macros-backend, quote, syn, target-lexicon, unicode-ident), the same set as
  the vetted `pgflowrs` extension. That is 13 third-party crates, 16 with ours: the count of
  `cargo tree -e normal,build --prefix none --workspace | sort -u` on x86-64 Linux, which lists 16
  lines. `Cargo.lock` has one more package, `portable-atomic`, that pyo3 only uses on targets
  without native atomics (14 third-party over all targets: `... --target all`).
  `Cargo.lock` is committed; no tokio/hyper/tonic/prost/reqwest/opentelemetry-rust.
* `#![forbid(unsafe_code)]` in `rustotel-core`, `rustotel-otlp` and `rustotel-py`: the compiler
  rejects any `unsafe` in our sources. The FFI `unsafe` is PyO3's, in a dependency.
* `gil_used = true` (the module is not declared free-threading safe).
* TLS: not implemented. Adding rustls would mean several crates (rustls, ring or aws-lc-rs,
  webpki, pki-types, ...) for a localhost agent hop; the decision is plain HTTP only.
* gzip/deflate: zero-dependency fixed-Huffman LZ77 (6% larger than Python `gzip -9` on a
  production-shaped batch, 2.4x faster on repetitive ones, `porting/otlp.md`); `flate2` rejected.
