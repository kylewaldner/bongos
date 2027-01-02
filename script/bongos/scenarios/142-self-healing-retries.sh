# Scenario for feature 142-self-healing-retries. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY,
# the proxy and the helpers of lib.sh. Debug builds only. Modelled on scenarios 99 and 110, whose project
# setup, hand over, fake gh and job helpers it reuses.
#
# Setup: a project with one hosted lane kind `build` that pulls the fix queue `fixes` (declared as the
# README documents it: `dedupe = "signature"`, `target` and `subject` optional, `class` optional), one code
# repository and `[self_healing]` on with `repair_depth = 1` and `environment_failures = 2`, so an
# exhausted fix files no repair of its own. A fake `gh` keeps the hosted runs the scenario starts in a
# directory and answers for each. A debug build has no release of its own, so the scenario names the
# release its hosted passes and jobs run under with BONGOS_DEV_RELEASE (0.44.0, later 0.45.0). Every
# task is of a program-node workflow "fake job" that fails while the flag file exists and its goal starts
# with "Fail"; the fix workflow "fix note" holds, declares a diagnosis of the definitions, or ends well,
# as the mode file says.
#
# The stages run in this order and the run stops at the first that fails:
#   1. stop: a failing task files the item `fixes#1`, which holds the task kept halted.
#   2. lost: two jobs pull the item and are killed; after each the pass gives the item back as a lost
#      runner, which uses no attempt (so each says "attempt 1 lost its runner"), until the second
#      exhausts it at `environment_failures`.
#   3. exhausted: `queue list` (text and JSON `healing.retry`) and `github status` say it exhausted
#      under the release and definitions it ran under, with the next retry and its round.
#   4. definitions: a change to the definitions tree reopens the item once ("retried after
#      definitions <tree>"); a second pass does not. The job that pulls it declares a diagnosis of the
#      definitions: the item parks with no attempt used, and the next pass files exactly one item of the
#      fix queue for the diagnosis, which the queue accepts as declared. Parked, the item waits for a new
#      release or definitions.
#   5. release: a new release reopens the parked item once ("retried after release 0.45.0"); the job of
#      that release ends the fix well, the item is done and the held task is released with no person step.
# Not shown, because this build cannot drive it: a scheduled round (its delay is an hour at the least),
# and the release itself (a debug build has none, so the variable stands in for it).
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 142-self-healing-retries skipped under BONGOS_STOCK=1: the stock run has no hosted lanes"
  return 0
fi

for tool in git python3 pgrep timeout; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  local log
  for log in $(find "$RUN"/home-142-* -name 'engine-host-*.log' 2>/dev/null); do
    echo "bongos: --- $log (tail)" >&2
    tail -n 40 "$log" >&2 || true
  done
  exit 1
}

HOME_ONE=$HOME
HOME_JOB="$RUN/home-142-job"
HOME_PASS="$RUN/home-142-pass"
mkdir -p "$HOME_JOB" "$HOME_PASS"

CONFIG_DIR="$HOME_ONE/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME_ONE/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
SEED="$RUN/seed-142"
BARE="$RUN/remote-142/ledger-demo.git"
CODE_BARE="$RUN/remote-142/quillcart.git"
CODE="$RUN/code-142/quillcart"
CODE_KEY=app
CODE_SLUG=bongos-smoke/quillcart
CODE_URL="https://github.com/$CODE_SLUG.git"
NOTE="$HOME_ONE/note-142.txt"
EDIT="$RUN/edit-142"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
HEADLESS="$(dirname "$BONGOS_BIN")/bongos-headless"
LABEL=bongos-smoke
SLUG=bongos/ledger-demo
JOB_ENGINE_ID=hosted-build-1
STATE=refs/bongos/state/v1
CODE_TOKEN_VALUE="code-token-$(cat /proc/sys/kernel/random/uuid)"
PROJECT_TOKEN_VALUE="project-token-$(cat /proc/sys/kernel/random/uuid)"
# The files that steer the fake workflows, and the release the hosted passes and jobs run under.
FAIL_FLAG="$RUN/fail-flag-142"
FIX_MODE_FILE="$RUN/fix-mode-142"
RELEASE_NOW=0.44.0

# --- Input ------------------------------------------------------------------------------------

choose() {
  act type_text "$1"
  act keys Return
}

focus_center() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH / 4)) $((HEIGHT / 3)) click 1
  wait_for_settled
}

click_confirm() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH / 2)) 106 click 1
  wait_for_settled
}

launch_drawn() {
  launch "$@"
  wait_for_window
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

# --- The remote -------------------------------------------------------------------------------

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }
main_names() { git -C "$BARE" show main:definitions/project.toml 2>/dev/null | grep -qE "$1"; }
has_state() { [ -n "$(git -C "$BARE" for-each-ref --format='%(refname)' "$STATE/" 2>/dev/null)" ]; }
# The body of the record <name> (a path under the state refs), empty when there is none.
record_body() {
  git -C "$BARE" show "$STATE/$1:record.toml" 2>/dev/null | python3 -I -c '
import sys, tomllib
text = sys.stdin.read()
if text.strip():
    body = tomllib.loads(text).get("body", "")
    print(body if isinstance(body, str) else "")
' || true
}

