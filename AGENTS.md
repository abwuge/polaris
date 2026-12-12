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
