# eviltransform-fast

WGS-84, GCJ-02 and BD-09 conversions in Rust for Python 3.11+.
No database or NumPy dependency. Install with `pip install eviltransform-fast`.

```python
from array import array
import eviltransform_fast as geo

lat, lng = geo.wgs2gcj(39.915, 116.404)
converted = geo.transform([(39.915, 116.404), (25.033, 121.5654)], "wgs2bd")
points = array("d", [39.915, 116.404, 25.033, 121.5654])
geo.transform_in_place(points, "wgs2bd")
```

All APIs use **latitude, longitude** in degrees. The six names are
`wgs2gcj`, `gcj2wgs`, `gcj2bd`, `bd2gcj`, `wgs2bd` and `bd2wgs`.
Inverses are single-pass approximations. `in_china(lat, lng)` uses an approximate
mask for Mainland China, Hong Kong, Macau, and Taiwan. All six transforms
pass through points outside the mask or with a non-finite ordinate.

`transform` returns a new list of tuples. For large inputs use
`transform_in_place` with a writable, aligned, C-contiguous native float64 buffer,
either flat or shaped `(N, 2)` (for example a NumPy array). It copies data
to Rust, releases the GIL during conversion, and writes the result back.
Non-native byte order is rejected before mutation. Do not concurrently
mutate the buffer.
