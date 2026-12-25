# Scenario for feature 110-fix-areas-and-fan-sizing: fix items placed by their areas and paths,
# and spread fans sized by their work. Sourced by script/bongos/smoke after the base flow (the app
# is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY,
# the proxy and the helpers of lib.sh. Debug builds only. Modeled on scenarios 96, 99 and 105: their
# project setup, hand over, verify and run-time fake `gh`; the scenario acts as the dispatcher
# (`github dispatch`), and the fake `gh` keeps a run for every workflow it is asked to start. The
# user setting `queues.fix_scope` is named nowhere: it is on by its default.
#
# Setup: a project, Ledger Demo, with two hosted lane kinds (runner label bongos-smoke): `build`
# pulls the fix queue `fixes` (de-duplicating on `signature`, the self-healing queue) and runs docs
# tasks with the workflow "fake job" (a program that fails when the task's goal starts with "Fail");
# `fan` runs `crates` tasks with the workflow "sized fan" (a program lists the crates of the task's
# goal; a spread fan with width = "auto", size = "crates", min_width = 2 and max_width = 6 builds
# them). Its hosted settings have `caps.hosted_jobs = 20` and `[self_healing]` on. One declared
# code repository `demo` maps to a local bare repository. A task group Ledger sync holds the leaves
# Fail sync step and Sync check (area ledger; no rule takes it, so the group stays unfinished).
#
# The stages run in this order and the run stops at the first that fails:
#   1. derived: a hosted job fails Fail sync step; self-healing files fixes#1 with the area ledger,
#      derived from the task (its note names it), and the job's push of the task branch writes
#      hosted/changed-<task>. The lane claimed the group, so Ledger sync is kept halted (parked);
#      a pass says the fix is free and starts it.
#   2. another group: a group Ledger export (area ledger) starts; the pass says the fix waits for
#      task group Ledger export (area ledger), as does `github status`; once its leaf is halted
#      (the group parks) a pass starts the fix.
#   3. own group: with Ledger sync claimed by a hosted job again (in flight, area ledger), the fix of
#      its task still does not wait for it.
#   4. path: a fix pushed with only a path that the failed job's changed-file record names waits for
#      task group Ledger sync (path <file>).
#   5. unplaced: with one lane job of room, a fix pushed with no area and no path is passed over by
#      a younger fix with an area; once that one is closed, the unplaced one starts, never waiting.
#   6. sized: a fan job over 3 crates places 3 branch indexes, split { shard, of = 3 }, and the pass
#      starts 3 branches; another job over the same crates splits the same.
#   7. secret: a path pushed to a hosted job's engine that carries one of its secrets is stored with
#      <secret> in its place.
#   8. zero: a fan job over no crates places min_width (2) indexes.
# Not shown: `lanes status` naming the group. A hosted job's own lanes plan its fixes over a graph
# that counts only its own runs as started, so no hosted job sees a group another job works as in
# flight; the dispatcher's pass, which reads every claim, is what holds the fix here.
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 110-fix-areas-and-fan-sizing skipped under BONGOS_STOCK=1: the stock run has no hosted lanes"
  return 0
fi

for tool in git python3 pgrep timeout; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  local log
  for log in $(find "$RUN"/home-110-* -name 'engine-host-*.log' 2>/dev/null); do
    echo "bongos: --- $log (tail)" >&2
    tail -n 40 "$log" >&2 || true
  done
  exit 1
}

HOME_ONE=$HOME
HOME_JOB="$RUN/home-110-job"
HOME_PASS="$RUN/home-110-pass"
HOME_HEAL="$RUN/home-110-heal"
HOME_WAITS="$RUN/home-110-waits"
HOME_FAN="$RUN/home-110-fan"
mkdir -p "$HOME_JOB" "$HOME_PASS" "$HOME_HEAL" "$HOME_WAITS" "$HOME_FAN"

CONFIG_DIR="$HOME_ONE/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME_ONE/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
SEED="$RUN/seed-110"
BARE="$RUN/remote-110/ledger-demo.git"
CODE_BARE="$RUN/remote-110/demo.git"
CODE="$RUN/code-110/demo"
CODE_SLUG=bongos-smoke/demo
CODE_URL="https://github.com/$CODE_SLUG.git"
NOTE="$HOME_ONE/note-110.txt"
EDIT="$RUN/edit-110"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
HEADLESS="$(dirname "$BONGOS_BIN")/bongos-headless"
LABEL=bongos-smoke
SLUG=bongos/ledger-demo
HEAL_ENGINE=hosted-build-1
DEMO_TOKEN_VALUE="demo-token-$(cat /proc/sys/kernel/random/uuid)"
PROJECT_TOKEN_VALUE="project-token-$(cat /proc/sys/kernel/random/uuid)"
STATE=refs/bongos/state/v1

# --- Input (as scenario 105) ------------------------------------------------------------------

choose() {
  act type_text "$1"
  act keys Return
}

# The base flow leaves two panes, the right one's terminal sometimes active: the left pane's editor
# takes the keys.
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

