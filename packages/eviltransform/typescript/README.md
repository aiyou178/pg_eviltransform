# eviltransform-fast

WGS-84, GCJ-02 and BD-09 coordinate transforms. Install with
`npm install eviltransform-fast`. Includes TypeScript declarations, ESM
and CommonJS. Requires a browser with WebAssembly SIMD or Node.js 18+.
The Wasm module is bundled; no filesystem, network or asynchronous init.

```ts
import { wgs2gcj, transform, transformInPlace } from "eviltransform-fast";

const [lat, lng] = wgs2gcj(39.915, 116.404);
const points = new Float64Array([39.915, 116.404, 25.033, 121.5654]);
const result = transform(points, "wgs2bd");
transformInPlace(points, "gcj2bd");
```

Coordinates use **latitude, longitude** in degrees, including interleaved
batches. Use `wgs2gcj`, `gcj2wgs`, `gcj2bd`, `bd2gcj`, `wgs2bd` or
`bd2wgs` as a scalar function or as a transform name. Inverses are
single-pass approximations. `transform` returns a new Float64Array;
`transformInPlace` writes the converted batch back into the original.

`inChina(lat, lng)` uses an approximate mask for Mainland China, Hong Kong,
Macau, and Taiwan. Points outside it or with non-finite ordinates pass through.
