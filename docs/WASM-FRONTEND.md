# Zero-npm Rust WebAssembly Frontend (`apps/web-wasm`)

For security-focused operators who do not want Node.js, `npm`, or JavaScript package trees on their build or production hosts, Kanbrix ships a **pure Rust WebAssembly frontend** in [`apps/web-wasm/`](../apps/web-wasm/).

## Design Principles

- **Zero `npm` packages and zero `node_modules`** — no `package.json`, no bundler, no transpiler.
- **Zero external Rust crates** — [`apps/web-wasm/Cargo.toml`](../apps/web-wasm/Cargo.toml) has an empty `[dependencies]` section, so the entire UI compiles offline using only `rustc` + `wasm32-unknown-unknown`.
- **Single-binary deployment option** — `kanbrix-api` natively serves the built WASM directory whenever `FRONTEND_STATIC_DIR` is set, removing both Node.js and Nginx if desired.
- **Strict CSP & XSS defense** — Every rendered field is escaped in Rust (`html::escape_html`), and `index.html` enforces `default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'` with zero inline scripts or external CDNs.

## Included Capabilities vs. Full React UI (`apps/web`)

| Capability | `apps/web-wasm` (Pure Rust WASM) | `apps/web` (React + TS) |
| --- | :---: | :---: |
| Build dependencies | **Rust (`wasm32-unknown-unknown`) only** | Node.js 24 + npm |
| Auth (Sign in / Register / Logout) | Yes | Yes |
| Workspaces & Projects | Yes | Yes |
| Kanban Board (WIP limits, filter, drag-and-drop) | Yes | Yes |
| Issue Details, Editing & Comments | Yes | Yes |
| Backlog & Sprints (create, start, complete) | Yes | Yes |
| Project Docs (view & create) | Yes | Yes (with Tiptap + Mermaid) |
| System, DB Backend & Cache Diagnostics | Yes | Yes |
| Code Browser, PR Diff Review, CI Logs, Charts | Use `apps/web` or API/CLI | Yes |

## Building & Running (No Docker, No npm)

```sh
# 1. Build the WebAssembly binary + static shell into apps/web-wasm/dist/
./scripts/build-wasm-web.sh

# 2. Serve directly from kanbrix-api on http://localhost:8080
FRONTEND_STATIC_DIR="$(pwd)/apps/web-wasm/dist" ./target/release/kanbrix-api
```

## Testing

```sh
# Pure Rust workflow tests (auth, board rendering, XSS escaping, move issue, system status)
cargo test --manifest-path apps/web-wasm/Cargo.toml

# Shell, CSP, zero-npm, zero-crate, and FFI ABI verification
node apps/web-wasm/tests/verify-wasm-shell.mjs
```
