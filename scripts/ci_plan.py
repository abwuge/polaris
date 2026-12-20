#!/usr/bin/env python3
"""Plan CI from independently validated module revisions on the main history."""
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
    sdk = (ROOT / "crates/polaris-plugin-sdk/src/plugin_io.rs").read_text()
    version = int(re.search(r"^pub const VERSION: u32 = (\d+);$", sdk, re.M).group(1))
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
        if (desc["id"] != name or desc["version"] != version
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
        if path in {
            "scripts/ci_plan.py", "scripts/test_ci_plan.py", "scripts/check-repo-hygiene.py",
            "scripts/audit-batch.py", "scripts/test_audit_batch.py", "scripts/audit-models.py",
            "scripts/test_audit_models.py", "scripts/audit_decisions.py", "scripts/audit_metrics.py",
            "scripts/audit-task.mjs", "scripts/test_audit_task.mjs",
        }:
            # The planning/hygiene job always checks these. They do not change
            # the inputs or commands of any build/validation job.
            continue
        elif path == "Cargo.lock":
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


def validated_modules(jobs, plugins):
    """A skipped job is never evidence. A failed sibling cannot erase a pass."""
    passed = {job["name"]: job for job in jobs if job.get("conclusion") == "success"}
    if "plan affected modules" not in passed:
        return set()
    result = set()
    platforms = [p["platform"] for p in PLATFORMS]
    if all(f"core {p}" in passed for p in platforms) and "runtime Rust 1.88 compatibility" in passed:
        result.add("core")
    if all(f"desktop {p}" in passed for p in platforms):
        result.add("desktop")
    for name in plugins:
        if all(f"plugin {name} / {p}" in passed for p in platforms):
            result.add(f"plugin:{name}")
    web = passed.get("frontend verification and bundle", {})
    steps = {step["name"] for step in web.get("steps", []) if step.get("conclusion") == "success"}
    if "verify generated protocol" in steps:
        result.add("protocol")
    if {"check frontend types", "frontend layout tests", "build verified web bundle"} <= steps:
        # A failed deployment still needs a new web bundle on a main push.
        if "deploy verified web bundle" in passed:
            result.add("web")
    return result


def module_names(plugins):
    return {"core", "desktop", "web", "protocol"} | {f"plugin:{name}" for name in plugins}


def baselines(head, plugins):
    """Find a real successful validation for each module this UTC week.

    Search completed main pushes (including failed workflows), verify ancestry,
    and require the complete platform matrix for each individual module.
    Do not mistake skipped checks or a partial matrix for a validated baseline.
    """
    result = {}
    wanted = module_names(plugins)
    try:
        repo = os.environ["GITHUB_REPOSITORY"]
        runs = json.loads(command(
            "gh", "run", "list", "--repo", repo,
            "--workflow", "build-binaries.yml", "--branch", "main",
            "--event", "push", "--status", "completed", "--limit", "100",
            "--json", "databaseId,headSha,createdAt"))
        week = dt.datetime.now(dt.timezone.utc).isocalendar()[:2]
        for run in runs:
            sha = run["headSha"]
            created = dt.datetime.fromisoformat(run["createdAt"].replace("Z", "+00:00"))
            if created.isocalendar()[:2] != week:
                continue
            if sha == head or subprocess.run(
                ["git", "merge-base", "--is-ancestor", sha, head], cwd=ROOT,
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
            ).returncode != 0:
                continue
            # --paginate is necessary if more than 100 matrix jobs are added.
            try:
                jobs = json.loads(command(
                    "gh", "api", "--paginate", "--slurp",
                    f"repos/{repo}/actions/runs/{run['databaseId']}/jobs?filter=latest&per_page=100"))
                verified = validated_modules([j for page in jobs for j in page["jobs"]], plugins)
            except (KeyError, ValueError, OSError, subprocess.CalledProcessError) as exc:
                print(f"Cannot verify run {run['databaseId']}: {type(exc).__name__}")
                continue
            for module in (verified & wanted) - result.keys():
                result[module] = sha
            if result.keys() >= wanted:
                break
    except (KeyError, ValueError, OSError, subprocess.CalledProcessError) as exc:
        print(f"No trustworthy CI baselines: {type(exc).__name__}")
    return result


def module_selection(head, bases, plugins, protocol_deps, desktop_deps):
    """Select only the modules with changed inputs since their own validation."""
    decisions = {}
    diffs = {}
    for module in sorted(module_names(plugins)):
        base = bases.get(module)
        if base not in diffs:
            changes = changed_paths(base, head)
            relevant = validation_paths(base, head, changes)
            diffs[base] = select(relevant, plugins, protocol_deps, desktop_deps)
        core, desktop, web, protocol, selected = diffs[base]
        if module.startswith("plugin:"):
            decisions[module] = module.split(":", 1)[1] in selected
        else:
            decisions[module] = {"core": core, "desktop": desktop, "web": web, "protocol": protocol}[module]
    return (decisions["core"], decisions["desktop"], decisions["web"],
            decisions["protocol"], {name for name in plugins if decisions[f"plugin:{name}"]})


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


def make_plan(plugins, protocol_deps, desktop_deps, changes, event, ref, package_requested, deploy_requested, selection=None):
    main = ref == "refs/heads/main"
    package = ref.startswith("refs/tags/v") or (event == "workflow_dispatch" and package_requested)
    # PRs, releases and manual validations always run the full gate.
    if event != "push" or not main or package:
        changes = None
        selection = None
    core, desktop, web, protocol, selected = selection if selection is not None else select(changes, plugins, protocol_deps, desktop_deps)
    # Protocol validation runs in the web job, including a fresh frontend test
    # when the protocol inputs changed.
    web |= protocol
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
    package_requested = args.package or os.environ.get("PACKAGE_REQUESTED") == "true"
    deploy_requested = args.deploy or os.environ.get("DEPLOY_REQUESTED") == "true"
    plugins, protocol_deps, desktop_deps = discover()
    selection = None
    bases = {}
    changes = relevant = None
    if args.base is not None:
        changes = changed_paths(args.base, head)
        relevant = validation_paths(args.base, head, changes)
        bases = dict.fromkeys(module_names(plugins), args.base)
    elif args.event == "push" and args.ref == "refs/heads/main" and not package_requested:
        bases = baselines(head, plugins)
        selection = module_selection(head, bases, plugins, protocol_deps, desktop_deps)
    plan = make_plan(plugins, protocol_deps, desktop_deps, relevant, args.event, args.ref,
                     package_requested, deploy_requested, selection)
    print(json.dumps({"baselines": bases, "changed_paths": sorted(changes) if changes is not None else None,
                      "validation_paths": sorted(relevant) if relevant is not None else None,
                      "plan": plan}, indent=2))
    if output := os.environ.get("GITHUB_OUTPUT"):
        with open(output, "a", encoding="utf-8") as f:
            for key, value in plan.items():
                f.write(f"{key}={json.dumps(value, separators=(',', ':'))}\n")


if __name__ == "__main__":
    main()
