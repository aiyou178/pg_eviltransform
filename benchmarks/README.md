# Standalone performance comparisons

Speedup over the **fastest tested alternative** within each runtime,
measured on an Apple M5 Pro. See the [five-run results and limitations](../doc/benchmarks/2026-12-28-standalone.md)
for individual competitors, elapsed times and ranges.

| Runtime | Coordinate batch | Coordinate loop | Jenks: distinct | Repeated integers | Repeated fractions |
| --- | ---: | ---: | ---: | ---: | ---: |
| Rust | 2.87× | 1.95× | 1.25× | 55.34× | 23.71× |
| Python | 5.40× | 4.52× | 1.28× | 47.69× | 22.93× |
| Node.js | 6.52× | 3.67× | 1.09× | 46.46× | 22.31× |

These are workload-specific medians, not a guarantee. The closest result
was Node.js on distinct values, where one of five runs was slightly slower
than the fastest alternative.

## Reproduce

Run the [local package build](../packages/README.md) first. Use a quiet
machine with CPython 3.13 for the native competitors. Unlike the PostgreSQL
SQL benchmarks these compare libraries within each runtime.

```sh
cargo run --locked --release --manifest-path benchmarks/rust/Cargo.toml > dist/rust.tsv
python -m pip install -r benchmarks/python/requirements.txt
python benchmarks/python/compare.py > dist/python.tsv
npm ci --prefix benchmarks/npm --ignore-scripts
npm install --prefix benchmarks/npm --no-save --ignore-scripts "$PWD"/dist/npm/*.tgz
node benchmarks/npm/compare.mjs > dist/npm.tsv
python benchmarks/report.py dist/rust.tsv dist/python.tsv dist/npm.tsv
```

All runners start from seed 42 and use the same 32-bit linear congruential
sequence. Times are medians in milliseconds of 11 calls after three warm-ups.
Setup, compilation, imports and correctness comparisons are outside timing.
We time public calls including output creation, input copies where needed,
and binding overhead. No hard timing assertions run on pull requests.

- Coordinates: 50,000 WGS-84 → GCJ-02 conversions, all in the interior
  (26–39° N, 102–116° E). This avoids gaining speed from skipping points.
  Scalar timings are loops over the same inputs. The batch comparison uses
  native batch APIs where available and a loop otherwise. Inputs are prepared
  in each library's axis order. Output differences must be below 2e-7 degrees
  per ordinate to accommodate different ellipsoid radii. This is not an
  inverse-accuracy or border-policy comparison.
- Fisher–Jenks: 10,000 unsorted values, seven classes, either distinct
  doubles, 128 repeated integer levels, or 128 repeated fractional levels
  (level squared divided by 13). Check exact edges on these datasets. Compare
  the same partition objective, not identical output structures. Some
  libraries additionally return full groups or labels. Those can cost more
  to materialize than edges alone. For rounded cuts, validation finds the
  greatest input below each cut and checks the resulting internal edges.
  All such validation runs outside timing.

## Alternatives

Competitors are pinned separately from published libraries. Python uses
[eviltransform 0.1.1](https://pypi.org/project/eviltransform/0.1.1/)
(the [1.0.0 entry](https://pypi.org/project/eviltransform/) has no distribution file),
[pybind11-coordtransform](https://pypi.org/project/pybind11-coordtransform/),
[xyconvert](https://pypi.org/project/xyconvert/),
[jenkspy](https://pypi.org/project/jenkspy/), [kmeans1d](https://pypi.org/project/kmeans1d/)
and [ckmeans](https://pypi.org/project/ckmeans/). npm includes
[eviltransform](https://www.npmjs.com/package/eviltransform),
[coordtransform](https://www.npmjs.com/package/coordtransform),
[gcoord](https://www.npmjs.com/package/gcoord),
[@isvend/coord-transform](https://www.npmjs.com/package/@isvend/coord-transform),
[wasm-spatial-core](https://www.npmjs.com/package/wasm-spatial-core),
[simple-statistics](https://www.npmjs.com/package/simple-statistics),
[ckmeans](https://www.npmjs.com/package/ckmeans) and
[SIMD Wasm ckmeans](https://www.npmjs.com/package/@urschrei/ckmeans).
Rust uses [coordtransform](https://crates.io/crates/coordtransform),
[gcj02](https://crates.io/crates/gcj02),
[natural-breaks](https://crates.io/crates/natural-breaks)
and [ckmeans](https://crates.io/crates/ckmeans).

## Release check

`python benchmarks/report.py dist/rust.tsv --require-win jenksbins` applies
the manual publish gate for that family and runtime. A strict majority of
its workloads must take at least 10% less time than the fastest measured
alternative (both coordinate workloads or at least two of three Jenks
workloads). Each workload must include our measurement and at least two
alternatives. Duplicate, nonpositive or non-finite measurements fail the
check. A win on one distribution does not imply a win on others.
