#!/usr/bin/env python3
"""Self-test of script/bongos/git-layer-check over fixture trees (standard library only)."""
import os
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(os.path.dirname(HERE), "git-layer-check")
ZERO = "git_spawn 0: x\ngh_spawn 0: x\ntest_git_spawn 0: x\ngh_token_env 0: x\n"


class GitLayerCheck(unittest.TestCase):
    def run_check(self, files, ceilings=ZERO):
        with tempfile.TemporaryDirectory() as tmp:
            root = os.path.join(tmp, "root")
            os.makedirs(root)
            for rel, text in files.items():
                path = os.path.join(root, rel)
                os.makedirs(os.path.dirname(path), exist_ok=True)
                with open(path, "w", encoding="utf-8") as handle:
                    handle.write(text)
            ceil = os.path.join(tmp, "ceilings")
            with open(ceil, "w", encoding="utf-8") as handle:
                handle.write(ceilings)
            result = subprocess.run([sys.executable, SCRIPT, root, "--ceilings", ceil], capture_output=True, text=True)
            return result.returncode, result.stdout + result.stderr

    def count(self, files, kind):
        code, out = self.run_check(files, "# all raised\n" + "".join(f"{k} 999: x\n" for k in ("git_spawn", "gh_spawn", "test_git_spawn", "gh_token_env")))
        self.assertEqual(code, 0, out)
        line = [l for l in out.splitlines() if l.startswith(f"git-layer-check: {kind} ")][0]
        return int(line.split()[2])

    def prod(self, text):
        return {"crates/bongos_a/src/a.rs": text}

    def test_each_git_pattern_counts_once(self):
        for text in (
            "fn f() { std::process::Command::new(\"git\"); }",
            "fn f() { Command::new(git_binary); }",
            "fn f() { Command::new(&self.git); }",
            "fn f() { Command::new(self.git); }",
            "fn f() { util::command::new_command(\"git\"); }",
            "fn f() { smol::process::Command::new(\"git\"); }",
            "fn f() { new_std_command(\"git\"); }",
        ):
            self.assertEqual(self.count(self.prod(text), "git_spawn"), 1, text)

    def test_gh_counts_once(self):
        self.assertEqual(self.count(self.prod("fn f() { Command::new(\"gh\"); }"), "gh_spawn"), 1)
        self.assertEqual(self.count(self.prod("fn f() { Command::new(\"gh\"); }"), "git_spawn"), 0)

    def test_zero_cases(self):
        for text in (
            "fn f() { GitCommand::new(\"git\", &EXTENSIONS); }",
            "fn f() { GitCommand::new(git_binary, &PLAIN); }",
            "fn f() { GhCommand::new(\"gh\", x); }",
            "fn f() { my_new_command(x); }",
        ):
            for kind in ("git_spawn", "gh_spawn", "test_git_spawn"):
                self.assertEqual(self.count(self.prod(text), kind), 0, text)

    def test_allowlisted_paths_skipped(self):
        files = {
            "crates/bongos_git/src/lib.rs": "fn f() { Command::new(\"git\"); .env(\"GH_TOKEN\", t) }",
            "crates/bongos_test_support/src/git.rs": "fn f() { Command::new(\"git\"); }",
        }
        for kind in ("git_spawn", "test_git_spawn", "gh_token_env"):
            self.assertEqual(self.count(files, kind), 0)

    def test_cfg_test_module_counts_as_test(self):
        text = "fn a() { Command::new(\"git\"); }\n#[cfg(test)]\nmod t { fn b() { Command::new(\"git\"); Command::new(\"gh\"); } }\n"
        self.assertEqual(self.count(self.prod(text), "git_spawn"), 1)
        self.assertEqual(self.count(self.prod(text), "test_git_spawn"), 2)

    def test_test_files_count_as_test(self):
        for rel in ("crates/bongos_a/src/a_tests.rs", "crates/bongos_a/tests/it.rs", "crates/bongos_test_support/src/other.rs"):
            files = {rel: "fn f() { Command::new(\"git\"); }"}
            self.assertEqual(self.count(files, "test_git_spawn"), 1, rel)
            self.assertEqual(self.count(files, "git_spawn"), 0, rel)

    def test_gh_token_env_counts(self):
        self.assertEqual(self.count(self.prod("c.env(\"GH_TOKEN\", t);"), "gh_token_env"), 1)

    def test_above_ceiling_fails_with_message(self):
        code, out = self.run_check(self.prod("fn f() { Command::new(\"git\"); }"))
        self.assertEqual(code, 1)
        self.assertIn("git_spawn has 1, ceiling 0", out)
        self.assertIn("bongos_git::GitCommand", out)
        self.assertIn("One git and gh layer", out)

    def test_shipped_ceilings_are_all_zero_and_fail_a_raw_spawn(self):
        shipped = os.path.join(os.path.dirname(HERE), "git-layer-ceilings")
        with open(shipped, encoding="utf-8") as handle:
            text = handle.read()
        lines = [l for l in text.splitlines() if l and not l.startswith("#")]
        self.assertEqual(
            sorted(l.split()[0] for l in lines),
            ["gh_spawn", "gh_token_env", "git_spawn", "test_git_spawn"],
        )
        for line in lines:
            self.assertTrue(line.split()[1].startswith("0:"), line)
        code, out = self.run_check(self.prod("fn f() { Command::new(\"git\"); }"), text)
        self.assertEqual(code, 1)
        self.assertIn("git_spawn has 1, ceiling 0", out)
        self.assertIn("One git and gh layer", out)

    def test_below_ceiling_passes_and_prints_number(self):
        code, out = self.run_check(self.prod("fn f() { Command::new(\"git\"); }"), ZERO.replace("git_spawn 0", "git_spawn 3"))
        self.assertEqual(code, 0, out)
        self.assertIn("git-layer-check: git_spawn 1 (ceiling 3)", out)

    def test_empty_and_missing_trees_pass_with_zeros(self):
        for files in ({}, {"crates/bongos_a/src/a.rs": "fn f() {}"}):
            code, out = self.run_check(files)
            self.assertEqual(code, 0, out)
            self.assertIn("git_spawn 0 (ceiling 0)", out)


if __name__ == "__main__":
    unittest.main()
