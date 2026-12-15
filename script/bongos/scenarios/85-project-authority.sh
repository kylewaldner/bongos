# Scenario for feature 85-project-authority. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Debug builds only.
#
# Setup: `"base_keymap": "Emacs"`, one code repository $CODE in `work.repositories`,
# `workflows.programs.unsandboxed = "allow"`, and one new-format project, Authority Demo, built as a
# git repository (definitions, a lane table with one attended lane, a fake workflow with a merge,
# three tasks) and added with `project: add existing` from a local bare repository, which stays the
# project's remote for the whole scenario. A lane job runs in its task's own tree, so the window
# starts the three tasks (`task: start`) in home one; home two starts none, so engine two's lane
# waits on "no worktree" while it holds its claim. Two engines work on it: engine one is this home's (a window, then the engine host
# `bongos lanes start` starts); engine two is a headless `bongos --engine-host --checkout <clone>`
# with its own home, its own engine id (BONGOS_ENGINE_ID) and a runner label (BONGOS_RUNNER_LABEL).
# The fake workflow "fake job" waits while the file $SCRATCH/hold names the task's goal, so a job is
# held without a model. The stages run in this order:
#   1. A window with a text file open: C-u C-c w g H is a dry run (nothing changes on the remote even
#      though the confirmation is answered); C-c w g H hands the authority over to github (the remote's
#      main names it and refs/bongos/state exists). A lock held by another engine is put on the
#      remote: C-c w g u offers only expired locks (none, the lock stays) and C-u C-c w g u offers
#      every lock (the lock is broken). C-c w g p opens the authority view.
#   2. A second engine is started headless by checkout; a second one on the same checkout is refused
#      (exit 3, stderr). Home two's `bongos lanes start --project <id>` starts engine two's lanes (the
#      command line finds a checkout engine by its cache). The scenario waits for the first claim event of engine two (a task ref on
#      the remote that names it), then starts engine one's lane (`bongos lanes start`): exactly one
#      engine owns each task ref, and engine one's lane works on another task.
#   3. The remote is made unreachable (its path is moved): a window shows the status note
#      (screenshot), the lane that finishes its task takes no new one. The remote is put back,
#      C-c w g f refreshes, and the lane takes the next task.
#   4. Both engines stop cleanly (lanes stop, host stop: claims released, locks released, no kill),
#      and C-c w g H hands the authority back to local (the remote's main no longer names github).
# Deviations, each forced by what the build offers today:
# - The status note ("remote unreachable, showing cache from N ago") has no text surface in the app:
#   the scenario takes the screenshots and asserts the lane behavior and the refresh failure in the
#   log, not the words.
# - The prompts of the commands (pick lists, the plan buffer) are not readable text; each is driven
#   by keys and asserted by what lands on the remote.
# The scenario leaves the app quit, restores settings.json and never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 85-project-authority skipped under BONGOS_STOCK=1: the stock run has no project authority"
  return 0
fi

for tool in git python3 awk pgrep; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  exit 1
}

HOME_ONE=$HOME
HOME_TWO=/tmp/h2
mkdir -p "$RUN/home2"
ln -sfn "$RUN/home2" "$HOME_TWO"

CONFIG_DIR="$HOME_ONE/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME_ONE/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
PROJECTS="$DATA_DIR/projects"
PROJ="$PROJECTS/authority-demo"
REPO="$PROJ/repository"
SEED="$RUN/seed-85"
BARE="$RUN/remote-85/authority-demo.git"
AWAY="$RUN/remote-85/away.git"
CHECKOUT_TWO="$RUN/checkout-85"
SCRATCH="$RUN/authority-85"
CODE="$RUN/code-85/demo"
NOTE="$HOME_ONE/note.txt"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
ENGINE_TWO=$(cat /proc/sys/kernel/random/uuid)
ENGINE_ONE_FILE="$HOME_ONE/.local/state/bongos/authority/engine-id"
ENGINE_TWO_OUT="$RUN/engine-two.out"
ENGINE_TWO_ERR="$RUN/engine-two.err"

