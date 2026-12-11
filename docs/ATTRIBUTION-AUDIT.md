# Attribution and licence audit (0.1.0)

What was checked before the repository goes public and the package goes to PyPI, how, and what is still open. Everything below was observed on 2026-12-11 on the branch `chore/release-0.1.0`; items that could not be established are marked DOUBTFUL.

## Method

- Upstream checkouts at the pinned commits (`PORTING.md`): opentelemetry-python `v1.45.3` (`0d6a1375`), opentelemetry-python-contrib `v0.66b3` (`39c8e192`), opentelemetry-proto `v1.10.0` (`ca839c51`), opentelemetry-rust (`e6bc436`), hyperium/h2, no-std-rs/micro-h2, grpc-go.
- Every `.rs`, `.py`, `.pyi`, `.sh` file was checked for the header `Portions derived from ... (Apache-2.0), modified: ...`; the porting tables (`porting/*.md`) were cross-referenced with the files that lack it.
- For every file without the header, each line of 30 or more characters (comments excluded) was compared with every file of all seven upstream repositories; every string literal of 25 or more characters was compared with the Python and proto sources.
- The RFC 7541 tables were regenerated from the RFC text and compared with the Rust arrays.
- Dependencies: `cargo tree`, `cargo deny check` (advisories, licenses, bans, sources; deny.toml), the licence files of the crates.

## Result

| Area | Finding |
|---|---|
| Licence of the project | `LICENSE` is the unmodified Apache License 2.0 text (byte-identical to the file of opentelemetry-python). `Cargo.toml` and the wheel metadata say `Apache-2.0` (PEP 639 `License-Expression`). |
| Ported code | 124 of 155 sources under `crates/` and `python/` carry the upstream header. The tests, benchmarks and tools under `tests/`, `bench/` carry it where they are ported or adapted from upstream. |
| Headers added in this release | `grpc/config/tests.rs`, `tests/grpc_interop.rs` (ports of upstream gRPC exporter tests, listed in `porting/otlp.md`) and `exporter/retry/tests.rs` (a port of `exporter/opentelemetry-exporter-otlp-common/tests/test_http_client.py`, found by the re-scan after the rebase onto 1.45.3) had none; they now have it. |
| Upstream NOTICE files | none at the pinned commits of the three OpenTelemetry repositories, so there is no Apache-2.0 section 4(d) text to carry over. |
| Files without header | 31 under `crates/` and `python/`: `rustotel-core/src/entropy.rs`; `rustotel-otlp/src/net.rs`; the OTLP/gRPC client written from the RFCs (`rustotel-otlp/src/grpc/{client,conn,frame,hpack,huffman,status}*`, `mod.rs`); the interop test servers and harness; nine Python modules (`__init__`, `_convert`, `_install`, `_native.pyi`, `asgi`, `export`, `id_generator`, `sampling`, `instrumentation/{__init__,hookup}`). The line and string comparison found no copied text in them: the hits are `import` lines, API signatures that the public `opentelemetry-api`/`-sdk` define (parameter lists in `_native.pyi`, `export.py`, `_install.py`) and the RFC 7541 data below. |
| RFC 7541 | `grpc/huffman.rs` (Appendix B) and `grpc/hpack/table.rs` (Appendix A) match the RFC text exactly (regenerated and compared: 257 codes and lengths, 61 static entries). RFC 7541 requires Simplified BSD License text for code components extracted from it; the text and the IETF Trust copyright are in `THIRD-PARTY-NOTICES`, and a one-line note heads the three files that use tables or vectors. The hyperium/h2 `table.rs` contains the same numbers, as it must; the same comparison finds no other coinciding line of h2 or micro-h2 except the RFC's 32-byte entry overhead. |
| opentelemetry-rust | read for API naming only; the comparison found no copied line (only `use` lines and `bind("127.0.0.1:0")` idioms). Not mentioned as a source of code in `NOTICE`. |
| Dependencies | The module links `libc`, `once_cell`, `pyo3`, `pyo3-ffi` (checked in the built binary with `strings`); `pyo3-macros` and its tree (`heck`, `proc-macro2`, `pyo3-macros-backend`, `quote`, `syn`, `unicode-ident`) run at compile time and generate code. All MIT OR Apache-2.0 (`unicode-ident`: `(MIT OR Apache-2.0) AND Unicode-3.0`; the build-only `target-lexicon` is `Apache-2.0 WITH LLVM-exception`). `THIRD-PARTY-NOTICES` lists the 11 crates with their licence files (generated from `Cargo.lock`). `rustotel-core`, `rustotel-http`, `rustotel-otlp` have no dependencies. `cargo deny check`: advisories, bans, licenses, sources ok. |

## DOUBTFUL items (decision or knowledge of the owner needed)

1. **Over-attribution, harmless.** Some files carry the header though they look original (`rustotel-otlp/src/gzip.rs` and `tests/gzip.rs`, `rustotel-core/src/guard.rs`, `rustotel-py/src/{sync,cache}.rs`, `rustotel-otlp/tests/support/*.rs`, `rustotel-core/tests/hot_path.rs`). The header says "portions"; project and upstream are both Apache-2.0, so an unneeded header costs nothing. Left as is.
2. **Under-attribution, unlikely.** The nine headerless Python modules implement behaviour specified by the upstream API (`export.py` mirrors the constructor parameters of the stock `BatchSpanProcessor`, `_native.pyi` the signatures of the API classes). No text beyond signatures matches. If you want zero doubt, add the one-line header to `export.py`, `_native.pyi` and `_install.py`; this was not done because it would claim derivation that was not found.
3. **grpc-go.** `porting/otlp.md` lists grpc-go `internal/transport/http_util.go` among the sources read for the HTTP status to gRPC code table (`grpc/client.rs::status_of_http`). The table is also in the gRPC specification (`PROTOCOL-HTTP2.md`) and no grpc-go line appears in the Rust files, so `NOTICE` lists it as read, not as a source of code. Whether the table was written from the spec or from the Go file cannot be told from the repository.
4. **opentelemetry-python-contrib `LICENSE.BSD3`** (Copyright 2016 Datadog) exists next to the Apache `LICENSE`. Nothing in the repository references it, and no ported package (asgi, fastapi, starlette, util-http) mentions Datadog or BSD; which contrib code it covers could not be determined here. The ported sources are Apache-2.0 by their own headers.
5. **Copyright holder.** `NOTICE` says "Copyright 2026 the rustotel authors"; the git history has two author identities (`tuan3w` and `Claude`, the latter with a `Co-Authored-By` trailer). Decide the holder name you want there.
