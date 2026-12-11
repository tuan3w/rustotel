# Releasing rustotel

The pipeline is `.github/workflows/release.yml`: tag `vX.Y.Z` on `main` -> `verify` -> build (sdist, three wheels) -> `assemble` (content checks, SBOM, checksums) -> `smoke` (every wheel, on a runner of its platform, on Python 3.10-3.13) -> `attest` -> `publish` (waits for approval of the `pypi` environment) -> `github-release` (a draft). Started by hand (`workflow_dispatch`) it is a **rehearsal**: everything up to and including `attest` runs, `publish` and `github-release` never do.

`verify` catches **mistakes** (wrong tag, red CI on that commit, stale audit, unsigned tag, no CHANGELOG section). It is **not** an authorization boundary: whoever can push a tag can also push a workflow without `verify`. What stops that is outside the workflow: the tag ruleset and the reviewer of the `pypi` environment (setup below).

## What is built, and why

| wheel | built on | how | proof in the pipeline |
|---|---|---|---|
| `cp310-abi3-manylinux2014_x86_64.manylinux_2_17_x86_64` | ubuntu-24.04 | maturin with zig as linker against glibc 2.17 | `auditwheel show` must say `manylinux_2_17_x86_64`; smoke test on ubuntu-24.04 |
| `cp310-abi3-manylinux2014_aarch64.manylinux_2_17_aarch64` | ubuntu-24.04 (cross) | same, target `aarch64-unknown-linux-gnu` | `auditwheel show`; smoke test on the native arm runner `ubuntu-24.04-arm` |
| `cp310-abi3-macosx_11_0_arm64` | macos-15 | maturin, native | smoke test on macos-15 |
| `rustotel-X.Y.Z.tar.gz` | ubuntu-24.04 | `maturin sdist` | `tools/check_dist.py` (no binary, allowlisted paths) |

abi3 means one wheel per platform for every CPython >= 3.10. Zig instead of a manylinux container: no container image to pin, the same hash-locked `pip` tooling on every runner, and a wheel that is manylinux2014 independent of the runner image's glibc. No macOS x86_64 wheel (Intel Macs install the sdist and need a Rust toolchain >= 1.83); no Windows, no musl.

Every tool is pinned: actions by full commit SHA, the compiler (`RUST_TOOLCHAIN` in `ci.yml` and `release.yml`, keep them equal), build tools by version and hash (`tools/ci/*.txt`, compiled from the `.in` files next to them), `cargo-cyclonedx` by version and sha256. `cargo build --locked` everywhere. The checks are in `tools/check_dist.py` (dist contents), `tools/smoke_wheel.py` (installed wheel), `tools/gen_notices.py --check` (`THIRD-PARTY-NOTICES` matches `Cargo.lock`).

## One-time setup (owner)

Do these in this order, once, before the first tag. Nothing here is done by the repository.

1. **Read `docs/ATTRIBUTION-AUDIT.md`** (what the package attributes, what is doubtful) and the files it covers (`NOTICE`, `THIRD-PARTY-NOTICES`), then make the repository public: Settings -> General -> Danger Zone -> *Change visibility*. The arm runner (`ubuntu-24.04-arm`) is free for public repositories only.
2. **Merge to `main`** and let CI run on the merge commit; then `gh workflow run audit.yml --ref main` (the release refuses a `main` whose last green Audit run is 8 or more days old).
3. **PyPI project and publishing credential.** The name `rustotel` was not registered on PyPI on 2026-12-11 (`https://pypi.org/pypi/rustotel/json` answered 404); the first upload claims it. Pick one:
   - **Trusted Publisher (recommended).** pypi.org -> *Your account* -> *Publishing* -> *Add a new pending publisher*: PyPI project name `rustotel`, owner `tuan3w`, repository name `rustotel`, workflow name `release.yml`, environment name `pypi`. Leave the repository variable `PYPI_PUBLISH_METHOD` unset (or `oidc`). The upload then carries PyPI-side attestations (PEP 740).
   - **API token.** pypi.org -> *Account settings* -> *API tokens* -> *Add API token*, scope *Entire account* (the project does not exist yet). Store it as the secret `PYPI_API_TOKEN` of the **`pypi` environment** (step 4), not as a repository secret, and set the repository **variable** `PYPI_PUBLISH_METHOD` to `token`. After the first release replace it with a token scoped to the project `rustotel`, or move to the Trusted Publisher and delete the secret. A token upload has no PyPI-side attestation; the GitHub one is unaffected.
4. **Environment `pypi`**: Settings -> Environments -> *New environment* `pypi`; *Required reviewers*: add yourself (tick *Prevent self-review* only if a second account exists to approve); *Deployment branches and tags* -> *Selected branches and tags* -> add tag rule `v*`.
5. **Tag and branch rules.** Settings -> Rules -> Rulesets: a tag ruleset for `v*` that restricts creation to you and blocks deletion and updates; a branch ruleset for `main` that requires the `CI` checks to pass. Settings -> Actions -> General: *Require actions to be pinned to a full-length commit SHA*.
6. **Signed tags.** `git config gpg.format ssh && git config user.signingkey ~/.ssh/id_ed25519.pub && git config tag.gpgsign true`; upload the same public key to GitHub as a *Signing key*; set the repository variable `RELEASE_TAGGER_EMAILS` to the verified e-mail of that account (comma separated if several). Without a key, set `ALLOW_UNSIGNED_TAG=true` for the first release only and delete it afterwards.
7. **Reporting channel.** Settings -> Code security -> enable *Private vulnerability reporting* (`SECURITY.md` points to it), Dependabot alerts and secret scanning.

