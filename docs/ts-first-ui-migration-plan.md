# TS-first UI migration plan

## Goal

Replace the Slint-rendered web and desktop UI with one DOM UI written in
TypeScript. The Rust server remains the only source of truth; every client keeps
using the existing Polaris protocol over WebSocket or WebRTC.

The desktop shell is an implementation detail. Tauri can host the same DOM UI
and auto-start `polaris-server`, but the UI must not depend on Tauri commands
for application state.

## Constraints

- Do not bundle CJK fonts. Chinese text must render through browser/WebView
  system font fallback.
- Do not use icon fonts. Icons must be SVG components.
- Do not ask users to set environment variables or install extra runtime pieces
  before opening the app.
- Keep the client/server split: `polaris-server` owns store, runtime,
  orchestrator, providers, and task state.
- Keep hosted web deployable as static files on Cloudflare Pages.
- Keep desktop startup automatic: launch the UI, start/connect to local
  `polaris-server`, then render the same frontend bundle.

## Target architecture

```text
crates/polaris-core       Rust domain types
crates/polaris-protocol   Rust serde protocol + generated TS bindings
crates/polaris-server     Rust HTTP/WS/WebRTC server, source of truth
web/polaris-app           Svelte/Vite/TypeScript DOM UI
crates/polaris-ui         Desktop shell that starts server and hosts the DOM UI
```

The frontend owns only view state:

- selected task
- optimistic form state
- connection profile state
- last-seen event sequence per task

All durable state continues to flow through `Command` and `ServerEvent`.

## Migration steps

1. Add generated TypeScript protocol bindings.
   - Use `ts-rs` derives in `polaris-protocol`.
   - Generate bindings into `web/polaris-app/src/lib/protocol/generated/`.
   - Keep serde tags and rename rules as the canonical wire contract.

2. Add a Svelte/Vite workspace.
   - Build one static app under `web/polaris-app/dist`.
   - Implement a protocol client that encodes/decodes `Frame<Command>` and
     `Frame<ServerEvent>`.
   - Support both normal WebSocket and hosted WebRTC direct connection.

3. Rebuild the app UI as DOM.
   - Tasks view: start/stop task, task history, event stream, decisions,
     completion/approval alerts.
   - Providers view: list, create/update/delete provider, save API key.
   - Settings view: role bindings, defaults, sandbox settings.
   - Use CSS system font stacks and SVG icons.

4. Replace the web build path.
   - `scripts/build-web.sh` builds the Svelte bundle and pre-compresses static
     assets.
   - Cloudflare Pages workflow uploads the new static output.
   - Remove Slint wasm-specific verification from the new web path.

5. Convert the desktop app into a shell.
   - Keep `polaris-ui` as the binary users run.
   - Start or connect to local `polaris-server` exactly as today.
   - Host the same built DOM app in a native WebView.
   - Inject only bootstrap connection information; all app state still goes
     through the server protocol.

6. Retire Slint artifacts after parity.
   - Remove `.slint`, Slint build scripts, wasm client UI glue, and generated
     wasm web artifacts once the DOM UI covers the same workflows.

## Verification

- `cargo check --workspace`
- `cargo test --workspace`
- `npm run --prefix web/polaris-app check`
- `npm run --prefix web/polaris-app build`
- `scripts/build-web.sh`
- Browser screenshot checks for Chinese text and SVG icons.
- Desktop smoke test: `cargo run -p polaris-ui` opens the DOM UI and connects to
  the spawned local server.

## Commit boundaries

- Plan document
- Protocol TS bindings
- Svelte app skeleton and build pipeline
- Protocol transport/client
- Main DOM UI workflows
- Web deployment switch
- Desktop shell switch
- Slint removal and cleanup
- Formatting/test fixes
