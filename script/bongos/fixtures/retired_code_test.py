#!/usr/bin/env python3
"""Self-test of script/bongos/retired-code-check over canned source trees (standard library only)."""
import importlib.machinery
import importlib.util
import os
import sys
import tempfile
import unittest

# Loading the helper must not leave a __pycache__ beside it in the checkout.
sys.dont_write_bytecode = True

HERE = os.path.dirname(os.path.abspath(__file__))
HELPER = os.path.join(os.path.dirname(HERE), "retired-code-check")


def load_helper():
    loader = importlib.machinery.SourceFileLoader("retired_code_check", HELPER)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


helper = load_helper()

AGENT = "fn f(a: Agent) -> bool { matches!(a, Agent::Codex) }\n"
AGENT_KIND = "fn f() -> AgentKind {\n    AgentKind::Codex\n}\n"
RUNNER = "use runner_codex::CodexRunner;\n"
PLACEHOLDER = "use gpui::App;\n\npub fn init(_cx: &mut App) {}\n"
PLACEHOLDER_CRATE = "pub(crate) fn register(_: &mut gpui::App) {\n}\n"
PLACEHOLDER_SPACED = "//! A crate.\n\npub fn init(\n    _cx: &mut App,\n) {\n}\n"
ENUM_AGENT = "pub enum Agent {\n    Claude,\n    Codex,\n}\n"
ENUM_AGENT_KIND = "enum AgentKind {\n    Claude,\n    Codex { fast: bool },\n}\n"
SELF_CODEX_FILE = "enum Agent {\n    Claude,\n}\nimpl Agent {\n    fn f() -> Self { Self::Codex }\n}\n"
TOML = "[dependencies]\nrunner_codex.workspace = true\n"

MARKERS = """\
pub const RETIRED_AGENTS: &[&str] = &["codex"];
pub const RETIRED_RUNNERS: &[&str] = &["runner_codex_old"];
fn f(raw: RawAgent) { if let RawAgent::Retired(name) = raw { drop(name); } }
// Agent::Codex and runner_codex are only named in this comment.
"""
PRIVATE_EMPTY = "fn register(_cx: &mut App) {}\n"
METHOD = "impl Thing {\n    pub fn init(&self, _cx: &mut App) {}\n}\n"
TRAIT_IMPL = "impl Module for Thing {\n    fn init(_cx: &mut App) {}\n}\n"
OTHER_PARAMS = "pub fn start(_run_id: &str, _cx: &mut App) {}\n"
REAL_INIT = "pub fn init(cx: &mut App) {\n    cx.set_global(Thing::default());\n}\n"
OTHER_ENUM = "enum Provider {\n    Codex,\n}\nimpl Provider {\n    fn f() -> Self { Self::Codex }\n}\n"
TOML_CLEAN = "[dependencies]\n# runner_codex was retired\nrunner_claude.workspace = true\n"
OTHER_NAMES = "enum Agent { Claude }\nfn f() { let codex_note = \"Agent::Claude\"; let runner_codexes = 1; }\n"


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


class RetiredCodeTest(unittest.TestCase):
    def scan(self, files):
        tree = Tree(files)
        self.addCleanup(tree.close)
        return tree.scan()

    def test_every_planted_violation_fails(self):
        for name, text in [
            ("agent", AGENT),
            ("agent kind", AGENT_KIND),
            ("runner", RUNNER),
            ("placeholder", PLACEHOLDER),
            ("pub(crate) placeholder", PLACEHOLDER_CRATE),
            ("spaced placeholder", PLACEHOLDER_SPACED),
        ]:
            with self.subTest(name):
                self.assertNotEqual(self.scan({"bongos_x/src/a.rs": text}), [])

    def test_new_rules_fail(self):
        for name, files in [
            ("agent enum variant", {"agent/src/a.rs": ENUM_AGENT}),
            ("agent kind enum variant", {"agent/src/a.rs": ENUM_AGENT_KIND}),
            ("self codex", {"agent/src/a.rs": SELF_CODEX_FILE}),
            ("runner dir", {"crates/runner_codex_x/src/a.rs": "fn f() {}\n"}),
            ("runner in toml", {"agent/Cargo.toml": TOML}),
        ]:
            with self.subTest(name):
                self.assertNotEqual(self.scan(files), [])

    def test_new_rules_leave_other_code_alone(self):
        files = {"agent/src/a.rs": OTHER_ENUM, "agent/Cargo.toml": TOML_CLEAN}
        self.assertEqual(self.scan(files), [])

    def test_retired_names_fail_in_any_crate(self):
        for text in (AGENT, AGENT_KIND, RUNNER):
            self.assertNotEqual(self.scan({"agent_ui/src/a.rs": text}), [])

    def test_failure_names_the_file_and_line(self):
        self.assertEqual([hit[:2] for hit in self.scan({"bongos_x/src/a.rs": AGENT_KIND})], [("bongos_x/src/a.rs", 2)])
        self.assertEqual([hit[:2] for hit in self.scan({"bongos_x/src/a.rs": PLACEHOLDER})], [("bongos_x/src/a.rs", 3)])
        self.assertEqual([hit[:2] for hit in self.scan({"bongos_x/src/a.rs": PLACEHOLDER_SPACED})], [("bongos_x/src/a.rs", 3)])

    def test_clean_variants_pass(self):
        files = {
            "bongos_x/src/markers.rs": MARKERS,
            "bongos_x/src/private.rs": PRIVATE_EMPTY,
            "bongos_x/src/method.rs": METHOD,
            "bongos_x/src/trait_impl.rs": TRAIT_IMPL,
            "bongos_x/src/other_params.rs": OTHER_PARAMS,
            "bongos_x/src/real.rs": REAL_INIT,
            "bongos_x/src/names.rs": OTHER_NAMES,
        }
        self.assertEqual(self.scan(files), [])

    def test_placeholder_rule_is_only_for_bongos_crates(self):
        self.assertEqual(self.scan({"gpui_ext/src/lib.rs": PLACEHOLDER, "zed/src/a.rs": PLACEHOLDER_CRATE}), [])

    def test_target_is_skipped(self):
        self.assertEqual(self.scan({"bongos_x/target/debug/a.rs": AGENT}), [])

    def test_main_exit_codes(self):
        bad = Tree({"bongos_x/src/a.rs": RUNNER})
        good = Tree({"bongos_x/src/a.rs": MARKERS})
        self.addCleanup(bad.close)
        self.addCleanup(good.close)
        with open(os.devnull, "w") as sink:
            stdout, stderr, sys.stdout, sys.stderr = sys.stdout, sys.stderr, sink, sink
            try:
                self.assertEqual(helper.main(["x", bad.dir.name]), 1)
                self.assertEqual(helper.main(["x", good.dir.name]), 0)
                self.assertEqual(helper.main(["x"]), 2)
            finally:
                sys.stdout, sys.stderr = stdout, stderr


if __name__ == "__main__":
    unittest.main()
