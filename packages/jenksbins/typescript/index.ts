import { load } from "../../wasm";

const { wasm, stage, read } = load<{
  classify(classes: number, invert: boolean): number;
}>();

export function jenksBins(
  values: Float64Array | readonly number[],
  classes: number,
  invert = false,
): number[] {
  if (!Number.isInteger(classes) || classes < 1 || classes > 0x7fffffff) {
    throw new RangeError("classes must be a positive 32-bit integer");
  }
  if (typeof invert !== "boolean") throw new TypeError("invert must be a boolean");
  const { pointer } = stage(values);
  const count = wasm.classify(classes, invert);
  if (count === -1) throw new RangeError("Jenks input must be finite");
  if (count < 0) throw new Error("Jenks classification failed");
  return Array.from(read(pointer, count));
}
