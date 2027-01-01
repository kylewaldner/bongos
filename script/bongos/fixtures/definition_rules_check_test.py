#!/usr/bin/env python3
"""Self-test of script/bongos/definition-rules-check over planted source trees (standard library only)."""
import importlib.machinery
import importlib.util
import os
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True

HERE = os.path.dirname(os.path.abspath(__file__))
HELPER = os.path.join(os.path.dirname(HERE), "definition-rules-check")


def load_helper():
    loader = importlib.machinery.SourceFileLoader("definition_rules_check", HELPER)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


helper = load_helper()

RULE = "pub fn contribute(set: &mut DefinitionRuleSet, context: &RuleContext) {}\n"
STATIC_RULE = RULE + "static GATE: AtomicBool = AtomicBool::new(false);\n"


class Tree:
    def __init__(self, test, ceiling="0: none", allow=None):
        self.dir = tempfile.TemporaryDirectory()
        test.addCleanup(self.dir.cleanup)
        self.root = self.dir.name
        self.write("script/bongos/problem-types-ceiling", ceiling + "\n")
        if allow is not None:
            self.write("script/bongos/definition-rules-allow", allow)

    def write(self, rel, text):
        path = os.path.join(self.root, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8") as handle:
            handle.write(text)

    def run(self):
        failures, count, modules, _ = helper.check(self.root)
        return failures, count, modules


class DefinitionRulesCheckTest(unittest.TestCase):
    def test_clean_tree_passes(self):
        tree = Tree(self)
        tree.write("crates/bongos_a/src/a.rs", RULE + "pub struct Thing;\n")
        failures, count, modules = tree.run()
        self.assertEqual(failures, [])
        self.assertEqual(modules, ["crates/bongos_a/src/a.rs"])

    def test_fn_addr_eq_fails(self):
        tree = Tree(self)
        tree.write("crates/bongos_a/src/a.rs", RULE + "fn same(a: fn(), b: fn()) -> bool { std::ptr::fn_addr_eq(a, b) }\n")
        failures, _, _ = tree.run()
        self.assertTrue(any("fn_addr_eq" in f for f in failures))

    def test_statics_fail_in_rule_modules(self):
        for ty in ("Mutex<u8>", "RwLock<u8>", "OnceLock<u8>", "LazyLock<u8>", "AtomicUsize"):
            with self.subTest(ty=ty):
                tree = Tree(self)
                tree.write("crates/bongos_a/src/a.rs", RULE + f"static GATE: {ty} = make();\n")
                failures, _, _ = tree.run()
                self.assertTrue(any("static GATE" in f for f in failures), failures)

    def test_registering_makes_a_rule_module(self):
        tree = Tree(self)
        tree.write("crates/bongos_a/src/a.rs", "fn f(set: &mut S) { set.add_hook(h); }\nstatic G: Mutex<u8> = x;\n")
        failures, _, _ = tree.run()
        self.assertEqual(len(failures), 1)

    def test_static_outside_rule_module_passes(self):
        tree = Tree(self)
        tree.write("crates/bongos_a/src/a.rs", "use DefinitionRuleSet;\nfn f(c: &RuleContext) {}\nstatic G: Mutex<u8> = x;\n")
        self.assertEqual(tree.run()[0], [])

    def test_allow_file(self):
        allow = "# comment\ncrates/bongos_a/src/a.rs GATE: the switch\n"
        tree = Tree(self, allow=allow)
        tree.write("crates/bongos_a/src/a.rs", STATIC_RULE)
        tree.write("crates/bongos_a/src/b.rs", RULE + "static OTHER: AtomicBool = x;\n")
        failures, _, _ = tree.run()
        self.assertEqual(len(failures), 1)
        self.assertIn("b.rs", failures[0])

    def test_cfg_test_contribute_is_out_of_scope(self):
        tree = Tree(self)
        tree.write(
            "crates/bongos_a/src/a.rs",
            "static BUILD: Mutex<u8> = x;\n#[cfg(test)]\nmod tests {\n    fn contribute() { if a { } }\n    fn g(s: &mut S) { s.add_hook(h); }\n}\n",
        )
        self.assertEqual(tree.run()[0], [])

    def test_cfg_test_static_in_rule_module_is_ignored(self):
        tree = Tree(self)
        tree.write("crates/bongos_a/src/a.rs", RULE + "#[cfg(test)]\nmod tests {\n    static T: Mutex<u8> = x;\n}\n")
        self.assertEqual(tree.run()[0], [])

    def test_cfg_test_mod_file_and_test_files_are_excluded(self):
        tree = Tree(self)
        tree.write("crates/bongos_a/src/bongos_a.rs", "#[cfg(test)]\nmod helpers;\n")
        tree.write("crates/bongos_a/src/b.rs", "#[cfg(test)]\nmod more;\n")
        tree.write("crates/bongos_a/src/b/more.rs", RULE + "static T: Mutex<u8> = x;\n")
        tree.write("crates/bongos_a/src/helpers.rs", RULE + "static T: Mutex<u8> = x;\n")
        tree.write("crates/bongos_a/src/a_tests.rs", RULE + "static T: Mutex<u8> = x;\n")
        tree.write("crates/bongos_a/src/tests.rs", RULE + "fn_addr_eq\n")
        tree.write("crates/bongos_a/src/tests/x.rs", RULE + "fn_addr_eq\n")
        self.assertEqual(tree.run()[0], [])

    def test_comments_and_strings_do_not_count(self):
        tree = Tree(self)
        tree.write("crates/bongos_a/src/a.rs", RULE + '// fn_addr_eq static X: Mutex<u8>\nconst S: &str = "split_line {";\n')
        self.assertEqual(tree.run()[0], [])

    def test_split_line(self):
        for crate in ("bongos_definitions_check", "bongos_project_repo_x", "bongos_project_profile"):
            with self.subTest(crate=crate):
                tree = Tree(self)
                tree.write(f"crates/{crate}/src/a.rs", "fn f() { split_line(x); }\n")
                self.assertTrue(any("split_line" in f for f in tree.run()[0]))
        tree = Tree(self)
        tree.write("crates/bongos_a/src/a.rs", "fn f() { split_line(x); }\n")
        tree.write("crates/bongos_a/src/b.rs", RULE + "fn f() { split_line(x); }\n")
        failures, _, _ = tree.run()
        self.assertEqual(len(failures), 1)
        self.assertIn("b.rs", failures[0])

    def test_ceiling(self):
        types = "pub struct FooProblem;\npub(crate) enum BarDiagnostic {}\nstruct HiddenProblem;\npub struct Other;\n"
        for ceiling, fails in (("2: now", False), ("1: below", True), ("5: lower is fine", False)):
            with self.subTest(ceiling=ceiling):
                tree = Tree(self, ceiling=ceiling)
                tree.write("crates/bongos_a/src/a.rs", types)
                failures, count, _ = tree.run()
                self.assertEqual(count, 2)
                self.assertEqual(bool(failures), fails)

    def test_main_prints_count_and_names_section(self):
        import contextlib
        import io

        tree = Tree(self, ceiling="3: now")
        tree.write("crates/bongos_a/src/a.rs", "pub struct FooProblem;\n")
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(helper.main(["x", tree.root]), 0)
        self.assertIn("1", out.getvalue())
        tree.write("crates/bongos_a/src/b.rs", RULE + "fn f() { fn_addr_eq(a, b); }\n")
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(helper.main(["x", tree.root]), 1)
        self.assertIn("# Definition rules", out.getvalue())


if __name__ == "__main__":
    unittest.main()
