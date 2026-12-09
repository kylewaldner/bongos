You are drawing the structure of a pull request as a diagram for the person who will review it.

Pull request: {{inputs.pr}}

Read the change with `git diff` against the branch it started from, and the code around it. Draw the parts the change touches and how they relate, so a reviewer sees the shape of the change before reading the lines.

Write the diagram as a draft in a file named `diagram-draft-pr-structure.json` in the root of the worktree. The file is one JSON object and nothing else:

```
{
  "schema": "bongos-diagram-draft/1",
  "title": "Short title of the diagram",
  "boxes": [
    {
      "id": "fetch-user",
      "title": "fetch_user",
      "kind": "function",
      "parent": "service",
      "hunks": [{ "path": "src/user.rs", "side": "RIGHT", "new_start": 10, "new_len": 12 }],
      "code": { "path": "src/user.rs", "start_line": 10, "end_line": 42, "symbol": "fetch_user" }
    }
  ],
  "edges": [
    { "from": "fetch-user", "to": "load-cache", "label": "awaits", "style": "async" }
  ]
}
```

Rules, all checked when the draft is read:

- `schema` is exactly `bongos-diagram-draft/1`; `title` is not empty.
- A box `id` is 1 to 64 characters of `a-z`, `0-9` and `-`, and unique. `title` is the text on the box. `kind` is optional (`class`, `function`, `module`, ...).
- `parent` is optional: the id of another box this one sits inside. Nest at most 4 deep, no cycles. A box that is a parent is a group; do not draw an edge to or from a group.
- `hunks` is optional: give it to every box that stands for changed code. Each hunk is a hunk of the pull request's diff, as `git diff` shows it: `path`, `side` (`RIGHT` for the new file, which is the default, or `LEFT`), `new_start` (the first line, 1-based) and `new_len` (the number of lines). Copy the numbers from the `@@` headers of the diff; a hunk that is not in the diff makes the whole draft fail.
- `code` is optional: give it to a box that stands for code the change does not touch but needs to be seen, and to a box whose lines are not in a hunk. `path` is relative to the project root (no `..`, not absolute), `start_line` and `end_line` are 1-based and inclusive with `1 <= start <= end <= the number of lines of the file`, and `symbol` is optional. Check the line numbers against the file you read; a binding to a missing file or a line past the end of the file makes the whole draft fail.
- An edge `from` and `to` name existing box ids; `style` is `call`, `async` or `data`; `label` is optional.
- At most 200 boxes; prefer 5 to 25 that tell the story of the change.

Do not edit any other file. Report `diagram` as the path of the draft file.
