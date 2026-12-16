# Polaris Project Notes

## Development stage

Polaris is in personal development. Implement only the current interfaces, configuration and data formats. Remove historical-version compatibility code; do not add migrations, legacy aliases, dual-format readers or old-version fallbacks. Update clients and server together when contracts change.

## Product participation principle

Allow users to participate throughout, or leave the whole process to Polaris. Memory extraction, revision, conflict handling and maintenance run autonomously without approval queues. Keep inspection, editing, undo, locking and task opt-out available; defaults must not require user setup.

## Commit workflow

Use the existing main branch for development, commits, and pushes. This is a single-developer development repository; do not create additional branches or worktrees unless the user explicitly asks for them. Keep the repository on main.

Create a focused commit proactively whenever an independently reviewable unit is complete and its relevant checks pass. Commit during the work; do not accumulate the whole task into one final commit or wait for the user to request it. Keep dependent changes together so each commit remains coherent.

## Local macOS delivery

For desktop changes on this Mac, include the installed application in the task unless the user explicitly limits delivery to source or build artifacts. After checks and commits, rebuild the web assets, release binaries and app bundle. Check for active work before restarting. When idle, update and reopen /Applications/Polaris.app, preserving user data. Verify both installed binaries against the build, the running process paths, the client/server handshake and the changed behavior in the installed app before reporting completion.

## Frontend UI conciseness

Keep the Polaris frontend (`web/polaris-app/src/`) visually quiet and avoid introducing redundant labels, duplicate titles/entry points, default-state text pills (such as `有效`, `已完成`, `已回复`, `已启用`), or permanent explanatory paragraphs.

- Default states stay silent; reserve high-contrast badges or short text for abnormal, blocked, waiting, or conflict states.
- Use the unified status dot visual language (pulsing blue = running, green = online/done/enabled, amber = paused/waiting/tentative, red = failed/conflict/danger, gray/dashed/slash = off/archived/disconnected).
- Keep icon semantics single-purpose across the app (`Lock` exclusively for lock protection, `User` for member DM, `BrainCircuit` for memory, `Users` for team/all-roles, `Activity` for run details, `ShieldCheck` for QA, `FolderOpen` for workspace, `Trash2` for delete/uninstall, `RotateCcw` for retry/restore).
- Use L0 → L1 → L2 progressive disclosure: minimal L0 chrome with inline unit suffixes, L1 hover/focus tooltips (including shortcuts), hover-reveal secondary actions, and `InfoHint` (`ⓘ`) popovers for technical notes, and L2 contextual inputs/warnings only when triggered.
- Keep concise text for high-risk irreversible impact boundaries, error diagnostics/recovery actions, entity/verdict names, and core setting labels. Preserve full `aria-label`s, keyboard focus rings, and `@media (hover: none)` reachability for all icon-only or hover-revealed controls.

## Frontend preview workflow

When modifying `web/polaris-app/` and delivering visual previews, reuse the real Svelte components via the built-in preview scaffold instead of hand-writing mock HTML prototypes or throwaway screenshot scripts:

- Interactive dev preview (HMR, no server needed): `npm run --prefix web/polaris-app preview:dev` (supports `?scene=launchpad|workspace|archive|memory|todos|settings&theme=dark|light&tab=execution&bar=0`).
- Self-contained interactive HTML preview bundle (for `deliver` with the `artifact-preview` plugin): `POLARIS_PREVIEW_OUT=<output-dir> npm run --prefix web/polaris-app preview:bundle` produces only a single zero-external-link `polaris-preview.html` (transpiling `plugins/artifact-preview/web/client.ts` directly without touching `crates/polaris-web/web/`; relative paths resolve from the caller's working directory).
  Open the HTML directly in a browser to exercise nested attachment previews. When delivered inside Polaris, the host's stricter attachment sandbox still supports the interactive UI, but does not load a second preview plug-in inside that attachment.
- Multi-scene static PNG screenshots: `npm run --prefix web/polaris-app preview:snap -- --scenes workspace,settings --themes dark,light --viewports desktop,mobile --out <output-dir>` (optionally `--bundle <path/to/polaris-preview.html>` to skip rebuilding; relative paths resolve from the caller's working directory).
- Extend `web/polaris-app/src/preview/scenes.ts` when adding new core UI views so preview and tests share one source of mock state.
