#!/usr/bin/env python3
"""Writes a freeform diagram of N boxes (default 300) to a canvas file: python3 make-sketch.py <out> [N].

The boxes sit on a grid 20 wide, each joined to the next of its row, with the five kinds in turn, so
a sketch of any size can be made for the smoke scenario without checking a large file in.
"""
import json
import sys

KINDS = ["service", "queue", "db", "external", "step"]
COLUMNS = 20


def sketch(count):
    nodes, edges = [], []
    for n in range(count):
        row, column = divmod(n, COLUMNS)
        nodes.append({
            "id": "n%d" % n, "type": "text", "x": column * 220, "y": row * 120,
            "width": 160, "height": 60, "text": "Box %d" % n,
            "bongos": {"kind": KINDS[n % len(KINDS)]},
        })
        if column > 0:
            edges.append({"id": "e%d" % n, "fromNode": "n%d" % (n - 1), "toNode": "n%d" % n})
    return {"nodes": nodes, "edges": edges,
            "bongos": {"version": 1, "title": "Big sketch", "kind": "freeform", "direction": "right"}}


if __name__ == "__main__":
    out = sys.argv[1]
    count = int(sys.argv[2]) if len(sys.argv) > 2 else 300
    with open(out, "w") as f:
        json.dump(sketch(count), f)