# fix_fact <seq> <fact>: one fact of item fixes#<seq> from the remote record: state, attempts, holder,
# environment (the ends its environment caused), tries (the attempts counted), reason (the word of what
# it exhausted with), rounds (scheduled, change), retried (what started its latest round), filed (what
# its diagnosis filed), next (whether a next retry is set), under (release and tree it exhausted
# under), subject (the item it repairs), target and kind (fields of a diagnosis item).
fix_fact() {
  python3 -I - "$1" "$2" "$(record_body queue/fixes)" <<'PY'
import sys, tomllib
seq, what, text = int(sys.argv[1]), sys.argv[2], sys.argv[3]
for entry in (tomllib.loads(text).get("items", []) if text.strip() else []):
    item = entry["item"]
    if item["seq"] != seq:
        continue
    healing = item.get("healing") or {}
    retry = healing.get("retry") or {}
    reason = retry.get("reason")
    under = retry.get("under") or {}
    print({
        "state": item["state"],
        "attempts": item.get("attempts", 0),
        "holder": entry.get("holder") or "-",
        "environment": healing.get("environment_count", 0),
        "reason": (reason if isinstance(reason, str) else next(iter(reason), "-")) if reason else "-",
        "rounds": "%s,%s" % (retry.get("rounds", 0), retry.get("change_rounds", 0)),
        "retried": next(iter(retry.get("retried") or {}), "-"),
        "filed": ((reason or {}).get("diagnosis") or {}).get("filed", "-") if isinstance(reason, dict) else "-",
        "next": "yes" if retry.get("next_at") else "no",
        "under": "%s %s" % (under.get("release", "-"), (under.get("tree") or "-")[:7]),
        "subject": healing.get("subject", "-"),
        "target": item.get("fields", {}).get("target", "-"),
        "kind": item.get("fields", {}).get("reason", "-"),
    }[what])
    break
PY
}

# diagnosis_items: the seq of each item of the fix queue that a diagnosis filed (it names a `target`).
diagnosis_items() {
  python3 -I - "$(record_body queue/fixes)" <<'PY'
import sys, tomllib
text = sys.argv[1]
for entry in (tomllib.loads(text).get("items", []) if text.strip() else []):
    if "target" in entry["item"].get("fields", {}):
        print(entry["item"]["seq"])
PY
}

# The number of items the fix queue holds.
fix_count() {
  python3 -I - "$(record_body queue/fixes)" <<'PY'
import sys, tomllib
text = sys.argv[1]
print(len(tomllib.loads(text).get("items", [])) if text.strip() else 0)
PY
}

# task_facts <id>: the task's record as one line: owner (owned or released), kept state, the note's held_by
# and its class, `-` for each that is not there.
task_facts() {
  record_body "task/$1" | python3 -I -c '
import sys, tomllib
text = sys.stdin.read()
if not text.strip():
    print("none")
    raise SystemExit
record = tomllib.loads(text)
note = record.get("note") or {}
print("%s %s %s %s" % ("owned" if record.get("lane") else "released", str(record.get("state") or "-").lower(),
                       note.get("held_by") or "-", note.get("class") or "-"))
'
}

# --- The project ------------------------------------------------------------------------------

# write_hosted <dir>: the github.toml; retries on by default under `enabled`.
write_hosted() {
  cat >"$1/definitions/github/github.toml" <<TOML
schema = 1
trigger_kind = "build"

[switches]
dispatch = true
health_actions = true

[caps]
hosted_jobs = 20

[tokens]
project = "PROJECT_TOKEN"
actions = "job"

[timing]
idle_exit_seconds = 10
start_grace_minutes = 1

[self_healing]
enabled = true
queue = "fixes"
repair_depth = 1
environment_failures = 2
TOML
}

build_seed() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions/lanes" "$SEED/definitions/github" "$SEED/definitions/profiles/runner" \
    "$SEED/definitions/workflows/fake-job" "$SEED/definitions/workflows/fix-note" "$SEED/definitions/queues" \
    "$SEED/definitions/tasks/fail-one"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  PROJECT_ID=$(new_id)
  TASK_ONE=$(new_id)
  cat >"$SEED/definitions/project.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
title = "Retry Demo"
repositories = ["$CODE_KEY"]

[rebalance]
on_landing = false

[code_repository.$CODE_KEY]
url = "$CODE_URL"
token = "CODE_TOKEN"
TOML
  cat >"$SEED/definitions/task.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
goal = "Retry Demo"
kind = "other"
created = $(iso_now)
TOML
  write_task "$SEED" fail-one "Fail the first note" "$TASK_ONE"
  cat >"$SEED/definitions/lanes/lanes.toml" <<TOML
schema = 1
owner = "top"

[[kind]]
name = "build"
runner = "$LABEL"
areas = false
rules = ["prepare"]
unattended = false
pulls = [{ queue = "fixes", workflow = "fix note", repo = "$CODE_KEY", base = "main", inputs = { reason = "item.reason" } }]

[rules.prepare]
work_kind = "docs"
state = ["ready", "in-progress"]
workflow = "fake job"
TOML
  # The fix queue as the README declares it: a stop is filed with these fields and a diagnosis with
  # `target`, `reason`, `subject` and `signature` (no `class`), both de-duplicated on the signature.
  cat >"$SEED/definitions/queues/queues.toml" <<'TOML'
schema = 1

[[queue]]
name = "fixes"
dedupe = "signature"
max_attempts = 2
unattended = false
item = { run = { type = "text", optional = true }, workflow = { type = "text", optional = true }, task = { type = "text", optional = true }, reason = { type = "text" }, class = { type = "text", optional = true }, evidence = { type = "text", optional = true }, run_name = { type = "text", optional = true }, failing_tests = { type = "text", optional = true }, target = { type = "text", optional = true }, subject = { type = "text", optional = true }, signature = { type = "text" } }
TOML
  write_hosted "$SEED"
  cat >"$SEED/definitions/profiles/runner/profile.toml" <<TOML
schema = 1
name = "runner"

[runner]
labels = ["$LABEL"]

