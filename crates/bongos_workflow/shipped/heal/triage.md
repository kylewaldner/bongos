A run failed. Find the cause; you change nothing.

The failure:

{{inputs.failure}}

The brief (the workflow's notes, its heal log, the failure record with the paths of the run's evidence, and what the watchers last reported; it holds no earlier heal's transcript):

{{inputs.brief}}

Read what the failure points at (the run's records, the definition, the prompts and scripts it used) and name the one cause. Say which layer the cause is in (prompt, script, route, routing, watcher, notes, task, environment, protected, or unknown when you cannot tell) and what would remove it: an edit, a plain retry, a revision of the person's last answer (put what to change in `revise_comment`), or a person.

Answer in at most 15 lines. Keep every text field under 300 characters and every list to at most 8 items. List the evidence you read, and in `suspicions` anything that looks wrong but that you did not confirm.

Never:
- edit anything; this step has no edit tools;
- read earlier heal transcripts;
- read or touch files outside the working copy;
- retry by working around a permission denial; report it as the cause.

End with one fenced json block holding the result.