# --- Input -----------------------------------------------------------------------------------

wkeys() { act keys ctrl+c w "$@"; }

choose() {
  act type_text "$1"
  act keys Return
}

focus_center() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH * 3 / 4)) $((HEIGHT / 3)) click 1
  wait_for_settled
}

# The plan buffer takes the keyboard focus from the confirmation list: a click on the list's input line
# (at the top of the window) gives it back.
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

# --- The command line, one home at a time ---------------------------------------------------------

BONGOS_CLI=${BONGOS_CLI:-$(dirname "$BONGOS_BIN")/cli}
CLI_OUT="$RUN/cli-85.out"
CLI_ERR="$RUN/cli-85.err"
CLI_CODE=0

# cli <args>: runs `bongos <args>` with no display for the home in $CLI_HOME; output in $CLI_OUT and
# $CLI_ERR, the exit code in $CLI_CODE.
CLI_HOME=$HOME_ONE
cli() {
  CLI_CODE=0
  env -u DISPLAY -u WAYLAND_DISPLAY HOME="$CLI_HOME" "$BONGOS_CLI" "$@" >"$CLI_OUT" 2>"$CLI_ERR" || CLI_CODE=$?
}
cli_ok() {
  cli "$@"
  [ "$CLI_CODE" = 0 ] || fail "bongos $* exited $CLI_CODE: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
}
status_json() { cli lanes status --json; [ "$CLI_CODE" = 0 ]; }
lane_field() {
  python3 -I - "$CLI_OUT" "$1" "$2" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1]))
for lane in doc["lanes"]:
    if lane["id"] == sys.argv[2]:
        value = lane[sys.argv[3]]
        print("" if value is None else value)
        break
PY
}

# --- The remote -------------------------------------------------------------------------------------

main_names() { git -C "$BARE" show main:definitions/project.toml 2>/dev/null | grep -qE "$1"; }
state_refs() { git -C "$BARE" for-each-ref --format='%(refname)' 'refs/bongos/state/' 2>/dev/null; }
has_state() { [ -n "$(state_refs)" ]; }
# The engine that owns the task ref of <task id>, empty when nobody does.
task_owner() {
  local text
  text=$(git -C "$BARE" show "refs/bongos/state/v1/task/$1:record.toml" 2>/dev/null) || return 0
  python3 -I -c '
import sys, tomllib
body = tomllib.loads(sys.stdin.read()).get("body", "")
record = tomllib.loads(body) if isinstance(body, str) else body
print(record.get("engine", "") if record.get("lane") else "")
' <<<"$text"
}
engine_one() { tr -d '\n' <"$ENGINE_ONE_FILE"; }
owned_by() {
  local id owners=""
  for id in "$PALETTE_ID" "$TABS_ID" "$BILLING_ID"; do
    [ "$(task_owner "$id")" = "$1" ] && owners="$owners $id"
  done
  printf '%s' "${owners# }"
}
engine_two_claimed() { [ -n "$(owned_by "$ENGINE_TWO")" ]; }

# --- The Work view and the state store (see scenario 48) -------------------------------------------

VIEW_FILE="$LOGS_DIR/work-view.txt"
STATE_DB="$PROJ/state/state.db"

palette() {
  act keys ctrl+shift+p
  choose "$1"
}
dump_view() {
  rm -f "$VIEW_FILE"
  palette "work: dump view"
  assert_file "$VIEW_FILE"
}
breadcrumb() { head -n1 "$VIEW_FILE"; }
view_title() {
  awk -v goal="$1" 'NR > 1 && substr($0, 2, 1) != " " {
    t = substr($0, 2); if (t == goal || index(t, goal "  ") == 1) { print t; exit }
  }' "$VIEW_FILE"
}
go_top() {
  local i
  for i in 1 2 3 4 5; do
    dump_view
    [ "$(breadcrumb)" = Work ] && return 0
    palette "work: up"
  done
  fail "work: up did not reach the top level: $(breadcrumb)"
}
view_lists() { dump_view; [ -n "$(view_title "$1")" ]; }
wait_listed() {
  go_top
  poll 40 "$1 in the Work view" view_lists "$1" || fail "$1 is not in the Work view: $(cat "$VIEW_FILE")"
}

