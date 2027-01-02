#!/usr/bin/env python3
"""Self-test of script/bongos/engine-layers-check over canned source trees (standard library only)."""
import os
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT_DIR = os.path.dirname(HERE)
GUARD = os.path.join(SCRIPT_DIR, "engine-layers-check")
REPO = os.path.dirname(os.path.dirname(SCRIPT_DIR))

OUTSIDE = "crates/bongos_x/src/a.rs"
INSIDE = "crates/bongos_workflow/src/engine.rs"
NODE_ENV = "crates/bongos_workflow/src/node_env.rs"
LIB = "crates/bongos_x/src/lib.rs"
POISON_LINE = "let g = m.lock().unwrap_or_else(PoisonError::into_inner);\n"


def run(files, ceiling=None, root=None):
    with tempfile.TemporaryDirectory() as temp:
        tree = os.path.join(temp, "tree")
        for rel, text in files.items():
            path = os.path.join(tree, rel)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w", encoding="utf-8") as handle:
                handle.write(text)
        os.makedirs(os.path.join(tree, "crates"), exist_ok=True)
        ceiling_file = os.path.join(temp, "ceiling.txt")
        with open(ceiling_file, "w", encoding="utf-8") as handle:
            handle.write(f"{1000 if ceiling is None else ceiling}\n")
        done = subprocess.run(
            [sys.executable, "-B", GUARD, "--root", tree, "--ceiling", ceiling_file],
            capture_output=True,
            text=True,
        )
        return done.returncode, done.stdout + done.stderr


