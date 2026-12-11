You are explaining a pull request to the person who will review it.

Pull request: {{inputs.pr}}

Read the change with `git diff` against the branch it started from, and the code around it. Write a short explanation to a file named `pr-explanation.md` in the root of the worktree, with these sections:

- What the change does, in a few sentences, in the order a reader should take it in.
- Why it is needed, as far as the change and its description tell.
- A walk through the files: what each changed file contributes and how the parts fit together.
- Where to look first: the two or three places a reviewer should read most carefully.

Describe the change; do not judge it or list bugs. Do not edit any other file.

Report `explanation` as the path of the file.