# The worktree a started task records in the state store, on stdout.
worktree_in_state() {
  python3 -I - "$STATE_DB" "$1" <<'PY'
import sqlite3, sys, tomllib
db = sqlite3.connect("file:" + sys.argv[1] + "?mode=ro", uri=True)
row = db.execute("select state_toml from tasks where id = ?", (sys.argv[2],)).fetchone()
path = tomllib.loads(row[0]).get("worktree", "") if row else ""
if not path:
    sys.exit(1)
print(path)
PY
}

# start_task <goal text> <task id>: `task: start`, then waits for the worktree in the state store.
start_task() {
  focus_center
  wkeys s
  choose "$1"
  started() { worktree_in_state "$1" >/dev/null; }
  poll 40 "the worktree of $1 in the state store" started "$2" ||
    fail "$1 was not started: no worktree in the state store"
  poll 20 "the worktree directory of $1" test -d "$(worktree_in_state "$2")"
}

# --- The project as files ------------------------------------------------------------------------

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }

write_task() {
  local dir="$SEED/definitions/tasks/$1"
  LAST_ID=$(new_id)
  mkdir -p "$dir"
  cat >"$dir/task.toml" <<TOML
schema = 1
id = "$LAST_ID"
goal = "$2"
kind = "pr-ship"
work_kind = "docs"
areas = []
created = $(iso_now)

[[todos]]
name = "implement"
TOML
}

build_seed() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions" "$SCRATCH"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  PROJECT_ID=$(new_id)
  # The graph rebalancer is off: the tasks have no edges, and a landing that records a started task
  # would otherwise wait for its model (see scenario 53).
  printf 'schema = 1\nid = "%s"\ntitle = "Authority Demo"\nrepositories = ["demo"]\n\n[rebalance]\non_landing = false\n' "$PROJECT_ID" >"$SEED/definitions/project.toml"
  cat >"$SEED/definitions/task.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
goal = "Authority Demo"
kind = "other"
created = $(iso_now)
TOML
  write_task write-first-note "Write first note"
  PALETTE_ID=$LAST_ID
  write_task write-second-note "Write second note"
  TABS_ID=$LAST_ID
  write_task write-third-note "Write third note"
  BILLING_ID=$LAST_ID
  mkdir -p "$SEED/definitions/lanes" "$SEED/definitions/workflows/fake-job"
  cat >"$SEED/definitions/lanes/lanes.toml" <<'TOML'
schema = 1
owner = "top"

[[kind]]
name = "design"
count = 1
areas = false
rules = ["prepare"]
unattended = false

[rules.prepare]
work_kind = "docs"
state = ["ready", "in-progress"]
workflow = "fake job"
TOML
  cat >"$SEED/definitions/workflows/fake-job/workflow.toml" <<'TOML'
schema = 1
name = "fake job"
description = "A job that waits while its goal is in the hold file"
start = "work"

[inputs]
goal = { type = "text", from = "task.goal" }

[nodes.work]
kind = "program"
purpose = "Hold, then pass"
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
  { when = { result = "merged" }, to = "done" },
  { when = { result = "conflict" }, to = "stuck" },
]

[ends.done]
kind = "success"

[ends.stuck]
kind = "failure"
reason = "merge conflict needs a hand"
TOML
  cat >"$SEED/definitions/workflows/fake-job/job.py" <<PY
import json
import os
import subprocess
import time

control = "$SCRATCH"


def listed(name):
    try:
        return open(control + "/" + name).read().splitlines()
    except OSError:
        return []


with open(os.environ["BONGOS_STATE"]) as state_file:
    goal = json.load(state_file)["inputs"].get("goal", "")
while goal in listed("hold"):
    time.sleep(0.2)
# Some work in the run's tree: a run whose end state equals its start fails as no progress.
with open("note.txt", "w") as note:
    note.write(goal + "\n")