[runner.settings.lanes]
reevaluate_interval = 2
on_interruption = "ask"

[runner.settings.lanes.host]
idle_exit_seconds = 600

[runner.settings.workflows.programs]
unsandboxed = "allow"

[runner.settings.project_authority]
enabled = true
fresh_seconds = 5
refresh_interval_seconds = 5
# The remote is a local bare repository: GitHub's six pushes a minute would hold each job's ledger
# rows and its end's give-back behind whole minutes of the write budget.
max_writes_per_minute = 600
TOML
  cat >"$SEED/definitions/workflows/fake-job/workflow.toml" <<'TOML'
schema = 1
name = "fake job"
description = "A job that fails while its goal starts with Fail and the flag file exists"
start = "work"

[inputs]
goal = { type = "text", from = "task.goal" }

[nodes.work]
kind = "program"
purpose = "Commit a note, then pass or fail"
script = "job.py"
language = "python"
permissions = { commands = ["git"], network = [], mcp = [] }
output = { result = { type = "choice", values = ["ok", "fail"] } }
routes = [
  { when = { result = "ok" }, to = "merge" },
  { when = { result = "fail" }, to = "broken" },
]

[nodes.merge]
kind = "program"
purpose = "Bring the run branch into the task branch"
use = "merge"
with = { style = "merge-commit" }
output = { result = { type = "choice", values = ["merged", "conflict"] } }
routes = [
  { when = { result = "merged" }, to = "done" },
  { when = { result = "conflict" }, to = "stuck" },
]

[ends.done]
kind = "success"

[ends.broken]
kind = "failure"
reason = "could not apply the note"

[ends.stuck]
kind = "failure"
reason = "merge conflict needs a hand"
TOML
  cat >"$SEED/definitions/workflows/fake-job/job.py" <<PY
import json
import os
import subprocess
import time
import tomllib

with open(os.environ["BONGOS_STATE"]) as state_file:
    goal = json.load(state_file)["inputs"].get("goal", "")
with open("note.txt", "w") as note:
    note.write(goal + "\n")
for args in (["add", "note.txt"], ["-c", "user.name=bongos", "-c", "user.email=bongos@example.invalid",
                                   "commit", "-qm", goal]):
    subprocess.run(["git"] + args, capture_output=True)
# Work that lasts until the host published the live run's progress.
# The lane instance is joined here so that no text of the script names one.
lane_ref = "$STATE/lane/$JOB_ENGINE_ID/" + "build" + "-1:record.toml"
deadline = time.monotonic() + 120
while time.monotonic() < deadline:
    shown = subprocess.run(["git", "-C", "$BARE", "show", lane_ref], capture_output=True, text=True)
    if shown.returncode == 0:
        body = tomllib.loads(shown.stdout).get("body", "")
        claim = tomllib.loads(body) if isinstance(body, str) else body
        if isinstance(claim.get("progress"), dict):
            break
    time.sleep(0.2)
failing = goal.startswith("Fail") and os.path.exists("$FAIL_FLAG")
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "fail" if failing else "ok"}, out)
PY
  cat >"$SEED/definitions/workflows/fix-note/workflow.toml" <<'TOML'
schema = 1
name = "fix note"
description = "Hold the job, declare a diagnosis of the definitions, or end well, as the mode file says"
start = "fix"

[inputs]
reason = { type = "text", from = "literal:none" }

[failure_reasons]
"diagnosis-definitions" = { class = "task" }

[nodes.fix]
kind = "program"
purpose = "Work on the fix"
script = "fix.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { result = { type = "choice", values = ["ok"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
TOML
  cat >"$SEED/definitions/workflows/fix-note/fix.py" <<PY
import json
import os
import time

with open("$FIX_MODE_FILE") as mode_file:
    mode = mode_file.read().strip()
with open(os.environ["BONGOS_STATE"]) as state_file:
    reason = json.load(state_file)["inputs"].get("reason", "")
if mode == "hold":
    time.sleep(900)
# Only the fix of the task's own stop declares the diagnosis; the stop its failed run files is fixed well.
diagnose = mode == "diagnose" and reason == "failure end reached"
result = {"bongos_failure": "diagnosis-definitions"} if diagnose else {"result": "ok"}
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump(result, out)
PY
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the retry demo project"
  mkdir -p "$(dirname "$BARE")"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
}

# write_task <dir> <folder> <goal> <id>: a docs task the lane kind's rule gives to "fake job".
write_task() {
  mkdir -p "$1/definitions/tasks/$2"
  cat >"$1/definitions/tasks/$2/task.toml" <<TOML
schema = 1
id = "$4"
goal = "$3"
kind = "pr-ship"
created = $(iso_now)
work_kind = "docs"
repositories = ["$CODE_KEY"]

[[todos]]
id = "$(new_id)"
name = "implement"
TOML
}

write_settings() {
  mkdir -p "$(dirname "$1")"
  cat >"$1" <<JSON
{
  "base_keymap": "Emacs",
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": true },
  "workflows": { "programs": { "unsandboxed": "allow" } },
  "work": {
    "repositories": [
      { "name": "$CODE_KEY", "path": "$CODE", "deployments": true, "branch_template": "{slug}" }
    ]
  },
  "project_authority": { "enabled": true, "fresh_seconds": 5, "refresh_interval_seconds": 5 },
  "lanes": { "reevaluate_interval": 2, "on_interruption": "ask", "host": { "idle_exit_seconds": 600 } }
}
JSON
}

# Commits what <edit> does to a fresh checkout of the project's main and pushes it.
edit_project() {
  rm -rf "$EDIT"
  git clone -q "$BARE" "$EDIT"
  "$@"
  git -C "$EDIT" add -A
  git -C "$EDIT" "${GIT_ID[@]}" commit -qm "edit: $*"
  git -C "$EDIT" push -q origin HEAD:refs/heads/main
}

