#!/usr/bin/env python3
"""Self-test of script/bongos/core-helpers-check over a fixture tree (standard library only)."""
import os
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(os.path.dirname(HERE), "core-helpers-check")
CEILINGS = os.path.join(os.path.dirname(HERE), "core-helpers-ceilings")

# One recorded copy of each kind outside bongos_core, plus text that must not count.
RECORDED = {
    "crates/bongos_a/src/a.rs": (
        "fn write_atomic_json() {}\n"
        "fn mover() { std::fs::rename(a, b); }\n"
        "pub trait OtherClock {}\n"
        "struct FakeClock;\n"
        "fn format_elapsed() {}\n"
        "pub struct Cancel;\n"
        "// fn pid_alive() and fs::rename( in a comment do not count\n"
    ),
    "crates/bongos_a/src/a_tests.rs": "fn t() { fs::rename(a, b); }\n",
    "crates/bongos_core/src/fs.rs": "pub fn write_atomic() {}\npub fn pid_alive() {}\n",
    "crates/fs/src/fs.rs": "fn replace_file() { fs::rename(a, b); }\n",
}
CEILINGS_TEXT = (
    "atomic_write 1: x\nfs_rename 1: x\nclock_trait 1: x\nfake_clock 1: x\nformatter 1: x\n"
    "process_probe 0: x\nstop_cancel 1: x\n"
)


def run(root, ceilings):
    result = subprocess.run([sys.executable, SCRIPT, root, ceilings], capture_output=True, text=True)
    return result.returncode, result.stdout + result.stderr


class CoreHelpersCheckTest(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.root = os.path.join(self.dir.name, "tree")
        self.ceilings = os.path.join(self.dir.name, "ceilings")
        with open(self.ceilings, "w", encoding="utf-8") as handle:
            handle.write(CEILINGS_TEXT)
        self.write(RECORDED)

    def write(self, files):
        for rel, text in files.items():
            path = os.path.join(self.root, rel)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w", encoding="utf-8") as handle:
                handle.write(text)

    def test_the_recorded_tree_passes(self):
        code, output = run(self.root, self.ceilings)
        self.assertEqual(code, 0, output)

    def test_each_added_copy_fails(self):
        added = {
            "atomic_write": "fn write_atomically() {}\n",
            "fs_rename": "fn m() { fs::rename(a, b); }\n",
            "clock_trait": "trait ToolClock {}\n",
            "fake_clock": "impl Clock for FixedClock {}\n",
            "formatter": "fn age_ago() {}\n",
            "process_probe": "fn process_start_time() {}\n",
            "stop_cancel": "struct StopHandle;\n",
        }
        for kind, text in added.items():
            with self.subTest(kind=kind):
                self.write({"crates/bongos_b/src/b.rs": text})
                code, output = run(self.root, self.ceilings)
                os.remove(os.path.join(self.root, "crates/bongos_b/src/b.rs"))
                self.assertEqual(code, 1, output)
                self.assertIn(kind, output)
                self.assertIn("use bongos_core (see CLAUDE.md, Shared core helpers)", output)

    def test_a_new_duration_text_is_counted(self):
        for name in ("duration_text", "ago", "minutes_ago", "open_for"):
            with self.subTest(name=name):
                self.write({"crates/bongos_b/src/b.rs": f"pub fn {name}(ms: i64) -> String {{ String::new() }}\n"})
                code, output = run(self.root, self.ceilings)
                os.remove(os.path.join(self.root, "crates/bongos_b/src/b.rs"))
                self.assertEqual(code, 1, output)
                self.assertIn("formatter has 2 copies", output)

    def test_a_formatter_name_in_a_test_file_is_not_counted(self):
        self.write({"crates/bongos_b/src/b_tests.rs": "fn ago() {}\n"})
        code, output = run(self.root, self.ceilings)
        self.assertEqual(code, 0, output)

    def test_a_lower_count_passes_and_prints_the_number(self):
        os.remove(os.path.join(self.root, "crates/bongos_a/src/a.rs"))
        code, output = run(self.root, self.ceilings)
        self.assertEqual(code, 0, output)
        self.assertIn("atomic_write is down to 0", output)

    def test_the_real_ceilings_file_parses(self):
        code, output = run(self.root, CEILINGS)
        self.assertIn(code, (0, 1), output)
        self.assertNotIn("Traceback", output)


if __name__ == "__main__":
    unittest.main()