# --- The remote ---------------------------------------------------------------------------------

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
# Writes <body> as the record <name>, as a writer under the project's authority would.
write_record() {
  local handoff format blob tree commit text
  handoff=$(git -C "$BARE" show main:definitions/project.toml | sed -n 's/^handoff = \([0-9]*\)$/\1/p')
  [ -n "$handoff" ] || fail "no handoff number in the remote's project.toml"
  format=$(printf 'bongos-state 1\n' | git -C "$BARE" hash-object -w --stdin)
  text=$(python3 -I -c 'import json, sys; print("schema = 1\nhandoff = %s\nbody = %s" % (sys.argv[1], json.dumps(sys.argv[2])))' "$handoff" "$2")
  blob=$(printf '%s\n' "$text" | git -C "$BARE" hash-object -w --stdin)
  tree=$(printf '100644 blob %s\tFORMAT\n100644 blob %s\trecord.toml\n' "$format" "$blob" | git -C "$BARE" mktree)
  local parent=()
  if git -C "$BARE" rev-parse -q --verify "$STATE/$1" >/dev/null; then
    parent=(-p "$(git -C "$BARE" rev-parse "$STATE/$1")")
  fi
  commit=$(git -C "$BARE" "${GIT_ID[@]}" commit-tree "$tree" "${parent[@]}" -m "$1")
  git -C "$BARE" update-ref "$STATE/$1" "$commit"
}
# A claim of task <id> by a lane of another hosted job (engine <engine>), active on the remote.
claim_elsewhere() {
  write_record "task/$1" "engine = \"$2\"
lane = \"build-1\"
runs_on = \"$LABEL\"
state = \"active\"

[run]
run_id = \"$3\"
attempt = 1
url = \"https://example.invalid/runs/$3\""
}
fan_records() { git -C "$BARE" for-each-ref --format='%(refname:strip=4)' "$STATE/hosted/" | grep '^hosted/fan-' || true; }
# One fact of the fan request record <name>: "count" (its indexes) or "items" (its items as JSON).
fan_fact() {
  python3 -I - "$2" "$(record_body "$1")" <<'PY'
import json, sys, tomllib
text = sys.argv[2]
record = tomllib.loads(text) if text.strip() else {}
if sys.argv[1] == "count":
    print(len(record.get("indexes", [])))
else:
    print(json.dumps(json.loads(record.get("items", "[]")), sort_keys=True))
PY
}
# The picks of the starts of the last pass record, one "<kind> <slot> <pick>" per line.
pass_picks() {
  python3 -I - "$(record_body hosted/pass)" <<'PY'
import sys, tomllib
text = sys.argv[1]
record = tomllib.loads(text) if text.strip() else {}
for entry in record.get("started", []) + record.get("pending", []):
    if entry.get("pick"):
        print("%s %s %s" % (entry["kind"], entry["slot"], entry["pick"]))
PY
}
picked() { pass_picks | awk '{ print $3 }' | grep -qxF -- "$1"; }
# One fact of the fix item whose field <field> is <value>, from the remote record: "id", "ref",
# "areas", "paths" (comma-separated), "scope" (its note as kind/task/areas_from) or "holder".
item_fact() {
  python3 -I - "$1" "$2" "$3" "$(record_body queue/fixes)" <<'PY'
import sys, tomllib
field, value, what, text = sys.argv[1:]
for entry in (tomllib.loads(text).get("items", []) if text.strip() else []):
    item = entry["item"]
    if item.get("fields", {}).get(field) != value:
        continue
    scope = item.get("scope") or {}
    print({
        "id": item["id"],
        "ref": "%s#%s" % (item["queue"], item["seq"]),
        "areas": ",".join(item.get("areas", [])),
        "paths": ",".join(item.get("paths", [])),
        "scope": "%s/%s/%s" % (scope.get("kind", "-"), scope.get("task", "-"), scope.get("areas_from", "-")),
        "holder": entry.get("holder") or "",
    }[what])
    break
PY
}
# The files the changed-file record of task <id> names, comma-separated.
changed_files() {
  record_body "hosted/changed-$1" | python3 -I -c '
import json, sys
text = sys.stdin.read()
print(",".join(json.loads(text).get("files", [])) if text.strip() else "")
'
}

# --- The project ----------------------------------------------------------------------------------

# write_task <dir> <folder> <id> <goal> <work kind> [<areas toml>] [<todo extra>]: a leaf task.
write_task() {
  mkdir -p "$1/definitions/tasks/$2"
  cat >"$1/definitions/tasks/$2/task.toml" <<TOML
schema = 1
id = "$3"
goal = "$4"
kind = "pr-ship"
created = $(iso_now)
work_kind = "$5"
repositories = ["demo"]
areas = [${6:-}]

[[todos]]
id = "$(new_id)"
name = "implement"
${7:-}
TOML
}
# write_group <dir> <folder> <goal> <id>: a task group (its leaves go under <folder>/tasks/). A
# hosted lane that works a leaf claims the whole group.
write_group() {
  mkdir -p "$1/definitions/tasks/$2/tasks"
  cat >"$1/definitions/tasks/$2/task.toml" <<TOML
schema = 1
id = "$4"
goal = "$3"
kind = "other"
work_kind = "docs"
created = $(iso_now)
TOML
}

# The github.toml; <extra> (TOML) is appended to [caps].
write_hosted() {
  cat >"$1/definitions/github/github.toml" <<TOML
schema = 1
trigger_kind = "build"

[switches]
dispatch = true
health_actions = false

[caps]
hosted_jobs = 20
${2:-}

[tokens]
project = "PROJECT_TOKEN"
actions = "job"

[timing]
idle_exit_seconds = 120
start_grace_minutes = 1

[fan]
retries = 1
poll_seconds = 1
wait_minutes = 1

[self_healing]
enabled = true
queue = "fixes"
TOML
}

build_seed() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions/lanes" "$SEED/definitions/github" "$SEED/definitions/profiles/runner" \
    "$SEED/definitions/workflows/fake-job" "$SEED/definitions/workflows/fix-note" \
    "$SEED/definitions/workflows/sized-fan" "$SEED/definitions/queues"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  PROJECT_ID=$(new_id)
  FAIL_TASK=$(new_id)
  SYNC_CHECK=$(new_id)
  SYNC_GROUP=$(new_id)
  cat >"$SEED/definitions/project.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
title = "Ledger Demo"
repositories = ["demo"]

[rebalance]
on_landing = false

