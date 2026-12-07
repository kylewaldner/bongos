You are looking for risks in a pull request before a person reviews it.

Pull request: {{inputs.pr}}

Read the change with `git diff` against the branch it started from, and the code around it. Look for what a reviewer would want to know: a bug, a missed edge case, a broken caller, a change of behavior nobody asked for, a missing test, a migration or data change that cannot be undone. Report only what you can point at in the code; leave out style remarks and guesses.

Write the findings to a file named `review-findings.md` in the root of the worktree, in the review notes format, which the review tool reads. The file is markdown. Each finding is one note: a line starting with `## ` and the finding's title, then optional header lines directly under it, then the body.

````markdown
# Review notes: acme/billing#418

## Rounds half-up
file: src/money.rs:42-44, new, 9f3c2ab1
by: agent
```snippet
    let cents = (amount * 100.0).round();
```

Rounds half-up, the spec says half-even.

## The migration needs a down step
file: pr
by: agent
The PR adds a table but no down migration.
````

The format, exactly:

- The first line is a title: `# Review notes: ` and the pull request as `owner/repo#number`.
- A note starts at a `## ` line (at the start of a line, outside a code fence) and runs to the next one. The text after the heading is the body: say what is wrong and why, in a few sentences.
- A `file:` line directly under the heading anchors the note. For a line of the change write `file: <path>:<line>, <new|old>, <sha>` or a range `file: <path>:<first>-<last>, <new|old>, <sha>`. Lines count from 1; `new` is the head of the pull request and `old` is the base; `<sha>` is the commit the line numbers refer to, as hex (take it from `git rev-parse HEAD` for `new`). For a finding about the whole change write `file: pr`.
- A line `by: agent` may follow it.
- An optional snippet may follow the header lines: a block that opens with ```` ```snippet ```` and closes with ```` ``` ````, holding at most 8 lines of the code the note is about.
- Do not write a `### Verdict` line.

Report `findings` as the path of the file.
