# Standalone package benchmarks — 2026-12-28

Local Apple M5 Pro (ARM64), macOS 27.2.1. Rust 1.99.1, CPython 3.13.18
and Node.js 24.22.2. No PostgreSQL server, SQL or I/O in the timings.
These are release-mode builds of the six standalone 0.1.0 libraries, not results for
the previously released database extension.

## Results

Times in milliseconds. Each process checks outputs, warms each implementation
three times, then takes the median of 11 calls. Each of the three
[benchmark programs](../../benchmarks/README.md) ran in five new processes.
The two time columns are medians of those five process medians. Speedup is
the fastest alternative's median divided by ours, within the same runtime
and workload. The range shows the five paired ratios against that same
named alternative. The release check instead compares each run against
its fastest competitor. All six distributions passed in each of the five runs.

| Runtime | Workload | Ours (ms) | Fastest alternative | Alternative (ms) | Speedup | Five-run range |
| --- | --- | ---: | --- | ---: | ---: | ---: |
| Rust | Coordinate batch | 0.474750 | `coordtransform` | 1.361708 | 2.87× | 2.75–3.51× |
| Rust | Coordinate loop | 0.696667 | `coordtransform` | 1.358333 | 1.95× | 1.92–2.01× |
| Rust | Jenks, distinct | 0.758791 | `ckmeans` | 0.945958 | 1.25× | 1.17–1.26× |
| Rust | Jenks, repeated integers | 0.010458 | `ckmeans` | 0.578791 | 55.34× | 54.51–56.70× |
| Rust | Jenks, repeated fractions | 0.023792 | `ckmeans` | 0.564125 | 23.71× | 22.64–24.44× |
| Python | Coordinate batch | 0.501500 | `pybind11-coordtransform` | 2.706708 | 5.40× | 5.33–5.43× |
| Python | Coordinate loop | 3.054833 | `pybind11-coordtransform` | 13.792583 | 4.52× | 4.40–4.58× |
| Python | Jenks, distinct | 0.691791 | `ckmeans.breaks` | 0.882875 | 1.28× | 1.16–1.31× |
| Python | Jenks, repeated integers | 0.012500 | `ckmeans` | 0.596125 | 47.69× | 45.33–49.21× |
| Python | Jenks, repeated fractions | 0.025541 | `ckmeans` | 0.585583 | 22.93× | 21.99–23.38× |
| Node.js | Coordinate batch | 0.710333 | `wasm-spatial-core` | 4.628500 | 6.52× | 5.99–6.52× |
| Node.js | Coordinate loop | 1.265250 | `eviltransform` | 4.637750 | 3.67× | 2.79–3.87× |
| Node.js | Jenks, distinct | 0.940209 | `@urschrei/ckmeans.roundbreaks` | 1.027584 | 1.09× | 0.99–1.17× |
| Node.js | Jenks, repeated integers | 0.016875 | `@urschrei/ckmeans.roundbreaks` | 0.784042 | 46.46× | 45.62–55.80× |
| Node.js | Jenks, repeated fractions | 0.034209 | `@urschrei/ckmeans.roundbreaks` | 0.763125 | 22.31× | 22.04–23.11× |

## Interpretation

- Coordinate workloads convert 50,000 interior WGS-84 points to GCJ-02.
  The batch case includes a new output and the copies required by the
  binding. The scalar case loops over the same points. These numbers do
  not measure other transform directions, border accuracy or startup.
- Jenks workloads classify 10,000 unsorted values into seven classes.
  The largest differences are on low-cardinality data: a small histogram
  or sampled frequency table reduces the classification problem to 128
  weighted values. With all values distinct, the advantage is much smaller.
  Microsecond timings for repeated values are particularly sensitive to
  scheduling, allocation and garbage collection.
- On distinct values, Node.js took 0.940 ms versus 1.028 ms for the fastest
  alternative. It was slightly slower in one run (0.99×). The two repeated
  workloads, not this small margin, qualified the npm package for release.
- Group, label, rounded-cut and edge APIs return different amounts of data.
  Validation reconstructs edges outside timing and checks they agree on the
  fixed datasets. A group-returning library may do more work than an edge API.
- The comparisons are against the pinned [Rust](../../benchmarks/rust/Cargo.toml),
  [Python](../../benchmarks/python/requirements.txt) and
  [npm](../../benchmarks/npm/package.json) alternatives. Different inputs,
  architectures and runtime versions can change the ranking. The manual
  release workflow measures again rather than relying on these figures.
