#!/usr/bin/env python3
"""Self-test of script/bongos/assemble-settings (standard library only).

Every case runs the script with --root on its own temporary tree; the real default.json is only
read, never written.
"""
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(os.path.dirname(HERE), "assemble-settings")
REPO = os.path.dirname(os.path.dirname(os.path.dirname(HERE)))
REAL_DEFAULT = os.path.join(REPO, "assets", "settings", "default.json")

# The object sections bongos added since the fork: six spread through the file, then the run from
# "minibuffer" to "confinement", which holds only bongos keys.
NAMED = ["emacs", "navigation_history", "kotlin", "java", "terraform", "language_extensions"]
RUN = [
    "minibuffer", "navigation", "project_search", "undo_tree", "scratch_buffers", "buffers", "work",
    "inbox", "project_repository", "project_authority", "runners", "github_lanes", "chats", "prompts",
    "markdown", "task_builder", "linear", "slack", "notion", "workflows", "setup", "settings_editor",
    "shell_environment", "scratch", "notes", "server", "mcp", "lanes", "notifications", "task_groups",
    "graph_edits", "pools", "queues", "triggers", "hooks", "project_profile", "project_check", "review",
    "diagram", "unattended_runs", "wait_graph", "supervision", "task_checks", "confinement",
]
BONGOS_KEYS = NAMED + RUN

KEY_OBJECT = re.compile(r'^  "([^"]+)": \{$')


def strip_jsonc(text):
    """JSON with comments and trailing commas to plain JSON (string-aware)."""
    out = []
    i, n = 0, len(text)
    in_string = False
    while i < n:
        c = text[i]
        if in_string:
            out.append(c)
            if c == "\\":
                out.append(text[i + 1])
                i += 1
            elif c == '"':
                in_string = False
        elif c == '"':
            in_string = True
            out.append(c)
        elif text.startswith("//", i):
            while i < n and text[i] != "\n":
                i += 1
            continue
        else:
            out.append(c)
        i += 1
    return re.sub(r",(\s*[}\]])", r"\1", "".join(out))


class Tree:
    def __init__(self, default_text=None):
        self.root = tempfile.mkdtemp(prefix="assemble-settings-test-")
        os.makedirs(os.path.join(self.root, "assets", "settings"))
        self.default = os.path.join(self.root, "assets", "settings", "default.json")
        self.sources = os.path.join(self.root, "assets", "sources", "settings")
        if default_text is None:
            shutil.copyfile(REAL_DEFAULT, self.default)
        else:
            self.write_default(default_text)

    def write_default(self, text):
        with open(self.default, "w") as f:
            f.write(text)

    def read_default(self):
        with open(self.default, "rb") as f:
            return f.read()

    def source(self, key):
        return os.path.join(self.sources, key + ".json")

    def write_source(self, key, text):
        os.makedirs(self.sources, exist_ok=True)
        with open(self.source(key), "w") as f:
            f.write(text)

    def read_source(self, key):
        with open(self.source(key)) as f:
            return f.read()

    def run(self, *args):
        return subprocess.run(
            [sys.executable, "-I", SCRIPT, "--root", self.root, *args],
            capture_output=True,
            text=True,
        )

    def cleanup(self):
        shutil.rmtree(self.root, ignore_errors=True)


def real_bytes():
    with open(REAL_DEFAULT, "rb") as f:
        return f.read()


SMALL = """{
  "a": 1,
  // about b
  "b": {
    "x": "}",

    "y": [1, 2],
  },
  // detached comment

  // about c
  // more about c
  "c": {
    "z": "// not a comment",
  },
  "d": "end"
}
"""


