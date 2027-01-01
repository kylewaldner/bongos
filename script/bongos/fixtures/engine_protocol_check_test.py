#!/usr/bin/env python3
"""Self-test of script/bongos/engine-protocol-check over fixture trees (standard library only)."""
import os
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(os.path.dirname(HERE), "engine-protocol-check")
CEILINGS = os.path.join(os.path.dirname(HERE), "engine-protocol-ceilings")

CLEAN = {
    "crates/bongos_engine_host/Cargo.toml": (
        '[package]\nname = "bongos_engine_host"\n\n[dependencies]\nbongos_engine_protocol.workspace = true\n\n'
        "[dev-dependencies]\n# bongos_engine_cli is only named in a comment\n"
    ),
    "crates/bongos_engine_protocol/src/wire.rs": (
        'fn hello() { json!({"message": "hello"}); let v = payload["verb"].as_str(); }\n'
    ),
    "crates/bongos_lanes/src/a.rs": "fn run() -> Out { Out::fail(ExitClass::Usage, x) }\n// fail(9) in a comment\n",
    "crates/bongos_lanes/src/a_tests.rs": 'fn t() { fail(7); payload["verb"] == "x"; }\n',
    "crates/cli/src/main.rs": "fn main() { process::exit(1); }\n",
}
CEILINGS_TEXT = "exit_literal 1: x\n"
ONE_LITERAL = {"crates/bongos_lanes/src/b.rs": "fn f() { fail(2, x); }\n"}


def run(root, ceilings):
    result = subprocess.run([sys.executable, SCRIPT, root, ceilings], capture_output=True, text=True)
    return result.returncode, result.stdout + result.stderr


class EngineProtocolCheckTest(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.root = os.path.join(self.dir.name, "tree")
        self.ceilings = os.path.join(self.dir.name, "ceilings")
        with open(self.ceilings, "w", encoding="utf-8") as handle:
            handle.write(CEILINGS_TEXT)
        self.write(CLEAN)
        self.write(ONE_LITERAL)

    def write(self, files):
        for rel, text in files.items():
            path = os.path.join(self.root, rel)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w", encoding="utf-8") as handle:
                handle.write(text)

    def assert_fails(self, rule):
        code, output = run(self.root, self.ceilings)
        self.assertEqual(code, 1, output)
        self.assertIn(rule, output)
        self.assertIn("bongos_engine_protocol", output)

    def test_the_clean_tree_passes(self):
        code, output = run(self.root, self.ceilings)
        self.assertEqual(code, 0, output)

    def test_an_engine_host_depending_on_the_command_line_fails(self):
        self.write({"crates/bongos_engine_host/Cargo.toml": "[dependencies]\nbongos_engine_cli = { path = \"../x\" }\n"})
        self.assert_fails("host_dependency")

    def test_the_command_line_as_a_dependency_table_fails(self):
        for header in ("[dependencies.bongos_engine_cli]", "[target.'cfg(unix)'.dependencies.bongos_engine_cli]"):
            with self.subTest(header=header):
                self.write({"crates/bongos_engine_host/Cargo.toml": f'{header}\npath = "../x"\n'})
                self.assert_fails("host_dependency")

    def test_the_command_line_in_a_target_dependencies_table_fails(self):
        self.write({"crates/bongos_engine_host/Cargo.toml": "[target.'cfg(unix)'.dependencies]\nbongos_engine_cli.workspace = true\n"})
        self.assert_fails("host_dependency")

    def test_an_empty_inline_test_module_does_not_hide_production_code(self):
        self.write({"crates/bongos_engine_host/src/q.rs": "#[cfg(test)]\nmod tests {\n}\nfn m() { fail(8); }\n"})
        self.assert_fails("exit_literal")

    def test_a_hand_built_hello_or_request_fails(self):
        for word in ("hello", "request"):
            with self.subTest(word=word):
                self.write({"crates/bongos_lanes/src/c.rs": f'fn m() {{ json!({{"message": "{word}"}}); }}\n'})
                self.assert_fails("wire_message")

    def test_a_payload_verb_read_fails(self):
        for text in ('let v = payload["verb"].as_str();', 'if x["payload"]["verb"] == "a" {}', 'payload["verb"]\n    .as_str()'):
            with self.subTest(text=text):
                self.write({"crates/bongos_hosted_setup/src/c.rs": f"fn m() {{ {text} }}\n"})
                self.assert_fails("payload_verb")

    def test_exit_literals_above_the_ceiling_fail(self):
        for text in ("code: 3,", "Exit::new(4)", "const EXIT_BAD: i32 = 5;", "const X_EXIT_CODE: i32 = 6;", "process::exit(2)"):
            with self.subTest(text=text):
                self.write({"crates/bongos_engine_cli/src/c.rs": f"fn m() {{ {text} }}\n"})
                self.assert_fails("exit_literal")

    def test_exit_literals_outside_the_table_crates_do_not_count(self):
        self.write({"crates/other/src/c.rs": "fn m() { fail(3); }\n"})
        code, output = run(self.root, self.ceilings)
        self.assertEqual(code, 0, output)

    def test_the_allowlisted_spots_pass(self):
        lines = ["\n"] * 278 + ['let verb = match payload["verb"].as_str() {\n'] + ["\n"] * 10
        lines += ['let is_run = payload["verb"].as_str() == Some("run");\n']
        decoder = ["\n"] * 250 + ['let name = payload["verb"].as_str();\n']
        self.write(
            {
                "crates/bongos_authority/src/headless.rs": "".join(lines),
                "crates/bongos_hosted_model/src/github_request.rs": "".join(decoder),
            }
        )
        code, output = run(self.root, self.ceilings)
        self.assertEqual(code, 0, output)
        self.write({"crates/bongos_authority/src/headless.rs": '\n\nlet v = payload["verb"].as_str();\n'})
        self.assert_fails("payload_verb")
        self.write({"crates/bongos_lanes/src/github_host.rs": 'fn m() { payload["verb"]\n.as_str(); }\n'})
        self.assert_fails("payload_verb")

    def test_an_inline_test_module_is_not_counted(self):
        self.write({"crates/bongos_engine_host/src/p.rs": '#[cfg(test)]\nmod tests {\n    const G: &str = r#"{"message":"request"}"#; fn t() { fail(8); }\n}\n'})
        code, output = run(self.root, self.ceilings)
        self.assertEqual(code, 0, output)

    def test_a_lower_count_passes_and_prints_the_number(self):
        os.remove(os.path.join(self.root, "crates/bongos_lanes/src/b.rs"))
        code, output = run(self.root, self.ceilings)
        self.assertEqual(code, 0, output)
        self.assertIn("exit_literal is down to 0", output)

    def test_the_real_ceilings_file_parses(self):
        code, output = run(self.root, CEILINGS)
        self.assertIn(code, (0, 1), output)
        self.assertNotIn("Traceback", output)


if __name__ == "__main__":
    unittest.main()
