#!/usr/bin/env python3
"""Self-test of script/bongos/integration-core-check over fixture trees (standard library only)."""
import json
import os
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(os.path.dirname(HERE), "integration-core-check")

CLEAN = {
    "crates/bongos_integration_core/src/http.rs": (
        "pub fn loopback_url() {}\nfn resolve_endpoint() {}\n"
        "const MAX_RESPONSE_BYTES: usize = 1;\nlet p = RedirectPolicy::NoFollow;\n"
    ),
    "crates/bongos_server_install/src/pinned.rs": "pub fn ensure_installed() {}\n",
    "crates/bongos_a/src/a.rs": (
        "// fn loopback_url() and pinned::ensure_installed in a comment do not count\n"
        "fn spawn_ensure_installed() {}\n"
        "use bongos_server_install::install::ensure_installed;\n"
        "use bongos_server_install::pinned::{spawn_ensure_installed, Other};\n"
    ),
    "crates/http_client/src/http_client.rs": "fn resolve_endpoint() {}\n",
    "crates/bongos_notion_model/Cargo.toml": '[dependencies]\n# pulldown_cmark is not used\nserde = "1"\n',
    "crates/bongos_notion_model/src/lib.rs": "// pulldown_cmark mentioned in a comment\n",
    "crates/bongos_slack_engine/src/client_tests.rs": "assert_eq!(p, RedirectPolicy::NoFollow);\n",
    "crates/bongos_notion/src/client_tests.rs": "assert_eq!(p, RedirectPolicy::NoFollow);\n",
    "crates/bongos_kotlin/tests/pinned_fixtures.rs": "use bongos_server_install::pinned::ensure_installed;\n",
    "crates/bongos_a/target/x.rs": "fn loopback_url() {}\n",
}


def metadata(java_depends_on_kotlin=False, terraform_depends_on_kotlin=False):
    def package(name, dependencies):
        return {"name": name, "dependencies": [{"name": dep} for dep in dependencies]}

    return {
        "packages": [
            package("bongos_java", ["bongos_core"] + (["bongos_kotlin"] if java_depends_on_kotlin else [])),
            package("bongos_terraform", ["serde"] + (["bongos_kotlin"] if terraform_depends_on_kotlin else [])),
            package("bongos_kotlin", ["bongos_core"]),
        ]
    }


class IntegrationCoreCheck(unittest.TestCase):
    def run_check(self, files, meta=None):
        with tempfile.TemporaryDirectory() as root:
            for rel, text in {**CLEAN, **files}.items():
                path = os.path.join(root, rel)
                os.makedirs(os.path.dirname(path), exist_ok=True)
                with open(path, "w", encoding="utf-8") as handle:
                    handle.write(text)
            meta_path = os.path.join(root, "metadata.json")
            with open(meta_path, "w", encoding="utf-8") as handle:
                json.dump(meta if meta is not None else metadata(), handle)
            result = subprocess.run(
                [sys.executable, SCRIPT, root, "--metadata", meta_path], capture_output=True, text=True
            )
            return result.returncode, result.stdout + result.stderr

    def assert_fails(self, files, needle, meta=None):
        code, output = self.run_check(files, meta)
        self.assertEqual(code, 1, output)
        self.assertIn(needle, output)

    def test_clean_tree_passes(self):
        code, output = self.run_check({})
        self.assertEqual((code, output), (0, ""))

    def test_each_denied_helper_fails_outside_the_core(self):
        for text in (
            "fn loopback_url() {}\n",
            "fn resolve_endpoint(x: u8) {}\n",
            "let p = RedirectPolicy::NoFollow;\n",
            "const MAX_RESPONSE_BYTES: usize = 4;\n",
        ):
            with self.subTest(text=text):
                self.assert_fails({"crates/bongos_b/src/b.rs": text}, "crates/bongos_b/src/b.rs:1")

    def test_helper_near_misses_pass(self):
        code, output = self.run_check(
            {"crates/bongos_b/src/b.rs": "fn loopback_url_for() {}\nconst MAX_RESPONSE_BYTES_X: u8 = 1;\n"}
        )
        self.assertEqual((code, output), (0, ""))

    def test_pulldown_cmark_fails_in_notion_model(self):
        self.assert_fails({"crates/bongos_notion_model/src/md.rs": "use pulldown_cmark::Parser;\n"}, "md.rs:1")
        self.assert_fails(
            {"crates/bongos_notion_model/Cargo.toml": "[dependencies]\npulldown_cmark.workspace = true\n"},
            "Cargo.toml:2",
        )
        self.assert_fails(
            {"crates/bongos_notion_model/Cargo.toml": "[dependencies]\npulldown-cmark.workspace = true\n"},
            "Cargo.toml:2",
        )

    def test_allowed_client_tests_still_deny_other_helpers(self):
        self.assert_fails(
            {"crates/bongos_notion/src/client_tests.rs": "fn loopback_url() {}\n"}, "client_tests.rs:1"
        )
        code, output = self.run_check(
            {"crates/bongos_notion/src/client_tests.rs": "let p = RedirectPolicy::NoFollow;\n"}
        )
        self.assertEqual((code, output), (0, ""))

    def test_pulldown_cmark_is_fine_elsewhere(self):
        code, _ = self.run_check({"crates/bongos_markdown_model/src/m.rs": "use pulldown_cmark::Parser;\n"})
        self.assertEqual(code, 0)

    def test_pinned_call_fails(self):
        self.assert_fails(
            {"crates/bongos_b/src/b.rs": "fn f() { pinned::ensure_installed(x); }\n"}, "b.rs:1"
        )

    def test_pinned_import_fails_including_multi_line(self):
        self.assert_fails(
            {"crates/bongos_b/src/b.rs": "use x::pinned::{Other, ensure_installed};\n"}, "b.rs:1"
        )
        self.assert_fails(
            {"crates/bongos_b/src/b.rs": "use x::pinned::{\n    Other,\n    ensure_installed,\n};\n"}, "b.rs:1"
        )

    def test_pinned_is_fine_in_the_installer_and_for_near_misses(self):
        code, output = self.run_check(
            {
                "crates/bongos_server_install/src/other.rs": "use crate::pinned::ensure_installed;\n",
                "crates/bongos_b/src/b.rs": "use x::install::ensure_installed;\nfn spawn_ensure_installed() {}\n",
            }
        )
        self.assertEqual((code, output), (0, ""))

    def test_language_crates_must_not_depend_on_kotlin(self):
        self.assert_fails({}, "bongos_java depends on bongos_kotlin", metadata(java_depends_on_kotlin=True))
        self.assert_fails(
            {}, "bongos_terraform depends on bongos_kotlin", metadata(terraform_depends_on_kotlin=True)
        )


if __name__ == "__main__":
    unittest.main()
