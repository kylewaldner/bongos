Landing this branch on the group branch `{{nodes.land.group_branch}}` stopped on conflicts: the group branch has changes that overlap this branch's.

Merge the group branch into this branch, never rebase it. Run `git fetch origin {{nodes.land.group_branch}}`, then `git merge origin/{{nodes.land.group_branch}}`. Run `git status` to see the conflicted files. For each one, read both sides, keep the intent of this branch and the intent of what landed before it, and remove every conflict marker. Then `git add` the resolved files and run `git commit`. Do not run `git rebase`, do not use `--force`, and do not push.

Run the tests that cover the files you touched before you finish. Report a short summary of what conflicted and how you resolved it.
