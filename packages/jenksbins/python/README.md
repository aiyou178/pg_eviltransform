# jenksbins

Fisher–Jenks natural breaks in Rust for Python 3.11+.
Install with `pip install jenksbins`. No database or NumPy dependency.

```python
from jenksbins import jenks_bins

values = [11, 1, 10, 2, 2]
assert jenks_bins(values, 2) == [2.0, 11.0]
assert jenks_bins(values, 2, invert=True) == [1.0, 10.0]
```

Pass a one-dimensional numeric sequence or NumPy array. Native float64
buffers use a bulk copy. Explicit little- or big-endian float64 buffers are
decoded in their declared byte order. Computation releases the GIL and leaves the input
unchanged. Values are converted to double precision. Repeated observations
are weighted. The result has one upper (or lower with `invert=True`) edge
per class, **not** an extra leading minimum. The class count is capped at
the number of distinct values. Empty input returns `[]`. Non-finite values
or nonpositive class counts raise `ValueError`.
