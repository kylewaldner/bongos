#!/usr/bin/env python3
"""Self-test of script/bongos/no-direct-repositories-check over canned source trees (standard library only)."""
import importlib.machinery
import importlib.util
import os
import sys
import tempfile
import unittest

# Loading the helper must not leave a __pycache__ beside it in the checkout.
sys.dont_write_bytecode = True

HERE = os.path.dirname(os.path.abspath(__file__))
HELPER = os.path.join(os.path.dirname(HERE), "no-direct-repositories-check")


def load_helper():
    loader = importlib.machinery.SourceFileLoader("no_direct_repositories_check", HELPER)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


helper = load_helper()

CHAIN = "fn f(cx: &App) { let n = WorkSettings::get_global(cx).repositories.len(); }\n"
MULTILINE = "fn f(cx: &App) {\n    let n = WorkSettings::get_global(cx)\n        .repositories\n        .len();\n}\n"
BOUND = "fn f(cx: &App) {\n    let settings = WorkSettings::get_global(cx);\n    let n = settings.repositories.clone();\n}\n"
QUALIFIED = "fn f(cx: &App) {\n    let s = bongos_work::WorkSettings::get_global(cx);\n    let n = &s.repositories;\n}\n"
CLOSURE = "fn f(cx: &App) {\n    WorkSettings::try_get(cx).map(|settings| settings.repositories.len());\n}\n"
NAMED = "fn f(content: &SettingsContent) { let n = content.work.repositories.len(); }\n"

OTHER_FIELDS = """\
fn f(cx: &App) {
    let settings = WorkSettings::get_global(cx);
    let enabled = settings.enabled;
    let root = WorkSettings::get_global(cx).default_worktree_root.clone();
    let tasks = project.repositories.len();
    let repos = task.repositories.iter();
    // work.repositories is only mentioned in this comment: settings.repositories
}
"""
UNRELATED = "fn f(store: &GitStore) { let n = store.repositories.len(); let settings = Other::get(cx); settings.repositories; }\n"
REPOSITORY_SOURCE = "fn f(cx: &App) { let all = RepositorySource::all(cx); let one = RepositorySource::resolve(\"a\", cx); }\n"


class Tree:
    def __init__(self, files):
        self.dir = tempfile.TemporaryDirectory()
        for rel, text in files.items():
            path = os.path.join(self.dir.name, rel)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w", encoding="utf-8") as handle:
                handle.write(text)

    def scan(self):
        return helper.scan(self.dir.name)

    def close(self):
        self.dir.cleanup()


class NoDirectRepositoriesTest(unittest.TestCase):
    def scan(self, files):
        tree = Tree(files)
        self.addCleanup(tree.close)
        return tree.scan()

    def test_every_read_form_fails(self):
        for name, text in [
            ("chain", CHAIN),
            ("multiline", MULTILINE),
            ("bound", BOUND),
            ("qualified", QUALIFIED),
            ("closure", CLOSURE),
            ("named", NAMED),
        ]:
            with self.subTest(name):
                self.assertEqual(self.scan({"bongos_x/src/a.rs": text}) != [], True)

    def test_failure_names_the_file_and_line(self):
        self.assertEqual(self.scan({"bongos_x/src/a.rs": MULTILINE}), [("bongos_x/src/a.rs", 2)])

    def test_each_allowed_path_passes(self):
        files = {
            "bongos_work_engine/src/repositories_engine.rs": CHAIN,
            "settings_content/src/settings_content.rs": NAMED,
            "settings_ui/src/pages/work_repositories.rs": BOUND,
            "bongos_work/src/repositories.rs": BOUND,
            "bongos_x/src/a_tests.rs": CHAIN,
            "bongos_x/src/tests.rs": CHAIN,
        }
        self.assertEqual(self.scan(files), [])

    def test_a_similar_path_is_not_allowed(self):
        self.assertNotEqual(self.scan({"bongos_work/src/commands.rs": CHAIN}), [])
        self.assertNotEqual(self.scan({"bongos_work_engine_extra/src/a.rs": CHAIN}), [])

    def test_other_reads_pass(self):
        files = {
            "bongos_x/src/a.rs": OTHER_FIELDS,
            "bongos_x/src/b.rs": UNRELATED,
            "bongos_x/src/c.rs": REPOSITORY_SOURCE,
        }
        self.assertEqual(self.scan(files), [])

    def test_main_exit_codes(self):
        bad = Tree({"bongos_x/src/a.rs": CHAIN})
        good = Tree({"bongos_x/src/a.rs": REPOSITORY_SOURCE})
        self.addCleanup(bad.close)
        self.addCleanup(good.close)
        with open(os.devnull, "w") as sink:
            stdout, sys.stdout = sys.stdout, sink
            try:
                self.assertEqual(helper.main(["x", bad.dir.name]), 1)
                self.assertEqual(helper.main(["x", good.dir.name]), 0)
                self.assertEqual(helper.main(["x"]), 2)
            finally:
                sys.stdout = stdout


if __name__ == "__main__":
    unittest.main()
