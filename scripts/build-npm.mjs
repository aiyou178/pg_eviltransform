import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { build } from "esbuild";

const name = process.argv[2];
const root = fileURLToPath(new URL("../", import.meta.url));
const target = resolve(root, process.env.CARGO_TARGET_DIR ?? "target");
const triple = "wasm32-unknown-unknown";
execFileSync("cargo", [
  "build", "--locked", "--release", "--target", triple, "-p", name + "-wasm",
], {
  cwd: root,
  stdio: "inherit",
  env: {
    ...process.env,
    CARGO_TARGET_DIR: target,
    CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS: "-Ctarget-feature=+simd128 -Cstrip=symbols",
  },
});

const declarations = resolve(target, "declarations");
execFileSync(process.execPath, [
  resolve(root, "node_modules/typescript/bin/tsc"), "--strict", "--target", "ES2022",
  "--module", "esnext", "--moduleResolution", "bundler", "--declaration", "--emitDeclarationOnly",
  "--rootDir", "../..", "--outDir", declarations, "index.ts",
], { stdio: "inherit" });

const wasm = readFileSync(resolve(target, triple, "release", name + "_wasm.wasm"));
mkdirSync("dist", { recursive: true });
copyFileSync(resolve(root, "LICENSE"), "dist/LICENSE");
for (const [format, suffix] of [["esm", "js"], ["cjs", "cjs"]]) {
  await build({
    entryPoints: ["index.ts"],
    outfile: "dist/index." + suffix,
    format,
    bundle: true,
    target: "es2022",
    minify: true,
    define: { WASM_BASE64: JSON.stringify(wasm.toString("base64")) },
  });
  copyFileSync(resolve(declarations, name, "typescript/index.d.ts"),
    format === "esm" ? "dist/index.d.ts" : "dist/index.d.cts");
}