# --- Setup --------------------------------------------------------------------------------------
step "setup: a retry demo project handed over to github by keys, verified"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-142.json"
for home in "$HOME_ONE" "$HOME_JOB" "$HOME_PASS"; do
  printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$home/.gitconfig"
done
for home in "$HOME_JOB" "$HOME_PASS"; do
  printf '[url "%s"]\n\tinsteadOf = %s\n' "$CODE_BARE" "$CODE_URL" >>"$home/.gitconfig"
done
mkdir -p "$(dirname "$CODE_BARE")"
git init -q --bare -b main "$CODE_BARE"
git init -q -b main "$CODE"
printf '# quillcart\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
git -C "$CODE" push -q "$CODE_BARE" main
: >"$FAIL_FLAG"
printf 'hold\n' >"$FIX_MODE_FILE"
build_seed
mkdir -p "$RUN/no-bwrap-142"
printf '#!/bin/sh\necho "bwrap is not available in this scenario" >&2\nexit 1\n' >"$RUN/no-bwrap-142/bwrap"
chmod +x "$RUN/no-bwrap-142/bwrap"
printf 'a note the editor holds focus in\n' >"$NOTE"
write_settings "$SETTINGS_FILE"
launch_drawn
focus_center
act keys ctrl+c w g a
choose "$BARE"
project_cloned() { compgen -G "$DATA_DIR/projects/*/repository/.git" >/dev/null; }
poll 90 "the project's clone under $DATA_DIR/projects" project_cloned
poll 30 "the project list" test -s "$HOME_ONE/.local/state/bongos/project-repositories.toml"
quit_app
launch_drawn "$NOTE"
focus_center
keys ctrl+c w g shift+h
wait_for_settled
act keys Return
wait_for_settled
click_confirm
act type_text Confirm
keys Return
poll 120 "the remote's main to name the github authority" main_names '^system = "github"$' || fail "the hand over did not reach the remote: $(git -C "$BARE" show main:definitions/project.toml)"
poll 60 "shared state on the remote" has_state || fail "no refs/bongos/state on the remote after the hand over"
quit_app
cp "$RUN/config-backup/settings-142.json" "$SETTINGS_FILE"

# --- The fake gh ---------------------------------------------------------------------------------

FAKE_GH_DIR="$RUN/fake-gh-142"
FAKE_GH_LOG="$RUN/fake-gh-142.log"
FAKE_RUNNER_DIR="$RUN/fake-runner-142"
mkdir -p "$FAKE_GH_DIR" "$FAKE_RUNNER_DIR" "$FAKE_GH_LOG.runs"
: >"$FAKE_GH_LOG"
# A run for every workflow it starts, as scenario 110's; the scenario ends a run by rewriting its file.
cat >"$FAKE_GH_DIR/gh" <<'PY'
#!/usr/bin/env python3
import base64, datetime, hashlib, json, os, sys, urllib.parse
args = sys.argv[1:]
LOG = os.environ.get("FAKE_GH_LOG") or "@FAKE_GH_LOG@"
with open(LOG, "a") as log:
    log.write(" ".join(args) + "\n")
runs = LOG + ".runs"
def flag(name):
    return args[args.index(name) + 1] if name in args else ""
def stored_runs():
    return [json.load(open(os.path.join(runs, name))) for name in sorted(os.listdir(runs)) if name.endswith(".json")]
if args[:2] == ["run", "list"]:
    workflow = flag("--workflow")
    listed = [run for run in stored_runs() if run.get("workflow") == workflow]
    print(json.dumps([{"databaseId": run["id"], "status": run["status"], "conclusion": run.get("conclusion"),
                       "attempt": 1, "url": run["url"], "createdAt": run["created_at"],
                       "displayTitle": run["name"]} for run in listed]))
elif args[:2] == ["run", "view"]:
    print(json.dumps({"jobs": []}))
elif args[:2] == ["run", "cancel"]:
    run_file = os.path.join(runs, args[2] + ".json")
    if os.path.exists(run_file):
        run = json.load(open(run_file))
        run.update(status="completed", conclusion="cancelled")
        json.dump(run, open(run_file, "w"))
elif args[:1] == ["api"] and len(args) > 1 and "/actions/runs/" in args[1]:
    run_file = os.path.join(runs, args[1].rsplit("/", 1)[-1] + ".json")
    if not os.path.exists(run_file):
        sys.stderr.write("gh: Not Found (HTTP 404)\n")
        sys.exit(1)
    run = json.load(open(run_file))
    print(json.dumps({"id": run["id"], "status": run["status"], "conclusion": run.get("conclusion"),
                      "run_attempt": 1, "path": ".github/workflows/" + run.get("workflow", ""),
                      "html_url": run["url"], "created_at": run["created_at"], "display_title": run["name"]}))
elif args[:2] == ["workflow", "run"]:
    workflow = args[2]
    inputs = dict(value.split("=", 1) for flag_name, value in zip(args, args[1:]) if flag_name == "-f")
    counter = os.path.join(runs, "counter")
    number = int(open(counter).read()) + 1 if os.path.exists(counter) else 7000
    open(counter, "w").write(str(number))
    if workflow.startswith("bongos-lane-"):
        name = "bongos %s-%s" % (workflow[len("bongos-lane-"):-len(".yml")], inputs.get("slot"))
    else:
        name = "bongos " + workflow
    run = {"id": number, "workflow": workflow, "status": "in_progress", "conclusion": None,
           "url": "https://example.invalid/runs/%d" % number,
           "created_at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
           "name": name}
    json.dump(run, open(os.path.join(runs, "%d.json" % number), "w"))