for args in (["add", "note.txt"], ["-c", "user.name=bongos", "-c", "user.email=bongos@example.invalid",
                                   "commit", "-qm", goal]):
    subprocess.run(["git"] + args, capture_output=True)
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "ok"}, out)
PY
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the authority demo project"
  mkdir -p "$(dirname "$BARE")"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
}

# The settings both homes run with: one code repository, $CODE, in `work.repositories`.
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
      { "name": "demo", "path": "$CODE", "deployments": true, "merge_is_ship": true, "branch_template": "{slug}" }
    ]
  },
  "project_authority": { "enabled": true, "fresh_seconds": 5, "refresh_interval_seconds": 5 },
  "lanes": { "reevaluate_interval": 2, "on_interruption": "ask", "host": { "idle_exit_seconds": 600 } }
}
JSON
}

# ---------------------------------------------------------------------------------------------
step "setup: the project as a repository, added in a window"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-85.json"
for home in "$HOME_ONE" "$HOME_TWO"; do
  printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$home/.gitconfig"
done
git init -q -b main "$CODE"
printf '# demo\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
build_seed
# The smoke sandbox is itself a bubblewrap sandbox whose /tmp/h is a symlink, so a program node's own
# sandbox cannot see the run's files: a `bwrap` that always fails makes the engine run the node under
# the audit hook alone.
mkdir -p "$RUN/no-bwrap"
printf '#!/bin/sh\necho "bwrap is not available in this scenario" >&2\nexit 1\n' >"$RUN/no-bwrap/bwrap"
chmod +x "$RUN/no-bwrap/bwrap"
export PATH="$RUN/no-bwrap:$PATH"
printf '%s\n' "Write first note" "Write second note" "Write third note" >"$SCRATCH/hold"
printf 'a note the editor holds focus in\n' >"$NOTE"
write_settings "$SETTINGS_FILE"
write_settings "$HOME_TWO/$BONGOS_CONFIG_PATH/settings.json"
launch_drawn
focus_center
wkeys g a
choose "$BARE"
poll 90 "the clone in $PROJ" test -d "$PROJ/repository/.git"
poll 30 "the project list" test -s "$HOME_ONE/.local/state/bongos/project-repositories.toml"
wait_listed "Authority Demo"
# A lane job runs in the task's own tree, so every task is started first (`task: start`).
for pair in "first note:$PALETTE_ID" "second note:$TABS_ID" "third note:$BILLING_ID"; do
  start_task "${pair%%:*}" "${pair#*:}"
done
quit_app
say "smoke: project added from $BARE; three tasks started"

# ---------------------------------------------------------------------------------------------
step "keys: C-u C-c w g H is a dry run, C-c w g H hands over to github"
launch_drawn "$NOTE"
focus_center
MAIN_BEFORE=$(git -C "$BARE" rev-parse main)
# C-u reaches the command: it opens the plan as a dry run and asks nothing, so the answer typed below
# goes into the read-only buffer and nothing is handed over.
act keys ctrl+u
keys ctrl+c w g shift+h
wait_for_settled
act keys Return
wait_for_settled
shot dry-run-hand-over
type_text Confirm
keys Return
wait_for_settled
! has_state || fail "a dry run wrote shared state: $(state_refs)"
[ "$(git -C "$BARE" rev-parse main)" = "$MAIN_BEFORE" ] || fail "a dry run moved main on the remote"
say "smoke: C-u C-c w g H reached the command: a dry run, the confirmation answered, nothing on the remote"
focus_center
keys ctrl+c w g shift+h
wait_for_settled
act keys Return
wait_for_settled
shot hand-over-confirm
click_confirm
act type_text Confirm
keys Return
poll 120 "the remote's main to name github" main_names 'github' || fail "the hand over did not reach the remote: $(git -C "$BARE" show main:definitions/project.toml)"
poll 60 "shared state on the remote" has_state || fail "no refs/bongos/state on the remote after the hand over"
say "smoke: C-c w g H handed the authority over to github: main names it and the state is under refs/bongos/state"

