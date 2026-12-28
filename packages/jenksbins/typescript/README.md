# jenksbins

Fisher–Jenks natural breaks. Install with `npm install jenksbins`.
Includes TypeScript declarations, ESM and CommonJS. Requires a browser with
WebAssembly SIMD or Node.js 18+. No filesystem, network or asynchronous init.

```ts
import { jenksBins } from "jenksbins";

const values = new Float64Array([11, 1, 10, 2, 2]);
const upper = jenksBins(values, 2);        // [2, 11]
const lower = jenksBins(values, 2, true);  // [1, 10]
```

Accepts a number array or Float64Array. Inputs are not modified. Repeated
observations are weighted. Returns one upper (or lower with `invert=true`)
edge per class, **not** an extra leading minimum. The class count is capped
at the number of distinct values. Empty input returns `[]`. Non-finite
values or invalid class counts raise a RangeError.