class EngineLayersTest(unittest.TestCase):
    def assertFails(self, files, needle, **kw):
        code, out = run(files, **kw)
        self.assertEqual(code, 1, out)
        self.assertIn(needle, out)

    def assertPasses(self, files, **kw):
        code, out = run(files, **kw)
        self.assertEqual(code, 0, out)

    def test_each_hook_outside_a_test_file_fails(self):
        hooks = [
            "let w = test_lifecycle(1);",
            "engine.runtime_mut().go();",
            "let r = x.lifecycle().runtime;",
            "use bongos_workflow::test_world::World;",
            "use bongos_workflow::scripted::Step;",
        ]
        for hook in hooks:
            with self.subTest(hook=hook):
                self.assertFails({OUTSIDE: f"fn f() {{\n    {hook}\n}}\n"}, f"{OUTSIDE}:2: rule (a)")

    def test_hook_in_a_comment_passes(self):
        self.assertPasses({OUTSIDE: "// test_lifecycle( is for tests\nfn f() {}\n"})

    def test_tests_rs_file_passes(self):
        self.assertPasses({"crates/bongos_x/src/a_tests.rs": "fn t() { test_lifecycle(1); }\n"})

    def test_tests_directory_passes(self):
        self.assertPasses({"crates/bongos_x/tests/it.rs": "fn t() { test_lifecycle(1); }\n"})

    def test_inside_workflow_crate_passes(self):
        self.assertPasses({INSIDE: "fn t() { test_lifecycle(1); e.runtime_mut(); }\n"})

    def test_cfg_test_declared_file_passes(self):
        use = "fn t() { test_lifecycle(1); }\n"
        self.assertPasses({LIB: "#[cfg(test)]\nmod test_support;\n", "crates/bongos_x/src/test_support.rs": use})
        self.assertPasses({LIB: "#[cfg(test)]\npub(crate) mod test_world;\n", "crates/bongos_x/src/test_world.rs": use})

    def test_cfg_any_test_declared_file_passes(self):
        self.assertPasses({
            LIB: '#[cfg(any(test, feature = "test-support"))]\nmod test_support;\n',
            "crates/bongos_x/src/test_support.rs": "fn t() { test_lifecycle(1); }\n",
        })

    def test_cfg_test_in_a_module_directory_passes(self):
        self.assertPasses({
            "crates/bongos_x/src/engine.rs": "#[cfg(test)]\nmod test_support;\n",
            "crates/bongos_x/src/engine/test_support.rs": "fn t() { test_lifecycle(1); }\n",
        })

    def test_cfg_test_path_attribute_passes(self):
        self.assertPasses({
            LIB: '#[cfg(test)]\n#[path = "support/helpers.rs"]\nmod helpers;\n',
            "crates/bongos_x/src/support/helpers.rs": "fn t() { test_lifecycle(1); }\n",
        })

    def test_file_declared_by_a_cfg_test_file_passes(self):
        self.assertPasses({
            LIB: "#[cfg(test)]\nmod test_support;\n",
            "crates/bongos_x/src/test_support.rs": "mod inner;\n",
            "crates/bongos_x/src/test_support/inner.rs": "fn t() { test_lifecycle(1); }\n",
        })

    def test_ungated_declaration_fails(self):
        self.assertFails(
            {LIB: "mod test_support;\n", "crates/bongos_x/src/test_support.rs": "fn t() { test_lifecycle(1); }\n"},
            "crates/bongos_x/src/test_support.rs:1: rule (a)",
        )

    def test_gate_on_another_module_does_not_carry_over(self):
        self.assertFails(
            {LIB: "#[cfg(test)]\nmod other;\nmod test_support;\n", "crates/bongos_x/src/test_support.rs": "fn t() { test_lifecycle(1); }\n"},
            "test_support.rs:1: rule (a)",
        )

    def test_ceiling_ratchet(self):
        files = {INSIDE: POISON_LINE * 3}
        self.assertPasses(files, ceiling=3)
        self.assertPasses(files, ceiling=5)
        code, out = run(files, ceiling=3)
        self.assertIn("poisoned-lock recoveries in crates/bongos_workflow/: 3 (ceiling 3)", out)
        self.assertFails(files, "rule (b)", ceiling=2)

    def test_closure_form_and_whitespace_count(self):
        text = "let a = m.lock().unwrap_or_else( | err |  err.into_inner() );\nlet b = PoisonError::into_inner;\n"
        self.assertFails({INSIDE: text}, "rule (b)", ceiling=1)
        self.assertPasses({INSIDE: text}, ceiling=2)

    def test_test_files_and_comments_count_for_the_ceiling(self):
        files = {"crates/bongos_workflow/src/a_tests.rs": POISON_LINE, INSIDE: "// " + POISON_LINE}
        self.assertPasses(files, ceiling=1)
        self.assertFails(files, "rule (b)", ceiling=0)

    def test_poison_outside_workflow_crate_is_not_counted(self):
        self.assertPasses({OUTSIDE: POISON_LINE * 4}, ceiling=0)

    def test_enum_exit(self):
        self.assertPasses({"crates/bongos_workflow/src/supervisor.rs": "enum Exit { A }\n"})
        self.assertPasses({OUTSIDE: "enum Exit { A }\n"})
        self.assertPasses({INSIDE: "enum Exited { A }\n"})
        self.assertFails({INSIDE: "fn f() {}\nenum Exit { A }\n"}, f"{INSIDE}:2: rule (c)")
        self.assertFails({"crates/bongos_workflow/src/engine/start.rs": "pub enum Exit { A }\n"}, "rule (c)")

    def test_env_items_outside_node_env_fail(self):
        for text in ["const PASSED_ENV: &[&str] = &[];", "fn node_env() {}", "pub fn apply_env_edits(x: u8) {}"]:
            with self.subTest(text=text):
                self.assertFails({OUTSIDE: f"// ok\n{text}\n"}, f"{OUTSIDE}:2: rule (c)")
                self.assertPasses({NODE_ENV: f"{text}\n"})

    def test_env_reads_and_lookalikes_pass(self):
        self.assertPasses({OUTSIDE: "for k in PASSED_ENV {}\nfn node_envs() {}\nfn apply_env_edits_all() {}\n"})


W = "crates/bongos_workflow/src/"


