#!/usr/bin/env python3
"""Self-test of script/bongos/hosted-seam-check over canned source trees (standard library only)."""
import os
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
GUARD = os.path.join(os.path.dirname(HERE), "hosted-seam-check")

SHELL = "crates/bongos_hosted_model/src/generate/shell.rs"
OTHER = "crates/bongos_hosted_model/src/generate/steps.rs"
SCOPE = "crates/bongos_project_profile_model/src/scope.rs"
TOKENS = "crates/bongos_hosted_model/src/tokens.rs"
USER = "crates/bongos_x/src/a.rs"


def run(files):
    with tempfile.TemporaryDirectory() as root:
        for rel, text in files.items():
            path = os.path.join(root, rel)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w", encoding="utf-8") as handle:
                handle.write(text)
        done = subprocess.run(
            [sys.executable, "-B", GUARD, "--root", root],
            capture_output=True,
            text=True,
        )
        return done.returncode, done.stdout + done.stderr


class HostedSeamTest(unittest.TestCase):
    def test_shell_tools_stay_in_shell_rs(self):
        code, _ = run({SHELL: 'let t = "mktemp -d; sha256sum";\n', "crates/bongos_hosted_model/src/a_tests.rs": "sha256sum\n"})
        self.assertEqual(code, 0)
        code, out = run({OTHER: 'fn f() {\n    let t = "sha256sum x";\n}\n'})
        self.assertEqual(code, 1)
        self.assertIn(f"rule 1: {OTHER}:2", out)

    def test_scope_prefix_stays_in_scope_rs(self):
        text = 'fn f(scope: &str) {\n    scope\n        .starts_with("kind:");\n    let l = ["kind:", "lane:"];\n}\n'
        code, _ = run({SCOPE: text})
        self.assertEqual(code, 0)
        code, out = run({USER: text})
        self.assertEqual(code, 1)
        self.assertIn(f"rule 2: {USER}:2", out)
        self.assertIn(f"rule 2: {USER}:4", out)

    def test_token_variable_ratchet(self):
        bare = "struct A { token_variable: SecretName }\n"
        owned = "struct A { token_variable: &str, other: String }\nfn f() { let token_variable: String; }\n"
        code, out = run({USER: owned + bare * 3})
        self.assertEqual(code, 0)
        self.assertIn("token_variable sites: 3", out)
        code, out = run({USER: bare * 4})
        self.assertEqual(code, 1)
        self.assertIn("rule 3", out)
        code, out = run({USER: bare})
        self.assertEqual(code, 0)
        self.assertIn("lower the budget to 1", out)

    def test_actions_list_ratchet(self):
        listed = "const L: [&str; 2] = [\n    ACTIONS_API_ENV,\n    GITHUB_TOKEN_ENV\n];\n"
        code, out = run({TOKENS: listed * 3})
        self.assertEqual(code, 0)
        self.assertIn("Actions token lists: 0", out)
        code, out = run({USER: listed})
        self.assertEqual(code, 1)
        self.assertIn(f"rule 4: {USER}:1", out)
        code, out = run({"crates/bongos_x/src/b.rs": "x = [GITHUB_TOKEN_ENV, ACTIONS_API_ENV, \"GH_TOKEN\"];\n"})
        self.assertEqual(code, 1)
        self.assertIn("rule 4", out)


if __name__ == "__main__":
    unittest.main()
