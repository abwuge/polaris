#!/usr/bin/env python3
"""Reject tracked local state even when the change also modifies .gitignore."""
import subprocess
from pathlib import PurePosixPath


def git_paths(*args):
    return {p.decode("utf-8", "surrogateescape") for p in
            subprocess.check_output(["git", "ls-files", "-z", *args]).split(b"\0") if p}


def prohibited(path):
    parts = PurePosixPath(path).parts
    return (
        any(p in {".agent", ".codex", ".claude", ".polaris", ".mindfs", "node_modules", "target"} for p in parts)
        or path.startswith("crates/polaris-web/web/")
        or path.startswith("dist/")
        or any(p == ".env" or (p.startswith(".env.") and p not in {".env.example", ".env.sample"}) for p in parts)
        or parts[-1].endswith((".db", ".db-journal", ".db-wal", ".db-shm"))
    )


def main():
    rejected = git_paths("--cached", "--ignored", "--exclude-per-directory=.gitignore")
    rejected.update(path for path in git_paths("--cached") if prohibited(path))
    if rejected:
        print("Tracked local state or generated output:")
        for path in sorted(rejected):
            print(repr(path))
        raise SystemExit(1)


if __name__ == "__main__":
    main()
