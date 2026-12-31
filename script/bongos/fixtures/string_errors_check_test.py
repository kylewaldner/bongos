#!/usr/bin/env python3
"""Self-test of script/bongos/string-errors-check over canned crate trees (standard library only)."""
import importlib.machinery
import importlib.util
import io
import os
import sys
import tempfile
import unittest
from contextlib import redirect_stdout

# Loading the helper must not leave a __pycache__ beside it in the checkout.
sys.dont_write_bytecode = True

HERE = os.path.dirname(os.path.abspath(__file__))
HELPER = os.path.join(os.path.dirname(HERE), "string-errors-check")


def load_helper():
    loader = importlib.machinery.SourceFileLoader("string_errors_check", HELPER)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


helper = load_helper()

A = "bongos_x/src/a.rs"

# One matching line for each named pattern, in the order of PATTERNS.
SAMPLES = [
    "if state != bongos_project_repo::ALREADY_LANDING {}",
    "if state == LANDING_ABANDONED {}",
    "if note == UNSAVED_EDITS {}",
    "if note  ==  WAITING_MASTER_SPLIT {}",
    'if note.starts_with("waiting for approval") {}',
    "if note.starts_with(APPROVAL_WAIT) {}",
    'if note.starts_with( "the landing failed") {}',
    "if note.starts_with(MASTER_MOVED_PREFIX) {}",
    "if note.starts_with(bongos_project_repo::SENT_AS_PULL_REQUEST) {}",
    "if note.starts_with(&check) {}",
    "if note.contains(RECORD_CHANGED) {}",
    "if note.contains(MASTER_MOVED) {}",
    "if note.contains(DOCUMENT_CHANGED) {}",
    "if note.contains(COMPATIBILITY_MARK_CHECK) {}",
    'if note.contains(&format!("at most {MAX_LOGS} logs")) {}',
    'if note.contains("already a working copy") {}',
    'if note.contains("locked") {}',
]


