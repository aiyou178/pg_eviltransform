# `pg_eviltransform` Specification & Audit (v0.1.0)

## 1. Purpose & Runtime Matrix

The SQL interface is v0.1.0. Paths and implementation notes describe the
current workspace, which shares its algorithms with the [standalone libraries](../packages/README.md).
Those libraries are separate from the PostgreSQL release artifacts.

`pg_eviltransform` is a pure-Rust PostgreSQL and PostGIS extension built with `pgrx =0.20.1` and Rust `1.99.1` (no `librttopo`, `GEOS`, or C build dependencies). It provides:

1. **`ST_EvilTransform`**: In-database coordinate transformations between `WGS84` (`4326`), `CGCS2000` (`4490`), `GCJ-02` (`990001`), `BD-09` (`990002`), and any SRID or PROJ string supported by PostGIS `ST_Transform`.
2. **`ST_JenksBins`**: Exact Fisher-Jenks natural breaks classification (following PostGIS PR #6217 / `ST_JenksBins` semantics) as both array functions and streaming aggregates.
3. **`Regex_EvilTransform`** (`regex_eviltransform.sql`): Standalone SQL/PLpgSQL reference and benchmark baseline using regex WKT rewriting (referencing CN112000902B).

### Target Support Matrix

- **PostgreSQL**: `15.20+`, `16.16+`, `17.12+`, `18.7+`, `19.0+`
- **PostGIS**: `3.x` (`geometry` / `GSERIALIZED` storage format)
- **CI architectures**: `linux/amd64`, `linux/arm64`. macOS is not covered by this matrix.

---

## 2. Coordinate Reference System Registry

| System | Canonical SRID | Text Aliases (case-insensitive, trimmed) | Handling |
| :--- | :--- | :--- | :--- |
| **WGS 84** | `4326` | Handled by PostGIS (`EPSG:4326`, PROJ strings) | Standard PostGIS geographic CRS; intermediate pivot for cross-CRS transforms |
| **GCJ-02** | `990001` | `990001`, `EPSG:990001`, `GCJ02`, `GCJ-02` | Pure-Rust in-place `GSERIALIZED` transform |
| **BD-09** | `990002` | `990002`, `EPSG:990002`, `BD09`, `BD-09` | Pure-Rust in-place `GSERIALIZED` transform |
| **CGCS2000** | `4490` | `4490`, `EPSG:4490`, `CGCS2000`, `CGCS-2000` | Custom text alias resolved to SRID `4490`, delegated to PostGIS `ST_Transform` |

---

## 3. `ST_EvilTransform` Specification

### 3.1 Function Signatures

All overloads are `IMMUTABLE`, `STRICT`, and `PARALLEL SAFE`:

1. `st_eviltransform(geom anyelement, dst_srid integer) -> anyelement`
   - Pure-Rust fast path using `Internal` datum ABI and cached call-site type validation.
   - Accepts PostGIS `geometry` and domains over `geometry`, preserving the caller's type (or domain type) on return.
   - Validates that `get_fn_expr_argtype(flinfo, 0)` or its `getBaseType` equals the PostGIS `geometry` type OID before dereferencing `geom` (cached per `flinfo->fn_expr` and reset on catalog invalidation); raises `ERROR: ST_EvilTransform requires a PostGIS geometry` otherwise, including for zero-valued scalars.
2. `st_eviltransform(geom geometry, to_proj text) -> geometry`
   - Rust routing resolves custom aliases or delegates to the schema-resolved PostGIS function OID.
3. `st_eviltransform(geom geometry, from_proj text, to_srid integer) -> geometry`
   - Rust routing overrides the input CRS with `from_proj`, then transforms to `to_srid`.
4. `st_eviltransform(geom geometry, from_proj text, to_proj text) -> geometry`
   - Rust routing overrides the input CRS with `from_proj`, then transforms to `to_proj`.

An explicit `from_proj` always takes precedence over `ST_SRID(geom)`, including
when the existing SRID is custom. Aliases relabel the input before routing;
standard PROJ strings are passed to PostGIS as the source CRS. NULL results from
PostGIS are preserved (for example, an unresolved source SRID with a text target).
Standard text targets follow PostGIS and return SRID 0. Alias parsing ignores case and
surrounding ASCII whitespace. The legacy SQL helper remains available as
`eviltransform_internal.__parse_custom_srid(text)` for existing dependencies.
Schema-independent lookup does not make PostGIS itself relocatable; its own
schema-relocation restrictions and SQL-body dependencies still apply.

### 3.2 Routing & Transformation Rules

Given input geometry with `src_srid = ST_SRID(geom)` and target `dst_srid`:

| `src_srid` | `dst_srid` | Execution Path | Output SRID |
| :--- | :--- | :--- | :--- |
| `s` | `s` (`src_srid == dst_srid`) | Identity fast return (no copy/reprojection) | `s` |
| `∉ {990001, 990002}` | `∉ {990001, 990002}` | Direct delegation to PostGIS `ST_Transform(geom, dst_srid)` | `dst_srid` |
| `4326` | `990001` | Pure-Rust `Wgs2Gcj` (`GSERIALIZED`) | `990001` |
| `990001` | `4326` | Pure-Rust `Gcj2Wgs` (`GSERIALIZED`) | `4326` |
| `4326` | `990002` | Pure-Rust `Wgs2Bd` (`GSERIALIZED`) | `990002` |
| `990002` | `4326` | Pure-Rust `Bd2Wgs` (`GSERIALIZED`) | `4326` |
| `990001` | `990002` | Pure-Rust `Gcj2Bd` (`GSERIALIZED`) | `990002` |
| `990002` | `990001` | Pure-Rust `Bd2Gcj` (`GSERIALIZED`) | `990001` |
| `4326` | `other` | PostGIS `ST_Transform(geom, dst_srid)` | `dst_srid` |
| `990001` | `other` | `MODE_GCJ2WGS` $\rightarrow$ `4326`, then `ST_Transform(wgs, dst_srid)` | `dst_srid` |
| `990002` | `other` | `MODE_BD2WGS` $\rightarrow$ `4326`, then `ST_Transform(wgs, dst_srid)` | `dst_srid` |
| `other` | `4326` | PostGIS `ST_Transform(geom, 4326)` | `4326` |
| `other` | `990001` | `ST_Transform(geom, 4326)`, then `MODE_WGS2GCJ` $\rightarrow$ `990001` | `990001` |
| `other` | `990002` | `ST_Transform(geom, 4326)`, then `MODE_WGS2BD` $\rightarrow$ `990002` | `990002` |

### 3.3 Geometry & Mathematical Semantics

- **Dimensionality & Flags**: Transforms X/Y while keeping Z/M unchanged. Pure-Rust `src/gserialized.rs` handles all 16 PostGIS `GSERIALIZED` v1/v2 geometry types (`POINT` through `NURBSCURVE`), PostGIS v2 `G2FLAG_EXTENDED` (`0x10`, e.g., `ST_MakeSolid`), 1-byte short and 4-byte uncompressed PostgreSQL varlenas, and inline outward-rounded `f32` Cartesian bounding-box updates (including circular arc extrema). Non-bbox Cartesian `POINT`s write directly into a single `palloc_extended(..., MCXT_ALLOC_NO_OOM)` buffer (or mutate owned 4-byte buffers in place) without `pg_detoast_datum`. Geodetic or `NURBSCURVE` geometries with cached bboxes refresh their box via schema-resolved `postgis_dropbbox` + `postgis_addbbox`. Empty geometries retain their shape with the target SRID.
- **China Region Check (`in_china`, `packages/eviltransform/rust/src/china_bounds.rs`)**:
  - Fast inscribed mainland core acceptance (`lat ∈ [23.75°, 41.0°)`, `lng ∈ [98.75°, 117.5°)` — strict subset of the band table) followed by outer bounding-box rejection (`lat ∈ [18.125°, 53.625°)`, `lng ∈ [73.6005859375°, 135.0673828125°)`) using positive comparisons so `NaN` ordinates always evaluate as outside China and never corrupt a finite partner axis.
  - Direct-indexed separated rectangles: `568` uniform `0.0625°` (`1/16°`, ~6.9 km) latitude bands storing disjoint `1/1024°`-quantized `[min_lng, max_lng]` spans. The widest two spans per band are checked branchlessly in a single 64-bit load (`BAND_SPANS`, 99.4% hit rate across the region, including Xinjiang, Yunnan, and Tibet), with a cold `OVERFLOW_SPANS` table for bands with 3+ spans (`6,312` bytes total, L1-cache-resident).
  - Covers Mainland China, Hong Kong, Macau, and Taiwan — plus internal coastal waters/straits (Bohai Sea, Hangzhou Bay, Pearl River Estuary, Qiongzhou Strait, Taiwan Strait) — with an asymmetric outward buffer matching the WGS-84 → GCJ-02 / BD-09 shift envelopes so border locations stay inside across all three systems. Cuts covered area by 72.9% (`981.29 deg²` vs legacy `3,620.54 deg²`), excluding neighboring countries and overseas regions.
  - Outside this region, all six native Rust transforms (`WGS84 <-> GCJ-02`, `GCJ-02 <-> BD-09`, and `WGS84 <-> BD-09`) leave `(lng, lat)` unchanged while updating the output SRID, matching AMap/Tencent/Baidu overseas WGS-84 behavior. Chained transforms (`WGS84 <-> BD-09`) check `in_china` once on the input coordinate so points near a rectangle boundary never receive a half-transformed GCJ-02-only result.
  - The standalone regex SQL reference differs: it retains the legacy single bounding box and an unconditional GCJ-02 / BD-09 polar offset. It is a historical baseline, not a bit-identical oracle for native results.
- **Ellipsoid & Constants**:
  - `EARTH_R = 6378137.0`
  - `EE = 0.00669342162296594323`
  - `X_PI = PI * 3000.0 / 180.0`
  - `GCJ2WGS` uses single-step first-order delta subtraction: `wgs = 2 * gcj - wgs2gcj(gcj)`.

---

## 4. `ST_JenksBins` Specification

### 4.1 Function Signatures

- **Array Overloads (`IMMUTABLE STRICT PARALLEL SAFE`; nullable result)**:
  - `st_jenksbins(values T[], breaks integer) -> double precision[]`
  - `st_jenksbins(values T[], breaks integer, invert boolean) -> double precision[]`
  - Supported element types `T`: `double precision`, `real`, `bigint`, `integer`, `smallint`, `numeric`.
- **Aggregate Overloads (`STYPE = internal`)**:
  - `st_jenksbins(value T, breaks integer) -> double precision[]`
  - `st_jenksbins(value T, breaks integer, invert boolean) -> double precision[]`
  - Supported element types `T`: `double precision`, `numeric`.

### 4.2 Classification Semantics

- **NULL & Empty Handling**:
  - SQL `NULL` array inputs, empty arrays, arrays containing only `NULL` elements, or aggregate groups with zero non-`NULL` rows return `NULL`.
  - Non-`NULL` elements are converted to `f64`. `AnyNumeric` uses pgrx's native PostgreSQL `numeric_float8` conversion, not a string round-trip.
- **Validation**:
  - `breaks < 1` raises `ERROR: breaks must be greater than or equal to 1` for evaluated calls (STRICT functions skip NULL arguments).
  - Aggregate calls with `NULL` `breaks` or `NULL` `invert` raise `ERROR: breaks must not be NULL` or `ERROR: ST_JenksBins invert argument must not be NULL`.
  - `NaN` or infinity raises `ERROR: Jenks input must be finite f64, got ...`; numeric overflow raises a conversion error.
  - Aggregate calls where `breaks` or `invert` vary across rows in the same group raise `ERROR: ST_JenksBins aggregate breaks and invert arguments must be constant`.
- **Output Contract**:
  - Let $m$ be the count of distinct finite values (after normalizing `-0.0` to `+0.0`) and $k = \text{breaks}$.
  - If $m \le k$, returns all $m$ sorted distinct values.
  - If $k = 1$, returns the global maximum (or minimum when `invert = true`). A contiguous float64 input needs one validating scan and no sort.
  - If $m > k$, partitions the sorted distinct values into $k$ contiguous non-empty classes minimizing total within-class sum of squared deviations (SSD):
    - When `invert = false` (default): returns the **maximum** value of each class (length $k$, ending with the global maximum).
    - When `invert = true`: returns the **minimum** value of each class (length $k$, starting with the global minimum).
  - Power-of-two scaling and a Chan/Welford fallback reduce overflow and cancellation. When squared distances would underflow in the presence of extreme outliers, `working_range` first removes provable singleton classes and rescales the remaining data. All costs still use double precision.
  - Singleton bound: let $R$ be the largest magnitude among the $m-k+1$ smallest magnitudes. Grouping those values and leaving all others as singletons costs at most $2^{64}R^2$ (the total weight fits in a `u64`). A value with magnitude greater than $2^{96}R$ is more than $2^{43}R$ from any other distinct double by the spacing of binary64. Grouping it with even one such observation would cost more than $2^{85}R^2$. It therefore needs its own class in every optimum. The remaining interval is found by scanning at most $k-1$ endpoints in each direction, without squaring the bounds.
  - Special-case $O(m)$ `k = 2`. For larger class counts, SMAWK finds the minimum for every eighth row of the Monge matrix, then three bounded interpolation passes fill the gaps. Column reduction caches scores in the as-yet unused output row. Only $m-k+1$ reachable states per intermediate class are retained. The compact `u32` split matrix holds at most 64M entries, with $O(m+k(m-k+1))$ cost evaluations. Larger weighted and unweighted inputs use an in-crate $O(m)$-space Hirschberg reconstruction fallback.

---

## 5. Audit Resolution

The original audit described v0.0.8. The following reconciles its claims with
the source and the v0.0.9–v0.1.0 changes. Released migration files are unchanged.

| Finding | Resolution |
| --- | --- |
| 5.1: text overloads depend on caller search_path | Fixed. All three retain their geometry signatures but now use Rust routing and PostGIS OIDs resolved in the extension's owning schema. |
| 5.2: process-lifetime PostGIS OIDs become stale | Fixed. Cache entries are database-keyed and invalidated by procedure, type and namespace syscache callbacks, including the object changes made by extension recreation. Callbacks only increment a generation; lookups occur outside callbacks and cache borrows. Schema renames and same-session extension recreation are regression-covered. |
| 5.3: missing 0.0.1-0.0.6 migration chain | Incorrect. The repository already contains 0.0.2 through 0.0.8 migrations; its initial source version is 0.0.2. No released 0.0.1 schema is established, so no speculative migration is added. |
| 5.4: explicit source CRS overrides input SRID | Intended PostGIS-compatible behavior, now documented and tested even for conflicting input SRIDs. |
| 5.5: differing coordinate mathematics | Native Earth radius 6378137.0 and regex SQL radius 6378245.0 are intentional historical differences. Native transforms guard both GCJ-02 and BD-09 steps with the separated-rectangle `in_china` region check (overseas stays WGS-84). |
| 5.5: regex does not accept signs, integers or exponents | Stale: the existing token regex already accepts these. A separate real defect was found and fixed: preserve Z/M in both POINT and multi-point WKT rewriting. |
| Additional: borrowed input mutation | Fixed. Custom transforms never mutate borrowed datums; borrowed inputs allocate a fresh 4-byte-header output buffer while owned 4-byte intermediates mutate in place. |
| Additional: stale cached geometry bounds | Fixed. Pure-Rust `gserialized::transform_gserialized_in_place` updates cached Cartesian 2D float bounds (outward-rounded via `next_down`/`next_up`, including circular arc extrema) while keeping invariant Z/M bounds intact, and refreshes geodetic/NURBS boxes via `postgis_dropbbox`/`postgis_addbbox`. |
| Additional: parallel-worker XID error during PostGIS lookup | Fixed. `pgrx 0.20`'s `Spi::get_one` executes in read-write mode and failed inside parallel workers (`cannot assign transaction IDs during a parallel operation`). PostGIS schema resolution now reads `pg_extension` directly via read-only `table_open`/`systable_beginscan` with `AccessShareLock`, uniform across PG15-19. |
| Additional: Jenks cancellation / overflow / underflow & outlier splits | Fixed. Exact power-of-two scaling plus Chan/Welford fallback variance oracle handles shifted, extreme-magnitude, and outlier-dominated inputs, and Hirschberg recursion provides $O(m)$-space fallback for both weighted and unweighted large inputs. |
| Additional: PostGIS v2 `G2FLAG_EXTENDED` (`0x10`) & `NURBSCURVE` (`16`) crashes | Fixed. Baseline C bridge checked `0x80` instead of `0x10` and crashed PG19 on `ST_MakeSolid` and PostGIS 3.7 `NURBSCURVE`, and carried an undeclared runtime link to `librttopo.so.1`. Pure-Rust `src/gserialized.rs` supports all 16 PostGIS types and `G2FLAG_EXTENDED = 0x10` with zero `librttopo`/`libgeos` dependency. |
| Additional: EWKB type codes, ISO Z/M/ZM, NURBS, recursion cap | Fixed. `packages/eviltransform/rust/src/ewkb.rs` rejects abstract OGC types `13`/`14`, supports PostGIS types `15`–`17` and `21` (`NURBSCURVE`), supports ISO SQL/MM Z/M/ZM offsets (`+1000/+2000/+3000`), and enforces a recursion depth cap (`128`). |
| Additional: `NaN` ordinate check & border specificity in `in_china` | Fixed. Positive bounds keep `NaN` ordinates outside the region, and the legacy single bounding box is replaced by 568 direct-indexed latitude-band rectangle strips (`packages/eviltransform/rust/src/china_bounds.rs`) covering Mainland China, Hong Kong, Macau, and Taiwan while excluding neighboring countries and overseas regions. Chained `WGS84 <-> BD-09` checks `in_china` once on input to prevent half-shifted edge points. |
| Additional: Jenks aggregate NULL `breaks`/`invert` panic | Fixed. Aggregate `Args` accept `Option<i32>` / `Option<bool>` and raise clean PostgreSQL errors on SQL `NULL`. |

### Upgrade

Install the 0.1.0 shared library and SQL files, then run:

```sql
ALTER EXTENSION pg_eviltransform UPDATE TO '0.1.0';
```

The 0.0.8--0.0.9 migration replaces text-overload bodies in place, preserving
their function OIDs, argument names and dependent objects, and discovers both
extension schemas from PostgreSQL catalogs rather than assuming public. The
0.0.9--0.1.0 migration updates extension metadata in place with identical SQL
signatures and symbol ABI.

Recompute stored custom-transform results from the original source geometries,
refresh affected materialized views, and rebuild expression indexes using these transforms. Library replacement does
not repair old serialized bounding boxes or index entries.

## 6. Performance Decisions

| Original opportunity | Decision |
| --- | --- |
| 6.1: repeated detoasting & FFI boundary overhead | Implemented: uncompressed 1-byte and 4-byte PostgreSQL varlenas (`geometry` and `text`) are inspected inline without calling `pg_detoast_datum`; `ST_EvilTransform` and `float8` `ST_JenksBins` aggregates use direct PostgreSQL V1 C wrappers with panic-free fast paths (cached per-`fn_expr` arg0 validation and `try_fast_point_transform` / `push_no_grow`) and `#[cold]` guarded fallbacks; allocations use non-longjmp `palloc_extended(..., MCXT_ALLOC_NO_OOM)` / `pfree`; and `from_proj` custom aliases route directly without `ST_SetSRID` Fmgr calls. |
| 6.2: PostgreSQL allocators / direct GSERIALIZED mutation | Implemented across all 16 PostGIS `GSERIALIZED` v1/v2 geometry types in pure Rust (`src/gserialized.rs`), eliminating `librttopo` deserialization, `malloc`/`free`, and C bridge overhead. |
| 6.2: generic point iterator overhead | Replaced with contiguous coordinate-block loops using 2-wide SIMD (`apply_pair` via `aarch64` NEON / `x86_64` SSE2) and inline bounding-box tracking. |
| 6.3: cache initialized FmgrInfo | Implemented via per-call-site `CallSiteCache` in `fcinfo->flinfo->fn_extra` (allocated in `fn_mcxt`, keyed on `(MyDatabaseId, CATALOG_GENERATION)`, zeroed on syscache invalidation) and a compile-time `offset_of!`-verified stack `LocalFcinfo3`. Eliminates per-row `fmgr_info`/`palloc0`/`pfree` and lets PostGIS retain `PROJSRSCache` across rows. |
| 6.4: two-stage intermediate geometries | Implemented: `OwnedDatum` / `ReadyGeometry` mutate owned 4-byte intermediates in place and release owned varlenas via `pfree`, with input/output alias checks; custom-to-WGS84-to-PostGIS point chaining stages intermediate WGS84 points in an 8-byte-aligned stack buffer (`StackPointBuffer`) to avoid heap `palloc`/`pfree`. |
| 6.5: fast trig, multiple-angle identities & SIMD | Implemented in `packages/eviltransform/rust/src/coord.rs`: full-precision range-reduced `sincospi_x2` polynomials, multiple-angle identities, 45°-centered `sincos_lat_china`, small-angle polar rotation for `gcj2bd`/`bd2gcj` (avoiding `atan2` and outer `sin`/`cos`), and portable `F64x2` SIMD (`aarch64` NEON / `x86_64` SSE2) verified to `< 1e-13` degrees against `libm`. |
| 6.6: eager array Vec & aggregate context switching | Implemented: non-generic `JenksCollector`, a contiguous `f64` fast path (`breaks_from_f64_slice`) with a bounded histogram for dense integers, sampled hash compression for large duplicate-heavy inputs, and direct radix sorting otherwise. Streaming `float8` aggregates use open-addressing `JenksCounts` with panic-free `push_no_grow` and an `Aggregate::in_memory_context` fast path skipping per-row `AggCheckCallContext` once state is allocated. |
| 6.6: numeric string round-trip | Already optimized in v0.0.8: `f64::try_from(AnyNumeric)` calls `numeric_float8` in `pgrx 0.20.x`. |
| 6.6: Jenks DP allocations | Implemented: interleaved `Prefix` array (`{weight, sum, sum_sq}`), lazy `ChanSegTree` fallback, compact `u32` split matrix, single scan for `k = 1` on contiguous float64 input, $O(m)$ `k = 2`, hybrid SMAWK DP with $O(m)$ final row, and in-crate $O(m)$-space Hirschberg fallback beyond 64M entries. |
| 6.6: alternate hashing / sorting | Implemented with an in-crate open-addressing `JenksCounts` (randomly seeded SplitMix64, `-0.0` empty sentinel) and 8-bit LSD radix sort. |
| 6.7: package size reduction | Implemented: removed `librttopo`/`libgeos`/`cc`/`natural-breaks`; release packaging rebuilds runtime `.so` with `pgrx/no-schema-generation` and `-Wl,--gc-sections`, strips unneeded symbols (`strip --strip-unneeded`), and compresses DEBs/RPMs with `xz` (`-z9`). |
| 6.6: parallel aggregation | Deferred as a separate feature. Requires combine/serialization contracts, cross-worker argument validation and error/lifecycle tests, not merely PARALLEL SAFE. Existing aggregate signatures are unchanged. |

Builds retain generic CPU targets, Rust `opt-level=3`, fat LTO, and `panic = "unwind"`. No
native-CPU, fast-math, unsafe-postgres or installation-privilege changes are made.

## 7. Regression Coverage

- pgrx tests: POINT/LINESTRING in 2D/Z/M/ZM, collection fallback, transformed
  bounding-box containment, Z/M preservation, explicit source override, empty
  geometries, toasted inputs, identity result lifetime, parallel-worker execution
  across all four overloads, polygons/collections/curves/boxed points, Jenks
  numerical stability, non-null scalar arrays, and aggregate NULL argument errors.
- `tests/catalog_lifecycle.sql`: separate extension schemas, restricted caller
  search_path, parallel workers under restricted `search_path`, serialized 2D/ND
  box predicates, prepared call-site cache invalidation across schema rename,
  same-backend PostGIS recreation (including text overloads), and regex Z/M.
  Run it in a disposable database; CI runs it on PostgreSQL 15-19 / amd64-arm64.
- Existing core tests retain coordinate reference cases and known Jenks clusters.
  Core tests also cover `NaN` ordinate guards and shifted/extreme-range Jenks stability.

Raw benchmark output and machine-specific intermediate files remain local.
The [2026-11-22 spec-audit report](benchmarks/2026-11-22-spec-audit.md) and
[2026-11-24 `pgrx 0.20.1` report](benchmarks/2026-11-24-pgrx-0.20.1.md) record
the measured progression across these changes.

Initial verification on 2026-11-22 passed on Linux ARM64: 32 tests per PostgreSQL
major (15.20, 16.16, 17.12, 18.7, 19.0), the full catalog/cached-box fixture on
all five versions, 13 standalone core tests, and all five DEB builds. Package
inspection verified architecture, version and migration contents. A real
published-0.0.8-to-0.0.9 upgrade preserved function OIDs and a dependent view.
Native amd64/arm64 coverage is provided by the PostgreSQL 15-19 CI matrix;
the local measurements above describe ARM64 only. Consult the PR checks for
the final commit's CI result.

The subsequent traversal optimization reran all 32 tests and the catalog/cached-box
fixture on each of the five PostgreSQL versions. An additional 358-case matrix
preserved EWKB results, input ownership and applicable cached-box predicates.
Two independent 20-pair benchmark batches showed 6.6-7.4% lower composed-query
medians and 11.8-12.3% lower toasted-line medians versus the correct baseline.

Verification on 2026-11-24 with `pgrx 0.20.1` passed on Linux ARM64: 15 core Rust
tests, 39 release `pgrx` tests and `tests/catalog_lifecycle.sql` on PG19.0 GA,
real published `0.0.8 -> 0.0.9` DEB upgrade preserving OIDs and views, and all
five PG15-19 ARM64 DEB builds. Paired PG19.0 GA benchmarks against `pgrx 0.20.0`
(`67ca2f2`) matched EWKB and Jenks outputs byte-for-byte while reducing medians by
25.0% on direct points, 22.4% on composed `4326 -> BD09 -> 3857`, 19.1% on
standard `4326 -> 3857` delegation, 9.2% on toasted lines, 12.8% on polygons,
14.8% on duplicate-heavy Jenks arrays, 8.2% on Jenks aggregates, and 59.1% on
10k unique Jenks arrays. Consult the PR checks for the full PG15-19 amd64/arm64
CI matrix result.
