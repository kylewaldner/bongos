#!/usr/bin/env python3
"""Counts visible "zed" words per file and compares them with script/bongos/strings-allow.txt.

Usage: check_strings.py --root <repo> [--allow <file>] [--list | --self-test]

The word is case-insensitive `zed` not adjacent to [A-Za-z0-9_] (`Zed`, `zed::Quit`, `zed::`, `.zed/`, "zed" hit;
`zed_actions`, `ZED_TERM`, `zeditor` do not). Counted, one per line that has a hit:
  crates/**/*.rs   inside string literals (normal, byte, raw), lexed across lines, comments skipped; tests dirs and
                   test files are excluded; `///` and `//!` lines also count in the crates settings_content,
                   zed_actions, workspace and agent_ui (they become schema and action descriptions)
  assets/settings, assets/keymaps  *.json, every line
  shipped markdown assets/**/*.md, crates/*/builtin/**/*.md and every .md named in an include_str!
Allowlist lines: `<path> <max> <kind>: <reason>`, kind one of permanent, service or queued-fix.
A file over its max or with hits and not listed fails; a lower count or a listed file without hits is reported only.
"""
import os
import re
import sys

WORD = re.compile(r"(?<![A-Za-z0-9_])zed(?![A-Za-z0-9_])", re.IGNORECASE)
DOC_CRATES = ("settings_content", "zed_actions", "workspace", "agent_ui")
SKIP_DIRS = {"target", "tests", "test_data", "fixtures", "benches"}
KIND = r"(?:permanent|service|queued-fix)"
ALLOW_LINE = re.compile(r"^(\S+) ([0-9]+) (%s): (\S.*)$" % KIND)
INCLUDE_MD = re.compile(r'include_str!\(\s*"([^"]+\.md)"')


def is_ident(c):
    return c.isalnum() or c == "_"


def hit_lines(text, start, end, base_line, out):
    """Adds the line numbers of word hits in text[start:end] to out."""
    chunk = re.sub(r"\\[nrt]", "  ", text[start:end])
    for m in WORD.finditer(chunk):
        out.add(base_line + chunk.count("\n", 0, m.start()))


def scan_rust(text, doc_scope):
    """Returns the set of 1-based line numbers with a hit in a string literal (or a doc comment when doc_scope)."""
    lines = set()
    n = len(text)
    i = 0
    line = 1
    while i < n:
        c = text[i]
        if c == "\n":
            line += 1
            i += 1
        elif text.startswith("//", i):
            j = text.find("\n", i)
            j = n if j < 0 else j
            is_doc = (text.startswith("///", i) and not text.startswith("////", i)) or text.startswith("//!", i)
            if is_doc and doc_scope:
                hit_lines(text, i + 3, j, line, lines)
            i = j
        elif text.startswith("/*", i):
            depth = 1
            i += 2
            while i < n and depth:
                if text.startswith("/*", i):
                    depth += 1
                    i += 2
                elif text.startswith("*/", i):
                    depth -= 1
                    i += 2
                else:
                    if text[i] == "\n":
                        line += 1
                    i += 1
        elif c in "rbc" and (i == 0 or not is_ident(text[i - 1])) and raw_start(text, i):
            hashes, body = raw_start(text, i)
            close = '"' + "#" * hashes
            j = text.find(close, body)
            j = n if j < 0 else j
            hit_lines(text, body, j, line, lines)
            line += text.count("\n", i, j)
            i = j + len(close)
        elif c == '"':
            j = i + 1
            while j < n and text[j] != '"':
                j += 2 if text[j] == "\\" else 1
            j = min(j, n)
            hit_lines(text, i + 1, j, line, lines)
            line += text.count("\n", i, j)
            i = j + 1
        elif c == "'":
            if i + 1 < n and text[i + 1] == "\\":
                j = i + 3  # past the escaped character, so '\\' and '\'' close correctly
                while j < n and text[j] != "'" and text[j] != "\n":
                    j += 1
                i = j + 1
            elif i + 2 < n and text[i + 2] == "'" and text[i + 1] != "\n":
                i += 3
            else:
                i += 1  # a lifetime or label
        else:
            i += 1
    return lines


def raw_start(text, i):
    """If a raw string (r"", r#""#, br"", cr"") starts at i, returns (hash count, body offset)."""
    j = i
    if text[j] in "bc":
        j += 1
    if j >= len(text) or text[j] != "r":
        return None
    j += 1
    hashes = 0
    while j < len(text) and text[j] == "#":
        hashes += 1
        j += 1
    if j < len(text) and text[j] == '"':
        return hashes, j + 1
    return None


def scan_lines(text):
    return {k + 1 for k, ln in enumerate(text.split("\n")) if WORD.search(ln)}


def walk(root, top, suffix, skip_dirs=()):
    base = os.path.join(root, top)
    for d, dirs, files in os.walk(base):
        dirs[:] = sorted(x for x in dirs if x not in skip_dirs)
        for f in sorted(files):
            if f.endswith(suffix):
                yield os.path.join(d, f)


def read(path):
    with open(path, encoding="utf-8", errors="replace") as fh:
        return fh.read()


def is_test_file(name):
    return name.endswith("_tests.rs") or name.endswith("_test.rs") or name == "tests.rs"


