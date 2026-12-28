# eviltransform

Dependency-free coordinate transforms using the same implementation as
[pg_eviltransform](https://github.com/aiyou178/pg_eviltransform). No database required.

```rust
use eviltransform::{wgs2gcj, transform_in_place, TransformKind};

let (lat, lng) = wgs2gcj(39.915, 116.404);
assert!((lat - 39.916404).abs() < 1e-6);
let mut points = [[39.915, 116.404], [37.5665, 126.978]];
transform_in_place(&mut points, TransformKind::Wgs2Gcj);
assert_eq!(points[1], [37.5665, 126.978]);
```

All point functions use **latitude, longitude** in degrees, in that order.
Use `wgs2gcj`, `gcj2wgs`, `gcj2bd`, `bd2gcj`, `wgs2bd`, or `bd2wgs`.
`TransformKind::from_name` accepts these names. The reverse transforms
are single-pass approximations, not exact inverses. The batch API works
in place without allocation and uses two-lane SIMD where supported.

`in_china` is an approximate dispatch mask covering Mainland China, Hong Kong,
Macau, and Taiwan. All six operations pass through points outside the mask
or with a non-finite ordinate. Boundaries include buffers and some coastal
waters; they are neither surveyed borders nor a guarantee of provider behavior.

`ewkb::transform_ewkb_in_place` operates on encoded X/Y (longitude/latitude),
preserving other ordinates and SRID bytes. On malformed input it may return
an error after modifying earlier coordinates; discard the buffer on error.