elif args[:1] == ["api"] and len(args) > 1 and "/contents/" in args[1]:
    path = urllib.parse.unquote(args[1].split("/contents/", 1)[1].split("?", 1)[0])
    name = path.rsplit("/", 1)[-1]
    body = "name: 'fake " + name + "'\non:\n  workflow_dispatch:\njobs:\n"
    if name == "bongos-fan.yml":
        body += "  branch:\n    runs-on: x\n    steps:\n      - name: Branch\n        id: bongos-branch\n        run: 'true'\n"
    else:
        body += "  lane:\n    runs-on: x\n    steps:\n      - name: Job\n        id: bongos-job\n        run: 'true'\n"
        body += "      - name: Finish\n        id: bongos-finish\n        if: always()\n        run: 'true'\n"
    text = "# Generated by bongos.\n# bongos-generated: sha256=" + hashlib.sha256(body.encode()).hexdigest() + "\n" + body
    print(json.dumps({"content": base64.b64encode(text.encode()).decode(), "sha": "0"}))
elif args[:2] == ["repo", "view"]:
    print(json.dumps({"defaultBranchRef": {"name": "main"}}))
else:
    sys.stderr.write("fake gh: not scripted: " + " ".join(args) + "\n")
    sys.exit(1)
PY
sed -i "s|@FAKE_GH_LOG@|$FAKE_GH_LOG|" "$FAKE_GH_DIR/gh"
cat >"$FAKE_RUNNER_DIR/claude" <<'SH'
#!/bin/sh
case "$1" in
  --version) echo "2.1.400 (Claude Code)" ;;
  --help)
    for flag in --print --output-format --verbose --model --permission-mode --allowedTools \
      --max-turns --json-schema --append-system-prompt-file --session-id; do
      echo "  $flag <value>  a flag"
    done ;;
  *) exit 1 ;;
esac
SH
printf '#!/bin/sh\nexit 0\n' >"$FAKE_RUNNER_DIR/bwrap"
chmod +x "$FAKE_GH_DIR/gh" "$FAKE_RUNNER_DIR/claude" "$FAKE_RUNNER_DIR/bwrap"

# --- The passes and jobs --------------------------------------------------------------------------

runner_env() {
  env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR \
    PATH="$RUN/no-bwrap-142:$FAKE_GH_DIR:$PATH" FAKE_GH_LOG="$FAKE_GH_LOG" BONGOS_DEV_RELEASE="$RELEASE_NOW" \
    GITHUB_REPOSITORY="$SLUG" DEFAULT_BRANCH=main BONGOS_RUNNER_LABEL="$LABEL" \
    CODE_TOKEN="$CODE_TOKEN_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" "$@"
}

VERIFY_CHECKOUT="$RUN/checkout-142-verify"
git clone -q "$BARE" "$VERIFY_CHECKOUT"
VERIFY_OUT=$(env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_JOB" \
  PATH="$FAKE_RUNNER_DIR:$FAKE_GH_DIR:$PATH" BONGOS_ENGINE_ID=hosted-verify BONGOS_RUNNER_LABEL="$LABEL" \
  GITHUB_REPOSITORY="$SLUG" DEFAULT_BRANCH=main FAKE_GH_LOG="$FAKE_GH_LOG" \
  CODE_TOKEN="$CODE_TOKEN_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" \
  timeout 300 "$HEADLESS" github verify-job --project "$VERIFY_CHECKOUT" --nonce "smoke-142-$(new_id)" </dev/null 2>&1) ||
  fail "github verify-job failed: $VERIFY_OUT"
say "smoke: [${SECONDS}s] the retry demo project is under github authority on $BARE and verified"

DISPATCHER_ENGINE_ID=$(sed -n 's/^ *BONGOS_ENGINE_ID: *//p' \
  "$BONGOS_ROOT/crates/bongos_hosted_model/src/golden/host_is_project/bongos-dispatch.yml")
[ -n "$DISPATCHER_ENGINE_ID" ] || fail "the golden dispatcher workflow sets no BONGOS_ENGINE_ID"

hosts_of_gone() {
  local pid
  for pid in $(pgrep -f -- '--engine-host' || true); do
    if tr '\0' '\n' <"/proc/$pid/cmdline" 2>/dev/null | grep -qxF -- "$1"; then
      return 1
    fi
  done
  return 0
}
# The process tree of the hosted job <pid> over checkout <real path>, and its kill.
job_tree() {
  local real=$1 root=$2 pid queue child
  queue="$root"
  for pid in $(pgrep -f -- '--engine-host' || true); do
    tr '\0' '\n' <"/proc/$pid/cmdline" 2>/dev/null | grep -qxF -- "$real" && queue="$queue $pid"
  done
  while [ -n "$queue" ]; do
    set -- $queue
    pid=$1
    shift
    queue="$*"
    echo "$pid"
    for child in $(pgrep -P "$pid" || true); do queue="$queue $child"; done
  done
}
kill_job() {
  local pids
  pids=$(job_tree "$1" "$2" | sort -u | tr '\n' ' ')
  kill -KILL $pids 2>/dev/null || true
  wait "$2" 2>/dev/null || true
  poll 60 "every process of the job to be gone" hosts_of_gone "$1" || fail "the job's engine host survived the kill"
}

# set_run <id> <status> <conclusion>: the run the fake gh keeps under <id>.
set_run() {
  printf '{"id": %s, "workflow": "bongos-lane-build.yml", "status": "%s", "conclusion": %s, "url": "https://example.invalid/runs/%s", "created_at": "%s", "name": "bongos build-1"}\n' \
    "$1" "$2" "$( [ "$3" = null ] && echo null || echo "\"$3\"" )" "$1" "$(iso_now)" >"$FAKE_GH_LOG.runs/$1.json"
}
# Ends every run the fake gh keeps that is still live (the lane runs the passes started).
complete_live_runs() {
  python3 -I - "$FAKE_GH_LOG.runs" <<'PY'
import json, os, sys
for name in os.listdir(sys.argv[1]):
    if name.endswith(".json"):
        path = os.path.join(sys.argv[1], name)
        run = json.load(open(path))
        if run["status"] != "completed":
            run.update(status="completed", conclusion="success")
            json.dump(run, open(path, "w"))
PY
}

