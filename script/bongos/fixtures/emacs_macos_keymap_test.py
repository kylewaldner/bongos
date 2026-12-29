#!/usr/bin/env python3
"""Self-test of script/bongos/emacs-macos-keymap (standard library only).

Every case runs the script with --root on its own temporary tree; the real tree is only read.
"""
import json
import os
import stat
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(os.path.dirname(HERE), "emacs-macos-keymap")
REPO = os.path.dirname(os.path.dirname(os.path.dirname(HERE)))
LINUX = os.path.join("assets", "keymaps", "linux", "emacs.json")
MACOS = os.path.join("assets", "keymaps", "macos", "emacs.json")
TABLE = os.path.join("assets", "sources", "keymaps", "emacs-macos-overrides.json")

BASE = "a\nb\nc\nd\ne\nb\n"


def run(root, *args):
    p = subprocess.run([sys.executable, SCRIPT, "--root", root, *args], capture_output=True)
    return p.returncode, p.stdout.decode("utf-8"), p.stderr.decode("utf-8")


class Tree(unittest.TestCase):
    def tree(self, linux=BASE, edits=(), table=True, mode=0o755):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        root = d.name
        for rel in (LINUX, MACOS, TABLE):
            os.makedirs(os.path.join(root, os.path.dirname(rel)))
        with open(os.path.join(root, LINUX), "wb") as f:
            f.write(linux.encode("utf-8") if isinstance(linux, str) else linux)
        with open(os.path.join(root, MACOS), "wb") as f:
            f.write(b"stale\n")
        os.chmod(os.path.join(root, MACOS), mode)
        if table:
            with open(os.path.join(root, TABLE), "w") as f:
                json.dump({"edits": list(edits)}, f)
        return root

    def out(self, root):
        with open(os.path.join(root, MACOS), "rb") as f:
            return f.read().decode("utf-8")

    def gen(self, linux, edits):
        root = self.tree(linux, edits)
        code, _o, err = run(root)
        self.assertEqual(code, 0, err)
        return self.out(root)

    def fails(self, linux, edits, *words):
        root = self.tree(linux, edits)
        code, _o, err = run(root)
        self.assertEqual(code, 1)
        for w in words:
            self.assertIn(w, err)
        self.assertEqual(self.out(root), "stale\n")


class Operations(Tree):
    def test_replace(self):
        self.assertEqual(self.gen(BASE, [{"why": "w", "anchor": "a", "replace": ["x", "y"]}]), "x\ny\nb\nc\nd\ne\nb\n")

    def test_replace_empty_deletes(self):
        self.assertEqual(self.gen(BASE, [{"why": "w", "anchor": "c", "replace": []}]), "a\nb\nd\ne\nb\n")

    def test_insert_before(self):
        self.assertEqual(self.gen(BASE, [{"why": "w", "anchor": "c", "insert_before": ["x"]}]), "a\nb\nx\nc\nd\ne\nb\n")

    def test_insert_after(self):
        self.assertEqual(self.gen(BASE, [{"why": "w", "anchor": "c", "insert_after": ["x"]}]), "a\nb\nc\nx\nd\ne\nb\n")

    def test_delete_through(self):
        self.assertEqual(self.gen(BASE, [{"why": "w", "anchor": "b", "occurrence": 1, "delete_through": "d"}]), "a\ne\nb\n")

    def test_full_line_match(self):
        self.fails("abc\n", [{"why": "partial", "anchor": "ab", "replace": []}], "partial")

    def test_empty_edits_equals_linux(self):
        self.assertEqual(self.gen(BASE, []), BASE)

    def test_missing_anchor(self):
        self.fails(BASE, [{"why": "no such line", "anchor": "zzz", "replace": []}], "no such line")

    def test_ambiguous_anchor(self):
        self.fails(BASE, [{"why": "twice", "anchor": "b", "replace": []}], "twice")

    def test_occurrence_resolves_ambiguity(self):
        self.assertEqual(self.gen(BASE, [{"why": "w", "anchor": "b", "occurrence": 2, "replace": ["B"]}]), "a\nb\nc\nd\ne\nB\n")

    def test_occurrence_out_of_range(self):
        self.fails(BASE, [{"why": "too far", "anchor": "b", "occurrence": 3, "replace": []}], "too far")

    def test_overlapping_edits(self):
        edits = [
            {"why": "first", "anchor": "b", "occurrence": 1, "delete_through": "d"},
            {"why": "second", "anchor": "c", "replace": ["x"]},
        ]
        self.fails(BASE, edits, "second", "first")

    def test_two_operations_in_one_edit(self):
        self.fails(BASE, [{"why": "both", "anchor": "a", "replace": [], "insert_after": []}], "both")

    def test_missing_table_names_path(self):
        root = self.tree(table=False)
        code, _o, err = run(root)
        self.assertEqual(code, 1)
        self.assertIn(TABLE, err)
        self.assertEqual(self.out(root), "stale\n")

    def test_unreadable_linux_input(self):
        root = self.tree(linux=b"\xff\xfe\n")
        code, _o, _e = run(root)
        self.assertEqual(code, 1)
        self.assertEqual(self.out(root), "stale\n")
        os.unlink(os.path.join(root, LINUX))
        code, _o, _e = run(root)
        self.assertEqual(code, 1)
        self.assertEqual(self.out(root), "stale\n")

    def test_mode_kept(self):
        root = self.tree(edits=[{"why": "w", "anchor": "a", "replace": ["x"]}])
        self.assertEqual(run(root)[0], 0)
        self.assertEqual(stat.S_IMODE(os.stat(os.path.join(root, MACOS)).st_mode), 0o755)

    def test_crlf_preserved(self):
        got = self.gen("a\r\nb\r\nc\r\n", [{"why": "w", "anchor": "b", "insert_after": ["x"]}])
        self.assertEqual(got, "a\r\nb\r\nx\r\nc\r\n")

    def test_no_final_newline_preserved(self):
        self.assertEqual(self.gen("a\nb", [{"why": "w", "anchor": "a", "replace": ["x"]}]), "x\nb")
        self.assertEqual(self.gen("a\nb", [{"why": "w", "anchor": "b", "insert_after": ["x"]}]), "a\nb\nx")


class Check(Tree):
    def test_check_passes_on_fresh_output(self):
        root = self.tree(edits=[{"why": "w", "anchor": "a", "replace": ["x"]}])
        self.assertEqual(run(root)[0], 0)
        self.assertEqual(run(root, "--check")[0], 0)

    def test_check_fails_after_hand_edit(self):
        root = self.tree(edits=[{"why": "w", "anchor": "a", "replace": ["x"]}])
        self.assertEqual(run(root)[0], 0)
        path = os.path.join(root, MACOS)
        hand = self.out(root).replace("c", "C")
        with open(path, "w") as f:
            f.write(hand)
        edited = self.out(root)
        code, out, _e = run(root, "--check")
        self.assertEqual(code, 1)
        self.assertIn("-C", out)
        self.assertIn("+c", out)
        self.assertIn("run script/bongos/emacs-macos-keymap", out)
        self.assertEqual(self.out(root), edited)

    def test_check_writes_nothing_when_stale(self):
        root = self.tree()
        code, _o, _e = run(root, "--check")
        self.assertEqual(code, 1)
        self.assertEqual(self.out(root), "stale\n")


class RealTree(unittest.TestCase):
    def test_real_tree_is_current(self):
        p = subprocess.run([sys.executable, SCRIPT, "--root", REPO, "--check"], capture_output=True)
        self.assertEqual(p.returncode, 0, p.stdout.decode() + p.stderr.decode())


if __name__ == "__main__":
    unittest.main()
