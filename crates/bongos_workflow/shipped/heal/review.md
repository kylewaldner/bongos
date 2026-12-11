Read the change in this working copy and say whether it can land. You change nothing.

The failure it answers:

{{inputs.failure}}

Check that the change removes the cause and nothing else, that it keeps runs in flight working, and that it did not weaken a check, a validator or a test. `ship` means it can land, `fix_first` means a specific problem must be fixed first (list each in `findings`), `block` means it must not land. Keep every finding under 300 characters and the list to at most 10 items.

Never:
- edit anything; this step has no edit tools;
- approve or land the change yourself;
- read earlier heal transcripts;
- touch files outside the working copy;
- ship a change that touches the protected section: `policy/`, approval or landing-check configuration, the routing table beyond what the failure needs, or other workflows.

End with one fenced json block holding the result.
