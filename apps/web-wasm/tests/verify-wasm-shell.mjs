#!/usr/bin/env node
/**
 * Verifies the zero-npm Kanbrix WebAssembly frontend shell, CSP hygiene,
 * Cargo.toml zero-dependency invariant, and FFI symbol contract between
 * Rust (apps/web-wasm/src/lib.rs) and the browser loader (static/wasm-host.js).
 */
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const wasmDir = path.resolve(__dirname, "..");

const cargoToml = fs.readFileSync(path.join(wasmDir, "Cargo.toml"), "utf8");
const libRs = fs.readFileSync(path.join(wasmDir, "src", "lib.rs"), "utf8");
const indexHtml = fs.readFileSync(path.join(wasmDir, "static", "index.html"), "utf8");
const hostJs = fs.readFileSync(path.join(wasmDir, "static", "wasm-host.js"), "utf8");
const stylesCss = fs.readFileSync(path.join(wasmDir, "static", "styles.css"), "utf8");

// 1. Verify zero npm / package.json files exist in apps/web-wasm
assert.ok(!fs.existsSync(path.join(wasmDir, "package.json")), "apps/web-wasm must not depend on package.json/npm");
assert.ok(!fs.existsSync(path.join(wasmDir, "node_modules")), "apps/web-wasm must not contain node_modules");

// 2. Verify Cargo.toml has zero external crate dependencies
const depsSection = cargoToml.split("[dependencies]")[1]?.split("[")[0] ?? "";
const nonCommentDeps = depsSection
  .split("\n")
  .map((l) => l.trim())
  .filter((l) => l.length > 0 && !l.startsWith("#"));
assert.equal(nonCommentDeps.length, 0, `Expected 0 external crates in Cargo.toml, found: ${nonCommentDeps.join(", ")}`);

// 3. Verify strict CSP and zero external CDN links in index.html
assert.ok(indexHtml.includes("wasm-unsafe-eval"), "index.html must include wasm-unsafe-eval CSP directive");
assert.ok(!/https?:\/\//i.test(indexHtml), "index.html must not reference external CDNs");
assert.ok(!/<script[^>]*>[^<]+<\/script>/i.test(indexHtml), "index.html must not use inline scripts");

// 4. Verify every WASM export called by wasm-host.js exists in src/lib.rs
const expectedExports = [
  "kbx_alloc",
  "kbx_dealloc",
  "kbx_result_ptr",
  "kbx_result_len",
  "kbx_init",
  "kbx_set_input",
  "kbx_handle_action",
  "kbx_handle_http_response",
];
for (const sym of expectedExports) {
  assert.ok(libRs.includes(`pub extern "C" fn ${sym}`), `Missing Rust FFI export ${sym}`);
  assert.ok(hostJs.includes(`wasm.${sym}`), `wasm-host.js does not reference ${sym}`);
}

// 5. Verify both dark and light CSS themes exist
assert.ok(stylesCss.includes('[data-theme="dark"]'), "Missing dark theme CSS tokens");
assert.ok(stylesCss.includes('[data-theme="light"]'), "Missing light theme CSS tokens");

// 6. Verify stale-response cancellation and IME/debounced search handling
assert.ok(hostJs.includes("AbortController"), "wasm-host.js must cancel superseded GET requests");
assert.ok(hostJs.includes("compositionstart"), "wasm-host.js must respect IME composition");
assert.ok(libRs.includes("is_stale_response"), "src/lib.rs must guard against out-of-order HTTP responses");

console.log("PASS: Zero-npm Rust WebAssembly frontend verified (0 npm packages, 0 external crates, strict CSP, FFI ABI aligned).");
