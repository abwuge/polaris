import datetime as dt
import json
import os
import subprocess
import unittest
from unittest.mock import patch

from ci_plan import baseline, changed_paths, make_plan, select

PLUGINS = {
    "chatgpt": {"plugins/chatgpt", "crates/core", "crates/sdk", "crates/responses"},
    "embedding": {"plugins/embedding", "crates/core", "crates/sdk"},
    "webrtc": {"plugins/webrtc", "crates/core", "crates/sdk", "crates/protocol"},
}
PROTOCOL = {"crates/core", "crates/protocol"}


class PlanTests(unittest.TestCase):
    def test_plugin_change(self):
        self.assertEqual(select({"plugins/embedding/src/lib.rs"}, PLUGINS, PROTOCOL),
                         (False, False, False, {"embedding"}))

    def test_shared_dependency(self):
        self.assertEqual(select({"crates/sdk/src/lib.rs"}, PLUGINS, PROTOCOL),
                         (True, False, False, set(PLUGINS)))
        self.assertEqual(select({"crates/responses/src/lib.rs"}, PLUGINS, PROTOCOL),
                         (True, False, False, {"chatgpt"}))

    def test_protocol_and_frontend(self):
        self.assertEqual(select({"crates/protocol/src/lib.rs"}, PLUGINS, PROTOCOL),
                         (True, True, True, {"webrtc"}))
        self.assertEqual(select({"web/polaris-app/src/App.svelte"}, PLUGINS, PROTOCOL),
                         (False, True, False, set()))
        self.assertEqual(select({"web/polaris-app/package-lock.json"}, PLUGINS, PROTOCOL),
                         (False, True, False, set()))

    def test_core_only_and_docs(self):
        self.assertEqual(select({"crates/runtime/src/command.rs"}, PLUGINS, PROTOCOL),
                         (True, False, False, set()))
        self.assertEqual(select({"README.md", "docs/ci.md"}, PLUGINS, PROTOCOL),
                         (False, False, False, set()))

    def test_uncertain_inputs_are_full(self):
        for changes in (None, {"Cargo.toml"}, {"rust-toolchain.toml"},
                        {"plugins/deleted/src/lib.rs"}, {".github/workflows/ci.yml"},
                        {"scripts/ci_plan.py"}, {"unknown"}):
            self.assertEqual(select(changes, PLUGINS, PROTOCOL), (True, True, True, set(PLUGINS)))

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
        tag = make_plan(PLUGINS, PROTOCOL, set(), "push", "refs/tags/v1", False, False)
        self.assertTrue(tag["package"] and tag["core"] and tag["web"])
        self.assertFalse(tag["deploy"])
        self.assertEqual(len(tag["plugin_matrix"]["include"]), 9)
        for event in ("pull_request", "workflow_dispatch"):
            plan = make_plan(PLUGINS, PROTOCOL, set(), event, "refs/heads/main", False, False)
            self.assertTrue(plan["core"] and plan["web"])
            self.assertEqual(set(plan["plugins"]), set(PLUGINS))

    def test_main_deploy_only_when_web_affected(self):
        plan = make_plan(PLUGINS, PROTOCOL, {"plugins/embedding/Cargo.lock"}, "push",
                         "refs/heads/main", False, False)
        self.assertFalse(plan["core"] or plan["web"] or plan["package"] or plan["deploy"])
        self.assertEqual(len(plan["plugin_matrix"]["include"]), 3)
        plan = make_plan(PLUGINS, PROTOCOL, {"web/polaris-app/src/App.svelte"}, "push",
                         "refs/heads/main", False, False)
        self.assertTrue(plan["deploy"])
        self.assertFalse(plan["package"] or plan["protocol"])

    def test_exact_lock_and_generator_inputs(self):
        self.assertEqual(select({"Cargo.lock"}, PLUGINS, PROTOCOL),
                         (True, True, True, set()))
        self.assertEqual(select({"crates/polaris-web/web/index.html"}, PLUGINS, PROTOCOL),
                         (True, True, False, set()))
        self.assertEqual(select({"web/polaris-app/src/lib/protocol/generated/Event.ts"}, PLUGINS, PROTOCOL),
                         (False, True, True, set()))
        self.assertEqual(select({"scripts/plugin-packager/package-lock.json"}, PLUGINS, PROTOCOL),
                         (False, False, False, set(PLUGINS)))
        self.assertEqual(select({"web/polaris-app/package-lock.json", "crates/protocol/src/lib.rs"}, PLUGINS, PROTOCOL),
                         (True, True, True, {"webrtc"}))

    def test_full_plans_verify_protocol_even_when_diff_empty(self):
        for event, ref in [("pull_request", "refs/pull/1/merge"),
                           ("workflow_dispatch", "refs/heads/main"),
                           ("push", "refs/tags/v1")]:
            self.assertTrue(make_plan(PLUGINS, PROTOCOL, set(), event, ref, False, False)["protocol"])


if __name__ == "__main__":
    unittest.main()