# A lock another engine holds, put on the remote by hand (a lock record is a commit with the
# format file and a record.toml). C-c w g u offers only expired ones, C-u C-c w g u offers every one.
LOCK_REF=refs/bongos/locks/scenario-lock
python3 -I - "$BARE" "$ENGINE_TWO" "$LOCK_REF" "$RUN/lock-work" <<'PY'
import os, subprocess, sys, time, tomllib
bare, engine, ref, work = sys.argv[1:5]
env = dict(os.environ, GIT_AUTHOR_NAME="bongos", GIT_AUTHOR_EMAIL="b@example.invalid",
           GIT_COMMITTER_NAME="bongos", GIT_COMMITTER_EMAIL="b@example.invalid")
def git(*args, input=None):
    return subprocess.run(["git", "-C", bare, *args], check=True, capture_output=True, text=True,
                          input=input, env=env).stdout.strip()
meta = [r for r in git("for-each-ref", "--format=%(refname)", "refs/bongos/state/").split() if r.endswith("/meta")][0]
format_text = git("show", meta + ":FORMAT")
record = tomllib.loads(git("show", meta + ":record.toml"))
body = f'holder = "{engine}"\npurpose = "the scenario"\ntaken_at = {int(time.time())}\nexpiry_seconds = 86400\n'
text = f'schema = {record["schema"]}\nhandoff = {record["handoff"]}\nbody = """\n{body}"""\n'
fmt = git("hash-object", "-w", "--stdin", input=format_text + "\n")
rec = git("hash-object", "-w", "--stdin", input=text)
tree = git("mktree", input=f"100644 blob {fmt}\tFORMAT\n100644 blob {rec}\trecord.toml\n")
commit = git("commit-tree", tree, "-m", "lock")
git("update-ref", ref, commit)
PY
has_lock() { git -C "$BARE" rev-parse -q --verify "$LOCK_REF" >/dev/null; }
has_lock || fail "the lock was not put on the remote"
focus_center
keys ctrl+c w g u
wait_for_settled
shot break-lock-plain
has_lock || fail "C-c w g u broke a lock that has not expired"
act keys ctrl+u
keys ctrl+c w g u
wait_for_settled
act keys Return
wait_for_settled
shot break-lock-all
act type_text "Break it"
keys Return
no_lock() { ! has_lock; }
poll 60 "the lock to be broken" no_lock || fail "C-u C-c w g u did not offer and break the lock"
say "smoke: C-c w g u offered no unexpired lock; C-u C-c w g u offered it and broke it"
focus_center
keys ctrl+c w g p
wait_for_settled
shot authority-view
frame_has_ui authority-view
quit_app

# ---------------------------------------------------------------------------------------------
step "engine two: a headless engine by checkout; the same checkout twice is refused"
git clone -q "$BARE" "$CHECKOUT_TWO"
git -C "$CHECKOUT_TWO" config user.name bongos
git -C "$CHECKOUT_TWO" config user.email bongos@example.invalid
engine_two() {
  env -u DISPLAY -u WAYLAND_DISPLAY HOME="$HOME_TWO" BONGOS_ENGINE_ID="$ENGINE_TWO" BONGOS_RUNNER_LABEL=runner-two \
    "$BONGOS_BIN" --engine-host --checkout "$CHECKOUT_TWO"
}
engine_two >"$ENGINE_TWO_OUT" 2>"$ENGINE_TWO_ERR" &
ENGINE_TWO_PID=$!
# The command line of home two finds the checkout engine by its cache (engine-checkouts/<hex>/) and
# starts its lanes there once it serves its socket.
engine_two_hosts() {
  kill -0 "$ENGINE_TWO_PID" 2>/dev/null || fail "engine two exited: $(cat "$ENGINE_TWO_ERR")"
  compgen -G "$HOME_TWO/.local/state/bongos/engine-checkouts/*/state/host.json" >/dev/null
}
poll 120 "engine two to serve its project" engine_two_hosts || fail "engine two wrote no host.json: $(cat "$ENGINE_TWO_ERR")"
CLI_HOME=$HOME_TWO
engine_two_lanes_started() { cli lanes start --project "$PROJECT_ID"; [ "$CLI_CODE" = 0 ]; }
poll 120 "engine two's lanes to start" engine_two_lanes_started || fail "lanes start on engine two: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
CLI_HOME=$HOME_ONE
engine_two_up() {
  kill -0 "$ENGINE_TWO_PID" 2>/dev/null || fail "engine two exited: $(cat "$ENGINE_TWO_ERR")"
  engine_two_claimed
}
poll 180 "the first claim of engine two" engine_two_up || fail "engine two never claimed a task: $(cat "$ENGINE_TWO_ERR")"
FIRST_TASK=$(owned_by "$ENGINE_TWO")
[ -n "$FIRST_TASK" ] || fail "no task names engine two"
say "smoke: engine two ($ENGINE_TWO, pid $ENGINE_TWO_PID) claimed $FIRST_TASK"
CODE=0
engine_two >"$RUN/engine-again.out" 2>"$RUN/engine-again.err" || CODE=$?
[ "$CODE" = 3 ] || fail "a second engine on one checkout exited $CODE, not 3: $(cat "$RUN/engine-again.err")"
[ -s "$RUN/engine-again.err" ] || fail "a refused engine said nothing on stderr"
say "smoke: a second engine on the same checkout exits 3: $(head -n1 "$RUN/engine-again.err")"

