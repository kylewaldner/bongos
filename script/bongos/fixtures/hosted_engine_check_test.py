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

    def test_an_early_cfg_test_item_does_not_hide_later_violations(self):
        early = "#[cfg(test)]\nuse foo::bar;\n\n"
        self.write({"crates/bongos_lanes/src/b.rs": early + SETTER, "crates/bongos_lanes/src/c.rs": early + "fn f() { set_process_scrub_source(s); }\n"})
        code, output = run(self.root, self.allow)
        self.assertEqual(code, 1, output)
        self.assertIn("crates/bongos_lanes/src/b.rs:4:", output)
        self.assertIn("crates/bongos_lanes/src/c.rs:4:", output)
        tests = "#[cfg(test)]\n#[path = \"x.rs\"]\nmod x_tests;\n#[cfg(test)]\nmod tests {\n    fn t() { set_process_scrub_source(s); }\n}\n"
        self.write({"crates/bongos_lanes/src/b.rs": tests + "fn f() {}\n", "crates/bongos_lanes/src/c.rs": "fn f() {}\n"})
        code, output = run(self.root, self.allow)
        self.assertEqual(code, 0, output)

    def test_a_same_line_cfg_test_item_is_the_blanked_one(self):
        call = "fn g() { set_process_scrub_source(s); }\n"
        for head in ('#[cfg(test)] #[path="x.rs"] mod x_tests;\n', "#[cfg(test)] mod tests;\n"):
            with self.subTest(head=head):
                self.write({"crates/bongos_lanes/src/c.rs": head + call})
                code, output = run(self.root, self.allow)
                self.assertEqual(code, 1, output)
                self.assertIn("crates/bongos_lanes/src/c.rs:2:", output)
        self.write({"crates/bongos_lanes/src/c.rs": "#[cfg(test)] mod tests { fn t() { set_process_scrub_source(s); } }\nfn f() {}\n"})
        code, output = run(self.root, self.allow)
        self.assertEqual(code, 0, output)

    def test_braces_in_comments_and_strings_do_not_end_a_test_item_early(self):
        for inner in ("    /* { */\n", '    let s = "\n{\n";\n', '    let s = r#"\n{ "quoted"\n"#;\n', "    let c = '{';\n"):
            with self.subTest(inner=inner):
                text = "#[cfg(test)]\nmod tests {\n" + inner + "    fn t() { set_process_scrub_source(s); }\n}\nfn f() {}\n"
                self.write({"crates/bongos_lanes/src/c.rs": text})
                code, output = run(self.root, self.allow)
                self.assertEqual(code, 0, output)

    def test_a_semicolon_in_a_header_bracket_does_not_end_a_test_item(self):
        text = "#[cfg(test)]\nfn t(a: [u8; 3]) -> [u8; 3] {\n    set_process_scrub_source(s);\n    a\n}\n"
        self.write({"crates/bongos_lanes/src/c.rs": text + "fn g() { set_process_scrub_source(s); }\n"})
        code, output = run(self.root, self.allow)
        self.assertEqual(code, 1, output)
        self.assertIn("crates/bongos_lanes/src/c.rs:6:", output)
        self.assertNotIn("c.rs:3:", output)

    def test_engine_package_rename_and_dash_spelling_fail(self):
        self.write({"crates/bongos_lanes/Cargo.toml": '[dependencies]\nfoo = { package = "bongos-hosted-engine" }\n'})
        code, output = run(self.root, self.allow)
        self.assertEqual(code, 1, output)
        self.assertIn("crates/bongos_lanes/Cargo.toml:2:", output)

    def test_an_allow_line_without_a_reason_fails(self):
        self.set_allow(f"{SETTER_KEY}\n")
        code, output = run(self.root, self.allow)
        self.assertEqual(code, 1, output)
        self.assertIn("malformed allow line", output)

    def test_a_listed_scrub_caller_passes_and_a_gone_one_prints_a_note(self):
        self.write({"crates/bongos_lanes/src/c.rs": "use x::set_process_scrub_source;\nfn f() { set_process_scrub_source(s); }\n"})
        self.set_allow("scrub-caller crates/bongos_lanes/src/c.rs\ttoday's caller\nscrub-caller crates/bongos_lanes/src/z.rs\tgone\n")
        code, output = run(self.root, self.allow)
        self.assertEqual(code, 0, output)
        self.assertIn("note: scrub-caller entry gone: crates/bongos_lanes/src/z.rs", output)


if __name__ == "__main__":
    unittest.main()
