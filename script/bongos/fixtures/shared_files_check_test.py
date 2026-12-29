#!/usr/bin/env python3
"""Self-test of script/bongos/shared-files-check over fixture trees (standard library only, offline)."""
import importlib.machinery
import importlib.util
import os
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True

HERE = os.path.dirname(os.path.abspath(__file__))
HELPER = os.path.join(os.path.dirname(HERE), "shared-files-check")


def load_helper():
    loader = importlib.machinery.SourceFileLoader("shared_files_check", HELPER)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


helper = load_helper()

CLEAN = {
    "Cargo.toml": 'members = [\n    "crates/*",\n    "crates/refineable/derive_refineable",\n    "tooling/perf",\n]\n',
    "crates/command_palette_hooks/Cargo.toml": "",
    "crates/command_palette_hooks/src/lib.rs": "fn sync_palette() {}\nfn say_off() {}\n",
    "crates/settings/Cargo.toml": "",
    "crates/settings/src/vscode_import.rs": (
        "impl VsCodeSettings {\n"
        "    pub fn settings_content(&self) -> SettingsContent {\n"
        "        SettingsContent {\n"
        "            proxy: self.read_string(\"http.proxy\"),\n"
        "            workspace: WorkspaceContent { ..Default::default() },\n"
        "            ..Default::default()\n"
        "        }\n"
        "    }\n"
        "}\n"
    ),
    "crates/refineable/Cargo.toml": "",
    "crates/refineable/derive_refineable/Cargo.toml": "",
}


class SharedFilesTest(unittest.TestCase):
    def tree(self, changes=None):
        files = dict(CLEAN)
        for rel, text in (changes or {}).items():
            if text is None:
                files.pop(rel, None)
            else:
                files[rel] = text
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        for rel, text in files.items():
            path = os.path.join(directory.name, rel)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w", encoding="utf-8") as handle:
                handle.write(text)
        subprocess.run(["git", "-C", directory.name, "init", "-q"], check=True)
        subprocess.run(["git", "-C", directory.name, "add", "-f", "."], check=True)
        return directory.name

    def errors(self, changes=None):
        return helper.problems(self.tree(changes))[0]

    def test_clean_tree_passes(self):
        self.assertEqual(self.errors(), [])

    def test_added_palette_copy_fails(self):
        for name in ("sync_palette", "say_off"):
            with self.subTest(name):
                errors = self.errors({"crates/bongos_x/Cargo.toml": "", "crates/bongos_x/src/lib.rs": f"fn {name}(cx: &mut App) {{}}\n"})
                self.assertEqual(len(errors), 1)
                self.assertIn("use command_palette_hooks::FeatureGate (CLAUDE.md, Where a feature's shared pieces go)", errors[0])

    def test_a_palette_function_in_a_comment_passes(self):
        self.assertEqual(self.errors({"crates/settings/src/a.rs": "// fn sync_palette is gone\n"}), [])

    def test_importer_without_the_tail_fails(self):
        text = CLEAN["crates/settings/src/vscode_import.rs"].replace("            ..Default::default()\n        }\n    }", "        }\n    }")
        errors = self.errors({"crates/settings/src/vscode_import.rs": text})
        self.assertEqual(len(errors), 1)
        self.assertIn("..Default::default()", errors[0])

    def test_explicit_member_fails(self):
        errors = self.errors({"Cargo.toml": 'members = ["crates/*", "crates/settings", "tooling/perf"]\n'})
        self.assertEqual(len(errors), 1)
        self.assertIn('"crates/settings"', errors[0])

    def test_missing_glob_fails(self):
        errors = self.errors({"Cargo.toml": 'members = ["tooling/perf"]\n'})
        self.assertEqual(len(errors), 1)
        self.assertIn('"crates/*"', errors[0])

    def test_folder_without_cargo_toml_fails(self):
        errors = self.errors({"crates/leftover/src/lib.rs": "pub fn a() {}\n"})
        self.assertEqual(len(errors), 1)
        self.assertIn("crates/leftover", errors[0])

    def test_main_exit_codes(self):
        bad = self.tree({"crates/leftover/src/lib.rs": ""})
        good = self.tree()
        with open(os.devnull, "w") as sink:
            stdout, sys.stdout = sys.stdout, sink
            try:
                self.assertEqual(helper.main(["x", bad]), 1)
                self.assertEqual(helper.main(["x", good]), 0)
                self.assertEqual(helper.main(["x"]), 2)
            finally:
                sys.stdout = stdout


if __name__ == "__main__":
    unittest.main()