JOB_PID="" JOB_REAL="" JOB_OUT=""
# start_job <run id>: a `github job` of kind build in the background on a fresh clone, as slot 1.
start_job() {
  local checkout="$RUN/checkout-142-job-$1"
  JOB_OUT="$RUN/job-142-$1.out"
  git clone -q "$BARE" "$checkout"
  JOB_REAL=$(cd "$checkout" && pwd -P)
  set_run "$1" in_progress null
  runner_env HOME="$HOME_JOB" BONGOS_ENGINE_ID="$JOB_ENGINE_ID" \
    BONGOS_HOSTED_RUN_ID="$1" BONGOS_HOSTED_RUN_ATTEMPT=1 BONGOS_HOSTED_RUN_URL="https://example.invalid/runs/$1" \
    timeout 420 "$HEADLESS" github job --project "$checkout" --kind build >"$JOB_OUT" 2>&1 </dev/null &
  JOB_PID=$!
}
job_running() { kill -0 "$JOB_PID" 2>/dev/null; }
# finish_job: waits for the job to exit (a lane that halted exits 1) and for its host to go.
finish_job() {
  local code=0
  wait "$JOB_PID" || code=$?
  if [ "$code" != 0 ] && { [ "$code" != 1 ] || ! grep -qF "is halted" "$JOB_OUT"; }; then
    fail "the job exited $code: $(cat "$JOB_OUT")"
  fi
  poll 120 "the job's engine host to exit" hosts_of_gone "$JOB_REAL" || fail "the job's engine host still runs"
}

PASS_N=0
PASS_OUT=""
# One dispatcher pass on a fresh clone; its text in $PASS_OUT.
dispatch_pass() {
  PASS_N=$((PASS_N + 1))
  local checkout="$RUN/checkout-142-pass-$PASS_N"
  git clone -q "$BARE" "$checkout"
  PASS_OUT=$(runner_env HOME="$HOME_PASS" BONGOS_ENGINE_ID="$DISPATCHER_ENGINE_ID" \
    timeout 240 "$HEADLESS" github dispatch --project "$checkout" </dev/null 2>&1) ||
    fail "github dispatch failed: $PASS_OUT"
  poll 120 "the dispatcher's engine host to exit" hosts_of_gone "$checkout" || fail "the dispatcher's engine host still runs"
  rm -rf "$checkout"
}

STATUS_CHECKOUT=""
# A read word of a checkout reads its running engine: one is started for it and stopped after, under
# no runner label, so it takes no work.
status_env() { runner_env HOME="$HOME_PASS" BONGOS_ENGINE_ID="$DISPATCHER_ENGINE_ID" env -u BONGOS_RUNNER_LABEL "$@"; }
stop_status_engine() {
  status_env timeout 120 "$HEADLESS" host stop --now --project "$STATUS_CHECKOUT" </dev/null >/dev/null 2>&1 ||
    fail "the status checkout's engine did not stop"
  poll 120 "the status engine to exit" hosts_of_gone "$(cd "$STATUS_CHECKOUT" && pwd -P)" || fail "the status engine still runs"
}
# read_word <file> <pattern> <word...>: runs a read word on the status checkout until its text holds
# <pattern> (the engine reads the shared state in the first moments after it starts), keeping its text in
# <file>.
read_word() {
  local out=$1 pattern=$2 code=0 tries=0
  shift 2
  status_env timeout 120 "$HEADLESS" lanes start --project "$STATUS_CHECKOUT" >"$out.start" 2>&1 </dev/null || true
  while :; do
    code=0
    status_env timeout 120 "$HEADLESS" "$@" --project "$STATUS_CHECKOUT" >"$out" 2>"$out.err" </dev/null || code=$?
    if [ "$code" = 0 ] && grep -qF -- "$pattern" "$out"; then
      break
    fi
    tries=$((tries + 1))
    if [ "$tries" -ge 20 ]; then
      stop_status_engine
      fail "$* exited $code without '$pattern': $(cat "$out") $(cat "$out.err") (lanes start said: $(cat "$out.start"))"
    fi
    sleep 3
  done
  stop_status_engine
}
READ_N=0
# queue_text / queue_json / status_text: the text of each read word, in $READ_OUT.
READ_OUT=""
read_next() {
  READ_N=$((READ_N + 1))
  READ_OUT="$RUN/read-142-$READ_N.out"
  # Each read word has a clone of its own, as each pass of scenario 107 has.
  STATUS_CHECKOUT="$RUN/checkout-142-status-$READ_N"
  git clone -q "$BARE" "$STATUS_CHECKOUT"
}
queue_text() { read_next; read_word "$READ_OUT" "fixes#1" queue list; }
queue_json() { read_next; read_word "$READ_OUT" '"seq"' queue list --json; }
status_text() { read_next; read_word "$READ_OUT" "fixes#1" github status; }