class AssembleSettingsTest(unittest.TestCase):
    def setUp(self):
        self.real_before = real_bytes()

    def tearDown(self):
        self.assertEqual(real_bytes(), self.real_before, "the real default.json changed")

    def tree(self, default_text=None):
        t = Tree(default_text)
        self.addCleanup(t.cleanup)
        return t

    def extract_all(self, t, keys):
        for k in keys:
            r = t.run("--extract", k)
            self.assertEqual(r.returncode, 0, r.stderr)

    def test_real_file_key_list(self):
        text = real_bytes().decode("utf-8")
        objects = [m.group(1) for m in (KEY_OBJECT.match(l) for l in text.splitlines()) if m]
        for k in NAMED:
            self.assertIn(k, objects)
        run = objects[objects.index("minibuffer") : objects.index("confinement") + 1]
        self.assertEqual(run, RUN)
        self.assertEqual(len(BONGOS_KEYS), 50)
        self.assertEqual(len(set(BONGOS_KEYS)), 50)

    def test_extract_then_assemble_is_identity(self):
        t = self.tree()
        self.extract_all(t, BONGOS_KEYS)
        self.assertEqual(len(os.listdir(t.sources)), 50)
        r = t.run("--check")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        r = t.run()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(t.read_default(), self.real_before)
        self.assertTrue(t.read_source("minibuffer").startswith("{\n  // Settings for the minibuffer"))
        self.assertTrue(t.read_source("confinement").endswith("  },\n}\n"))

    def test_changed_source_replaces_only_its_span(self):
        t = self.tree()
        self.extract_all(t, BONGOS_KEYS)
        src = t.read_source("confinement")
        self.assertIn('"agent_steps": false,', src)
        t.write_source("confinement", src.replace('"agent_steps": false,', '"agent_steps": true,'))
        r = t.run()
        self.assertEqual(r.returncode, 0, r.stderr)
        before = self.real_before.decode().splitlines()
        after = t.read_default().decode().splitlines()
        self.assertEqual(len(before), len(after))
        diff = [i for i, (a, b) in enumerate(zip(before, after)) if a != b]
        self.assertEqual(len(diff), 1)
        self.assertEqual(after[diff[0]].strip(), '"agent_steps": true,')
        start = before.index('  "confinement": {')
        self.assertGreater(diff[0], start)
        self.assertLess(diff[0], start + 15)
        json.loads(strip_jsonc(t.read_default().decode()))

    def test_new_keys_land_after_last_sourced_key_in_name_order(self):
        t = self.tree()
        self.extract_all(t, ["emacs", "minibuffer", "confinement", "kotlin"])
        t.write_source("zz_new", '{\n  // the zz section\n  "zz_new": {\n    "on": true,\n  },\n}\n')
        t.write_source("aa_new", '{\n  "aa_new": {\n    "on": false,\n  }\n}\n')
        r = t.run()
        self.assertEqual(r.returncode, 0, r.stderr)
        lines = t.read_default().decode().splitlines()
        close = lines.index('  "confinement": {')
        while lines[close] != "  },":
            close += 1
        self.assertEqual(lines[close + 1], '  "aa_new": {')
        self.assertEqual(lines[close + 4], "  // the zz section")
        self.assertEqual(lines[close + 5], '  "zz_new": {')
        data = json.loads(strip_jsonc(t.read_default().decode()))
        self.assertEqual(data["aa_new"], {"on": False})
        self.assertEqual(data["zz_new"], {"on": True})
        r = t.run("--check")
        self.assertEqual(r.returncode, 0, r.stdout)

    def test_new_key_after_final_key_without_comma(self):
        t = self.tree(SMALL)
        t.write_source("d", '{\n  "d": "end"\n}\n')
        t.write_source("e", '{\n  "e": {\n    "k": 1,\n  },\n}\n')
        r = t.run()
        self.assertEqual(r.returncode, 0, r.stderr)
        text = t.read_default().decode()
        self.assertTrue(text.endswith('  "d": "end",\n  "e": {\n    "k": 1,\n  }\n}\n'), text)
        self.assertEqual(json.loads(strip_jsonc(text))["e"], {"k": 1})

    def test_wrong_key_two_keys_and_unclosed_are_errors(self):
        cases = {
            "wrong_name": '{\n  "other": {\n  },\n}\n',
            "two_keys": '{\n  "two_keys": 1,\n  "more": 2,\n}\n',
            "unclosed": '{\n  "unclosed": {\n    "x": 1,\n}\n',
            "no_wrapper": '  "no_wrapper": 1,\n',
        }
        for name, text in cases.items():
            with self.subTest(name):
                t = self.tree()
                t.write_source(name, text)
                r = t.run()
                self.assertEqual(r.returncode, 1, r.stdout)
                self.assertIn("assemble-settings:", r.stderr)
                self.assertEqual(t.read_default(), self.real_before)
                r = t.run("--check")
                self.assertEqual(r.returncode, 1)

    def test_unclosed_span_in_default_and_duplicate_key_are_errors(self):
        t = self.tree('{\n  "a": {\n    "x": 1,\n  "b": 2,\n}\n')
        t.write_source("a", '{\n  "a": {\n  },\n}\n')
        before = t.read_default()
        r = t.run()
        self.assertEqual(r.returncode, 1)
        self.assertIn("no closing line", r.stderr)
        self.assertEqual(t.read_default(), before)
        t = self.tree('{\n  "a": 1,\n  "a": 2,\n}\n')
        t.write_source("a", '{\n  "a": 3,\n}\n')
        before = t.read_default()
        r = t.run()
        self.assertEqual(r.returncode, 1)
        self.assertIn("ambiguous", r.stderr)
        self.assertEqual(t.read_default(), before)
        r = t.run("--extract", "missing")
        self.assertEqual(r.returncode, 1)

    def test_check_fails_after_hand_edit_in_sourced_span(self):
        t = self.tree()
        self.extract_all(t, BONGOS_KEYS)
        text = self.real_before.decode()
        edited = text.replace('    "agent_steps": false,', '    "agent_steps": true,', 1)
        self.assertNotEqual(edited, text)
        t.write_default(edited)
        r = t.run("--check")
        self.assertEqual(r.returncode, 1)
        self.assertIn("edit assets/sources/settings/", r.stdout)
        self.assertIn("then run script/bongos/assemble-settings", r.stdout)
        self.assertIn("edit assets/sources/settings/confinement.json", r.stdout)
        self.assertEqual(t.read_default(), edited.encode())

    def test_blank_lines_and_comment_rule(self):
        t = self.tree(SMALL)
        self.extract_all(t, ["b", "c", "d"])
        self.assertEqual(
            t.read_source("b"),
            '{\n  // about b\n  "b": {\n    "x": "}",\n\n    "y": [1, 2],\n  },\n}\n',
        )
        self.assertEqual(
            t.read_source("c"),
            '{\n  // about c\n  // more about c\n  "c": {\n    "z": "// not a comment",\n  },\n}\n',
        )
        self.assertEqual(t.read_source("d"), '{\n  "d": "end"\n}\n')
        t.write_source("b", t.read_source("b").replace("[1, 2]", "[3]"))
        r = t.run()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(t.read_default().decode(), SMALL.replace("[1, 2]", "[3]"))

    def test_no_sources_folder(self):
        t = self.tree()
        self.assertEqual(t.run("--check").returncode, 0)
        r = t.run()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(t.read_default(), self.real_before)
        os.makedirs(t.sources)
        self.assertEqual(t.run("--check").returncode, 0)
        self.assertEqual(t.read_default(), self.real_before)

    def test_error_leaves_default_untouched(self):
        t = self.tree()
        self.extract_all(t, ["kotlin", "java"])
        t.write_source("kotlin", t.read_source("kotlin").replace("{\n", "{\n  // changed\n", 1))
        t.write_source("java", t.read_source("java")[:-2])  # drop the closing "}"
        os.chmod(t.default, 0o640)
        r = t.run()
        self.assertEqual(r.returncode, 1)
        self.assertEqual(t.read_default(), self.real_before)
        self.assertEqual(sorted(os.listdir(os.path.dirname(t.default))), ["default.json"])
        t.write_source("java", t.read_source("java") + "}\n")
        r = t.run()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertNotEqual(t.read_default(), self.real_before)
        self.assertEqual(os.stat(t.default).st_mode & 0o777, 0o640)


if __name__ == "__main__":
    unittest.main()