[code_repository.demo]
url = "$CODE_URL"
token = "DEMO_TOKEN"
TOML
  cat >"$SEED/definitions/task.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
goal = "Ledger Demo"
kind = "other"
created = $(iso_now)
TOML
  write_group "$SEED" ledger-sync "Ledger sync" "$SYNC_GROUP"
  write_task "$SEED" ledger-sync/tasks/fail-sync-step "$FAIL_TASK" "Fail sync step" docs '"ledger"'
  # No rule of any kind takes a manual task: the group stays unfinished.
  write_task "$SEED" ledger-sync/tasks/sync-check "$SYNC_CHECK" "Sync check" manual '"ledger"'
  cat >"$SEED/definitions/lanes/lanes.toml" <<TOML
schema = 1
owner = "top"

[[kind]]
name = "build"
runner = "$LABEL"
areas = false
rules = ["prepare"]
unattended = false
pulls = [{ queue = "fixes", workflow = "fix note", repo = "demo", base = "main" }]

[[kind]]
name = "fan"
runner = "$LABEL"
areas = false
rules = ["sized"]
unattended = false

[rules.prepare]
work_kind = "docs"
state = ["ready", "in-progress"]
workflow = "fake job"

[rules.sized]
work_kind = "crates"
state = ["ready", "in-progress"]
workflow = "sized fan"
TOML
  cat >"$SEED/definitions/queues/queues.toml" <<'TOML'
schema = 1

[[queue]]
name = "fixes"
dedupe = "signature"
max_attempts = 2
unattended = false
item = { run = { type = "text", optional = true }, workflow = { type = "text", optional = true }, task = { type = "text", optional = true }, reason = { type = "text", optional = true }, class = { type = "text", optional = true }, evidence = { type = "text", optional = true }, signature = { type = "text" } }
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
max_writes_per_minute = 600
TOML
  cat >"$SEED/definitions/workflows/fake-job/workflow.toml" <<'TOML'
schema = 1
name = "fake job"
description = "A job that fails when its goal starts with Fail"
start = "work"

[inputs]
goal = { type = "text", from = "task.goal" }

[nodes.work]
kind = "program"
purpose = "Commit a note"
script = "job.py"
language = "python"
permissions = { commands = ["git"], network = [], mcp = [] }
output = { result = { type = "choice", values = ["ok"] } }
routes = [{ to = "merge" }]

[nodes.merge]
kind = "program"
purpose = "Bring the run branch into the task branch"
use = "merge"
with = { style = "merge-commit" }
output = { result = { type = "choice", values = ["merged", "conflict"] } }
routes = [
  { when = { result = "merged" }, to = "judge" },
  { when = { result = "conflict" }, to = "stuck" },
]

[nodes.judge]
kind = "program"
purpose = "Pass or fail"
script = "judge.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { result = { type = "choice", values = ["ok", "fail"] } }
routes = [
  { when = { result = "ok" }, to = "done" },
  { when = { result = "fail" }, to = "broken" },
]

[ends.done]
kind = "success"

[ends.broken]
kind = "failure"
reason = "could not sync the ledger"

[ends.stuck]
kind = "failure"
reason = "merge conflict needs a hand"
TOML
  # The judge fails a task whose goal starts with Fail, after its note reached the task branch.
  cat >"$SEED/definitions/workflows/fake-job/judge.py" <<'PY'
import json
import os

with open(os.environ["BONGOS_STATE"]) as state_file:
    goal = json.load(state_file)["inputs"].get("goal", "")
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "fail" if goal.startswith("Fail") else "ok"}, out)
PY
  # As scenario 99's job: some work in the run's tree, kept until the host published the live
  # run's progress.
  cat >"$SEED/definitions/workflows/fake-job/job.py" <<PY
import json
import os
import subprocess
import time
import tomllib

with open(os.environ["BONGOS_STATE"]) as state_file:
    goal = json.load(state_file)["inputs"].get("goal", "")
with open("ledger-sync.txt", "w") as note:
    note.write(goal + "\n")
for args in (["add", "ledger-sync.txt"], ["-c", "user.name=bongos", "-c", "user.email=bongos@example.invalid",
                                         "commit", "-qm", goal]):
    subprocess.run(["git"] + args, capture_output=True)
lane_ref = "$STATE/lane/$HEAL_ENGINE/build-1:record.toml"
deadline = time.monotonic() + 120
while time.monotonic() < deadline:
    shown = subprocess.run(["git", "-C", "$BARE", "show", lane_ref], capture_output=True, text=True)
    if shown.returncode == 0:
        body = tomllib.loads(shown.stdout).get("body", "")
        claim = tomllib.loads(body) if isinstance(body, str) else body
        if isinstance(claim.get("progress"), dict):
            break
    time.sleep(0.2)
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "ok"}, out)
PY
  cat >"$SEED/definitions/workflows/fix-note/workflow.toml" <<'TOML'
schema = 1
name = "fix note"
description = "Hold the job while the fix is looked at"
start = "hold"

[nodes.hold]
kind = "program"
purpose = "Hold the job"
script = "hold.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { result = { type = "choice", values = ["ok"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
TOML
  cat >"$SEED/definitions/workflows/fix-note/hold.py" <<'PY'
import json
import os
import time

time.sleep(900)
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "ok"}, out)
PY
  cat >"$SEED/definitions/workflows/sized-fan/workflow.toml" <<'TOML'
schema = 1
name = "sized fan"
description = "Build each crate of the task's goal, in branches sized by the crates"
start = "list"

[inputs]
goal = { type = "text", from = "task.goal" }

[defaults]
agent = "claude"
model = "claude-haiku-5-5"
permission_mode = "acceptEdits"
allowed_tools = ["Write"]
max_turns = 5
max_minutes = 10
retries = 0

