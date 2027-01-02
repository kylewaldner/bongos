#!/usr/bin/env python3
"""Self-test of script/bongos/hosted-engine-check over fixture trees (standard library only)."""
import os
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(os.path.dirname(HERE), "hosted-engine-check")

CLEAN = {
    "crates/bongos_hosted_engine/Cargo.toml": (
        '[package]\nname = "bongos_hosted_engine"\n\n[dependencies]\nbongos_lanes.workspace = true\n'
        "bongos_pools.workspace = true\n\n[dev-dependencies]\ntempfile.workspace = true\n"
    ),
    "crates/bongos_lanes/Cargo.toml": '[package]\nname = "bongos_lanes"\n\n[dependencies]\nbongos_pools.workspace = true\n',
    "crates/bongos_pools/Cargo.toml": '[package]\nname = "bongos_pools"\n\n[dev-dependencies]\n# bongos_hosted_engine in a comment\n',
    "crates/bongos_lanes/src/a.rs": "pub fn run(app: &mut App) {}\n// pub fn set_y(app: &mut App, f: Box<dyn Fn()>) {}\n",
    "crates/bongos_lanes/src/job_setup.rs": "pub fn go() { set_process_scrub_source(x); }\n",
    "crates/bongos_lanes/src/a_tests.rs": "fn t() { set_process_scrub_source(x); }\n",
    "crates/bongos_lanes/src/scrub.rs": "pub fn set_process_scrub_source(source: S) {}\n#[cfg(test)]\nmod tests { fn t() { set_process_scrub_source(x); } }\n",
    "crates/bongos_lanes/src/hosted_hooks.rs": "pub struct HostedHooks;\n",
}
SETTER = "pub fn set_x(app: &mut App, f: Box<dyn Fn(u32)>) {}\n"
ALIAS = "pub type Probe = Rc<dyn Fn() -> bool>;\n"
SETTER_KEY = "crates/bongos_lanes/src/b.rs::set_x"


def run(root, allow):
    result = subprocess.run([sys.executable, SCRIPT, root, allow], capture_output=True, text=True)
    return result.returncode, result.stdout + result.stderr


class HostedEngineCheckTest(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.root = os.path.join(self.dir.name, "tree")
        self.allow = os.path.join(self.dir.name, "allow")
        self.write(CLEAN)
        self.set_allow("")

    def write(self, files):
        for rel, text in files.items():
            path = os.path.join(self.root, rel)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w", encoding="utf-8") as handle:
                handle.write(text)

    def set_allow(self, text):
        with open(self.allow, "w", encoding="utf-8") as handle:
            handle.write(text)

    def test_a_lanes_dependency_on_the_engine_crate_fails(self):
        code, output = run(self.root, self.allow)
        self.assertEqual(code, 0, output)
        for rel in ("crates/bongos_lanes/Cargo.toml", "crates/bongos_pools/Cargo.toml"):
            with self.subTest(rel=rel):
                self.write({rel: '[package]\nname = "x"\n\n[dev-dependencies]\nbongos_hosted_engine.workspace = true\n'})
                code, output = run(self.root, self.allow)
                self.assertEqual(code, 1, output)
                self.assertIn(f"{rel}:5:", output)
                self.assertIn("hosted wiring goes through bongos_hosted_engine (see CLAUDE.md, Hosted engine)", output)
                self.write(CLEAN)

    def test_an_unlisted_hook_setter_or_alias_fails(self):
        for text in (SETTER, ALIAS):
            with self.subTest(text=text):
                self.write({"crates/bongos_lanes/src/b.rs": text})
                code, output = run(self.root, self.allow)
                self.assertEqual(code, 1, output)
                self.assertIn("crates/bongos_lanes/src/b.rs:1:", output)
        self.write({"crates/bongos_lanes/src/b_tests.rs": SETTER, "crates/bongos_lanes/src/b.rs": "fn f() {}\n"})
        code, output = run(self.root, self.allow)
        self.assertEqual(code, 0, output)

    def test_a_listed_hook_setter_passes(self):
        self.write({"crates/bongos_lanes/src/b.rs": SETTER})
        self.set_allow(f"# comment\n{SETTER_KEY}\tthe reason\n")
        code, output = run(self.root, self.allow)
        self.assertEqual(code, 0, output)
        self.assertNotIn("note:", output)

    def test_an_allow_entry_whose_item_is_gone_prints_a_note(self):
        self.set_allow(f"{SETTER_KEY}  gone\n")
        code, output = run(self.root, self.allow)
        self.assertEqual(code, 0, output)
        self.assertIn(f"note: allow entry gone: {SETTER_KEY}", output)

    def test_a_scrub_source_call_outside_job_setup_fails(self):
        self.write({"crates/bongos_lanes/src/c.rs": "fn f() { set_process_scrub_source(s); }\n"})
        code, output = run(self.root, self.allow)
        self.assertEqual(code, 1, output)
        self.assertIn("crates/bongos_lanes/src/c.rs:1:", output)
        self.assertIn("set_process_scrub_source", output)
        self.write({"crates/bongos_lanes/src/c.rs": "fn f() {}\n", "crates/x/src/hosted_hooks.rs": "use HostedHooks;\n", "crates/x/src/d.rs": "type H = HostedHooks;\n"})
        code, output = run(self.root, self.allow)
        self.assertEqual(code, 1, output)
        self.assertIn("crates/x/src/d.rs:1:", output)
        self.assertNotIn("crates/x/src/hosted_hooks.rs", output)


if __name__ == "__main__":
    unittest.main()
