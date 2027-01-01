#!/usr/bin/env python3
"""Self-test of script/bongos/engine-wiring-check over canned crate trees (standard library only)."""
import contextlib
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
HELPER = os.path.join(os.path.dirname(HERE), "engine-wiring-check")


def load_helper():
    loader = importlib.machinery.SourceFileLoader("engine_wiring_check", HELPER)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


helper = load_helper()

GLOBAL = "struct X;\nimpl Global for X {}\n"
GLOBAL_PATH = "impl gpui::Global for X {}\n"
GLOBAL_GENERIC = "impl<T: 'static> Global for X<T> {}\n"
GLOBAL_COMMENT = "// impl Global for X {}\n/* impl Global for Y {} */\nfn f() {}\n"
MUTEX_VEC = "static X: Mutex<Vec<Box<dyn Fn()>>> = Mutex::new(Vec::new());\n"
ONCE_DYN = "static HOOK: OnceLock<Option<Arc<dyn Foo>>> = OnceLock::new();\n"
LAZY_HOOKS = "static H: std::sync::LazyLock<RwLock<FooHooks>> = LazyLock::new(Default::default);\n"
MULTI_LINE = "pub static REG: parking_lot::Mutex<\n    Vec<Item>,\n> =\n    parking_lot::Mutex::new(Vec::new());\n"
THREAD_LOCAL = "thread_local! {\n    static X: RefCell<Vec<u8>> = RefCell::new(Vec::new());\n    static Y: Mutex<Vec<u8>> = Mutex::new(Vec::new());\n}\n"
PLAIN_STATIC = "static N: Mutex<u32> = Mutex::new(0);\nstatic NAMES: &[&str] = &[];\n"
ALIASED = "type Hook = Arc<dyn Fn() + Send>;\ntype Hooks = Vec<Hook>;\nstatic H: RwLock<Option<Hook>> = RwLock::new(None);\nstatic V: RwLock<Hooks> = RwLock::new(Vec::new());\n"
ALIASED_WRAPPER = "type Shared = Mutex<Vec<u8>>;\nstatic S: Shared = Mutex::new(Vec::new());\n"
ALIASED_PLAIN = "type Count = u32;\nstatic N: Mutex<Count> = Mutex::new(0);\n"
CFG_TEST_MOD = "fn f() {}\n#[cfg(test)]\nmod tests {\n    impl Global for T {}\n    static X: Mutex<Vec<u8>> = Mutex::new(Vec::new());\n    fn g() { if true { } }\n}\n"
AFTER_CFG_TEST = CFG_TEST_MOD + "impl Global for Real {}\n"


class Tree:
    def __init__(self, test):
        self.test = test
        self.dir = tempfile.TemporaryDirectory()
        self.crates = os.path.join(self.dir.name, "crates")
        os.makedirs(self.crates)
        self.baseline = os.path.join(self.dir.name, "baseline")
        self.write_baseline("")

    def write(self, rel, text):
        path = os.path.join(self.crates, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8") as handle:
            handle.write(text)

    def write_baseline(self, text):
        with open(self.baseline, "w", encoding="utf-8") as handle:
            handle.write(text)

    def run(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = helper.main(["engine-wiring-check", self.crates, self.baseline])
        return code, out.getvalue()


class EngineWiringTest(unittest.TestCase):
    def tree(self):
        tree = Tree(self)
        self.addCleanup(tree.dir.cleanup)
        return tree

    def assert_fails(self, source, kind, rel="src/lib.rs"):
        tree = self.tree()
        tree.write("foo/" + rel, source)
        code, out = tree.run()
        self.assertEqual(code, 1, out)
        self.assertIn(f"foo {kind} 0 -> 1", out)
        self.assertIn("use bongos_registry and an engine context (see CLAUDE.md, Engine wiring)", out)

    def assert_passes(self, source, rel="src/lib.rs"):
        tree = self.tree()
        tree.write("foo/" + rel, source)
        code, out = tree.run()
        self.assertEqual((code, out), (0, ""))

    def test_globals_fail(self):
        for source in (GLOBAL, GLOBAL_PATH, GLOBAL_GENERIC, AFTER_CFG_TEST):
            with self.subTest(source=source):
                self.assert_fails(source, "globals")

    def test_static_registries_fail(self):
        for source in (MUTEX_VEC, ONCE_DYN, LAZY_HOOKS, MULTI_LINE):
            with self.subTest(source=source):
                self.assert_fails(source, "static_registries")

    def test_aliased_static_registries_count(self):
        tree = self.tree()
        tree.write("foo/src/lib.rs", ALIASED)
        code, out = tree.run()
        self.assertEqual(code, 1, out)
        self.assertIn("foo static_registries 0 -> 2", out)
        self.assert_fails(ALIASED_WRAPPER, "static_registries")
        self.assert_passes(ALIASED_PLAIN)

    def test_test_files_pass(self):
        for rel in ("src/foo_tests.rs", "src/tests.rs", "tests/x.rs", "src/tests/x.rs", "src/test_support.rs"):
            for source in (GLOBAL, MUTEX_VEC):
                with self.subTest(rel=rel, source=source):
                    self.assert_passes(source, rel)

    def test_cfg_test_module_passes(self):
        self.assert_passes(CFG_TEST_MOD)

    def test_thread_local_and_plain_statics_pass(self):
        self.assert_passes(THREAD_LOCAL)
        self.assert_passes(PLAIN_STATIC)

    def test_comments_do_not_count(self):
        self.assert_passes(GLOBAL_COMMENT)

    def test_lower_count_passes_and_prints_number(self):
        tree = self.tree()
        tree.write("foo/src/lib.rs", GLOBAL)
        tree.write_baseline("# header\n\nfoo globals=5 static_registries=0\n")
        code, out = tree.run()
        self.assertEqual(code, 0)
        self.assertIn("foo globals 5 -> 1: lower the baseline line to 1", out)

    def test_equal_count_passes(self):
        tree = self.tree()
        tree.write("foo/src/lib.rs", GLOBAL + MUTEX_VEC)
        tree.write_baseline("foo globals=1 static_registries=1  # both\n")
        self.assertEqual(tree.run(), (0, ""))

    def test_above_baseline_fails(self):
        tree = self.tree()
        tree.write("foo/src/lib.rs", GLOBAL + GLOBAL_PATH)
        tree.write_baseline("foo globals=1 static_registries=0\n")
        code, out = tree.run()
        self.assertEqual(code, 1)
        self.assertIn("foo globals 1 -> 2", out)

    def test_crate_missing_from_baseline_counts_zero(self):
        tree = self.tree()
        tree.write("foo/src/lib.rs", "fn f() {}\n")
        tree.write("bar/src/lib.rs", GLOBAL)
        tree.write_baseline("foo globals=0 static_registries=0\n")
        code, out = tree.run()
        self.assertEqual(code, 1)
        self.assertIn("bar globals 0 -> 1", out)

    def test_print_baseline(self):
        tree = self.tree()
        tree.write("zed/src/lib.rs", GLOBAL)
        tree.write("quiet/src/lib.rs", "fn f() {}\n")
        tree.write("alpha/src/lib.rs", MUTEX_VEC)
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            helper.main(["engine-wiring-check", "--print-baseline", tree.crates])
        self.assertEqual(out.getvalue(), "alpha globals=0 static_registries=1\nzed globals=1 static_registries=0\n")


if __name__ == "__main__":
    unittest.main()
