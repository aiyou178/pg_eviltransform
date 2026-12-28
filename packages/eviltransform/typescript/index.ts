import { load } from "../../wasm";

const kinds = ["wgs2gcj", "gcj2wgs", "gcj2bd", "bd2gcj", "wgs2bd", "bd2wgs"] as const;
export type TransformKind = (typeof kinds)[number];
export type Point = [lat: number, lng: number];

const { wasm, stage, read } = load<{
  in_china(lat: number, lng: number): number;
  point(kind: number, lat: number, lng: number): number;
  longitude(): number;
  batch(kind: number): void;
}>();

function checkPoint(lat: number, lng: number) {
  if (typeof lat !== "number" || typeof lng !== "number") {
    throw new TypeError("expected numeric latitude and longitude");
  }
}

export function inChina(lat: number, lng: number): boolean {
  checkPoint(lat, lng);
  return Boolean(wasm.in_china(lat, lng));
}

function scalar(kind: number) {
  return (lat: number, lng: number): Point => {
    checkPoint(lat, lng);
    return [wasm.point(kind, lat, lng), wasm.longitude()];
  };
}

export const wgs2gcj = scalar(0);
export const gcj2wgs = scalar(1);
export const gcj2bd = scalar(2);
export const bd2gcj = scalar(3);
export const wgs2bd = scalar(4);
export const bd2wgs = scalar(5);

function convert(points: Float64Array | readonly number[], kind: TransformKind) {
  const code = kinds.indexOf(kind);
  if (code < 0) throw new RangeError("unknown transform");
  const { pointer, length } = stage(points, true);
  wasm.batch(code);
  return read(pointer, length);
}

export function transform(points: Float64Array | readonly number[], kind: TransformKind): Float64Array {
  return convert(points, kind).slice();
}

export function transformInPlace(points: Float64Array, kind: TransformKind): void {
  if (!(points instanceof Float64Array)) throw new TypeError("expected Float64Array");
  Float64Array.prototype.set.call(points, convert(points, kind));
}