# json_item <file> <seq> <python expression over item>: the item's fact from `queue list --json`.
json_item() {
  python3 -I - "$1" "$2" "$3" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1]))
items = doc["items"]["items"] if isinstance(doc.get("items"), dict) else doc["items"]
item = [i for i in items if i["seq"] == int(sys.argv[2])][0]
print(eval(sys.argv[3], {"item": item}))
PY
}

# ---------------------------------------------------------------------------------------------
step "stop: a failing task files the fix item that holds it"
start_job 9801
finish_job
set_run 9801 completed success
FACTS=$(task_facts "$TASK_ONE")
case "$FACTS" in
  "released halted fixes#1 "*) ;;
  *) fail "the failed task is not kept halted and held by fixes#1: $FACTS ($(cat "$JOB_OUT"))" ;;
esac
[ "$(fix_count)" = 1 ] && [ "$(fix_fact 1 state)" = open ] || fail "the fix queue does not hold one open item: $(record_body queue/fixes)"
say "smoke: [${SECONDS}s] the failed task is kept halted, held by fixes#1 ($FACTS)"

# ---------------------------------------------------------------------------------------------
step "lost: a job that loses its runner uses no attempt, until the environment bound exhausts the item"
lose_runner() {
  local run=$1
  start_job "$run"
  item_pulled() {
    [ "$(fix_fact 1 holder)" = "$JOB_ENGINE_ID" ] && return 0
    job_running || fail "the job of run $run exited before it pulled fixes#1: $(cat "$JOB_OUT")"
    return 1
  }
  poll 240 "the job of run $run to pull fixes#1" item_pulled || fail "fixes#1 is held by '$(fix_fact 1 holder)': $(cat "$JOB_OUT")"
  kill_job "$JOB_REAL" "$JOB_PID"
  set_run "$run" completed failure
  dispatch_pass
  grep -qF "gave back: fix item fixes#1 of $JOB_ENGINE_ID (run $run attempt 1): runner-lost" <<<"$PASS_OUT" ||
    fail "the pass did not give fixes#1 back as a lost runner: $PASS_OUT"
}
lose_runner 9802
[ "$(fix_fact 1 state)" = open ] && [ "$(fix_fact 1 attempts)" = 0 ] && [ "$(fix_fact 1 environment)" = 1 ] ||
  fail "after one lost runner fixes#1 is not open with no attempt used and one environment end: $(record_body queue/fixes)"
say "smoke: [${SECONDS}s] the first lost runner used no attempt: fixes#1 is open with one environment end"
lose_runner 9803
[ "$(fix_fact 1 state)" = exhausted ] && [ "$(fix_fact 1 attempts)" = 0 ] && [ "$(fix_fact 1 environment)" = 2 ] ||
  fail "after two lost runners fixes#1 is not exhausted with no attempt used: $(record_body queue/fixes)"
[ "$(fix_fact 1 reason)" = environment ] || fail "fixes#1 did not exhaust for its environment: $(fix_fact 1 reason)"
say "smoke: [${SECONDS}s] the second lost runner exhausted fixes#1 at the environment bound with no attempt used"

# ---------------------------------------------------------------------------------------------
step "exhausted: queue list and github status say what it exhausted under and when it is retried"
[ "$(fix_fact 1 next)" = yes ] || fail "fixes#1 has no next retry: $(record_body queue/fixes)"
UNDER_TREE=$(fix_fact 1 under)
case "$UNDER_TREE" in
  "$RELEASE_NOW "*) ;;
  *) fail "fixes#1 did not exhaust under release $RELEASE_NOW: $UNDER_TREE" ;;
esac
queue_text
for text in "2 environment failures" "attempt 1 lost its runner" "exhausted (environment)" "exhausted under release $RELEASE_NOW, definitions ${UNDER_TREE#* }" \
  "next retry at" "round 1 of 4"; do
  grep -qF -- "$text" "$READ_OUT" || fail "queue list does not say '$text': $(cat "$READ_OUT")"
done
queue_json
[ "$(json_item "$READ_OUT" 1 'item["healing"]["retry"]["under"]["release"]')" = "$RELEASE_NOW" ] &&
  [ "$(json_item "$READ_OUT" 1 'item["healing"]["retry"]["next_at"] > 0')" = True ] &&
  [ "$(json_item "$READ_OUT" 1 'len(item["healing"]["environment"])')" = 2 ] ||
  fail "queue list --json does not carry healing.retry (under, next_at) and the environment ends: $(cat "$READ_OUT")"
json_item "$READ_OUT" 1 'item["healing"]["retry_text"]' | grep -qF "next retry at" ||
  fail "queue list --json has no healing.retry_text with the next retry: $(cat "$READ_OUT")"
status_text
for text in "fixes#1" "exhausted (environment)" "next retry at"; do
  grep -qF -- "$text" "$READ_OUT" || fail "github status does not say '$text': $(cat "$READ_OUT")"
done
say "smoke: [${SECONDS}s] queue list (text and JSON) and github status show fixes#1 exhausted under release $RELEASE_NOW with its next retry"

# ---------------------------------------------------------------------------------------------
step "definitions: a changed definitions tree reopens the item once; a diagnosis of the definitions parks and is filed once"
complete_live_runs
change_definitions() { printf '# a change to the definitions\n' >>"$EDIT/definitions/plan.md"; }
edit_project change_definitions
dispatch_pass
REOPENED=$(grep -oE "retried fixes#1 after definitions [0-9a-f]{7}" <<<"$PASS_OUT" || true)
[ -n "$REOPENED" ] || fail "the pass did not reopen fixes#1 after the definitions changed: $PASS_OUT"
[ "$(fix_fact 1 state)" = open ] && [ "$(fix_fact 1 environment)" = 0 ] && [ "$(fix_fact 1 rounds)" = "0,1" ] ||
  fail "fixes#1 is not open again with one change round: $(record_body queue/fixes)"
