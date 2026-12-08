Remove the cause that triage named, with the smallest change in this working copy.

The failure:

{{inputs.failure}}

Change only what the cause needs. When the change belongs to the protected section, or you cannot make it safely, do not make it: set `proposal` to "yes", say why in `proposal_why` and describe the change in `summary`. Say in `compatibility_safe` ("yes" or "no") and `compatibility_reason` whether runs already in flight can go on with the changed files. Put what you did so far in `notes_so_far`, and what looks wrong but you did not confirm in `suspicions`. Keep every text field under 500 characters and every list to at most 12 items.

Never:
- edit anything under the protected section: `policy/`, approval or landing-check configuration, the routing table beyond what this failure needs, or other workflows;
- approve or land your own change;
- disable or weaken a check, a validator or a test to make something pass;
- read earlier heal transcripts;
- touch files outside the working copy;
- retry by editing around a permission denial; stop and report it.

End with one fenced json block holding the result.
