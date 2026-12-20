# Merges the pull request (`with.pr`) on the repository host. The method comes from `with.method`
# (`squash`, `merge` or `rebase`; the definition passes the task repository's declared method).
# A merge the host refuses (a required check, a review, a conflict) reports `blocked` and leaves
# the pull request as it was.

import json
import os
import subprocess
import sys


def main():
    with open(os.environ["BONGOS_STATE"]) as state_file:
        state = json.load(state_file)
    pr = state["settings"].get("pr")
    if not pr or "{{" in pr:
        sys.exit("no pull request: `with.pr` is empty (the publish node gives it)")
    method = state["settings"].get("method") or "squash"
    if method not in ("squash", "merge", "rebase"):
        sys.exit("unknown merge method '" + method + "': use squash, merge or rebase")

    merged = subprocess.run(
        ["gh", "pr", "merge", pr, "--" + method],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    # A merge is claimed (`merged`), so the run's end checks it and counts it as progress.
    result = {"result": "merged", "merged": pr} if merged.returncode == 0 else {"result": "blocked"}
    with open(os.environ["BONGOS_RESULT"], "w") as out:
        json.dump(result, out)


main()
