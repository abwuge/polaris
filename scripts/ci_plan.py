#!/usr/bin/env python3
"""Plan CI from the last successful main push, never from an unvalidated parent."""
import argparse
import datetime as dt
import json
import os
import pathlib
import re
import subprocess
import tomllib

ROOT = pathlib.Path(__file__).resolve().parents[1]
PLATFORMS = (
    {"platform": "linux", "os": "ubuntu-latest"},
    {"platform": "macos", "os": "macos-latest"},
    {"platform": "windows", "os": "windows-latest"},
)


def command(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True)


def metadata(manifest):
    return json.loads(command("cargo", "metadata", "--locked", "--no-deps",
                              "--format-version", "1", "--manifest-path", str(manifest)))


def discover():
    """Derive local dependencies from Cargo, including build/dev/optional deps."""
    roots = sorted((ROOT / "plugins").glob("*/Cargo.toml"))
    packages = {}
    plugin_ids = []
    for manifest in [ROOT / "Cargo.toml", *roots]:
        for pkg in metadata(manifest)["packages"]:
            path = pathlib.Path(pkg["manifest_path"]).resolve().parent
            packages[path] = pkg
    for manifest in roots:
        folder = manifest.parent
        name = folder.name
        if not re.fullmatch(r"[a-z0-9-]+", name):
            raise ValueError(f"Invalid plugin ID: {name}")
        spec = json.loads((folder / "package-spec.json").read_text())
        desc = json.loads((folder / "plugin.json").read_text())
        pkg = packages[folder.resolve()]
        bins = {t["name"]: t for t in pkg["targets"] if "bin" in t["kind"]}
        requested = [spec["worker"], *spec["extra_binaries"]]
        features = set(spec["features"])
        if (desc["id"] != name or desc["version"] != 2
                or desc["browser_extension"] != (spec["client"] is not None)
                or not features <= set(pkg["features"])
                or len(requested) != len(set(requested))
                or any(b not in bins or not set(bins[b].get("required-features", [])) <= features
                       for b in requested)):
            raise ValueError(f"Invalid plugin package contract: {name}")
        if spec["client"] is not None:
            client = (folder / spec["client"]).resolve()
            if not client.is_relative_to(folder.resolve()) or not client.is_file():
                raise ValueError(f"Invalid plugin client: {name}")
        plugin_ids.append(name)

    def closure(path):
        seen = set()
        todo = [path.resolve()]
        while todo:
            item = todo.pop()
            if item in seen:
                continue
            if not item.is_relative_to(ROOT) or item not in packages:
                raise ValueError(f"Unknown local dependency: {item}")
            seen.add(item)
            todo.extend(pathlib.Path(dep["path"]).resolve()
                        for dep in packages[item]["dependencies"] if dep.get("path"))
        return {p.relative_to(ROOT).as_posix() for p in seen}

    plugins = {name: closure(ROOT / "plugins" / name) for name in plugin_ids}
    protocol_deps = closure(ROOT / "crates/polaris-protocol")
    desktop_deps = closure(ROOT / "crates/polaris-ui")
    return plugins, protocol_deps, desktop_deps


def under(path, root):
    return path == root or path.startswith(root + "/")


def non_build_path(path):
    """Only explicit documentation, repository hygiene and local agent state."""
    return (path in {"README.md", "AGENTS.md", "LICENSE", "assets/branding/README.md"}
            or any(under(path, root) for root in ("docs", ".agent", ".codex", ".claude"))
            or pathlib.PurePosixPath(path).name == ".gitignore")


