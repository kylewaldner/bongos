#!/usr/bin/env python3
"""Self-test of script/bongos/test-support-check over fixture trees (standard library only)."""
import os
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(os.path.dirname(HERE), "test-support-check")

CEILINGS = """excluded_crates = ["bongos_lanes"]
[ceilings]
keymap_test_files = 44
app_state_test = 167
multi_workspace_test_new = 202
load_themes_just_base = 109
fake_authority_system = 4
fake_task_source = 0
fake_flaky_queue = 0
fake_registry_repo = 0
fake_project_port = 0
fake_engine_port = 0
fake_host_port = 0
"""

IMPL = "impl AuthoritySystem for Fake {}\n"


class TestSupportCheckTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="test-support-check-test-")
        self.addCleanup(tmp.cleanup)
        self.root = tmp.name
        os.makedirs(os.path.join(self.root, "crates"))
        # Fixed ceilings, so the tests do not move when the real ones are lowered.
        self.ceilings = os.path.join(self.root, "ceilings.toml")
        with open(self.ceilings, "w") as handle:
            handle.write(CEILINGS)

    def write(self, rel, text):
        path = os.path.join(self.root, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as handle:
            handle.write(text)

    def run_check(self):
        result = subprocess.run(
            [sys.executable, "-B", SCRIPT, "--root", self.root, "--ceilings", self.ceilings],
            capture_output=True,
            text=True,
        )
        return result.returncode, result.stdout + result.stderr

    def passes(self):
        code, out = self.run_check()
        self.assertEqual(code, 0, out)
        return out

    def fails(self, *needles):
        code, out = self.run_check()
        self.assertEqual(code, 1, out)
        for needle in needles:
            self.assertIn(needle, out)
        return out

    def test_empty_tree_sits_below_every_ceiling(self):
        # An empty tree is below the nonzero ceilings.
        out = self.passes()
        self.assertIn("lower the ceiling to 0 for app_state_test", out)

    def test_count_drop_passes_with_note(self):
        self.write("crates/bongos_a/src/x.rs", "fn a() { AppState::test(cx); }\n")
        out = self.passes()
        self.assertIn("lower the ceiling to 1 for app_state_test", out)

    def test_count_rise_fails_naming_the_rule(self):
        self.write("crates/bongos_a/src/x.rs", "AppState::test(cx);\n" * 1000)
        self.fails("app_state_test", "1000", "above its ceiling")

    def test_keymap_file_count(self):
        self.write("crates/bongos/src/a/b_keymap_tests.rs", "")
        self.write("crates/bongos/src/c_keymap_tests.rs", "")
        self.write("crates/bongos/src/d_tests.rs", "")
        out = self.passes()
        self.assertIn("lower the ceiling to 2 for keymap_test_files", out)

    def test_inline_cfg_test_impl_counts_only_after_the_gate(self):
        self.write("crates/bongos_a/src/before.rs", IMPL + "#[cfg(test)]\nmod t {}\n")
        self.write("crates/bongos_a/src/after.rs", "#[cfg(test)]\nmod t {\n" + IMPL + "}\n")
        out = self.passes()
        self.assertIn("lower the ceiling to 1 for fake_authority_system", out)

    def test_test_files_count_every_line(self):
        self.write("crates/bongos_a/src/x_tests.rs", IMPL)
        self.write("crates/bongos_a/tests/y.rs", "impl bongos_project_repo::AuthoritySystem for Y {}\n")
        self.write("crates/bongos_a/src/test_world.rs", IMPL)
        self.write("crates/bongos_a/src/plain.rs", IMPL)
        out = self.passes()
        self.assertIn("lower the ceiling to 3 for fake_authority_system", out)

    def test_own_test_support_files_are_not_counted(self):
        self.write("crates/bongos_a/src/test_support.rs", "#[cfg(test)]\n" + IMPL)
        self.write("crates/bongos_a/src/test_support/fakes.rs", "#[cfg(test)]\n" + IMPL)
        out = self.passes()
        self.assertIn("lower the ceiling to 0 for fake_authority_system", out)

    def test_second_fake_of_a_port_fails(self):
        for rule, trait in (
            ("fake_project_port", "ProjectPort"),
            ("fake_engine_port", "EnginePort"),
            ("fake_host_port", "HostPort"),
        ):
            with self.subTest(rule=rule):
                self.write("crates/bongos_a/src/x_tests.rs", "impl %s for Fake {}\nimpl %s for Other {}\n" % (trait, trait))
                self.fails(rule, "above its ceiling")
                os.remove(os.path.join(self.root, "crates/bongos_a/src/x_tests.rs"))
                self.passes()

    def test_excluded_crate_is_skipped_for_counts(self):
        self.write("crates/bongos_lanes/src/x_tests.rs", "AppState::test(cx);\n" * 1000 + IMPL)
        out = self.passes()
        self.assertIn("lower the ceiling to 0 for app_state_test", out)

    def test_excluded_crate_is_skipped_for_deny_patterns(self):
        self.write("crates/bongos_lanes/src/lib.rs", "mod test_support;\n")
        self.write(
            "crates/bongos_lanes/Cargo.toml",
            "[package]\nname = \"bongos_lanes\"\n[dependencies]\nbongos_test_support = { workspace = true }\n",
        )
        self.passes()

    def test_shared_crates_are_not_counted(self):
        text = "AppState::test(cx);\nMultiWorkspace::test_new(w);\n" + IMPL
        self.write("crates/bongos_test_window/src/lib.rs", text)
        self.write("crates/bongos_test_support/src/x_tests.rs", text)
        self.write("crates/bongos_keymap_tests/src/harness.rs", text)
        out = self.passes()
        self.assertIn("lower the ceiling to 0 for app_state_test", out)
        self.assertIn("lower the ceiling to 0 for multi_workspace_test_new", out)
        self.assertIn("lower the ceiling to 0 for fake_authority_system", out)

    def test_ungated_mod_test_support_fails(self):
        for i, decl in enumerate(["mod test_support;", "pub mod test_support {", "pub(crate) mod test_support;"]):
            self.write("crates/bongos_a/src/lib%d.rs" % i, "fn f() {}\n\n" + decl + "\n")
        out = self.fails("crates/bongos_a/src/lib0.rs:3", "lib1.rs:3", "lib2.rs:3")
        self.assertEqual(out.count("is not gated"), 3)

    def test_unrelated_attribute_does_not_gate(self):
        self.write("crates/bongos_a/src/lib.rs", "#[allow(dead_code)]\nmod test_support;\n")
        self.fails("lib.rs:2")

    def test_gated_modules_pass(self):
        self.write(
            "crates/bongos_a/src/a.rs",
            "#[cfg(test)]\n#[cfg_attr(not(test), allow(unused))]\nmod test_support;\n",
        )
        self.write(
            "crates/bongos_a/src/b.rs",
            '#[cfg(any(test, feature = "test-support"))]\npub mod test_support;\n',
        )
        self.write(
            "crates/bongos_a/src/c.rs",
            '#[cfg(any(\n    test,\n    feature = "test-support"\n))]\n#[allow(dead_code)]\npub mod test_support;\n',
        )
        self.passes()

    def test_shared_test_crate_outside_dev_dependencies_fails(self):
        cases = {
            "a": "[dependencies]\nbongos_test_support.workspace = true\n",
            "b": "[build-dependencies]\nbongos_test_window = { workspace = true }\n",
            "c": "[dependencies.bongos_keymap_tests]\nworkspace = true\n",
            "d": "[target.'cfg(unix)'.dependencies]\nbongos_test_support = \"1\"\n",
        }
        for name, body in cases.items():
            self.write("crates/bongos_%s/Cargo.toml" % name, "[package]\nname = \"x\"\n" + body)
        out = self.fails("bongos_a/Cargo.toml", "bongos_b/Cargo.toml", "bongos_c/Cargo.toml", "bongos_d/Cargo.toml")
        self.assertEqual(out.count("may only be a dev-dependency"), 4)

    def test_dev_dependencies_and_shared_manifests_pass(self):
        self.write(
            "crates/bongos_a/Cargo.toml",
            "[package]\nname = \"x\"\n[dev-dependencies]\nbongos_test_support = { workspace = true }\n"
            "[target.'cfg(unix)'.dev-dependencies]\nbongos_test_window.workspace = true\n",
        )
        self.write(
            "crates/bongos_test_window/Cargo.toml",
            "[package]\nname = \"bongos_test_window\"\n[dependencies]\nbongos_test_support.workspace = true\n",
        )
        self.passes()


if __name__ == "__main__":
    unittest.main()