## Per release

1. **Version.** One source: `[workspace.package] version` in `Cargo.toml`. Also bump the `version = "=X.Y.Z"` pins of the path dependencies in `crates/*/Cargo.toml`, rename `python/rustotel-OLD.dist-info` to the new version and change `Version:` in its `METADATA` (a development shim for `PYTHONPATH=python`; `tests/binding/test_version.py` fails when it disagrees), then `cargo update --workspace` so `Cargo.lock` follows. `pyproject.toml` has no version: maturin reads Cargo's.
2. **`CHANGELOG.md`**: a section `## X.Y.Z - date` (the release notes are exactly this section; `verify` fails without it).
3. **Regenerate** `python tools/gen_notices.py` after any change of `Cargo.lock`; commit.
4. **Merge to `main` through a pull request; CI green on the merge commit** (`gh run list --workflow ci.yml --event push --branch main --commit "$(git rev-parse HEAD)"`).
5. **Rehearse** whenever `release.yml`, `tools/`, a lock file or a tool version changed, and always before the first release: `gh workflow run release.yml --ref main -f rehearsal=true`, watch it. Download the `dist` artifact and run the "After the upload" checks 1-3 on it. Nothing reaches PyPI or the releases page.
6. **Tag** the merged commit: `git switch main && git pull --ff-only && git tag -s vX.Y.Z -m "rustotel X.Y.Z" && git push origin vX.Y.Z` (`git tag -v vX.Y.Z` must say `Good signature`). Never tag a commit that is not on `main`; never move or delete a pushed release tag.
7. **Approve the `pypi` environment** when `publish` waits. Before approving, open `assemble`: exactly one sdist and three wheels, `check_dist.py` ok, and the `smoke` matrix green. Approve only a run of a tag you just pushed; an approval request you did not expect means a compromised token or workflow: reject it.
8. **Publish the draft release** (Releases -> the `rustotel X.Y.Z` draft -> *Publish release*; it is marked pre-release for 0.x). It holds the wheels, the sdist, `SHA256SUMS` and `rustotel.cdx.json`.

## After the upload

1. Install from PyPI into a clean venv, no cache: `python3 -m venv /tmp/smoke && /tmp/smoke/bin/pip install --no-cache-dir --only-binary=:all: "rustotel==X.Y.Z" && /tmp/smoke/bin/python -c "import rustotel; print(rustotel.__version__)"`.
2. The bytes match the build: `pip download --no-deps --only-binary=:all: "rustotel==X.Y.Z" -d /tmp/dl`, then `gh release download vX.Y.Z -R tuan3w/rustotel -p SHA256SUMS -D /tmp/dl && (cd /tmp/dl && sha256sum --ignore-missing -c SHA256SUMS)`.
3. Provenance: `gh attestation verify /tmp/dl/rustotel-X.Y.Z-*.whl --repo tuan3w/rustotel --signer-workflow tuan3w/rustotel/.github/workflows/release.yml --source-ref refs/tags/vX.Y.Z`; with the Trusted Publisher also `pypi-attestations verify pypi --repository https://github.com/tuan3w/rustotel pypi:<file name>`.

## If something is wrong

- **Yank** a bad release: pypi.org -> project -> *Manage* -> release -> *Options* -> *Yank*, with a reason (there is no API). Resolvers skip it unless pinned with `==`; a lock file that already holds it keeps it, so tell the consumers. Fix on `main`, release the next version. Never delete: file names cannot be reused and hash-pinned lock files break.
- **Partial publish** (some files uploaded, the job died): never re-tag and never `skip-existing`. Re-run `publish` only if it failed before the first upload. Otherwise upload only the missing file by hand with `twine upload` and a project-scoped token (revoke it afterwards) from the `dist` artifact after `sha256sum -c` against the `assemble` job output.
- **Compromised token or workflow**: yank, revoke the token or the Trusted Publisher, check `gh api repos/tuan3w/rustotel/actions/runs` for runs you did not start, publish a GitHub Security Advisory.

## Maintenance

- Weekly: merge the grouped Dependabot pull requests after CI and Audit pass; read the Audit result.
- Quarterly, by hand: `RUST_TOOLCHAIN` (both workflows), the sha256 of `cargo-deny`, `actionlint`, `shellcheck`, `zizmor` (`audit.yml`) and `cargo-cyclonedx` (`release.yml`) taken from the upstream release pages, the `dtolnay/rust-toolchain` commit, and action major versions (Dependabot's cooldown cannot delay majors for GitHub Actions). Regenerate a `tools/ci/*.txt` with the command in the first lines of its `.in` file.

## What the first real run has to confirm

Not verified, because the workflows cannot run outside GitHub: the arm and macOS runners (labels `ubuntu-24.04-arm`, `macos-15`), the aarch64 and macOS wheels (the aarch64 wheel is only cross-compiled and inspected on the author's host, the macOS wheel is not built there at all; only `cargo clippy --target aarch64-apple-darwin` was run), `actions/upload-artifact`/`download-artifact` hand-over of four parts, `gh attestation verify` with `--deny-self-hosted-runners`, the draft release step, and the first PyPI upload with either credential. A rehearsal exercises everything except the last three.