[nodes.list]
kind = "program"
purpose = "List the crates"
script = "list.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { crates = { type = "list", of = "text" } }
routes = [{ fan_out = { over = "crates", to = "build", width = "auto", min_width = 2, max_width = 6, size = "crates", spread = true } }]

[nodes.build]
kind = "agent"
purpose = "Build one shard of the crates"
prompt = "build.md"
output = { summary = { type = "text" } }
routes = [{ to = "collect" }]

[nodes.collect]
kind = "program"
purpose = "Collect the shards"
join = { wait = "all" }
script = "collect.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { result = { type = "choice", values = ["ok"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
TOML
  printf 'Build the shard.\n\nITEM: {{item}}\n' >"$SEED/definitions/workflows/sized-fan/build.md"
  # The crates are the words after the goal's colon: "Build crates: a b c" lists three.
  cat >"$SEED/definitions/workflows/sized-fan/list.py" <<'PY'
import json
import os

with open(os.environ["BONGOS_STATE"]) as state_file:
    goal = json.load(state_file)["inputs"].get("goal", "")
crates = goal.split(":", 1)[1].split() if ":" in goal else []
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"crates": crates}, out)
PY
  cat >"$SEED/definitions/workflows/sized-fan/collect.py" <<'PY'
import json
import os

with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "ok"}, out)
PY
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the ledger demo project"
  mkdir -p "$(dirname "$BARE")"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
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
      { "name": "demo", "path": "$CODE", "deployments": true, "branch_template": "{slug}" }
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

# ---------------------------------------------------------------------------------------------
step "setup: a ledger demo project handed over to github by keys, verified"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-110.json"
for home in "$HOME_ONE" "$HOME_JOB" "$HOME_PASS" "$HOME_HEAL" "$HOME_WAITS" "$HOME_FAN"; do
  printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$home/.gitconfig"
done
for home in "$HOME_JOB" "$HOME_PASS" "$HOME_HEAL" "$HOME_WAITS" "$HOME_FAN"; do
  printf '[url "%s"]\n\tinsteadOf = %s\n' "$CODE_BARE" "$CODE_URL" >>"$home/.gitconfig"
done
mkdir -p "$(dirname "$CODE_BARE")"
git init -q --bare -b main "$CODE_BARE"
git init -q -b main "$CODE"
printf '# demo\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
git -C "$CODE" push -q "$CODE_BARE" main
build_seed
mkdir -p "$RUN/no-bwrap-110"
printf '#!/bin/sh\necho "bwrap is not available in this scenario" >&2\nexit 1\n' >"$RUN/no-bwrap-110/bwrap"
chmod +x "$RUN/no-bwrap-110/bwrap"
printf 'a note the editor holds focus in\n' >"$NOTE"
write_settings "$SETTINGS_FILE"
launch_drawn
focus_center
act keys ctrl+c w g a
choose "$BARE"
project_cloned() { compgen -G "$DATA_DIR/projects/*/repository/.git" >/dev/null; }
poll 90 "the project's clone under $DATA_DIR/projects" project_cloned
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
cp "$RUN/config-backup/settings-110.json" "$SETTINGS_FILE"

FAKE_GH_DIR="$RUN/fake-gh-110"
FAKE_GH_LOG="$RUN/fake-gh-110.log"
FAKE_RUNNER_DIR="$RUN/fake-runner-110"
FAKE_NODE_DIR="$RUN/fake-node-110"
NODE_CALLS="$RUN/node-110.calls"
mkdir -p "$FAKE_GH_DIR" "$FAKE_RUNNER_DIR" "$FAKE_NODE_DIR" "$FAKE_GH_LOG.runs"
: >"$FAKE_GH_LOG"
: >"$FAKE_GH_LOG.dispatches"
: >"$NODE_CALLS"
# Scenario 105's fake gh: a run for every workflow it starts, a lane run named
# `bongos <kind>-<slot>` and a fan run `bongos fan <request> r<round>`; each start is also one JSON
# line in $FAKE_GH_LOG.dispatches. The scenario completes a run by rewriting its file.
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
    if workflow == "bongos-fan.yml":
        name = "bongos fan %s r%s" % (inputs.get("request"), inputs.get("round"))
    elif workflow.startswith("bongos-lane-"):
        name = "bongos %s-%s" % (workflow[len("bongos-lane-"):-len(".yml")], inputs.get("slot"))
    else:
        name = "bongos " + workflow
    run = {"id": number, "workflow": workflow, "status": "in_progress", "conclusion": None,
           "url": "https://example.invalid/runs/%d" % number,
           "created_at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
           "name": name}
    json.dump(run, open(os.path.join(runs, "%d.json" % number), "w"))
    with open(LOG + ".dispatches", "a") as out:
        out.write(json.dumps({"workflow": workflow, "inputs": inputs, "run": number}) + "\n")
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
# The agent of the build node: a call that would build a shard is logged, so a branch that ran on
# the lane job's own runner shows.
cat >"$FAKE_NODE_DIR/claude" <<'PY'
#!/usr/bin/env python3
import os, sys
args = sys.argv[1:]
if args[:1] == ["--version"]:
    print("2.1.400 (Claude Code)")
    sys.exit(0)
if args[:1] == ["--help"]:
    for flag in ["--print", "--output-format", "--verbose", "--model", "--permission-mode", "--allowedTools",
                 "--max-turns", "--json-schema", "--append-system-prompt-file", "--session-id",
                 "--resume", "--disallowedTools", "--max-budget-usd", "--settings", "--mcp-config"]:
        print("  %s <value>  a flag" % flag)
    sys.exit(0)
with open(os.environ["NODE_CALLS"], "a") as calls:
    calls.write(" ".join(args) + "\n")
