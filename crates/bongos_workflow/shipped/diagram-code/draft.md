You are drawing a diagram of some code for a developer.

Request: {{inputs.request}}

Scope: {{inputs.scope}}

The scope is a path, a path with a line range (`path:start-end`, 1-based, inclusive), or the name of a symbol. Read the code in scope with Read, Glob and Grep, and the code it calls where the request needs it. Do not edit any code.

Write the diagram as a draft in a file named `diagram-draft-{{inputs.slug}}.json` in the root of the worktree. The file is one JSON object and nothing else:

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
- `code` is optional but give one to every box that stands for code: `path` relative to the project root (no `..`, not absolute), `start_line` and `end_line` (1-based, inclusive, `1 <= start <= end <= the number of lines of the file`), and optionally `symbol`. Check the line numbers against the file you read; a binding to a missing file or a line past the end of the file makes the whole draft fail.
- Do not use `hunks`.
- An edge `from` and `to` name existing box ids; `style` is `call`, `async` or `data`; `label` is optional.
- At most 200 boxes; prefer 5 to 25 that tell the story of the request.

Do not edit any other file. Report `diagram` as the path of the draft file.
