Merging the default branch into the group branch `{{inputs.group_branch}}` stopped on conflicts, so nothing was pushed. Do the merge here instead: this tree is on a branch cut from `{{inputs.group_branch}}`, and the update step already fetched the default branch as a remote-tracking branch (`origin/<default branch>`; the default branch is the group's base branch, `main` when the group names none).

Run `git merge --no-ff origin/<default branch>` in this tree. Run `git status` to see the conflicted files. For each one, read both sides, keep the intent of the work on the group branch and the intent of what landed on the default branch, and remove every conflict marker. Then `git add` the resolved files and `git commit` the merge with its default message. Do not abort the merge, do not rebase, and do not rewrite or drop any commit.

Do not push, and do not switch branches: once you finish, the next step gives this tree's branch back to the group branch.

Run the tests that cover the files you touched before you finish. Report a short summary of what conflicted and how you resolved it.