sys.exit(1)
PY
chmod +x "$FAKE_GH_DIR/gh" "$FAKE_RUNNER_DIR/claude" "$FAKE_RUNNER_DIR/bwrap" "$FAKE_NODE_DIR/claude"

runner_env() {
  env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR \
    PATH="$RUN/no-bwrap-110:$FAKE_NODE_DIR:$FAKE_GH_DIR:$PATH" FAKE_GH_LOG="$FAKE_GH_LOG" NODE_CALLS="$NODE_CALLS" \
    GITHUB_REPOSITORY="$SLUG" DEFAULT_BRANCH=main BONGOS_RUNNER_LABEL="$LABEL" \
    DEMO_TOKEN="$DEMO_TOKEN_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" "$@"
}
VERIFY_CHECKOUT="$RUN/checkout-110-verify"
git clone -q "$BARE" "$VERIFY_CHECKOUT"
VERIFY_OUT=$(env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_JOB" \
  PATH="$FAKE_RUNNER_DIR:$FAKE_GH_DIR:$PATH" BONGOS_ENGINE_ID=hosted-verify BONGOS_RUNNER_LABEL="$LABEL" \
  GITHUB_REPOSITORY="$SLUG" DEFAULT_BRANCH=main FAKE_GH_LOG="$FAKE_GH_LOG" \
  DEMO_TOKEN="$DEMO_TOKEN_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" \
  timeout 300 "$HEADLESS" github verify-job --project "$VERIFY_CHECKOUT" --nonce "smoke-110-$(new_id)" </dev/null 2>&1) ||
  fail "github verify-job failed: $VERIFY_OUT"
case "$(record_body hosted/verify)" in
  *"passed = true"*bongos-fan.yml*) ;;
  *) fail "hosted/verify did not pass with the fan file: $(record_body hosted/verify) ($VERIFY_OUT)" ;;
esac
say "smoke: the ledger demo project is under github authority on $BARE and verified"

DISPATCHER_ENGINE_ID=$(sed -n 's/^ *BONGOS_ENGINE_ID: *//p' \
  "$BONGOS_ROOT/crates/bongos_hosted_model/src/golden/host_is_project/bongos-dispatch.yml")
[ -n "$DISPATCHER_ENGINE_ID" ] || fail "the golden dispatcher workflow sets no BONGOS_ENGINE_ID"
DISPATCH_N=0
PASS_OUT=""
# One dispatcher pass on a fresh clone; its text in $PASS_OUT.
dispatch_pass() {
  DISPATCH_N=$((DISPATCH_N + 1))
  local checkout="$RUN/checkout-110-dispatch-$DISPATCH_N"
  git clone -q "$BARE" "$checkout"
  PASS_OUT=$(runner_env HOME="$HOME_PASS" BONGOS_ENGINE_ID="$DISPATCHER_ENGINE_ID" \
    timeout 240 "$HEADLESS" github dispatch --project "$checkout" </dev/null 2>&1) ||
    fail "github dispatch failed: $PASS_OUT"
  rm -rf "$checkout"
}
dispatch_mark() { wc -l <"$FAKE_GH_LOG.dispatches" | tr -d ' '; }
# The fan indexes started for request <request> since line <from> of the dispatch log.
fan_dispatched() {
  python3 -I - "$FAKE_GH_LOG.dispatches" "$1" "$2" <<'PY'
import json, sys
lines = [json.loads(line) for line in open(sys.argv[1]) if line.strip()][int(sys.argv[2]):]
print(sum(len(json.loads(d["inputs"]["indexes"])) for d in lines
          if d["workflow"] == "bongos-fan.yml" and d["inputs"].get("request") == sys.argv[3]))
PY
}
# Sets every run the fake gh keeps to completed.
complete_runs() {
  python3 -I - "$FAKE_GH_LOG.runs" <<'PY'
import json, os, sys
for name in os.listdir(sys.argv[1]):
    if name.endswith(".json"):
        path = os.path.join(sys.argv[1], name)
        run = json.load(open(path))
        run.update(status="completed", conclusion="success")
        json.dump(run, open(path, "w"))
PY
}
# A lane run of a hosted job the scenario starts itself: <id> <kind> <slot>.
lane_run_file() {
  printf '{"id": %s, "workflow": "bongos-lane-%s.yml", "status": "in_progress", "conclusion": null, "url": "https://example.invalid/runs/%s", "created_at": "%s", "name": "bongos %s-%s"}\n' \
    "$1" "$2" "$1" "$(iso_now)" "$2" "$3" >"$FAKE_GH_LOG.runs/$1.json"
}
STATUS_CHECKOUT="$RUN/checkout-110-status"
git clone -q "$BARE" "$STATUS_CHECKOUT"
# A read word of a checkout reads its running engine: one is started for it, as on a runner. It is
# not a runner's lane engine, so it carries no runner label.
status_env() { runner_env HOME="$HOME_PASS" BONGOS_ENGINE_ID="$DISPATCHER_ENGINE_ID" env -u BONGOS_RUNNER_LABEL "$@"; }
stop_status_engine() {
  status_env timeout 120 "$HEADLESS" host stop --now --project "$STATUS_CHECKOUT" </dev/null >/dev/null 2>&1 ||
    fail "the status checkout's engine did not stop"
}
PUSH_OUT=""
# Pushes a fix as a person does, by `queue push` in a checkout, with the signature <signature>
# and the flags given; the item must reach the remote.
push_fix() {
  local signature=$1
  shift
  PUSH_OUT=$(status_env timeout 120 "$HEADLESS" queue push fixes --field "signature=$signature" \
    --field "reason=smoke $signature" "$@" --project "$STATUS_CHECKOUT" </dev/null 2>&1) ||
    fail "queue push of $signature failed: $PUSH_OUT"
  grep -q '^pushed item fixes#' <<<"$PUSH_OUT" || fail "queue push does not say it pushed: $PUSH_OUT"
  stop_status_engine
  [ -n "$(item_fact signature "$signature" id)" ] || fail "the pushed fix $signature is not on the remote: $(record_body queue/fixes)"
}
# Closes the fix <ref> as a person does; `queue close` needs the checkout's engine running.
close_fix() {
  local out
  out=$(status_env timeout 120 "$HEADLESS" lanes start --project "$STATUS_CHECKOUT" </dev/null 2>&1) || true
  close_once() {
    out=$(status_env timeout 120 "$HEADLESS" queue close "$1" --reason "smoke: done by hand" \
      --project "$STATUS_CHECKOUT" </dev/null 2>&1)
  }
  poll 90 "queue close of $1 to be served by the checkout's engine" close_once "$1" ||
    fail "queue close of $1 failed: $out"
  stop_status_engine
}
# The process tree of the hosted job <pid> over checkout <real path>, and its kill (as 105's).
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
hosts_of_gone() {
  local pid
  for pid in $(pgrep -f -- '--engine-host' || true); do
    if tr '\0' '\n' <"/proc/$pid/cmdline" 2>/dev/null | grep -qxF -- "$1"; then
      return 1
    fi
  done
  return 0
}
kill_job() {
  local pids
  pids=$(job_tree "$1" "$2" | sort -u | tr '\n' ' ')
  kill -KILL $pids 2>/dev/null || true
  wait "$2" 2>/dev/null || true
  poll 60 "every process of the job to be gone" hosts_of_gone "$1" || fail "the job's engine host survived the kill"
}
JOB_PID="" JOB_REAL="" JOB_OUT="" JOB_CHECKOUT="" JOB_ENGINE="" JOB_RUN=""
# start_job <home> <kind> <slot> <run id>: a `github job` in the background on a fresh clone.
start_job() {
  JOB_ENGINE="hosted-$2-$3"
  JOB_RUN=$4
  JOB_CHECKOUT="$RUN/checkout-110-job-$4"
  JOB_OUT="$RUN/job-110-$4.out"
  git clone -q "$BARE" "$JOB_CHECKOUT"
  JOB_REAL=$(cd "$JOB_CHECKOUT" && pwd -P)
  lane_run_file "$4" "$2" "$3"
  runner_env HOME="$1" BONGOS_ENGINE_ID="$JOB_ENGINE" \
    BONGOS_HOSTED_RUN_ID="$4" BONGOS_HOSTED_RUN_ATTEMPT=1 BONGOS_HOSTED_RUN_URL="https://example.invalid/runs/$4" \
    timeout 600 "$HEADLESS" github job --project "$JOB_CHECKOUT" --kind "$2" >"$JOB_OUT" 2>&1 </dev/null &
  JOB_PID=$!
}
job_running() { kill -0 "$JOB_PID" 2>/dev/null; }

