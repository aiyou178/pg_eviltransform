# jenksbins

Dependency-free Fisher–Jenks natural breaks for one-dimensional data.
Uses the same dynamic program as
[pg_eviltransform](https://github.com/aiyou178/pg_eviltransform)'s `ST_JenksBins`.
Equal values are counted together, not assigned to separate bins.

```rust
use jenksbins::{jenks_bins, JenksResult};

fn main() -> JenksResult<()> {
    let data = [11.0, 1.0, 10.0, 2.0, 2.0];
    assert_eq!(jenks_bins(&data, 2, false)?, [2.0, 11.0]);
    assert_eq!(jenks_bins(&data, 2, true)?, [1.0, 10.0]);
    Ok(())
}
```

`jenks_bins(values, classes, invert)` returns the upper edge of each class,
or its lower edge if `invert` is true. There is **no extra leading minimum**.
The result is sorted and has at most one entry per distinct value. Empty
input returns an empty vector. Non-finite values and nonpositive class
counts return `JenksError`. Inputs are not modified. Values are processed
as `f64`; tied partitions may differ from other implementations.

For streams, use `JenksCounts::default()`, `push`, then `breaks_from_counts`.
The lower-level `breaks_from_*` APIs return `Ok(None)` on empty input, to
support SQL NULL semantics.
