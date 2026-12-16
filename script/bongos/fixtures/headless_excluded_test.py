#!/usr/bin/env python3
"""Self-test of script/bongos/headless-excluded-check over canned cargo tree output (standard library only)."""
import importlib.machinery
import importlib.util
import io
import os
import sys
import tempfile
import unittest

# Loading the helper must not leave a __pycache__ beside it in the checkout.
sys.dont_write_bytecode = True

HERE = os.path.dirname(os.path.abspath(__file__))
HELPER = os.path.join(os.path.dirname(HERE), "headless-excluded-check")


def load_helper():
    loader = importlib.machinery.SourceFileLoader("headless_excluded_check", HELPER)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


helper = load_helper()

CLEAN_TREE = """\
bongos_headless v0.1.0 (/src/crates/bongos_headless)
bongos_version v0.1.0 (/src/crates/bongos_version)
"""

DIRTY_TREE = """\
bongos_headless v0.1.0 (/src/crates/bongos_headless)
bongos_version v0.1.0 (/src/crates/bongos_version)
settings v0.1.0 (/src/crates/settings)
ui v0.1.0 (/src/crates/ui)
gpui v0.1.0 (/src/crates/gpui)
"""

UI_INVERSE = """\
0ui v0.1.0 (/src/crates/ui)
1settings v0.1.0 (/src/crates/settings)
2bongos_headless v0.1.0 (/src/crates/bongos_headless)
"""


class HeadlessExcludedTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="headless-excluded-test-")
        self.addCleanup(tmp.cleanup)
        self.root = tmp.name
        self.crates = os.path.join(self.root, "crates")
        for name in ["bongos_headless", "bongos_version", "ui", "settings"]:
            self.add_crate(name)
        with open(os.path.join(self.root, "Cargo.toml"), "w") as handle:
            handle.write('[workspace]\nmembers = [\n    "crates/ui",\n    "crates/settings",\n]\n')
        self.list_path = os.path.join(self.root, "headless-excluded-crates")
        self.write_list("# binary: bongos_headless\nui\nwgpu\n")
        self.tree_calls = []
        self.inverse_calls = []

    def add_crate(self, name, package=None):
        os.makedirs(os.path.join(self.crates, name))
        with open(os.path.join(self.crates, name, "Cargo.toml"), "w") as handle:
            handle.write('[package]\nname = "%s"\nversion = "0.1.0"\n' % (package or name))

    def write_list(self, text):
        with open(self.list_path, "w") as handle:
            handle.write(text)

    def run_check(self, tree=CLEAN_TREE, code=0, inverse=UI_INVERSE):
        def run_tree(binary):
            self.tree_calls.append(binary)
            return code, tree

        def run_inverse(crate, binary):
            self.inverse_calls.append((crate, binary))
            return inverse

        out = io.StringIO()
        result = helper.check(self.list_path, self.crates, run_tree, run_inverse, out)
        return result, out.getvalue()

    def test_clean_tree_passes(self):
        result, out = self.run_check()
        self.assertEqual(result, 0, out)
        self.assertEqual(out, "")
        self.assertEqual(self.tree_calls, ["bongos_headless"])
        self.assertEqual(self.inverse_calls, [])

    def test_listed_crate_in_tree_fails_naming_it_and_its_parent(self):
        result, out = self.run_check(tree=DIRTY_TREE)
        self.assertEqual(result, 1)
        self.assertIn("bongos: the headless binary's graph contains ui (via settings)", out)
        self.assertIn("2bongos_headless v0.1.0", out)
        self.assertEqual(self.inverse_calls, [("ui", "bongos_headless")])

    def test_third_party_listed_crate_in_tree_fails(self):
        tree = CLEAN_TREE + "wgpu v25.0.0\n"
        inverse = "0wgpu v25.0.0\n1gpui_wgpu v0.1.0 (/src/crates/gpui_wgpu)\n"
        result, out = self.run_check(tree=tree, inverse=inverse)
        self.assertEqual(result, 1)
        self.assertIn("contains wgpu (via gpui_wgpu)", out)

    def test_name_is_matched_whole_not_as_a_prefix(self):
        result, out = self.run_check(tree=CLEAN_TREE + "ui_input v0.1.0 (/src/crates/ui_input)\n")
        self.assertEqual(result, 0, out)

    def test_listed_first_party_crate_without_directory_fails(self):
        self.write_list("# binary: bongos_headless\nui\nbongos_gone\n")
        result, out = self.run_check()
        self.assertEqual(result, 1)
        self.assertIn("first-party crate bongos_gone", out)
        self.assertEqual(self.tree_calls, [])

    def test_workspace_member_without_directory_fails(self):
        with open(os.path.join(self.root, "Cargo.toml"), "a") as handle:
            handle.write('# "crates/menu"\n')
        self.write_list("# binary: bongos_headless\nmenu\n")
        result, out = self.run_check()
        self.assertEqual(result, 1)
        self.assertIn("first-party crate menu", out)

    def test_package_declared_in_another_directory_fails(self):
        self.add_crate("theme_dir", package="theme")
        self.write_list("# binary: bongos_headless\ntheme\n")
        result, out = self.run_check()
        self.assertEqual(result, 1)
        self.assertIn("crates/theme/Cargo.toml is missing", out)

    def test_third_party_name_absent_everywhere_passes(self):
        self.write_list("# binary: bongos_headless\nx11rb\nzed-scap\n")
        result, out = self.run_check()
        self.assertEqual(result, 0, out)

    def test_empty_tree_with_exit_zero_fails(self):
        result, out = self.run_check(tree="", code=0)
        self.assertEqual(result, 1)
        self.assertIn("bongos: cargo tree output does not contain bongos_headless", out)

    def test_tree_without_the_binary_line_fails(self):
        tree = "├── ui v0.1.0 (/x)\n└── bongos_version v0.1.0 (/y)\n"
        result, out = self.run_check(tree=tree, code=0)
        self.assertEqual(result, 1)
        self.assertIn("bongos: cargo tree output does not contain bongos_headless", out)

    def test_failing_cargo_tree_fails(self):
        result, out = self.run_check(tree="error: package not found\n", code=101)
        self.assertEqual(result, 1)
        self.assertIn("bongos: cargo tree failed", out)

    def test_missing_list_file_fails(self):
        os.remove(self.list_path)
        result, out = self.run_check()
        self.assertEqual(result, 1)
        self.assertIn("cannot read the headless exclusion list", out)
        self.assertEqual(self.tree_calls, [])

    def test_list_without_binary_line_fails(self):
        self.write_list("ui\n")
        result, out = self.run_check()
        self.assertEqual(result, 1)
        self.assertIn("# binary: <package>", out)

    def test_comments_and_blank_lines_are_ignored(self):
        self.write_list("# binary: bongos_headless\n\n# the UI\n   \n  ui  \n# settings\n")
        result, out = self.run_check(tree=DIRTY_TREE)
        self.assertEqual(result, 1)
        self.assertEqual(self.inverse_calls, [("ui", "bongos_headless")])
        self.assertNotIn("contains settings", out)


if __name__ == "__main__":
    unittest.main()
