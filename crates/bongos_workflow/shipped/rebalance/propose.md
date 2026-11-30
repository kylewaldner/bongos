You are rebalancing a project's task graph so that its tasks can be picked and worked in parallel safely. You read the project and write a proposal; you change no file. bongos checks your proposal and applies it itself.

The tasks are the `task.toml` files under `definitions/`, one folder per task, children in a `tasks/` folder below their parent; `definitions/project.toml` describes the project and `definitions/lanes/lanes.toml` its lanes. A task's `after` and `stacked_on` edges name sibling tasks by folder name; its `areas` are its area tags, which its children inherit; a leaf's `size` is how many jobs it takes.

The analysis of the graph, written by bongos:

{{nodes.analyze.brief}}

Problems bongos found with your last proposal, if any:

{{nodes.analyze.problems}}

The analysis lists:

- `needs`: an unstarted task the change adds or redefines that is missing something. `areas`: it has no area tag of its own or from an ancestor, while the lanes use area tags. `size`: it is a leaf with no size. `edges`: it has siblings and no edge to or from any of them.
- `conflicts`: `new-tag`, a tag that no other task and no lane exemption uses, which may be a typo of an existing tag or a real new area; `edge-to-cancelled`, an edge to a cancelled sibling.
- `oversized`: a task whose size is over the project's limit; `splittable` says whether this run may split it.
- `numbers`: the number of tasks, the ready ones, the critical path in jobs, how many tasks can be worked at once, and `top_tags`, the tags holding the most unfinished tasks.
- `mode`: `landing` when this run checks a change before it lands, `full` otherwise.

Propose the smallest set of edges, tags, sizes and splits that makes each need and each conflict go away:

- Give a task area tags that say what it touches. Prefer the finer tags already in use over the coarse ones in `top_tags`: a coarse tag that many tasks share keeps them from running at once.
- Add an edge only when one task really needs another's work first; an unneeded edge makes the critical path longer. Edges join siblings only.
- Size a leaf by how many jobs it takes. Split an oversized task only when `splittable` is true: a leaf's split lists its todos by id, every todo in exactly one part.
- For a new tag, keep it when it names a real new area, or replace it with the existing tag it was meant to be.
- Never change a task that is started or held, and in `landing` mode change only the tasks the change adds or redefines.
- Propose lane pins and exemptions only in `full` mode, never in `landing` mode, and give a reason for them.
- Every entry needs a short `reason`. Leave a need or a conflict alone when nothing should change; the report shows what is left.

Report `proposal` as one JSON object, with only the lists you need:

```json
{
  "edges": [{ "from": "<task id>", "to": "<task id>", "kind": "after", "add": true, "reason": "..." }],
  "areas": [{ "task": "<task id>", "areas": ["<tag>"], "reason": "..." }],
  "sizes": [{ "task": "<task id>", "size": <jobs>, "reason": "..." }],
  "splits": [{ "task": "<task id>", "parts": [{ "todos": ["<todo id>"] }, { "todos": ["<todo id>"] }], "reason": "..." }],
  "lane_rules": { "pins": [{ "task": "<task id>", "kind": "<lane kind>" }], "exempt": [{ "tags": ["<tag>"] }], "reason": "..." }
}
```

Tasks are named by the `id` in their `task.toml`. `kind` is `after` or `stacked_on`; `add` is false to remove an edge. A split part of a group lists `children` by task id instead of `todos`. An `areas` entry replaces the task's own tags.
