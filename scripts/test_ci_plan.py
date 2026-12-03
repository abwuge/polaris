import datetime as dt
import json
import os
import subprocess
import unittest
from unittest.mock import patch

from ci_plan import (baseline, changed_paths, license_metadata_only, make_plan,
                     non_build_path, select, validation_paths)

PLUGINS = {
    "chatgpt": {"plugins/chatgpt", "crates/core", "crates/sdk", "crates/responses"},
    "embedding": {"plugins/embedding", "crates/core", "crates/sdk"},
    "webrtc": {"plugins/webrtc", "crates/core", "crates/sdk", "crates/protocol"},
}
PROTOCOL = {"crates/core", "crates/protocol"}
DESKTOP = {"crates/polaris-ui"}


class PlanTests(unittest.TestCase):
    def test_plugin_change(self):
        self.assertEqual(select({"plugins/embedding/src/lib.rs"}, PLUGINS, PROTOCOL, DESKTOP),
                         (False, False, False, False, {"embedding"}))

    def test_shared_dependency(self):
        self.assertEqual(select({"crates/sdk/src/lib.rs"}, PLUGINS, PROTOCOL, DESKTOP),
                         (True, False, False, False, set(PLUGINS)))
        self.assertEqual(select({"crates/responses/src/lib.rs"}, PLUGINS, PROTOCOL, DESKTOP),
                         (True, False, False, False, {"chatgpt"}))

    def test_protocol_and_frontend(self):
        self.assertEqual(select({"crates/protocol/src/lib.rs"}, PLUGINS, PROTOCOL, DESKTOP),
                         (True, False, True, True, {"webrtc"}))
        self.assertEqual(select({"web/polaris-app/src/App.svelte"}, PLUGINS, PROTOCOL, DESKTOP),
                         (False, False, True, False, set()))
        self.assertEqual(select({"web/polaris-app/package-lock.json"}, PLUGINS, PROTOCOL, DESKTOP),
                         (False, False, True, False, set()))

    def test_core_only_and_docs(self):
        self.assertEqual(select({"crates/runtime/src/command.rs"}, PLUGINS, PROTOCOL, DESKTOP),
                         (True, False, False, False, set()))
        self.assertEqual(select({"README.md", "docs/ci.md"}, PLUGINS, PROTOCOL, DESKTOP),
                         (False, False, False, False, set()))

    def test_non_build_paths_do_not_select_modules(self):
        paths = {"README.md", "AGENTS.md", "LICENSE", "docs/ci.md",
                 "assets/branding/README.md", ".agent/.codex/TODO.md",
                 ".codex/state.json", ".claude/settings.json", ".gitignore",
                 "web/polaris-app/.gitignore"}
        self.assertTrue(all(non_build_path(path) for path in paths))
        self.assertEqual(select(paths, PLUGINS, PROTOCOL, DESKTOP),
                         (False, False, False, False, set()))
        self.assertEqual(select(paths | {"plugins/embedding/src/lib.rs"},
                                PLUGINS, PROTOCOL, DESKTOP),
                         (False, False, False, False, {"embedding"}))
        self.assertFalse(non_build_path("crates/runtime/src/README.md"))
        self.assertFalse(non_build_path("docs-other/readme.md"))
        self.assertFalse(non_build_path(".github/workflows/build-binaries.yml"))

    def test_license_metadata_only(self):
        old = '[workspace.package]\nversion = "0.1.0"\nlicense = "MIT"\n'
        new = old.replace("MIT", "AGPL-3.0-only")
        self.assertTrue(license_metadata_only("Cargo.toml", old, new))
        self.assertFalse(license_metadata_only("Cargo.toml", old,
                                              new.replace("0.1.0", "0.2.0")))
        self.assertFalse(license_metadata_only("Cargo.toml", old, "not TOML"))
        self.assertFalse(license_metadata_only("Cargo.toml", old,
                                              new.replace('"AGPL-3.0-only"', 'true')))
        old = '[package]\nname = "plugin"\nlicense = "MIT"\n[dependencies]\nfoo = "1"\n'
        new = old.replace("MIT", "AGPL-3.0-only")
        self.assertTrue(license_metadata_only("plugins/embedding/Cargo.toml", old, new))
        self.assertFalse(license_metadata_only("plugins/embedding/Cargo.toml", old,
                                              new.replace('foo = "1"', 'foo = "2"')))
        self.assertFalse(license_metadata_only("unrecognized/Cargo.toml", old, new))
        old = '{"name":"app","scripts":{"build":"vite build"}}'
        new = '{"name":"app","license":"AGPL-3.0-only","scripts":{"build":"vite build"}}'
        self.assertTrue(license_metadata_only("web/polaris-app/package.json", old, new))
        self.assertFalse(license_metadata_only("web/polaris-app/package.json", old,
                                              new.replace("vite build", "other")))
        old = '{"packages":{"":{"name":"app"},"node_modules/foo":{"license":"MIT"}}}'
        new = old.replace('"name":"app"', '"name":"app","license":"AGPL-3.0-only"')
        self.assertTrue(license_metadata_only("web/polaris-app/package-lock.json", old, new))
        self.assertFalse(license_metadata_only("web/polaris-app/package-lock.json", old,
                                              new.replace("MIT", "BSD-3-Clause")))

    def test_validation_paths_from_baseline(self):
        old = '[workspace.package]\nlicense = "MIT"\n'
        new = old.replace("MIT", "AGPL-3.0-only")
        paths = {"Cargo.toml", "LICENSE", ".agent/.codex/TODO.md",
                 "crates/runtime/src/lib.rs"}
        with patch("ci_plan.command", side_effect=[old, new]):
            self.assertEqual(validation_paths("base", "head", paths),
                             {"crates/runtime/src/lib.rs"})
        with patch("ci_plan.command", side_effect=subprocess.CalledProcessError(1, ["git"])):
            self.assertEqual(validation_paths("base", "head", paths),
                             {"Cargo.toml", "crates/runtime/src/lib.rs"})
        self.assertIsNone(validation_paths(None, "head", None))

    def test_uncertain_inputs_are_full(self):
        for changes in (None, {"Cargo.toml"}, {"rust-toolchain.toml"},
                        {"plugins/deleted/src/lib.rs"}, {".github/workflows/ci.yml"},
                        {"scripts/ci_plan.py"}, {"unknown"}):
            self.assertEqual(select(changes, PLUGINS, PROTOCOL, DESKTOP), (True, True, True, True, set(PLUGINS)))

    def test_baseline_rejects_non_ancestor_and_current_head(self):
        created = dt.datetime.now(dt.timezone.utc).isoformat()
        runs = [{"headSha": sha, "createdAt": created} for sha in ("head", "unrelated", "green")]
        with patch.dict(os.environ, {"GITHUB_REPOSITORY": "example/polaris"}), \
             patch("ci_plan.command", return_value=json.dumps(runs)) as query, \
             patch("ci_plan.subprocess.run", side_effect=[
                 subprocess.CompletedProcess([], 1), subprocess.CompletedProcess([], 0)]):
            self.assertEqual(baseline("head"), "green")
            self.assertIn("success", query.call_args.args)
            self.assertIn("push", query.call_args.args)

    def test_missing_or_failed_baseline_forces_full(self):
        with patch.dict(os.environ, {"GITHUB_REPOSITORY": "example/polaris"}), \
             patch("ci_plan.command", side_effect=subprocess.CalledProcessError(1, ["gh"])):
            self.assertIsNone(baseline("head"))
        self.assertIsNone(changed_paths(None, "head"))
        with patch("ci_plan.subprocess.run", return_value=subprocess.CompletedProcess([], 1)):
            self.assertIsNone(changed_paths("unrelated", "head"))

    def test_release_and_manual_never_skip(self):
        tag = make_plan(PLUGINS, PROTOCOL, DESKTOP, set(), "push", "refs/tags/v1", False, False)
        self.assertTrue(tag["package"] and tag["core"] and tag["desktop"] and tag["web"])
        self.assertFalse(tag["deploy"])
        self.assertEqual(len(tag["plugin_matrix"]["include"]), 9)
        for event in ("pull_request", "workflow_dispatch"):
            plan = make_plan(PLUGINS, PROTOCOL, DESKTOP, set(), event, "refs/heads/main", False, False)
            self.assertTrue(plan["core"] and plan["desktop"] and plan["web"])
            self.assertEqual(set(plan["plugins"]), set(PLUGINS))

    def test_main_deploy_only_when_web_affected(self):
        plan = make_plan(PLUGINS, PROTOCOL, DESKTOP, {"plugins/embedding/Cargo.lock"}, "push",
                         "refs/heads/main", False, False)
        self.assertFalse(plan["core"] or plan["desktop"] or plan["web"] or plan["package"] or plan["deploy"])
        self.assertEqual(len(plan["plugin_matrix"]["include"]), 3)
        plan = make_plan(PLUGINS, PROTOCOL, DESKTOP, {"web/polaris-app/src/App.svelte"}, "push",
                         "refs/heads/main", False, False)
        self.assertTrue(plan["deploy"])
        self.assertFalse(plan["package"] or plan["protocol"])

    def test_desktop_isolation(self):
        desktop = make_plan(PLUGINS, PROTOCOL, DESKTOP, {"crates/polaris-ui/src/main.rs"}, "push",
                            "refs/heads/main", False, False)
        self.assertTrue(desktop["desktop"])
        self.assertFalse(desktop["core"] or desktop["web"] or desktop["protocol"]
                         or desktop["deploy"] or desktop["has_plugins"])
        core = make_plan(PLUGINS, PROTOCOL, DESKTOP, {"crates/runtime/src/command.rs"}, "push",
                         "refs/heads/main", False, False)
        self.assertTrue(core["core"])
        self.assertFalse(core["desktop"] or core["web"])
        dependent = make_plan(PLUGINS, PROTOCOL, DESKTOP | {"crates/runtime"},
                              {"crates/runtime/src/command.rs"}, "push",
                              "refs/heads/main", False, False)
        self.assertTrue(dependent["core"] and dependent["desktop"])
        web = make_plan(PLUGINS, PROTOCOL, DESKTOP, {"web/polaris-app/src/App.svelte"}, "push",
                        "refs/heads/main", False, False)
        self.assertTrue(web["web"] and web["deploy"])
        self.assertFalse(web["desktop"] or web["core"])

    def test_exact_lock_and_generator_inputs(self):
        self.assertEqual(select({"Cargo.lock"}, PLUGINS, PROTOCOL, DESKTOP),
                         (True, True, True, True, set()))
        self.assertEqual(select({"crates/polaris-web/web/index.html"}, PLUGINS, PROTOCOL, DESKTOP),
                         (False, True, True, False, set()))
        self.assertEqual(select({"web/polaris-app/src/lib/protocol/generated/Event.ts"}, PLUGINS, PROTOCOL, DESKTOP),
                         (False, False, True, True, set()))
        self.assertEqual(select({"scripts/plugin-packager/package-lock.json"}, PLUGINS, PROTOCOL, DESKTOP),
                         (False, False, False, False, set(PLUGINS)))
        self.assertEqual(select({"web/polaris-app/package-lock.json", "crates/protocol/src/lib.rs"}, PLUGINS, PROTOCOL, DESKTOP),
                         (True, False, True, True, {"webrtc"}))

    def test_full_plans_verify_protocol_even_when_diff_empty(self):
        for event, ref in [("pull_request", "refs/pull/1/merge"),
                           ("workflow_dispatch", "refs/heads/main"),
                           ("push", "refs/tags/v1")]:
            self.assertTrue(make_plan(PLUGINS, PROTOCOL, DESKTOP, set(), event, ref, False, False)["protocol"])


if __name__ == "__main__":
    unittest.main()
