import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import test from "node:test";
import * as geo from "eviltransform-fast";
import { jenksBins } from "jenksbins";

const require = createRequire(import.meta.url);
const fixtures = JSON.parse(readFileSync(new URL("fixtures.json", import.meta.url)));

function compare(actual, expected) {
  assert.equal(actual.length, expected.length);
  for (const [index, value] of expected.entries()) {
    assert.ok(Math.abs(actual[index] - value) < 1e-12, actual[index] + " vs " + value);
  }
}

test("scalar, copy and in-place results agree with reference points", () => {
  for (const [kind, expected] of Object.entries(fixtures.expected)) {
    const points = fixtures.points.flat();
    const typed = new Float64Array(points);
    const converted = geo.transform(typed, kind);
    assert.deepEqual(Array.from(typed), points);
    compare(converted, expected.flat());
    geo.transformInPlace(typed, kind);
    compare(typed, expected.flat());
    compare(geo.transform(points, kind), expected.flat());
    for (const [index, point] of fixtures.points.entries()) {
      compare(geo[kind](...point), expected[index]);
    }
    assert.deepEqual(geo.transform([], kind), new Float64Array());
  }
});

test("preserves mask, non-finite partners and previously returned buffers", () => {
  for (const point of fixtures.points.slice(0, 4)) assert.equal(geo.inChina(...point), true);
  assert.equal(geo.inChina(37.5665, 126.978), false);
  const special = [NaN, 105, 35, Infinity];
  const result = geo.transform(special, "wgs2gcj");
  const large = new Float64Array(200_000);
  large.set([35, 105], large.length - 2);
  geo.transformInPlace(large, "wgs2gcj");
  compare(large.slice(-2), geo.wgs2gcj(35, 105));
  assert.deepEqual(Array.from(result), special);
});

test("invalid coordinate arguments fail before mutation", () => {
  const odd = new Float64Array([20, 110, 40]);
  assert.throws(() => geo.transformInPlace(odd, "wgs2bd"), RangeError);
  assert.throws(() => geo.transform([], "bad"), RangeError);
  assert.throws(() => geo.transformInPlace([1, 2], "wgs2bd"), TypeError);
  assert.throws(() => geo.wgs2gcj("35", 105), TypeError);
  assert.throws(() => geo.inChina(null, 105), TypeError);
  assert.throws(() => geo.transform([[35, 105], [34, 104]], "gcj2bd"), TypeError);
  assert.throws(() => geo.transform([35, undefined], "wgs2gcj"), TypeError);
  assert.deepEqual(Array.from(odd), [20, 110, 40]);
});

test("batch inputs cannot retain a view of the reusable Wasm buffer", () => {
  class Points extends Float64Array {
    set() {
      assert.fail("subclass methods must not receive shared storage");
    }
  }
  const points = new Points([35, 105]);
  geo.transformInPlace(points, "wgs2bd");
  compare(points, geo.wgs2bd(35, 105));
  const reentrant = [35, 105];
  Object.defineProperty(reentrant, 0, {
    get() {
      geo.transform(new Float64Array(400_000), "gcj2bd");
      return 35;
    },
  });
  compare(geo.transform(reentrant, "wgs2bd"), points);
});

test("weighted edges, empty input, large batches and validation", () => {
  for (const { values, classes, upper, lower } of fixtures.bins) {
    const typed = new Float64Array(values);
    assert.deepEqual(jenksBins(values, classes), upper);
    assert.deepEqual(jenksBins(typed, classes, true), lower);
    assert.deepEqual(Array.from(typed), values);
  }
  const values = Float64Array.from({ length: 100_000 }, (_, index) => [1, 2, 10, 11][index % 4]);
  assert.deepEqual(jenksBins(values, 2), [2, 11]);
  for (const count of [0, -1, 2.5, NaN, Infinity, 2 ** 31]) {
    assert.throws(() => jenksBins([], count), RangeError);
  }
  for (const invalid of [NaN, Infinity, -Infinity]) {
    assert.throws(() => jenksBins([1, invalid], 2), RangeError);
  }
  assert.throws(() => jenksBins([1], 1, "false"), TypeError);
  for (const invalid of [[null], ["1"], Array(2), "123", {}]) {
    assert.throws(() => jenksBins(invalid, 2), TypeError);
  }
});

test("CommonJS exposes the same functions", () => {
  compare(require("eviltransform-fast").wgs2bd(...fixtures.points[0]), fixtures.expected.wgs2bd[0]);
  assert.deepEqual(require("jenksbins").jenksBins([2, 1], 1), [2]);
});
