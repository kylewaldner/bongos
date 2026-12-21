#!/usr/bin/env python3
"""Self-test of script/bongos/github-allowlist-check (standard library only)."""
import importlib.machinery
import importlib.util
import os
import sys
import unittest

# Loading the helper must not leave a __pycache__ beside it in the checkout.
sys.dont_write_bytecode = True

HERE = os.path.dirname(os.path.abspath(__file__))
HELPER = os.path.join(os.path.dirname(HERE), "github-allowlist-check")


def load_helper():
    loader = importlib.machinery.SourceFileLoader("github_allowlist_check", HELPER)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


helper = load_helper()

ALLOWED = [
    ".github/workflows/release.yml",
    ".github/workflows/gate-shards.yml",
    ".github/actions/pipeline-job/action.yml",
]


class GithubAllowlistTest(unittest.TestCase):
    def test_generated_workflow_names_are_accepted(self):
        for name in [
            "bongos-dispatch.yml",
            "bongos-timer.yml",
            "bongos-verify.yml",
            "bongos-fan.yml",
            "bongos-lane-implement.yml",
        ]:
            path = ".github/workflows/" + name
            self.assertEqual(helper.disallowed([path], ALLOWED), [], path)

    def test_exact_names_are_accepted(self):
        self.assertEqual(helper.disallowed(ALLOWED, ALLOWED), [])

    def test_other_paths_are_rejected(self):
        for path in [
            ".github/workflows/ci.yml",
            ".github/workflows/sub/bongos-x.yml",
            ".github/actions/bongos-x.yml",
            ".github/workflows/bongos-x.yaml",
        ]:
            self.assertEqual(helper.disallowed([path], ALLOWED), [path], path)

    def test_mixed_list_returns_only_bad_paths_in_order(self):
        paths = [
            ".github/workflows/release.yml",
            ".github/workflows/ci.yml",
            ".github/workflows/bongos-dispatch.yml",
            ".github/workflows/sub/bongos-x.yml",
        ]
        self.assertEqual(
            helper.disallowed(paths, ALLOWED),
            [".github/workflows/ci.yml", ".github/workflows/sub/bongos-x.yml"],
        )


if __name__ == "__main__":
    unittest.main()
