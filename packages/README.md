# Standalone libraries

Each family ships independently in three ecosystems. All six distributions
use the same Rust code as PostgreSQL. The database wrapper and SQL migrations
remain at the repository root for pgrx. Both standalone crates support Rust
1.88 and have no dependencies. CI extracts their archives and tests them
offline on that version, separately from the workspace toolchain.

| Family | Python project / import | npm | crates.io |
| --- | --- | --- | --- |
| WGS-84, GCJ-02, BD-09 | [eviltransform-fast](eviltransform/python) / `eviltransform_fast` | [eviltransform-fast](eviltransform/typescript) | [eviltransform](eviltransform/rust) |
| Fisher–Jenks natural breaks | [jenksbins](jenksbins/python) / `jenksbins` | [jenksbins](jenksbins/typescript) | [jenksbins](jenksbins/rust) |

The original [PyPI](https://pypi.org/project/eviltransform/) and
[npm](https://www.npmjs.com/package/eviltransform) packages named
`eviltransform` are separate projects. Registry lookups do not reserve names.
The linked READMEs show usage after publication. For local testing, build from source.
See the [library comparisons](../benchmarks/README.md) for timings against
existing implementations in each ecosystem.

- Coordinates are always **latitude, longitude** in degrees in the point APIs.
  The approximate transform mask covers Mainland China, Hong Kong, Macau, and Taiwan.
  All six directions test the input once. Inverses are approximate. PostGIS
  routing to other projections is not part of these packages.
- Jenks outputs follow `ST_JenksBins` (one upper or lower edge per class).
  Use finite numbers rather than SQL NULLs. Empty input gives an empty result.
  No extra leading minimum is prepended. Classification uses double precision.

## Build and test locally

Use the pinned Rust toolchain, CPython 3.11+ and Node.js 24. From the repository root:

```sh
cargo test --locked -p pg_eviltransform -p eviltransform -p jenksbins
cargo package --locked -p eviltransform -p jenksbins

python3 -m venv .venv
. .venv/bin/activate
python -m pip install maturin==1.17.1 mypy
for lib in eviltransform jenksbins; do
  maturin build --release --locked -m "packages/$lib/python/Cargo.toml" --out dist/python
  maturin sdist -m "packages/$lib/python/Cargo.toml" --out dist/sdist
done
python -m pip install dist/python/*.whl
python tests/packages/test_packages.py
python -m mypy --strict tests/packages/consumer.py
python tests/packages/test_release.py

rustup target add wasm32-unknown-unknown
npm ci --ignore-scripts
bash scripts/check-npm.sh
```

The npm build embeds the optimized Wasm in ESM and CommonJS bundles, with
TypeScript declarations for each. WebAssembly SIMD and permission to compile
Wasm are required. The wheel builds use PyO3's CPython 3.11 stable ABI.
The workflow checks installed Python type stubs with
`python -m mypy --strict tests/packages/consumer.py`.
Python and JS tests share reference outputs in `tests/packages/fixtures.json`.
Those coordinate fixtures use the conventional trigonometric equations
with a 6,378,137 m radius, independent of the SIMD approximation.

## Publish one distribution

[Standalone libraries](../.github/workflows/libraries.yml) checks archives,
wheels, source installs and installed JS/TS consumers. Pushes and PRs **never
publish**. PostgreSQL tags such as `v0.1.0` remain independent.

1. Choose a family. Keep its `rust/Cargo.toml`, `python/Cargo.toml`,
   `typescript/Cargo.toml` and `typescript/package.json` versions in sync.
   Python metadata takes its version from Cargo. Refresh the lockfiles and run
   `python scripts/check-library-versions.py`.
2. Run **Standalone libraries → Run workflow** on `master` with registry
   `check` (default). Review [benchmark output](../benchmarks/README.md)
   and the `rust-crates`, `npm-tarballs` and `python-*` artifacts.
   This needs no registry secrets.
3. Configure GitHub environments and add the appropriate secrets. Restrict
   publishing to `master` and enable required reviewers where available.

   | Environment | Secret | Credential |
   | --- | --- | --- |
   | `pypi` | `PYPI_API_TOKEN` | [PyPI upload token](https://github.com/pypa/gh-action-pypi-publish) authorized for the selected project |
   | `npm` | `NPM_TOKEN` | [Granular npm token](https://docs.npmjs.com/using-private-packages-in-a-ci-cd-workflow/) authorized for unattended publication |
   | `crates.io` | `CARGO_REGISTRY_TOKEN` | [crates.io API token](https://doc.rust-lang.org/cargo/reference/config.html#registrytoken) with publish permission |

   For initial publication, the credential must allow creation of the name.
   Use the narrowest permissions possible. Don't put tokens in source or logs.
4. On `master`, choose **one** family and **one** registry, then supply the
   exact release version without `v`. The job rechecks the version, packages,
   and benchmarks. On the target runtime, the selected library must take
   at least 10% less time than the fastest measured competitor on a strict
   majority of its workloads: both coordinate tests or at least two of three
   Jenks tests. A check-only run reports all results without enforcing timings.
   If comparisons fail, investigate rather than publishing.
5. Repeat per registry. Python uploads the tested sdist and five wheels
   (Linux and macOS x86-64/ARM64, Windows x86-64). npm uploads the tested
   tarball. Cargo verifies and publishes the selected dependency-free crate
   from the same commit. Registries are not updated atomically.
