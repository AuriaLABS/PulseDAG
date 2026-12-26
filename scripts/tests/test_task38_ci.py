"""Regression tests for the Task 38 selector. No third-party dependencies."""

import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import task38_ci as ci


class SelectionTests(unittest.TestCase):
    def test_scopes_and_jobs(self):
        self.assertEqual(len(ci.PATHS), 23)
        self.assertEqual(set.union(*ci.JOBS.values()), set(ci.PATHS))
        self.assertEqual(len(ci.JOBS), 20)
        for file in ci.INFRA:
            self.assertEqual(ci.select("pull_request", "main", {file}), set(ci.PATHS))
            self.assertEqual(
                ci.select("push", "main", {file}), set(ci.PATHS) - ci.PR_ONLY - ci.PUSH_BRANCH.keys()
            )

    def test_any_pr(self):
        self.assertEqual(ci.select("pull_request", "other", {ci.SRC + "main.rs"}), {"loopback", "partition"})
        self.assertEqual(ci.select("pull_request", "other", {ci.VECTORS}), {"cuda-vectors"})
        self.assertEqual(ci.select("pull_request", "other", {"Cargo.toml"}), set())

    def test_extracted_miner_tests_keep_entrypoint_contracts(self):
        main = ci.SRC + "main.rs"
        tests = ci.SRC + "tests.rs"
        expected = {
            "partition", "opencl-discovery", "cuda-wiring", "cuda-devices",
            "watchdog", "loopback", "mixed", "reconnect-runtime",
        }
        self.assertEqual(ci.select("pull_request", "main", {tests}), expected)
        jobs = ci.plan("pull_request", "main", {tests})["jobs"]
        self.assertTrue({
            "software-wiring-contract", "cuda-workers", "loopback-transport",
            "reconnect-contracts", "mixed-vendor-contract",
            "cuda-watchdog-software-contract", "cross-platform-watchdog-build",
            "opencl-contracts", "task38-gpu-nonce-partition",
        } <= set(jobs))
        events = [("pull_request", "main"), ("pull_request", "other"), ("push", "main")]
        events.extend(("push", branch) for branch in ci.PUSH_BRANCH.values())
        for event, branch in events:
            with self.subTest(event=event, branch=branch):
                self.assertEqual(ci.plan(event, branch, {tests}), ci.plan(event, branch, {main}))
        self.assertEqual(ci.select("pull_request", "main", {tests + ".bak"}), {"partition"})

    def test_pr_only(self):
        path = ci.SRC + "lib.rs"
        self.assertTrue(ci.PR_ONLY <= ci.select("pull_request", "main", {path}))
        self.assertFalse(ci.PR_ONLY & ci.select("push", "main", {path}))

    def test_special_branches(self):
        for scope, branch in ci.PUSH_BRANCH.items():
            self.assertEqual(ci.select("push", branch, {"Cargo.toml"}), {scope})
            self.assertEqual(ci.select("push", branch, {ci.SRC + "main.rs"}), set())
            self.assertNotIn(scope, ci.select("push", "main", {"Cargo.toml"}))
        for event, branch in [("push", "other"), ("pull_request", ""), ("workflow_dispatch", "main")]:
            with self.assertRaises(ValueError):
                ci.select(event, branch, {"Cargo.toml"})

    def test_shared_contracts(self):
        selection = ci.plan("pull_request", "main", {ci.VECTORS})
        self.assertEqual(selection["scopes"], ["cuda-vectors", "opencl-vectors"])
        self.assertEqual(
            selection["jobs"], ["amd-opencl-compile", "canonical-vector-contract", "nvidia-cuda-compile"]
        )
        selection = ci.plan("pull_request", "main", {ci.MINER + "cuda/kheavyhash.cu"})
        self.assertEqual(selection["jobs"].count("nvidia-cuda-compile"), 1)
        self.assertIn("canonical-protocol-search-contract", selection["jobs"])
        self.assertIn("cuda-ptx-contracts", selection["jobs"])

    def test_path_boundaries(self):
        for file in ("README.md", "Cargo.lock.old", "apps/pulsedag-miner-old/src/main.rs"):
            self.assertEqual(ci.select("pull_request", "main", {file}), set())
        self.assertEqual(ci.select("pull_request", "main", {ci.SRC + "main.rs.bak"}), {"partition"})
        self.assertEqual(
            ci.select("pull_request", "main", {ci.MINER + "opencl/sub/kernel.cl"}),
            {"partition", "opencl-runtime", "opencl-wiring", "opencl-vectors"},
        )

    def test_missing_diff_expands_within_event_only(self):
        for files in (set(), None):
            self.assertEqual(ci.select("pull_request", "other", files), ci.ANY_PR)
            self.assertEqual(ci.select("pull_request", "main", files), set(ci.PATHS))
            for scope, branch in ci.PUSH_BRANCH.items():
                self.assertEqual(ci.select("push", branch, files), {scope})

    def test_real_git_diff(self):
        def git(*args):
            return subprocess.check_output(["git", *args], text=True).strip()

        original = Path.cwd()
        with tempfile.TemporaryDirectory() as temp:
            try:
                os.chdir(temp)
                git("init", "--quiet", "-b", "base")
                git("config", "user.email", "ci@example.invalid")
                git("config", "user.name", "CI")
                Path("old").write_text("one")
                git("add", "old")
                git("commit", "-qm", "root")
                git("branch", "topic")
                Path("unrelated").write_text("two")
                git("add", "unrelated")
                git("commit", "-qm", "base")
                base = git("rev-parse", "HEAD")
                git("switch", "--quiet", "topic")
                git("mv", "old", "new\nname")
                git("commit", "-qm", "rename")
                head = git("rev-parse", "HEAD")
                self.assertEqual(ci.changed_files("pull_request", base, head), {"old", "new\nname"})
                self.assertEqual(ci.changed_files("push", base, head), {"old", "new\nname", "unrelated"})
                self.assertIsNone(ci.changed_files("push", "0" * 40, head))
                with self.assertRaises(ValueError):
                    ci.changed_files("push", base, base)
            finally:
                os.chdir(original)