def license_metadata_only(path, before, after):
    """Ignore only a top-level package license change; fail closed otherwise.

    Dependency licenses, scripts, dependencies and all other manifest fields
    remain build inputs. Both files must parse and retain the expected structure.
    """
    try:
        if path == "Cargo.toml" or re.fullmatch(r"(crates|plugins)/[^/]+/Cargo\.toml", path):
            old, new = map(tomllib.loads, (before, after))
            old_package, new_package = ((old["workspace"]["package"], new["workspace"]["package"])
                                        if path == "Cargo.toml" else
                                        (old["package"], new["package"]))
        elif path in {"web/polaris-app/package.json", "scripts/plugin-packager/package.json",
                      "web/polaris-app/package-lock.json", "scripts/plugin-packager/package-lock.json"}:
            old, new = map(json.loads, (before, after))
            old_package, new_package = ((old["packages"][""], new["packages"][""])
                                        if path.endswith("package-lock.json") else (old, new))
        else:
            return False
        old_license = old_package.pop("license", None)
        new_license = new_package.pop("license", None)
        if (old_license is not None and not isinstance(old_license, str)
                or not isinstance(new_license, str) or not new_license.strip()
                or old_license == new_license):
            return False
        # repr preserves value types (unlike bool/int dictionary equality).
        return repr(old) == repr(new)
    except (ValueError, KeyError, TypeError, AttributeError):
        return False


def validation_paths(base, head, changes):
    if changes is None:
        return None
    relevant = set()
    for path in changes:
        if non_build_path(path):
            continue
        if path.endswith(("Cargo.toml", "package.json", "package-lock.json")):
            try:
                if license_metadata_only(path, command("git", "show", f"{base}:{path}"),
                                         command("git", "show", f"{head}:{path}")):
                    continue
            except (OSError, subprocess.CalledProcessError, UnicodeError):
                pass
        relevant.add(path)
    return relevant


def select(changes, plugins, protocol_deps, desktop_deps):
    """Unknown inputs invalidate every gate; only explicit non-build paths are ignored.

    The protocol generator and each plugin resolve against different Cargo locks.
    A successful baseline proves unchanged inputs need not be revalidated.
    """
    all_plugins = set(plugins)
    if changes is None:
        return True, True, True, True, all_plugins
    core, desktop, web, protocol, selected = False, False, False, False, set()
    for path in changes:
        if non_build_path(path):
            continue
        if path == "Cargo.lock":
            # Independent plugin workspaces use their own --locked resolution.
            core = desktop = web = protocol = True
        elif under(path, "crates/polaris-ui"):
            desktop = True
        elif under(path, "crates/polaris-web"):
            # Legacy tracked output removal requires a fresh verified bundle.
            desktop = web = True
        elif under(path, "crates"):
            core = True
            desktop |= any(under(path, dep) for dep in desktop_deps)
            protocol |= any(under(path, dep) for dep in protocol_deps)
            web |= protocol
            selected |= {name for name, deps in plugins.items()
                         if any(under(path, dep) for dep in deps)}
        elif under(path, "plugins"):
            affected = {name for name, deps in plugins.items()
                        if any(under(path, dep) for dep in deps)}
            if not affected:  # deleted, renamed or unrecognized plugin
                return True, True, True, True, all_plugins
            selected |= affected
        elif under(path, "web"):
            web = True
            protocol |= under(path, "web/polaris-app/src/lib/protocol/generated")
        elif under(path, "prompts"):
            core = True
        elif path in {"scripts/build-web.sh", "scripts/build-web-cloudflare.sh",
                      "scripts/deploy-web-cloudflare.sh", "wrangler.toml"}:
            web = protocol = True
        elif path in {"scripts/build-plugins.sh", "scripts/package-plugins.mjs"} or under(path, "scripts/plugin-packager"):
            selected |= all_plugins
        else:
            return True, True, True, True, all_plugins
    return core, desktop, web, protocol, selected