queue_text
grep -qE "retried after definitions [0-9a-f]{7}" "$READ_OUT" || fail "queue list does not say retried after definitions: $(cat "$READ_OUT")"
say "smoke: [${SECONDS}s] the changed definitions reopened fixes#1 once ($REOPENED)"
printf 'diagnose\n' >"$FIX_MODE_FILE"
complete_live_runs
start_job 9804
finish_job
set_run 9804 completed success
[ "$(fix_fact 1 state)" = exhausted ] && [ "$(fix_fact 1 attempts)" = 0 ] && [ "$(fix_fact 1 reason)" = diagnosis ] ||
  fail "the diagnosis did not park fixes#1 with no attempt used: $(record_body queue/fixes) ($(cat "$JOB_OUT"))"
[ "$(fix_fact 1 next)" = no ] || fail "a parked fixes#1 has a next retry while both change switches are on: $(record_body queue/fixes)"
[ -z "$(diagnosis_items)" ] || fail "an item of a diagnosis exists before one is filed: $(record_body queue/fixes)"
dispatch_pass
grep -qF "filed the diagnosis of fixes#1 as fixes#" <<<"$PASS_OUT" || fail "the pass did not file the diagnosis: $PASS_OUT"
! grep -qF "retried fixes#1" <<<"$PASS_OUT" || fail "a later pass reopened fixes#1 again: $PASS_OUT"
DIAGNOSIS_SEQ=$(diagnosis_items)
[ "$(printf '%s\n' "$DIAGNOSIS_SEQ" | grep -c .)" = 1 ] || fail "the diagnosis did not file exactly one item: $(record_body queue/fixes)"
[ "$(fix_fact "$DIAGNOSIS_SEQ" target)" = definitions ] && [ "$(fix_fact "$DIAGNOSIS_SEQ" kind)" = diagnosis-definitions ] ||
  fail "the filed item is not the diagnosis of the definitions: $(record_body queue/fixes)"
[ "$(fix_fact 1 filed)" = "fixes#$DIAGNOSIS_SEQ" ] || fail "fixes#1 does not record what its diagnosis filed: $(record_body queue/fixes)"
dispatch_pass
[ "$(diagnosis_items)" = "$DIAGNOSIS_SEQ" ] || fail "a second pass filed the diagnosis again: $(record_body queue/fixes)"
! grep -qF "filed the diagnosis" <<<"$PASS_OUT" || fail "a second pass said it filed the diagnosis again: $PASS_OUT"
queue_text
for text in "exhausted (diagnosis)" "waits for a new release or definitions"; do
  grep -qF -- "$text" "$READ_OUT" || fail "queue list does not say '$text': $(cat "$READ_OUT")"
done
status_text
grep -qF "waits for a new release or definitions" "$READ_OUT" || fail "github status does not say the item waits for a new release or definitions: $(cat "$READ_OUT")"
say "smoke: [${SECONDS}s] the diagnosis parked fixes#1 (no attempt used), filed fixes#$DIAGNOSIS_SEQ once into the queue as documented, and it waits for a new release or definitions"

# ---------------------------------------------------------------------------------------------
step "release: a new release reopens the parked item once, its fix succeeds and the held task is released with no person step"
RELEASE_NOW=0.45.0
printf 'ok\n' >"$FIX_MODE_FILE"
rm -f "$FAIL_FLAG"
complete_live_runs
dispatch_pass
grep -qF "retried fixes#1 after release $RELEASE_NOW" <<<"$PASS_OUT" || fail "the pass did not reopen fixes#1 after release $RELEASE_NOW: $PASS_OUT"
[ "$(fix_fact 1 state)" = open ] && [ "$(fix_fact 1 rounds)" = "0,2" ] ||
  fail "fixes#1 is not open again with two change rounds: $(record_body queue/fixes)"
queue_text
grep -qF "retried after release $RELEASE_NOW" "$READ_OUT" || fail "queue list does not say retried after release $RELEASE_NOW: $(cat "$READ_OUT")"
FACTS=$(task_facts "$TASK_ONE")
case "$FACTS" in
  "released halted fixes#1 "*) ;;
  *) fail "the task is not still held by fixes#1 before its fix: $FACTS" ;;
esac
say "smoke: [${SECONDS}s] release $RELEASE_NOW reopened fixes#1 once; the task stays held until the fix is done"
start_job 9805
finish_job
set_run 9805 completed success
[ "$(fix_fact 1 state)" = done ] || fail "the fix did not end fixes#1 done: $(record_body queue/fixes) ($(cat "$JOB_OUT"))"
dispatch_pass
! grep -qF "retried fixes#1" <<<"$PASS_OUT" || fail "a later pass reopened fixes#1 again: $PASS_OUT"
FACTS=$(task_facts "$TASK_ONE")
case "$FACTS" in
  *"fixes#1 "* | *"fixes#1") fail "the task is still held by fixes#1 after its fix is done: $FACTS" ;;
  "released "*) ;;
  *) fail "the task is not released, unkept and unheld after its fix is done: $FACTS" ;;
esac
[ -z "$(git -C "$BARE" for-each-ref --format='%(refname)' "$STATE/inbox/self-healing-*" 2>/dev/null)" ] ||
  fail "a needs-you item of self-healing is left after the heal"
say "smoke: [${SECONDS}s] the fix is done and the task is released with no person step ($FACTS)"

complete_live_runs
cp "$RUN/config-backup/settings-142.json" "$SETTINGS_FILE"