class GateTests(unittest.TestCase):
    def setUp(self):
        self.plan = ci.plan("pull_request", "main", {ci.VECTORS})
        self.needs = {
            "plan": {"result": "success", "outputs": {k: json.dumps(v) for k, v in self.plan.items()}}
        }
        for job in ci.JOBS:
            self.needs[job] = {"result": "success" if job in self.plan["jobs"] else "skipped"}

    def test_success(self):
        ci.verify(self.plan, self.needs)

    def test_missing_or_unexpected_job(self):
        for needs in (
            dict(self.needs, extra={"result": "success"}),
            {k: v for k, v in self.needs.items() if k != "cuda-workers"},
        ):
            with self.assertRaises(ValueError):
                ci.verify(self.plan, needs)

    def test_incomplete_or_extra_work(self):
        for job in ["plan", *self.plan["jobs"]]:
            for result in ("skipped", "cancelled", "failure", ""):
                with self.subTest(job=job, result=result), self.assertRaises(ValueError):
                    ci.verify(self.plan, {**self.needs, job: {"result": result}})
        self.needs["cuda-workers"]["result"] = "success"
        with self.assertRaises(ValueError):
            ci.verify(self.plan, self.needs)

    def test_selection_drift(self):
        self.needs["plan"]["outputs"]["scopes"] = "[]"
        with self.assertRaises(ValueError):
            ci.verify(self.plan, self.needs)

    def test_empty_and_failed_test_runs_are_rejected(self):
        with patch.object(ci.subprocess, "Popen") as popen, redirect_stdout(io.StringIO()):
            child = popen.return_value.__enter__.return_value
            for status, passed in ((0, 0), (1, 3)):
                child.stdout = [f"test result: ok. {passed} passed; 0 failed;"]
                child.wait.return_value = child.returncode = status
                with self.assertRaises(SystemExit):
                    ci.checked_test(["cargo", "test", "--locked"])
            child.wait.return_value = 0
            ci.checked_test(["cargo", "test", "--locked"])


if __name__ == "__main__":
    unittest.main()