def scan_repo(root):
    counts = {}
    md = set()

    def add(path, lines):
        if lines:
            counts[os.path.relpath(path, root)] = len(lines)

    for p in walk(root, "crates", ".rs", SKIP_DIRS):
        if is_test_file(os.path.basename(p)):
            continue
        rel = os.path.relpath(p, root).split(os.sep)
        text = read(p)
        add(p, scan_rust(text, len(rel) > 2 and rel[1] in DOC_CRATES and rel[2] == "src"))
        for m in INCLUDE_MD.finditer(text):
            target = os.path.normpath(os.path.join(os.path.dirname(p), m.group(1)))
            if os.path.isfile(target) and target.startswith(os.path.normpath(root) + os.sep):
                md.add(target)
    for top in ("assets/settings", "assets/keymaps"):
        for p in walk(root, top, ".json"):
            add(p, scan_lines(read(p)))
    md.update(walk(root, "assets", ".md"))
    for crate in sorted(os.listdir(os.path.join(root, "crates"))):
        md.update(walk(root, os.path.join("crates", crate, "builtin"), ".md"))
    for p in md:
        add(p, scan_lines(read(p)))
    return counts


def parse_allow(text):
    """Returns ({path: (max, kind, reason)}, [error])."""
    entries, errors = {}, []
    for k, raw in enumerate(text.split("\n"), 1):
        s = raw.strip()
        if not s or s.startswith("#"):
            continue
        m = ALLOW_LINE.match(s)
        if not m:
            errors.append("line %d needs '<path> <max> <kind>: <reason>' with kind permanent, service or queued-fix: %s" % (k, s))
        elif m.group(1) in entries:
            errors.append("line %d lists %s twice" % (k, m.group(1)))
        else:
            entries[m.group(1)] = (int(m.group(2)), m.group(3), m.group(4))
    return entries, errors


def compare(counts, entries):
    """Returns (failures, notes)."""
    fails, notes = [], []
    for path in sorted(counts):
        n = counts[path]
        if path not in entries:
            fails.append('bongos: %s has %d visible "zed" lines and is not in script/bongos/strings-allow.txt' % (path, n))
        elif n > entries[path][0]:
            fails.append('bongos: %s has %d visible "zed" lines, max %d; say bongos, or call it by name'
                         % (path, n, entries[path][0]))
        elif n < entries[path][0]:
            notes.append("bongos: %s is down to %d (allowed %d); lower its max in strings-allow.txt"
                         % (path, n, entries[path][0]))
    for path in sorted(entries):
        if path not in counts:
            notes.append("bongos: %s no longer has any; delete its line in strings-allow.txt" % path)
    return fails, notes


def self_test(fixtures):
    bad = []

    def expect(ok, what):
        if not ok:
            bad.append(what)

    def fx(name):
        return read(os.path.join(fixtures, name))

    expect(scan_rust(fx("multiline.rs.txt"), False) == {5, 6}, "multi-line literal hits (got %s)" % sorted(scan_rust(fx("multiline.rs.txt"), False)))
    expect(scan_rust(fx("raw.rs.txt"), False) == {3, 4}, "raw string hits (got %s)" % sorted(scan_rust(fx("raw.rs.txt"), False)))
    expect(scan_rust(fx("lower.rs.txt"), False) == {3, 9}, "lowercase hits only (got %s)" % sorted(scan_rust(fx("lower.rs.txt"), False)))
    expect(scan_rust(fx("docs.rs.txt"), False) == set(), "doc comments are not counted outside the doc crates")
    expect(scan_rust(fx("docs.rs.txt"), True) == {1, 2}, "doc comments count in the doc crates")
    expect(scan_lines(fx("shipped.md")) == {2}, "markdown hit")
    expect(not WORD.search("zed_actions ZED_TERM zeditor") and WORD.search("zed::Quit") and WORD.search(".zed/"), "word pattern")
    entries, errors = parse_allow(fx("allow-good.txt"))
    expect(not errors and len(entries) == 4, "good allowlist parses (%s)" % errors)
    _, errors = parse_allow(fx("allow-reasonless.txt"))
    expect(len(errors) == 2, "reasonless entries are rejected (%s)" % errors)
    _, errors = parse_allow(fx("allow-unknown-kind.txt"))
    expect(len(errors) == 1, "unknown kind is rejected (%s)" % errors)
    _, errors = parse_allow(fx("allow-pending-step.txt"))
    expect(len(errors) == 1, "a pending-step kind is rejected (%s)" % errors)
    fails, notes = compare({"a": 2, "b": 1, "c": 1}, {"a": (1, "permanent", "r"), "b": (2, "service", "r"), "d": (1, "queued-fix", "r")})
    expect(len(fails) == 2 and len(notes) == 2, "compare semantics (%s %s)" % (fails, notes))
    for b in bad:
        print("check-strings self-test failed: " + b)
    return 1 if bad else 0


def main(argv):
    root = os.getcwd()
    allow = None
    mode = "check"
    args = list(argv)
    while args:
        a = args.pop(0)
        if a == "--root":
            root = args.pop(0)
        elif a == "--allow":
            allow = args.pop(0)
        elif a in ("--list", "--self-test"):
            mode = a[2:]
        else:
            print("check_strings.py: unknown argument %s" % a)
            return 2
    here = os.path.dirname(os.path.abspath(__file__))
    allow = allow or os.path.join(here, "strings-allow.txt")
    if mode == "self-test":
        return self_test(os.path.join(here, "fixtures", "check-strings"))
    counts = scan_repo(root)
    if mode == "list":
        for p in sorted(counts):
            print("%s %d" % (p, counts[p]))
        return 0
    entries, errors = parse_allow(read(allow))
    fails, notes = compare(counts, entries)
    for line in ["bongos: strings-allow.txt " + e for e in errors] + fails + notes:
        print(line)
    return 1 if errors or fails else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