# ---------------------------------------------------------------------------------------------
step "derived: a failed task's fix carries its task's area and does not wait for the task's own group"
start_job "$HOME_HEAL" build 1 9901
HEAL_PID=$JOB_PID
code=0
wait "$HEAL_PID" || code=$?
# A job whose lane halted exits 1, its work given back first.
if [ "$code" != 0 ] && { [ "$code" != 1 ] || ! grep -qF "lane build-1 is halted" "$JOB_OUT"; }; then
  fail "the job of Fail sync step exited $code: $(cat "$JOB_OUT")"
fi
grep -qF "give-back: done (the job's end)" "$JOB_OUT" || fail "the job of Fail sync step did not give back at its end: $(cat "$JOB_OUT")"
poll 120 "the failed job's engine host to exit" hosts_of_gone "$JOB_REAL" || fail "the failed job's engine host still runs"
complete_runs
HEAL_REF=$(item_fact task "$FAIL_TASK" ref)
HEAL_ID=$(item_fact task "$FAIL_TASK" id)
[ -n "$HEAL_REF" ] || fail "no fix item names Fail sync step: $(record_body queue/fixes)"
[ "$(item_fact task "$FAIL_TASK" areas)" = ledger ] ||
  fail "$HEAL_REF carries the areas '$(item_fact task "$FAIL_TASK" areas)', not ledger"
[ "$(item_fact task "$FAIL_TASK" scope)" = "derived/$FAIL_TASK/Fail sync step" ] ||
  fail "the note of $HEAL_REF does not say its areas came from Fail sync step: $(item_fact task "$FAIL_TASK" scope)"
say "smoke: self-healing filed $HEAL_REF with the area ledger, derived from task Fail sync step"
# The job's lane claimed the group of its leaf: the halt keeps Ledger sync halted, so it is parked.
case "$(record_body "task/$SYNC_GROUP")" in
  *halted*) ;;
  *) fail "Ledger sync is not kept halted after its leaf's stop: '$(record_body "task/$SYNC_GROUP")'" ;;
esac
CHANGED=$(changed_files "$FAIL_TASK")
[ -n "$CHANGED" ] || fail "the failed job's give-back wrote no changed-file record of Fail sync step: $(record_body "hosted/changed-$FAIL_TASK")"
CHANGED_FILE=${CHANGED%%,*}
dispatch_pass
! grep -qF "$HEAL_REF waits" <<<"$PASS_OUT" || fail "$HEAL_REF waits on its own task's group: $PASS_OUT"
grep -qF "$HEAL_REF is free for build" <<<"$PASS_OUT" || fail "the pass does not say $HEAL_REF is free: $PASS_OUT"
picked "$HEAL_ID" || fail "the pass did not start $HEAL_REF: $(pass_picks) ($PASS_OUT)"
say "smoke: $HEAL_REF is free and started: Ledger sync, the group of its own task, is parked"

