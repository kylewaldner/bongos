#!/usr/bin/env python3
"""Self-test of script/bongos/redaction-check over canned source trees (standard library only)."""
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
HELPER = os.path.join(os.path.dirname(HERE), "redaction-check")


def load_helper():
    loader = importlib.machinery.SourceFileLoader("redaction_check", HELPER)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


helper = load_helper()

A = "bongos_x/src/a.rs"


class RedactionCheckTest(unittest.TestCase):
    def tree(self, files):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        for rel, text in files.items():
            path = os.path.join(directory.name, rel)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w", encoding="utf-8") as handle:
                handle.write(text)
        return directory.name

    def scan(self, files):
        return helper.scan(self.tree(files))

    def names(self, text, rel=A):
        return [(kind, name) for _, _, kind, name in self.scan({rel: text})]

    def run_main(self, files, budget):
        crates = self.tree(files)
        budget_file = os.path.join(self.tree({"budget.txt": budget}), "budget.txt")
        out = io.StringIO()
        with redirect_stdout(out):
            code = helper.main(["x", crates, budget_file])
        return code, out.getvalue()

    def test_planted_function_is_counted(self):
        self.assertEqual(self.names("fn scrub_x(text: &str) -> String { text.to_string() }\n"), [("fn", "scrub_x")])

    def test_qualifiers_generics_and_value_types(self):
        text = (
            "pub(crate) async fn redact_a<T: Into<String>>(v: &mut serde_json::Value) {}\n"
            "pub const fn scrubbed_b(s: String) {}\n"
            "fn redact_c(t: &toml::Value) {}\n"
        )
        self.assertEqual([n for _, n in self.names(text)], ["redact_a", "scrubbed_b", "redact_c"])

    def test_planted_closure_is_counted(self):
        self.assertEqual(self.names("fn f() { let redact = |text: &str| text.to_string(); }\n"), [("closure", "redact")])

    def test_untyped_closure_is_not_counted(self):
        self.assertEqual(self.names("fn f() { let redact = |text| text; let mut scrub = move |t| t; }\n"), [])

    def test_test_attributes_are_not_counted(self):
        text = (
            "#[test]\nfn scrub_case(text: &str) {}\n"
            "#[gpui::test]\nasync fn redact_case(text: &str) {}\n"
            "#[tokio::test]\n#[ignore]\nfn scrub_other(text: &str) {}\n"
        )
        self.assertEqual(self.names(text), [])

    def test_cfg_test_module_is_skipped_and_code_after_it_counts(self):
        text = (
            "#[cfg(test)]\nmod tests {\n    fn scrub_in(text: &str) { if true { } }\n    mod inner { fn redact_in(t: &str) {} }\n}\n"
            "fn scrub_after(text: &str) {}\n"
        )
        self.assertEqual(self.scan({A: text}), [(A, 6, "fn", "scrub_after")])

    def test_cfg_test_module_declaration_skips_nothing(self):
        self.assertEqual(self.names("#[cfg(test)]\nmod tests;\nfn scrub_a(text: &str) {}\n"), [("fn", "scrub_a")])

    def test_test_files_are_not_counted(self):
        text = "fn scrub_x(text: &str) {}\n"
        files = {
            "bongos_x/src/a_tests.rs": text,
            "bongos_x/src/tests.rs": text,
            "bongos_x/src/test_support.rs": text,
            "bongos_x/tests/it.rs": text,
            "bongos_x/src/tests/b.rs": text,
        }
        self.assertEqual(self.scan(files), [])

    def test_plumbing_without_text_parameter_is_not_counted(self):
        text = (
            "fn item_scrub_slot() {}\n"
            "fn set_item_scrub(f: Box<dyn Fn()>) {}\n"
            "fn fallback_scrub(env: &Env) {}\n"
            "fn redact_self(&self) {}\n"
        )
        self.assertEqual(self.names(text), [])

    def test_other_crates_are_not_counted(self):
        text = "fn scrub_x(text: &str) {}\n"
        files = {"util/src/redact.rs": text, "bongos_redact/src/lib.rs": text}
        self.assertEqual(self.scan(files), [])

    def test_trait_item_scrub_is_counted(self):
        self.assertEqual(self.names("pub trait ItemScrub { fn x(&self); }\ntrait ItemScrub<T> {}\n"), [("trait", "ItemScrub")] * 2)

    def test_text_only_inside_fn_type_is_not_counted(self):
        text = (
            "fn scrub_with(f: &dyn Fn(&str) -> String) {}\n"
            "fn fallback_scrub(env: &dyn Fn(&str) -> Option<String>) {}\n"
            "fn input_scrub(a: &Env, env: impl FnMut(&str)) {}\n"
        )
        self.assertEqual(self.names(text), [])

    def test_text_beside_fn_type_is_counted(self):
        text = "fn scrub_x(text: &str, env: &dyn Fn(&str) -> Option<String>) {}\n"
        self.assertEqual(self.names(text), [("fn", "scrub_x")])

    def test_name_part_must_match_exactly(self):
        self.assertEqual(self.names("fn scrubber_new(text: &str) {}\nfn unredact(text: &str) {}\n"), [])

    def test_comments_and_strings_are_ignored(self):
        text = '// fn scrub_a(text: &str) {}\n/* fn scrub_b(text: &str) {} */\nconst S: &str = "fn scrub_c(text: &str) {}";\n'
        self.assertEqual(self.names(text), [])

    def test_main_budget_equal_passes(self):
        code, out = self.run_main({A: "fn scrub_x(text: &str) {}\n"}, "1\n")
        self.assertEqual((code, out), (0, "redaction-check: ok (1)\n"))

    def test_main_over_budget_lists_file_and_line(self):
        code, out = self.run_main({A: "\nfn scrub_x(text: &str) {}\n"}, "0\n")
        self.assertEqual(code, 1)
        self.assertIn("bongos_x/src/a.rs:2: fn scrub_x", out)
        self.assertIn("bongos_redact::Redactor", out)

    def test_main_under_budget_prints_new_number(self):
        code, out = self.run_main({A: "fn scrub_x(text: &str) {}\n"}, "3\n")
        self.assertEqual(code, 1)
        self.assertIn("count is 1, below the budget 3; write 1 into script/bongos/redaction-budget.txt", out)

    def test_main_bad_budget_exits_2(self):
        code, _ = self.run_main({A: ""}, "many\n")
        self.assertEqual(code, 2)


if __name__ == "__main__":
    unittest.main()
