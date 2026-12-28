declare const WASM_BASE64: string;

interface Runtime {
  memory: WebAssembly.Memory;
  resize(length: number): number;
}

export function load<Exports>() {
  const bytes = Uint8Array.from(atob(WASM_BASE64), (char) => char.charCodeAt(0));
  const instance = new WebAssembly.Instance(new WebAssembly.Module(bytes));
  const wasm = instance.exports as unknown as Runtime & Exports;

  function stage(values: Float64Array | readonly number[], pairs = false) {
    if (!(values instanceof Float64Array) && !Array.isArray(values)) {
      throw new TypeError("expected a number array or Float64Array");
    }
    const length = values.length;
    if (pairs && length % 2 !== 0) throw new RangeError("expected latitude/longitude pairs");
    if (length > 0x0fffffff) throw new RangeError("input exceeds Wasm capacity");
    let input: Float64Array;
    if (values instanceof Float64Array) {
      input = values;
    } else {
      input = new Float64Array(length);
      for (let index = 0; index < length; index++) {
        const value = values[index];
        if (typeof value !== "number") throw new TypeError("expected numeric elements");
        input[index] = value;
      }
    }
    const pointer = wasm.resize(length) >>> 0;
    if (!pointer) throw new RangeError("unable to allocate Wasm buffer");
    new Float64Array(wasm.memory.buffer, pointer, length).set(input);
    return { pointer, length };
  }

  function read(pointer: number, length: number): Float64Array {
    return new Float64Array(wasm.memory.buffer, pointer, length);
  }

  return { wasm, stage, read };
}