# ---------------------------------------------------------------------------------------------
step "engine one: the window's lane starts on the same task and re-picks another"
lanes_started() { cli lanes start; [ "$CLI_CODE" = 0 ]; }
poll 120 "lanes start to be taken" lanes_started || fail "lanes start: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
ENGINE_ONE=$(engine_one)
[ -n "$ENGINE_ONE" ] && [ "$ENGINE_ONE" != "$ENGINE_TWO" ] || fail "engine one has no id of its own: $ENGINE_ONE"
engine_one_claimed() { [ -n "$(owned_by "$ENGINE_ONE")" ]; }
poll 120 "engine one to claim a task" engine_one_claimed || fail "engine one claimed nothing: $(owned_by "$ENGINE_TWO")"
ONE_TASK=$(owned_by "$ENGINE_ONE")
TWO_TASK=$(owned_by "$ENGINE_TWO")
[ "$ONE_TASK" != "$TWO_TASK" ] || fail "both engines own $ONE_TASK"
[ "$(wc -w <<<"$ONE_TASK")" = 1 ] && [ "$(wc -w <<<"$TWO_TASK")" = 1 ] || fail "an engine owns more than one task: one=$ONE_TASK two=$TWO_TASK"
[ "$TWO_TASK" = "$FIRST_TASK" ] || fail "engine two lost $FIRST_TASK: it owns $TWO_TASK"
status_json || fail "lanes status: $(cat "$CLI_ERR")"
[ "$(lane_field design-1 task)" = "$ONE_TASK" ] || fail "the lane of engine one works on $(lane_field design-1 task), not $ONE_TASK"
say "smoke: engine two owns $TWO_TASK, engine one owns $ONE_TASK; each task ref has one owner"

