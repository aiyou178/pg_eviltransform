import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { performance } from "node:perf_hooks";
import { transformWGS84ToGCJ02 } from "@isvend/coord-transform";
import { initSync, ckmeans_wasm, roundbreaks_wasm } from "@urschrei/ckmeans";
import { batchWgs84ToGcj02 } from "wasm-spatial-core/node";
import { ckmeans } from "simple-statistics";
import lowerEdges from "ckmeans";
import { wgs84togcj02 } from "coordtransform";
import legacy from "eviltransform";
import gcoord from "gcoord";
import { wgs2gcj, transform } from "eviltransform-fast";
import { jenksBins } from "jenksbins";

const require = createRequire(import.meta.url);
initSync({ module: readFileSync(require.resolve("@urschrei/ckmeans/ckmeans_bg.wasm")) });

function numbers(count) {
  let state = 42;
  return Float64Array.from({ length: count }, () => {
    state = (Math.imul(1664525, state) + 1013904223) >>> 0;
    return state / 4294967296;
  });
}

function measure(workload, name, run) {
  for (let index = 0; index < 3; index++) run();
  const times = [];
  for (let index = 0; index < 11; index++) {
    const start = performance.now();
    const result = run();
    times.push(performance.now() - start);
    assert.ok(result.length > 0);
  }
  times.sort((left, right) => left - right);
  console.log([workload, name, times[5].toFixed(6)].join("\t"));
}

const data = numbers(100_000).map((value, index) =>
  index % 2 ? 102 + 14 * value : 26 + 13 * value);
const xy = data.map((_, index) => data[index ^ 1]);

function scalar() {
  const output = new Float64Array(data.length);
  for (let index = 0; index < data.length; index += 2) {
    const [lat, lng] = wgs2gcj(data[index], data[index + 1]);
    output[index] = lat;
    output[index + 1] = lng;
  }
  return output;
}

function original() {
  const output = new Float64Array(data.length);
  for (let index = 0; index < data.length; index += 2) {
    const result = legacy.wgs2gcj(data[index], data[index + 1]);
    output[index] = result.lat;
    output[index + 1] = result.lng;
  }
  return output;
}

function coords() {
  const output = new Float64Array(data.length);
  for (let index = 0; index < data.length; index += 2) {
    const [lng, lat] = wgs84togcj02(data[index + 1], data[index]);
    output[index] = lat;
    output[index + 1] = lng;
  }
  return output;
}

function isvend() {
  const output = new Float64Array(data.length);
  for (let index = 0; index < data.length; index += 2) {
    const [lng, lat] = transformWGS84ToGCJ02(data[index + 1], data[index]);
    output[index] = lat;
    output[index + 1] = lng;
  }
  return output;
}

function gcoords() {
  const output = new Float64Array(data.length);
  for (let index = 0; index < data.length; index += 2) {
    const xy = [data[index + 1], data[index]];
    const [lng, lat] = gcoord.transform(xy, gcoord.WGS84, gcoord.GCJ02);
    output[index] = lat;
    output[index + 1] = lng;
  }
  return output;
}

const batch = () => transform(data, "wgs2gcj");
const spatial = () => batchWgs84ToGcj02(xy);
const reference = batch();
const spatialResult = spatial();
assert.equal(spatialResult.length, reference.length);
assert.ok(reference.every((value, index) => Math.abs(value - spatialResult[index ^ 1]) < 2e-7));
for (const run of [scalar, original, coords, gcoords, isvend]) {
  const result = run();
  assert.equal(result.length, reference.length);
  assert.ok(result.every((value, index) => Math.abs(value - reference[index]) < 2e-7));
}
measure("batch", "ours", batch);
measure("batch", "wasm-spatial-core", spatial);
measure("batch", "@isvend/coord-transform", isvend);
measure("batch", "eviltransform", original);
measure("batch", "coordtransform", coords);
measure("batch", "gcoord", gcoords);
measure("scalar", "ours", scalar);
measure("scalar", "@isvend/coord-transform", isvend);
measure("scalar", "eviltransform", original);
measure("scalar", "coordtransform", coords);
measure("scalar", "gcoord", gcoords);

for (const workload of ["unique", "repeated", "fractional"]) {
  const values = numbers(10_000).map((value) => {
    const level = Math.floor(value * 128);
    if (workload === "unique") return value * 1000;
    return workload === "repeated" ? level : level * level / 13;
  });
  const array = Array.from(values);
  const ours = () => jenksBins(values, 7);
  const wasm = () => ckmeans_wasm(values, 7);
  const rounded = () => roundbreaks_wasm(values, 7);
  const simple = () => ckmeans(array, 7);
  const lower = () => lowerEdges(array, 7);
  assert.deepEqual(ours(), wasm().map((group) => group.at(-1)));
  const maxima = Array.from(rounded(), (cut) => Math.max(...values.filter((value) => value < cut)));
  assert.deepEqual(ours().slice(0, -1), maxima);
  assert.deepEqual(ours(), simple().map((group) => group.at(-1)));
  assert.deepEqual(jenksBins(values, 7, true), lower());
  measure(workload, "ours", ours);
  measure(workload, "@urschrei/ckmeans", wasm);
  measure(workload, "@urschrei/ckmeans.roundbreaks", rounded);
  measure(workload, "simple-statistics", simple);
  measure(workload, "ckmeans", lower);
}