class PresentImportTest(unittest.TestCase):
    assertFails = EngineLayersTest.assertFails
    assertPasses = EngineLayersTest.assertPasses

    def test_test_file_passes(self):
        self.assertPasses({W + "lifecycle_tests.rs": "use crate::present::runs_panel;\n"})
        self.assertPasses({W + "engine_tests.rs": "use crate::present::runs_panel;\n"})

    def test_lifecycle_directory_file_fails(self):
        self.assertFails({W + "lifecycle/reads.rs": "use crate::present::runs_panel;\n"}, f"{W}lifecycle/reads.rs:1: rule (d)")

    def test_each_pattern_in_each_engine_file_fails(self):
        patterns = [
            "use present::x;", "use crate::run_view::A;", "use crate::runs_panel::A;",
            "use crate::documents_view::A;", "use crate::summary::A;", "use crate::gates::A;",
            "use crate::status_item::A;",
        ]
        names = ["runtime.rs", "runtime_x.rs", "lifecycle.rs", "engine.rs", "engine_run.rs", "supervisor.rs",
                 "node_env.rs", "runtime/a.rs", "lifecycle/deep/a.rs", "engine_parts/a.rs"]
        for pattern in patterns:
            for name in names:
                with self.subTest(pattern=pattern, name=name):
                    self.assertFails({W + name: f"fn f() {{}}\n{pattern}\n"}, f"{W}{name}:2: rule (d)")

    def test_other_files_pass(self):
        for name in ["present.rs", "judge.rs", "present/summary.rs", "supervisors.rs"]:
            with self.subTest(name=name):
                self.assertPasses({W + name: "use crate::present::runs_panel;\nuse crate::summary::A;\n"})

    def test_outside_workflow_crate_passes(self):
        self.assertPasses({"crates/bongos_x/src/engine.rs": "use crate::present::a;\n"})

    def test_cfg_test_declared_file_under_lifecycle_passes(self):
        self.assertPasses({
            W + "lifecycle.rs": "#[cfg(test)]\nmod reads;\n",
            W + "lifecycle/reads.rs": "use crate::present::runs_panel;\n",
        })

    def test_comment_and_lookalike_pass(self):
        self.assertPasses({W + "engine.rs": "// use crate::present::x;\nuse crate::summary_x::A;\nuse crate::gates_all::B;\n"})


class PrivateReexportTest(unittest.TestCase):
    assertFails = EngineLayersTest.assertFails
    assertPasses = EngineLayersTest.assertPasses

    def test_ungated_reexport_fails(self):
        self.assertFails({LIB: "pub use crate::runtime::Runtime;\n"}, f"{LIB}:1: rule (e)")
        self.assertFails({LIB: "pub use crate::lifecycle::Lifecycle;\n"}, "rule (e)")

    def test_multi_name_and_multi_line_fail(self):
        self.assertFails({LIB: "pub use crate::lifecycle::{Lifecycle, Other};\n"}, "rule (e)")
        self.assertFails({LIB: "fn f() {}\npub use crate::a::{\n    Other,\n    Runtime,\n};\n"}, f"{LIB}:2: rule (e)")

    def test_gated_reexport_passes(self):
        self.assertPasses({LIB: "#[cfg(test)]\npub use crate::runtime::Runtime;\n"})
        self.assertPasses({LIB: '#[cfg(any(test, feature = "test-support"))]\npub use crate::runtime::Runtime;\n'})
        self.assertPasses({LIB: "#[cfg(test)]\n#[allow(unused)]\npub use crate::a::{\n    Lifecycle,\n};\n"})

    def test_gate_does_not_carry_over(self):
        self.assertFails({LIB: "#[cfg(test)]\npub use crate::a::B;\npub use crate::runtime::Runtime;\n"}, f"{LIB}:3: rule (e)")

    def test_not_test_cfg_fails(self):
        self.assertFails({LIB: '#[cfg(feature = "x")]\npub use crate::runtime::Runtime;\n'}, "rule (e)")

    def test_crate_visible_and_lookalikes_pass(self):
        self.assertPasses({LIB: "pub(crate) use crate::runtime::Runtime;\n"})
        self.assertPasses({LIB: "pub use crate::runtime::Runtimes;\npub use crate::a::SharedLifecycle;\n"})
        self.assertPasses({LIB: "use crate::runtime::Runtime;\n"})
        self.assertPasses({LIB: "pub use runtime::{ProcessOutput, RunFacts};\n"})


class RealTreeTest(unittest.TestCase):
    def test_repository_is_clean(self):
        done = subprocess.run([sys.executable, "-B", GUARD, "--root", REPO], capture_output=True, text=True)
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)

    def test_usage_error(self):
        done = subprocess.run([sys.executable, "-B", GUARD, "--bogus"], capture_output=True, text=True)
        self.assertEqual(done.returncode, 2)


if __name__ == "__main__":
    unittest.main()
