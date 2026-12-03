# Polaris Project Notes

Maintain the memory system located at `/Users/wuhanxun/.claude/projects/-Users-wuhanxun-project-polaris/memory/`.

## Development stage

Polaris is in personal development. Implement only the current interfaces, configuration and data formats. Remove historical-version compatibility code; do not add migrations, legacy aliases, dual-format readers or old-version fallbacks. Update clients and server together when contracts change.

## Product participation principle

Allow users to participate throughout, or leave the whole process to Polaris. Memory extraction, revision, conflict handling and maintenance run autonomously without approval queues. Keep inspection, editing, undo, locking and task opt-out available; defaults must not require user setup.

## Commit workflow

Create a focused commit proactively whenever an independently reviewable unit is complete and its relevant checks pass. Commit during the work; do not accumulate the whole task into one final commit or wait for the user to request it. Keep dependent changes together so each commit remains coherent.

## Local desktop delivery

For a change that affects the locally installed Polaris app, delivery includes building and installing the matching desktop and server binaries in `/Applications/Polaris.app`, gracefully restarting the server, reopening the desktop app, and verifying that the new processes are running and the server is healthy. Use the server's `update` command to preserve active work; running or queued tasks are not a reason to skip the update. Packaging alone is not delivery. Skip installation and restart only for an explicit read-only, source-only, build-only, or no-restart request. If the handoff fails, report the verified blocker rather than marking delivery complete.
