# Kanbrix WebAssembly Frontend (`apps/web-wasm`)

A **zero-npm, zero-`node_modules`, zero-external-crate** Rust WebAssembly frontend for security-focused operators who want to run Kanbrix without installing Node.js or JavaScript package trees.

## Highlights

- **Zero npm packages & zero crates.io dependencies** — `Cargo.toml` has an empty `[dependencies]` section, so the entire UI builds completely offline using only `rustc` + `wasm32-unknown-unknown`.
- **Single-binary deployment option** — Point `FRONTEND_STATIC_DIR=/opt/kanbrix/web-wasm` at the built `dist/` folder and `kanbrix-api` serves both `/api/v1/*` and the WASM UI directly (no Node.js, no Nginx required).
- **Strict Content Security Policy** — Zero inline `<script>` or `<style>` blocks (`script-src 'self' 'wasm-unsafe-eval'`).
- **Included views** — Sign in / Register, Workspace & Project switcher, Kanban Board with drag-and-drop & WIP limits, Issue Detail & Comments, Backlog & Sprints, Project Docs, and live System & Cache Status.

## Build & Run (No Docker, No npm)

```sh
./scripts/build-wasm-web.sh
FRONTEND_STATIC_DIR="$(pwd)/apps/web-wasm/dist" cargo run --manifest-path apps/api/Cargo.toml
```

Then open `http://localhost:8080`.

## Unit Tests

```sh
cargo test --manifest-path apps/web-wasm/Cargo.toml
node apps/web-wasm/tests/verify-wasm-shell.mjs
```