# ---------------------------------------------------------------------------------------------
step "unreachable: the remote's path is moved; the cache label shows and no new work starts"
launch_drawn
focus_center
mv "$BARE" "$AWAY"
refresh_failed() { cat "$LOGS_DIR"/*.log 2>/dev/null | grep -qE "refreshing the cache of project .* failed"; }
poll 120 "a failed refresh in the log" refresh_failed || fail "the log shows no failed refresh while the remote was unreachable"
wait_for_settled
shot remote-unreachable
frame_has_ui remote-unreachable
# The lane that ends its task takes no new one while the remote cannot be asked.
THIRD_TASK=""
for id in "$PALETTE_ID" "$TABS_ID" "$BILLING_ID"; do
  [ "$id" != "$ONE_TASK" ] && [ "$id" != "$TWO_TASK" ] && THIRD_TASK=$id
done
[ -n "$THIRD_TASK" ] || fail "no third task"
goal_of() {
  case "$1" in
    "$PALETTE_ID") echo "Write first note" ;;
    "$TABS_ID") echo "Write second note" ;;
    *) echo "Write third note" ;;
  esac
}
# Engine one's task ends; engine two's job stays held.
printf '%s\n' "$(goal_of "$TWO_TASK")" "$(goal_of "$THIRD_TASK")" >"$SCRATCH/hold"
lane_waits() { status_json && [ "$(lane_field design-1 task)" != "$THIRD_TASK" ]; }
steady=0
for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
  lane_waits || fail "the lane started $THIRD_TASK while the remote was unreachable"
  sleep 1
  steady=$((steady + 1))
done
say "smoke: remote unreachable ($steady s): the lane took no new task and the refresh failures are in the log"
mv "$AWAY" "$BARE"
focus_center
wkeys g f
wait_for_settled
shot remote-restored
printf '%s\n' "$(goal_of "$TWO_TASK")" "$(goal_of "$THIRD_TASK")" >"$SCRATCH/hold"
engine_one_third() { status_json && [ "$(lane_field design-1 task)" = "$THIRD_TASK" ]; }
poll 120 "the lane to take $THIRD_TASK once the remote is back" engine_one_third || fail "the lane took no new task after the remote came back: $(cat "$CLI_OUT")"
say "smoke: remote restored and refreshed (C-c w g f): the lane took $THIRD_TASK"
quit_app

# ---------------------------------------------------------------------------------------------
step "hand back: both engines stop cleanly, then C-c w g H hands the authority back to local"
: >"$SCRATCH/hold"
# Engine one's job ends and its task with it, which releases the claim. Engine two's lane never runs
# a job: no task is started in home two, so it waits on "no worktree" holding its claim, which its
# lanes stop gives up (a clean stop releases every claim).
engine_one_done() { [ -z "$(owned_by "$ENGINE_ONE")" ]; }
poll 120 "engine one to finish $THIRD_TASK" engine_one_done || fail "engine one still owns $(owned_by "$ENGINE_ONE")"
CLI_HOME=$HOME_ONE
cli_ok lanes stop
cli_ok host stop
CLI_HOME=$HOME_TWO
cli_ok lanes stop --project "$PROJECT_ID"
engine_two_released() { [ -z "$(owned_by "$ENGINE_TWO")" ]; }
poll 60 "engine two's lanes stop to release its claim" engine_two_released || fail "engine two still owns $(owned_by "$ENGINE_TWO") after its lanes stopped"
cli_ok host stop --project "$PROJECT_ID"
engine_two_gone() { ! kill -0 "$ENGINE_TWO_PID" 2>/dev/null; }
poll 120 "engine two to exit" engine_two_gone || fail "engine two did not exit: $(cat "$ENGINE_TWO_ERR")"
wait "$ENGINE_TWO_PID" || fail "engine two exited with $?: $(cat "$ENGINE_TWO_ERR")"
engines_gone() { [ -z "$(pgrep -f -- '--engine-host' || true)" ]; }
poll 120 "engine one to exit" engines_gone || fail "an engine host still runs: $(pgrep -af -- '--engine-host')"
[ -z "$(owned_by "$ENGINE_ONE")$(owned_by "$ENGINE_TWO")" ] || fail "a claim is left after the clean stop: one=$(owned_by "$ENGINE_ONE") two=$(owned_by "$ENGINE_TWO")"
say "smoke: both engines stopped without a kill; no task ref names an owner"
launch_drawn "$NOTE"
focus_center
keys ctrl+c w g shift+h
wait_for_settled
act keys Return
wait_for_settled
shot hand-back-confirm
click_confirm
act type_text Confirm
keys Return
back_to_local() { ! main_names 'github'; }
poll 120 "main on the remote to stop naming github" back_to_local || fail "the hand back did not reach the remote: $(git -C "$BARE" show main:definitions/project.toml)"
quit_app
cp "$RUN/config-backup/settings-85.json" "$SETTINGS_FILE"
say "smoke: handed back to local; the remote's main names no github authority"