def baseline(head):
    """Use a successful push on this history, and require a full check each UTC week."""
    try:
        runs = json.loads(command(
            "gh", "run", "list", "--repo", os.environ["GITHUB_REPOSITORY"],
            "--workflow", "build-binaries.yml", "--branch", "main",
            "--event", "push", "--status", "success", "--limit", "30",
            "--json", "headSha,createdAt"))
        week = dt.datetime.now(dt.timezone.utc).isocalendar()[:2]
        for run in runs:
            sha = run["headSha"]
            created = dt.datetime.fromisoformat(run["createdAt"].replace("Z", "+00:00"))
            if (sha != head and created.isocalendar()[:2] == week
                    and subprocess.run(["git", "merge-base", "--is-ancestor", sha, head],
                                       cwd=ROOT, stdout=subprocess.DEVNULL,
                                       stderr=subprocess.DEVNULL).returncode == 0):
                return sha
    except (KeyError, ValueError, OSError, subprocess.CalledProcessError) as exc:
        print(f"No trustworthy CI baseline: {type(exc).__name__}")
    return None


def changed_paths(base, head):
    if base is None:
        return None
    try:
        if subprocess.run(["git", "merge-base", "--is-ancestor", base, head],
                          cwd=ROOT).returncode != 0:
            return None
        return set(filter(None, command("git", "diff", "--no-renames", "--name-only",
                                        "-z", base, head).split("\0")))
    except (OSError, subprocess.CalledProcessError):
        return None


def make_plan(plugins, protocol_deps, desktop_deps, changes, event, ref, package_requested, deploy_requested):
    main = ref == "refs/heads/main"
    package = ref.startswith("refs/tags/v") or (event == "workflow_dispatch" and package_requested)
    # PRs, releases and manual validations always run the full gate.
    if event != "push" or not main or package:
        changes = None
    core, desktop, web, protocol, selected = select(changes, plugins, protocol_deps, desktop_deps)
    deploy = main and ((event == "push" and web)
                       or (event == "workflow_dispatch" and deploy_requested))
    matrix = {"include": [dict(platform, plugin=name)
                          for name in sorted(selected) for platform in PLATFORMS]}
    return {"core": core, "desktop": desktop, "web": web, "protocol": protocol, "has_plugins": bool(selected),
            "plugin_matrix": matrix, "package": package, "deploy": deploy,
            "plugins": sorted(selected)}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--base", help="explicit baseline for local verification")
    parser.add_argument("--event", default=os.environ.get("GITHUB_EVENT_NAME", "push"))
    parser.add_argument("--ref", default=os.environ.get("GITHUB_REF", "refs/heads/main"))
    parser.add_argument("--package", action="store_true")
    parser.add_argument("--deploy", action="store_true")
    args = parser.parse_args()
    head = command("git", "rev-parse", "HEAD").strip()
    base = args.base
    if base is None and args.event == "push" and args.ref == "refs/heads/main":
        base = baseline(head)
    changes = changed_paths(base, head)
    relevant = validation_paths(base, head, changes)
    # A metadata-only main push requires neither Cargo metadata nor plugin discovery.
    if (args.event == "push" and args.ref == "refs/heads/main" and relevant == set()
            and not args.package and os.environ.get("PACKAGE_REQUESTED") != "true"):
        plugins, protocol_deps, desktop_deps = {}, set(), set()
    else:
        plugins, protocol_deps, desktop_deps = discover()
    plan = make_plan(plugins, protocol_deps, desktop_deps, relevant, args.event, args.ref,
                     args.package or os.environ.get("PACKAGE_REQUESTED") == "true",
                     args.deploy or os.environ.get("DEPLOY_REQUESTED") == "true")
    print(json.dumps({"baseline": base, "changed_paths": sorted(changes) if changes is not None else None,
                      "validation_paths": sorted(relevant) if relevant is not None else None,
                      "plan": plan}, indent=2))
    if output := os.environ.get("GITHUB_OUTPUT"):
        with open(output, "a", encoding="utf-8") as f:
            for key, value in plan.items():
                f.write(f"{key}={json.dumps(value, separators=(',', ':'))}\n")


if __name__ == "__main__":
    main()