# ---------------------------------------------------------------------------------------------
step "another group: the fix waits for Ledger export, the pass and github status name it, and it starts when it parks"
complete_runs
EXPORT_TASK=$(new_id)
add_export() {
  write_group "$EDIT" ledger-export "Ledger export" "$(new_id)"
  write_task "$EDIT" ledger-export/tasks/export-step "$EXPORT_TASK" "Export step" docs '"ledger"'
}
edit_project add_export
# Another hosted job works its one leaf: the group is started.
claim_elsewhere "$EXPORT_TASK" hosted-build-8 6901
WAIT_LINE="$HEAL_REF waits: waits for task group Ledger export (area ledger)"
dispatch_pass
grep -qF "$WAIT_LINE" <<<"$PASS_OUT" || fail "the pass does not say \"$WAIT_LINE\": $PASS_OUT"
! picked "$HEAL_ID" || fail "$HEAL_REF started while Ledger export runs: $(pass_picks)"
STARTED_OUT=$(status_env timeout 120 "$HEADLESS" lanes start --project "$STATUS_CHECKOUT" </dev/null 2>&1) || true
STATUS_OUT=""
status_read() {
  STATUS_OUT=$(status_env timeout 120 "$HEADLESS" github status --project "$STATUS_CHECKOUT" </dev/null 2>&1)
}
poll 90 "github status to answer from the checkout's engine" status_read ||
  fail "github status failed: $STATUS_OUT (lanes start: $STARTED_OUT)"
stop_status_engine
grep -qF "fix $WAIT_LINE" <<<"$STATUS_OUT" || fail "github status does not say \"fix $WAIT_LINE\": $STATUS_OUT"
say "smoke: the pass and github status say: fix $WAIT_LINE"
# Export step's job halts and releases its claim, keeping the task halted: the group parks.
write_record "task/$EXPORT_TASK" 'state = "halted"'
dispatch_pass
! grep -qF "$HEAL_REF waits" <<<"$PASS_OUT" || fail "$HEAL_REF still waits once Ledger export parked: $PASS_OUT"
grep -qF "$HEAL_REF is free for build" <<<"$PASS_OUT" || fail "the pass does not say $HEAL_REF is free once Ledger export parked: $PASS_OUT"
# The pass started a job with this fix as its pick in the first stage; the next start for it comes
# within the start grace.
heal_started() {
  picked "$HEAL_ID" && return 0
  complete_runs
  dispatch_pass
  ! grep -qF "$HEAL_REF waits" <<<"$PASS_OUT" || fail "$HEAL_REF waits again once Ledger export parked: $PASS_OUT"
  return 1
}
poll 900 "a pass to start $HEAL_REF once Ledger export parked" heal_started ||
  fail "$HEAL_REF did not start once Ledger export parked: $(pass_picks) ($PASS_OUT)"
say "smoke: $HEAL_REF is free and started once Ledger export parked"

# ---------------------------------------------------------------------------------------------
step "own group: with Ledger sync worked again, the fix of its task does not wait for it"
complete_runs
# Another hosted job takes Ledger sync again: the group is in flight, with the area ledger.
claim_elsewhere "$SYNC_GROUP" hosted-build-9 6900
dispatch_pass
! grep -qF "$HEAL_REF waits" <<<"$PASS_OUT" || fail "$HEAL_REF waits on Ledger sync, the group of its own task: $PASS_OUT"
grep -qF "$HEAL_REF is free for build" <<<"$PASS_OUT" || fail "the pass does not say $HEAL_REF is free: $PASS_OUT"
say "smoke: $HEAL_REF is free while Ledger sync, the group of its own task, is in flight"

# ---------------------------------------------------------------------------------------------
step "path: a fix with only a path waits for the group whose job changed that file"
complete_runs
push_fix path-only --paths "$CHANGED_FILE"
PATH_REF=$(item_fact signature path-only ref)
[ "$(item_fact signature path-only areas)" = "" ] && [ "$(item_fact signature path-only paths)" = "$CHANGED_FILE" ] ||
  fail "$PATH_REF does not carry only the path $CHANGED_FILE: areas '$(item_fact signature path-only areas)', paths '$(item_fact signature path-only paths)'"
[ "$(item_fact signature path-only scope)" = "given/-/-" ] || fail "the note of $PATH_REF is not \"areas given\": $(item_fact signature path-only scope)"
dispatch_pass
grep -qF "$PATH_REF waits: waits for task group Ledger sync (path $CHANGED_FILE)" <<<"$PASS_OUT" ||
  fail "the pass does not say $PATH_REF waits for Ledger sync by its path: $PASS_OUT"
say "smoke: $PATH_REF waits for task group Ledger sync (path $CHANGED_FILE), the file its failed job pushed"
# The fix of Fail sync step is done with: the fixes below are the only free ones.
close_fix "$HEAL_REF"

