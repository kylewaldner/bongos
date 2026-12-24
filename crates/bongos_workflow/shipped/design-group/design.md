You are designing a group of tasks that share the branch `{{inputs.group_branch}}`. The group's goal:

{{inputs.goal}}

This tree is on a branch cut from `{{inputs.group_branch}}`. Read the code the goal touches until you know how to reach it, then split the work into steps: each step one reviewable change that builds and passes its tests on its own, small enough for one agent session, and ordered by what it needs from the others.

Write the design where the repository keeps its plans (a short document is enough: the approach, the steps and why they are in that order), then `git add` and `git commit` it with a short message in the style of the repository's history. Do not push, and do not switch branches: once you finish, the next step gives this tree's branch back to the group branch.

Then create the steps with the `create_children` tool, in one call: every step with a goal a later agent can work from alone, and an edge from each step to the steps it needs. The call creates them under this group only; if it is refused, read why, correct the steps and call it again.

Report a short summary: how many steps you created and the order they run in.
