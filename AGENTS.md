# Polaris Project Notes

Repository-wide engineering conventions for contributors and coding agents.

## Compatibility Policy

Polaris is in active pre-1.0 development. Implement only the current interfaces, configuration schemas, and data formats. Remove historical-version compatibility code—do not add migrations, legacy aliases, dual-format readers, or old-version fallbacks. Update clients and server together whenever protocol or schema contracts change.

## Product Participation Principle

Users can participate throughout a task or leave the entire run to Polaris. Memory extraction, revision, conflict handling, and maintenance run autonomously without approval queues. Keep inspection, editing, undo, restoration, and per-task opt-out available; defaults must work without manual setup.

## Build & Verification

Requirements: Rust 1.88+ and Node.js.

```sh
./scripts/build-web.sh
cargo test --workspace --locked
python3 scripts/check-plugin-boundaries.py
for manifest in plugins/*/Cargo.toml; do
  cargo test --manifest-path "$manifest" --locked --all-features
done
npm run --prefix web/polaris-app check
```

Build desktop binaries and optional plugins:

```sh
./scripts/build-web.sh
cargo build --release --locked --bin polaris-ui --bin polaris-server
./scripts/build-plugins.sh <plugin-dir>
```

> Always run `./scripts/build-web.sh` before building `polaris-ui` so `crates/polaris-web/web/` contains up-to-date assets.

## Frontend UI Conciseness

Keep `web/polaris-app/src/` visually quiet. Avoid redundant labels, duplicate titles/entry points, default-state text pills (such as `Active`, `Done`, `Replied`, `Enabled`), and permanent explanatory paragraphs.

- **Default states stay silent**: reserve high-contrast badges or short text for abnormal, blocked, waiting, or conflict states.
- **Unified status dots**: pulsing blue = running, green = online/done/enabled, amber = paused/waiting/tentative, red = failed/conflict/danger, gray/dashed/slash = off/archived/disconnected.
- **Single-purpose icons**: `User` (member DM), `BrainCircuit` (memory), `Users` (team/all-roles), `Activity` (run details), `ShieldCheck` (QA), `FolderOpen` (workspace), `Trash2` (delete/uninstall), `RotateCcw` (retry/restore).
- **L0 → L1 → L2 progressive disclosure**: minimal L0 chrome with inline unit suffixes; L1 hover/focus tooltips (including shortcuts), hover-reveal secondary actions, and `InfoHint` (`ⓘ`) popovers; L2 contextual inputs and warnings only when triggered.
- **Clarity & accessibility**: keep concise text for irreversible impact boundaries, diagnostics/recovery actions, entity/verdict names, and core setting labels. Preserve full `aria-label`s, keyboard focus rings, and `@media (hover: none)` reachability for all icon-only or hover-revealed controls.

## Frontend Preview Workflow

Reuse real Svelte components via the built-in preview scaffold instead of hand-writing mock HTML prototypes or throwaway screenshot scripts:

- **Interactive dev preview (HMR, no server needed)**: `npm run --prefix web/polaris-app preview:dev` (supports `?scene=launchpad|workspace|archive|memory|todos|settings&theme=dark|light&tab=execution&bar=0`).
- **Self-contained HTML preview bundle**: `POLARIS_PREVIEW_OUT=<output-dir> npm run --prefix web/polaris-app preview:bundle` emits a single zero-external-link `polaris-preview.html` (transpiling `plugins/artifact-preview/web/client.ts` without touching `crates/polaris-web/web/`). Relative paths resolve from the caller's working directory. Open directly in a browser to test nested attachment previews; inside Polaris, the host's stricter attachment sandbox still runs the interactive UI without loading a nested preview plugin.
- **Multi-scene PNG screenshots**: `npm run --prefix web/polaris-app preview:snap -- --scenes workspace,settings --themes dark,light --viewports desktop,mobile --out <output-dir>` (pass `--bundle <path/to/polaris-preview.html>` to skip rebuilding).
- Extend `web/polaris-app/src/preview/scenes.ts` when adding new core views so preview and tests share one source of mock state.