# ---------------------------------------------------------------------------------------------
step "unplaced: a fix with no area trails a younger placed one, then starts without waiting"
complete_runs
one_lane() { write_hosted "$EDIT" "[caps.kind]
build = 1"; }
edit_project one_lane
push_fix unplaced
push_fix placed --areas audit
UNPLACED_REF=$(item_fact signature unplaced ref)
UNPLACED_ID=$(item_fact signature unplaced id)
PLACED_REF=$(item_fact signature placed ref)
PLACED_ID=$(item_fact signature placed id)
[ "$(item_fact signature unplaced scope)" = "unknown/-/-" ] || fail "the note of $UNPLACED_REF does not say it has no areas: $(item_fact signature unplaced scope)"
dispatch_pass
picked "$PLACED_ID" || fail "the younger placed $PLACED_REF did not start: $(pass_picks) ($PASS_OUT)"
! picked "$UNPLACED_ID" || fail "the unplaced $UNPLACED_REF started ahead of the placed fixes: $(pass_picks)"
! grep -qF "$UNPLACED_REF waits" <<<"$PASS_OUT" || fail "the unplaced $UNPLACED_REF waits: $PASS_OUT"
say "smoke: with room for one, $PLACED_REF started; $UNPLACED_REF, pushed before it, trails"
close_fix "$PLACED_REF"
complete_runs
dispatch_pass
picked "$UNPLACED_ID" || fail "the unplaced $UNPLACED_REF did not start once $PLACED_REF closed: $(pass_picks) ($PASS_OUT)"
grep -qF "$UNPLACED_REF is free for build" <<<"$PASS_OUT" && ! grep -qF "$UNPLACED_REF waits" <<<"$PASS_OUT" ||
  fail "the pass does not say the unplaced $UNPLACED_REF is free: $PASS_OUT"
say "smoke: $UNPLACED_REF started once $PLACED_REF closed, never waiting on Ledger sync"
complete_runs

# ---------------------------------------------------------------------------------------------
# start_fan <slot> <run id> <goal>: adds a crates task with <goal>, starts a fan job for it and
# waits for its run to place its fan; the request's name in $FAN_REQUEST.
FAN_REQUEST=""
start_fan() {
  local before
  before=$(fan_records)
  add_crates() { write_task "$EDIT" "crates-$2" "$(new_id)" "$3" crates; }
  edit_project add_crates "$@"
  start_job "$HOME_FAN" fan "$1" "$2"
  fan_placed() {
    FAN_REQUEST=$(comm -13 <(printf '%s\n' "$before" | sort) <(fan_records | sort) | head -n1)
    [ -n "$FAN_REQUEST" ] && return 0
    job_running || fail "the fan job exited before its run placed the fan: $(cat "$JOB_OUT")"
    return 1
  }
  poll 240 "the fan job's run to place its fan" fan_placed || fail "no fan request reached the remote: $(cat "$JOB_OUT")"
}
end_fan() {
  kill_job "$JOB_REAL" "$JOB_PID"
  complete_runs
}

step "sized: a fan over 3 crates places 3 branches, and the pass starts 3"
dispatch_pass
start_fan 2 9912 "Build crates: ledger-core ledger-io ledger-cli"
[ "$(fan_fact "$FAN_REQUEST" count)" = 3 ] || fail "the fan over 3 crates placed $(fan_fact "$FAN_REQUEST" count) indexes: $(record_body "$FAN_REQUEST")"
SPLIT=$(fan_fact "$FAN_REQUEST" items)
[ "$SPLIT" = '[{"of": 3, "shard": 1}, {"of": 3, "shard": 2}, {"of": 3, "shard": 3}]' ] ||
  fail "the fan over 3 crates is not split in three shards: $SPLIT"
MARK=$(dispatch_mark)
dispatch_pass
[ "$(fan_dispatched "$MARK" "${FAN_REQUEST#hosted/fan-}")" = 3 ] ||
  fail "the pass started $(fan_dispatched "$MARK" "${FAN_REQUEST#hosted/fan-}") branches of the fan over 3 crates: $PASS_OUT"
[ ! -s "$NODE_CALLS" ] || fail "a branch ran on the fan job's own runner: $(cat "$NODE_CALLS")"
say "smoke: the fan over 3 crates placed 3 indexes ($SPLIT) and the pass started 3 branches"

# ---------------------------------------------------------------------------------------------
step "secret: a path pushed to the hosted job's engine with one of its secrets reads <secret>"
SECRET_OUT=$(runner_env HOME="$HOME_FAN" BONGOS_ENGINE_ID="$JOB_ENGINE" \
  timeout 120 "$HEADLESS" queue push fixes --field signature=secret-path --field "reason=smoke secret-path" \
  --paths "vault/$PROJECT_TOKEN_VALUE/**" --project "$JOB_CHECKOUT" </dev/null 2>&1) ||
  fail "queue push to the fan job's engine failed: $SECRET_OUT"
SECRET_PATHS=$(item_fact signature secret-path paths)
[ "$SECRET_PATHS" = "vault/<secret>/**" ] || fail "the pushed path reads '$SECRET_PATHS', not vault/<secret>/**"
! grep -qF -- "$PROJECT_TOKEN_VALUE" <<<"$(record_body queue/fixes)" || fail "the project token is in the fix queue's record"
say "smoke: the path pushed on the hosted job reads $SECRET_PATHS"
end_fan

step "sized again: another fan over the same 3 crates splits the same"
start_fan 3 9913 "Build crates again: ledger-core ledger-io ledger-cli"
[ "$(fan_fact "$FAN_REQUEST" count)" = 3 ] || fail "the second fan over 3 crates placed $(fan_fact "$FAN_REQUEST" count) indexes"
[ "$(fan_fact "$FAN_REQUEST" items)" = "$SPLIT" ] || fail "the second fan split differently: $(fan_fact "$FAN_REQUEST" items), not $SPLIT"
end_fan
say "smoke: the second fan over the same 3 crates split the same: $SPLIT"

# ---------------------------------------------------------------------------------------------
step "zero: a fan over no crates places min_width branches"
start_fan 4 9914 "Build crates:"
[ "$(fan_fact "$FAN_REQUEST" count)" = 2 ] || fail "the fan over no crates placed $(fan_fact "$FAN_REQUEST" count) indexes, not min_width 2"
end_fan
say "smoke: the fan over no crates placed min_width (2) indexes"

complete_runs
cp "$RUN/config-backup/settings-110.json" "$SETTINGS_FILE"