class StringErrorsCheckTest(unittest.TestCase):
    def tree(self, files):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        for rel, text in files.items():
            path = os.path.join(directory.name, rel)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w", encoding="utf-8") as handle:
                handle.write(text)
        return directory.name

    def counts(self, text, rel=A):
        return helper.scan(self.tree({rel: text}))["bongos_x"]

    def run_main(self, files, table, write=False):
        crates = self.tree(files)
        table_file = os.path.join(self.tree({"t.toml": table}), "t.toml")
        argv = ["x"] + (["--write"] if write else []) + ["--table", table_file, crates]
        out = io.StringIO()
        with redirect_stdout(out):
            code = helper.main(argv)
        with open(table_file, encoding="utf-8") as handle:
            return code, out.getvalue(), handle.read()

    def section(self, crate="bongos_x", results=1, matches=0):
        return f"[crates.{crate}]\nstring_results = {results}\ntext_matches = {matches}\n"

    def test_nested_generics(self):
        text = (
            "fn a() -> Result<Vec<(A, B)>, String> {}\n"
            "fn b() -> std::result::Result<HashMap<K, Vec<V>>, String> {}\n"
            "fn c() -> Result<Box<dyn Fn(A, B) -> C>, String> {}\n"
            "fn d() -> Result<Option<String>, Error> {}\n"
            "fn e() -> anyhow::Result<String> {}\n"
            "fn f() -> Result<(), Vec<String>> {}\n"
        )
        self.assertEqual(self.counts(text), [3, 0])

    def test_comments_and_strings(self):
        text = (
            "// fn a() -> Result<(), String>\n"
            "/* fn b() -> Result<(), String> /* nested */ note == LANDING_ABANDONED */\n"
            'const T: &str = "Result<(), String>";\n'
            'fn c(n: &str) -> bool { n.contains("locked") }\n'
            "fn d() -> Result<(), String> {}\n"
        )
        self.assertEqual(self.counts(text), [1, 1])

    def test_cfg_test_items_and_test_files_are_skipped(self):
        text = (
            "fn prod() -> Result<(), String> {}\n"
            "#[cfg(test)]\nmod tests { fn t() -> Result<(), String> { if a == UNSAVED_EDITS {} } }\n"
            "#[cfg(test)]\nfn helper() -> Result<(), String> {}\n"
            "#[cfg(test)]\nuse a::{b, c};\n"
            '#[cfg(any(test, feature = "test-support"))]\nmod support { fn t() -> Result<(), String> { if a == UNSAVED_EDITS {} } }\n'
            '#[cfg(feature = "test-support")]\nfn fixture() -> Result<(), String> {}\n'
            "fn after() -> Result<(), String> {}\n"
        )
        files = {
            A: text,
            "bongos_x/src/x_tests.rs": "fn a() -> Result<(), String> {}\n",
            "bongos_x/src/tests.rs": "fn a() -> Result<(), String> {}\n",
            "bongos_x/src/test_support.rs": "fn a() -> Result<(), String> {}\n",
            "bongos_x/tests/it.rs": "fn a() -> Result<(), String> {}\n",
            "bongos_x/benches/b.rs": "fn a() -> Result<(), String> {}\n",
            "bongos_x/examples/e.rs": "fn a() -> Result<(), String> {}\n",
            "bongos_x/src/test_support/m.rs": "fn a() -> Result<(), String> {}\n",
            "bongos_test_support/src/a.rs": "fn a() -> Result<(), String> {}\n",
            "bongos_test_window/src/a.rs": "fn a() -> Result<(), String> {}\n",
            "bongos_keymap_tests/src/a.rs": "fn a() -> Result<(), String> {}\n",
        }
        counts = helper.scan(self.tree(files))
        self.assertEqual(counts["bongos_x"], [2, 0])
        self.assertEqual(sorted(counts), ["bongos_x"])

    def test_decoder_marker_skips_only_the_next_function(self):
        text = (
            "// string-errors-check: decoder (D4)\n"
            "fn decode(n: &str) -> Kind {\n    if n.contains(\"locked\") { return Kind::A; }\n    if n == LANDING_ABANDONED {}\n}\n"
            "fn other(n: &str) -> bool { n.contains(\"locked\") }\n"
        )
        self.assertEqual(self.counts(text), [0, 1])

    def test_a_rise_fails_naming_both_numbers(self):
        files = {A: "fn a() -> Result<(), String> {}\nfn b() -> Result<(), String> {}\n"}
        code, out, _ = self.run_main(files, helper.HEADER + "\n" + self.section(results=1))
        self.assertEqual(code, 1)
        self.assertEqual(out.strip(), "bongos_x: string_results 2, table 1")

    def test_a_fall_fails_asking_to_lower_the_table(self):
        files = {A: "fn a() -> Result<(), String> {}\n"}
        code, out, _ = self.run_main(files, helper.HEADER + "\n" + self.section(results=2))
        self.assertEqual(code, 1)
        self.assertIn("bongos_x: string_results 1, table 2; lower it in script/bongos/string-errors.toml", out)

    def test_missing_section_fails_and_write_fixes_it(self):
        files = {A: "fn a() -> Result<(), String> {}\n", "bongos_clean/src/a.rs": "fn a() {}\n"}
        code, out, _ = self.run_main(files, helper.HEADER)
        self.assertEqual(code, 1)
        self.assertIn("bongos_x: string_results 1, text_matches 0, no section", out)
        code, _, table = self.run_main(files, "", write=True)
        self.assertEqual(code, 0)
        self.assertEqual(table, helper.HEADER + "\n" + self.section())
        code, out, _ = self.run_main(files, table)
        self.assertEqual((code, out.startswith("string-errors-check: ok")), (0, True))

    def test_stale_section_fails(self):
        files = {A: "fn a() {}\n"}
        code, out, _ = self.run_main(files, helper.HEADER + "\n" + self.section(crate="bongos_gone"))
        self.assertEqual(code, 1)
        self.assertIn("bongos_gone: section in script/bongos/string-errors.toml names a crate that does not exist", out)

    def test_every_named_pattern_matches_alone(self):
        self.assertEqual(len(SAMPLES), len(helper.PATTERNS))
        for index, sample in enumerate(SAMPLES):
            with self.subTest(pattern=helper.PATTERNS[index]):
                self.assertEqual(self.counts(f"fn f() {{ {sample} }}\n"), [0, 1])


if __name__ == "__main__":
    unittest.main()
