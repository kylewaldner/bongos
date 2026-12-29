#!/usr/bin/env python3
"""Self-test of script/bongos/forge-check over canned repository trees (standard library only)."""
import importlib.machinery
import importlib.util
import io
import os
import sys
import tempfile
import unittest
from contextlib import redirect_stdout

sys.dont_write_bytecode = True

HERE = os.path.dirname(os.path.abspath(__file__))
HELPER = os.path.join(os.path.dirname(HERE), "forge-check")


def load_helper():
    loader = importlib.machinery.SourceFileLoader("forge_check", HELPER)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


helper = load_helper()

CEILINGS = "excluded_crates = \nforge_impls = 1\ngh_spawns = 1\n"
IMPL = "impl bongos_forge::Forge for RetryingForge {}\n"
SPAWN = 'fn f() { let c = Command::new("gh"); }\n'
FORGE_ROOT = 'mod classify;\n#[cfg(any(test, feature = "test-support"))]\nmod fake;\n#[cfg(any(test, feature = "test-support"))]\nmod fake_git;\n'
DEV_DEP = '[dependencies]\nbongos_forge.workspace = true\n\n[dev-dependencies]\nbongos_forge = { workspace = true, features = ["test-support"] }\n'


def clean():
    return {
        "script/bongos/forge-ceilings.txt": CEILINGS,
        "crates/bongos_x/src/a.rs": IMPL + SPAWN,
        "crates/bongos_x/Cargo.toml": DEV_DEP,
        "crates/bongos_forge/src/bongos_forge.rs": FORGE_ROOT,
        "crates/bongos_forge/src/gh.rs": 'fn f() { new_command("gh"); }\nimpl Forge for GhForge {}\n',
    }


class ForgeCheckTest(unittest.TestCase):
    def run_check(self, **changes):
        files = clean()
        files.update(changes)
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        for rel, text in files.items():
            path = os.path.join(tmp.name, rel)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w", encoding="utf-8") as handle:
                handle.write(text)
        out = io.StringIO()
        with redirect_stdout(out):
            code = helper.main(["forge-check", tmp.name])
        return code, out.getvalue()

    def test_clean_tree_passes(self):
        self.assertEqual(self.run_check(), (0, ""))

    def test_second_forge_impl_fails(self):
        code, out = self.run_check(**{"crates/bongos_y/src/b.rs": "impl Forge for Other {}\n"})
        self.assertEqual(code, 1)
        self.assertIn("forge_impls is 2", out)

    def test_second_gh_spawn_fails(self):
        for name, text in [("command", SPAWN), ("new_command", 'fn f() { new_command("gh"); }\n')]:
            with self.subTest(name):
                code, out = self.run_check(**{"crates/bongos_y/src/b.rs": text})
                self.assertEqual(code, 1)
                self.assertIn("gh_spawns is 2", out)

    def test_excluded_crate_is_not_counted(self):
        code, _ = self.run_check(
            **{"script/bongos/forge-ceilings.txt": CEILINGS.replace("excluded_crates = ", "excluded_crates = bongos_y"), "crates/bongos_y/src/b.rs": SPAWN}
        )
        self.assertEqual(code, 0)

    def test_comment_is_not_counted(self):
        code, _ = self.run_check(**{"crates/bongos_y/src/b.rs": '// Command::new("gh")\n'})
        self.assertEqual(code, 0)

    def test_lower_count_passes_and_says_so(self):
        code, out = self.run_check(**{"crates/bongos_x/src/a.rs": IMPL})
        self.assertEqual(code, 0)
        self.assertIn("lower the ceiling to 0", out)

    def test_verify_rewrite_fails(self):
        text = 'fn f(m: String) { let n = m.replacen("verified", "verify: ok", 1); }\n'
        code, out = self.run_check(**{"crates/bongos_y/src/b.rs": text})
        self.assertEqual(code, 1)
        self.assertIn("verify", out)
        self.assertEqual(self.run_check(**{"crates/bongos_y/src/b.rs": 'fn f(m: String) { m.replacen("a", "b", 1); }\n'})[0], 0)

    def test_test_support_outside_dev_dependencies_fails(self):
        inline = '[dependencies]\nbongos_forge = { workspace = true, features = ["test-support"] }\n'
        table = '[dependencies.bongos_forge]\nworkspace = true\nfeatures = ["test-support"]\n'
        for name, text in [("inline", inline), ("table", table)]:
            with self.subTest(name):
                code, out = self.run_check(**{"crates/bongos_y/Cargo.toml": text})
                self.assertEqual(code, 1)
                self.assertIn("test-support", out)

    def test_test_support_in_dev_dependencies_passes(self):
        table = '[dev-dependencies.bongos_forge]\nworkspace = true\nfeatures = ["test-support"]\n'
        self.assertEqual(self.run_check(**{"crates/bongos_y/Cargo.toml": table})[0], 0)

    def test_ungated_mod_fake_fails(self):
        for name, text in [
            ("none", "mod classify;\nmod fake;\n"),
            ("other cfg", '#[cfg(test)]\nmod fake;\n'),
            ("gated fake_git only", FORGE_ROOT.replace('#[cfg(any(test, feature = "test-support"))]\nmod fake;\n', "mod fake;\n")),
        ]:
            with self.subTest(name):
                code, out = self.run_check(**{"crates/bongos_forge/src/bongos_forge.rs": text})
                self.assertEqual(code, 1)
                self.assertIn("mod fake", out)

    def test_usage_error(self):
        with redirect_stdout(io.StringIO()), redirect_stderr_null():
            self.assertEqual(helper.main(["x", "a", "b"]), 2)


def redirect_stderr_null():
    from contextlib import redirect_stderr

    return redirect_stderr(io.StringIO())


if __name__ == "__main__":
    unittest.main()
