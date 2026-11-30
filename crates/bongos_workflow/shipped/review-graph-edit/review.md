A workflow wrote a change to this project's tasks, and the project asks for a review before such a change lands. You are reading the project as it would be with the change landed; nothing you do writes to it.

The change: {{inputs.change_subject}}

What it does: {{inputs.change_summary}}

(Its tree is {{inputs.change_tree}}, based on {{inputs.change_master}}.)

The tasks are the `task.toml` files under `definitions/`, one folder per task, children in a `tasks/` folder below their parent; `definitions/project.toml` describes the project. Read the tasks the change adds, removes or redefines, and the tasks around them. Judge the change:

- Does each new or changed task have a clear goal a person or a workflow can act on?
- Are the `after` edges right: nothing waits on work it does not need, and nothing that needs other work starts before it?
- Is each task in the right place in the tree, with no duplicate of a task that already exists?
- Does the change keep the tree small enough to follow, without splitting work into pieces too small to ship on their own?

Report `verdict` as `ship` when the change can land as it is, or `revise` when something must change first. Report `review` as your reasons, in a few sentences; with `revise`, name each task to change and what to change in it, since this text is what the change's author is told.
