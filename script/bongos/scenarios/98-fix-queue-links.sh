# Scenario for feature 98-fix-queue-links. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Debug builds only.
#
# Setup: `"base_keymap": "Emacs"`, `"queues": { "links": true }`, one code repository
# $HOME/src/storefront in `work.repositories`, and one new-format project "storefront" built as a git
# repository and added with `project: add existing` from a local bare remote: the pool `jobs` and
# `merge`, ONE queue `fixes`, a lane table with three `build` lanes pulling `fixes` before the picker,
# two fake workflows and five code tasks (four started from the window). Every stage that says "shell"
# drives the `bongos` command line with no display (DISPLAY unset).
# The fake workflows are Python program nodes. Each one waits while the file $SCRATCH/hold-<name>
# lists "*" (everyone) or its goal (a task's goal, a fix's `test` text) and answers "fail" while
# $SCRATCH/fail-<name> lists "*" or its goal, so a scenario holds a job, lets it end or fails it
# without a model. The scripts only read those files.
# The stages, in order:
#   setup. The project is added from a window, four code tasks are started, a free fix (no links) is
#      pushed in window mode, and the window quits.
#   a. `bongos lanes start`: of three lanes, one takes the free fix before the picker and two take
#      tasks; the fix ends and its lane takes a task.
#   b. An `after` fix: `queue push --after <fix>` shows the link in `queue list --json` with its
#      reason in `waits`; the successor stays open while its predecessor runs and runs once it is done.
#   e. Refused pushes (while every lane is busy): a link to a missing item, and a link cycle made with
#      `queue link`, each exit non-zero with the reason on stderr and push nothing.
#   c. A `before` fix holds a task: `queue list --json` shows the task held (`holds`); the lane that
#      frees takes the fix, no lane takes the held task, and it starts only after the fix is done.
#   d. Three fixes pushed while every lane is busy: three lanes take one each (fan-out).
#   f. A fix that fails twice is exhausted and holds its dependent; a notice for it is looked for in
#      the logs; `queue close` releases the dependent.
# Where a stage is checked indirectly, each forced by what the build offers today:
# - The command line's `lanes dry-run` prints no line for queue fixes or for the tasks they hold (only
#   the editor's dry-run buffer does), so the held task is read from `queue list --json` (`holds`,
#   `waits`); the scenario still runs `lanes dry-run` and records what it says.
# - `lanes status --json` carries no link reason; the link reasons are read from `queue list --json`.
# - The notice for an exhausted fix goes to the attached windows or to the desktop; with no window and
#   no desktop in the sandbox the scenario only looks for it in the logs and records what it found.
# The scenario leaves the app quit, restores settings.json and never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 98-fix-queue-links skipped under BONGOS_STOCK=1: the stock run has no queues"
  return 0
fi

for tool in git python3 find awk sed; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  exit 1
}

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
PROJECTS="$DATA_DIR/projects"
PROJ="$PROJECTS/storefront"
CODE="$HOME/src/storefront"
SEED="$RUN/seed-98"
BARE="$RUN/remote-98/storefront.git"
SCRATCH="$RUN/links-98"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)

# --- Input -----------------------------------------------------------------------------------

wkeys() { act keys ctrl+c w "$@"; }

choose() {
  act type_text "$1"
  act keys Return
}

palette() {
  act keys ctrl+shift+p
  choose "$1"
}

focus_center() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH * 3 / 4)) $((HEIGHT / 3)) click 1
  wait_for_settled
}

launch_drawn() {
  launch "$@"
  wait_for_window
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

# --- The command line, with no display -------------------------------------------------------------

BONGOS_CLI=${BONGOS_CLI:-$(dirname "$BONGOS_BIN")/cli}
CLI_OUT="$RUN/cli-98.out"
CLI_ERR="$RUN/cli-98.err"
CLI_CODE=0

# cli <args>: `bongos <args> --project storefront` with no display; the output goes to $CLI_OUT and
# $CLI_ERR and the exit code to $CLI_CODE.
cli() {
  CLI_CODE=0
  env -u DISPLAY -u WAYLAND_DISPLAY "$BONGOS_CLI" "$@" --project "$PROJ" >"$CLI_OUT" 2>"$CLI_ERR" || CLI_CODE=$?
}

cli_ok() {
  cli "$@"
  [ "$CLI_CODE" = 0 ] || fail "bongos $* exited $CLI_CODE: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
}

cliq() { cli "$@"; [ "$CLI_CODE" = 0 ]; }

# The last JSON document in $CLI_OUT, read by an expression: `L` the lanes by id, `I` the queue items,
# `Q` the queue items by ref, `d` the document, `A` the extra arguments.
PYJ='import json, sys
d = json.load(open(sys.argv[1]))
L = {l["id"]: l for l in d.get("lanes", [])}
I = d.get("items", [])
Q = {i["ref"]: i for i in I}
A = sys.argv[3:]
'
jq_get() { python3 -I -c "$PYJ"'print(eval(sys.argv[2]))' "$CLI_OUT" "$@"; }
jq_true() { python3 -I -c "$PYJ"'sys.exit(0 if eval(sys.argv[2]) else 1)' "$CLI_OUT" "$@" 2>/dev/null; }

st_true() { local expr=$1; shift; cliq lanes status --json && jq_true "$expr" "$@"; }
queue_true() { local expr=$1; shift; cliq queue list --json && jq_true "$expr" "$@"; }

# item_is <ref> <state>: the item is in that state. lanes_with <workflow> <n>: n lanes run it.
item_is() { queue_true 'Q[A[0]]["state"] == A[1]' "$1" "$2"; }
lanes_with() { st_true 'sum(1 for l in L.values() if l["workflow"] == A[0]) == int(A[1])' "$1" "$2"; }
# lane_runs <goal>: some lane runs the fake job of the task with this goal.
lane_runs() { st_true 'any(l["workflow"] == "fake job" and l["goal"] == A[0] for l in L.values())' "$1"; }

# push_fix <text> [queue push flags...]: pushes a fix with the field test=<text>; its ref goes to
# $LAST_REF.
push_fix() {
  local text=$1
  shift
  cli_ok queue push fixes --field "test=$text" "$@"
  LAST_REF=$(sed -n 's/^pushed item \(.*\)$/\1/p' "$CLI_OUT" | head -n1)
  [ -n "$LAST_REF" ] || fail "queue push said: $(cat "$CLI_OUT")"
}

host_json() {
  python3 -I - "$1/state/host.json" "$2" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1]))
print(doc.get(sys.argv[2], ""))
PY
}
host_mode_is() { [ -f "$1/state/host.json" ] && [ "$(host_json "$1" mode)" = "$2" ]; }
host_gone() { ! kill -0 "$1" 2>/dev/null; }

# --- The Work view and the state store (see scenarios 03, 48 and 51) -------------------------------

VIEW_FILE="$LOGS_DIR/work-view.txt"
STATE_DB="$PROJ/state/state.db"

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

start_task() {
  focus_center
  wkeys s
  choose "$1"
  poll 40 "the worktree of $1 in the state store" worktree_in_state "$2" ||
    fail "$1 was not started: no worktree in the state store"
  poll 20 "the worktree directory of $1" test -d "$(worktree_in_state "$2")"
}

# --- The project as files ----------------------------------------------------------------------

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }

write_task() {
  local dir="$1/definitions/tasks/$2"
  LAST_ID=$(new_id)
  mkdir -p "$dir"
  cat >"$dir/task.toml" <<TOML
schema = 1
id = "$LAST_ID"
goal = "$3"
kind = "$6"
work_kind = "$4"
areas = $5
created = $(iso_now)
TOML
  if [ "$6" = pr-ship ]; then
    printf '\n[[todos]]\nname = "implement"\n' >>"$dir/task.toml"
  fi
}

# write_job <seed> <folder> <token> [<goal expression>]: the program of a fake workflow. It holds while
# hold-<token> lists "*" or its goal and fails while fail-<token> lists "*" or its goal.
write_job() {
  local goal_expr=${4:-'json.load(state_file).get("inputs", {}).get("goal", "")'}
  mkdir -p "$1/definitions/workflows/$2"
  cat >"$1/definitions/workflows/$2/job.py" <<PY
import json
import os
import subprocess
import time

control = "$SCRATCH"
token = "$3"


def listed(name):
    try:
        return open(control + "/" + name).read().splitlines()
    except OSError:
        return []


def named(name):
    lines = listed(name)
    return "*" in lines or (goal != "" and goal in lines)


with open(os.environ["BONGOS_STATE"]) as state_file:
    goal = $goal_expr
print("job", token, goal, os.getpid(), flush=True)
while named("hold-" + token):
    time.sleep(0.2)
if token == "fake-job":
    # Some work in the run's tree: a task run whose end state equals its start fails as no progress
    # and keeps its lane.
    with open("note.txt", "w") as note:
        note.write(goal + "\n")
    for args in (["add", "note.txt"], ["-c", "user.name=bongos", "-c", "user.email=bongos@example.invalid",
                                       "commit", "-qm", goal]):
        subprocess.run(["git"] + args, capture_output=True)
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "fail" if named("fail-" + token) else "ok"}, out)
PY
}

write_flow() {
  mkdir -p "$1/definitions/workflows/$2"
  cat >"$1/definitions/workflows/$2/workflow.toml" <<TOML
schema = 1
name = "$3"
description = "A fake workflow that holds while its hold file says so and fails when its fail file says so"
start = "work"

[inputs]
$5

[nodes.work]
kind = "program"
purpose = "Hold, then pass or fail"
script = "job.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
$6
output = { result = { type = "choice", values = ["ok", "fail"] } }
routes = [
  { when = { result = "ok" }, to = "done" },
  { when = { result = "fail" }, to = "broken" },
]

[ends.done]
kind = "success"

[ends.broken]
kind = "failure"
reason = "told to fail"
TOML
  write_job "$1" "$2" "$4" "${7:-}"
}

LANE_TABLE='schema = 1
owner = "top"

[[kind]]
name = "build"
count = 3
rules = ["build"]
unattended = false
pulls = [{ queue = "fixes", priority = "before_picker", workflow = "fix release", repo = "storefront", inputs = { failing = "item.test" }, unattended = false }]

[kind.binding]
pools = ["jobs"]
dirs = ["target", "scratch"]

[rules.build]
work_kind = "code"
state = ["ready", "in-progress"]
workflow = "fake job"
'

build_seed() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions" "$SCRATCH"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  PROJECT_ID=$(new_id)
  printf 'schema = 1\nid = "%s"\ntitle = "Storefront"\nrepositories = ["storefront"]\n\n[rebalance]\non_landing = false\n' "$PROJECT_ID" >"$SEED/definitions/project.toml"
  cat >"$SEED/definitions/task.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
goal = "Storefront"
kind = "other"
created = $(iso_now)
TOML
  write_task "$SEED" cart-totals "Cart totals" code '["cart"]' pr-ship
  CART_ID=$LAST_ID
  write_task "$SEED" search-index "Search index" code '["search"]' pr-ship
  SEARCH_ID=$LAST_ID
  write_task "$SEED" billing-page "Billing page" code '["billing"]' pr-ship
  BILLING_ID=$LAST_ID
  write_task "$SEED" tax-rounding "Tax rounding" code '["tax"]' pr-ship
  TAX_ID=$LAST_ID
  write_task "$SEED" shipping-label "Shipping label" code '["shipping"]' pr-ship
  LABEL_ID=$LAST_ID
  mkdir -p "$SEED/definitions/pools" "$SEED/definitions/queues" "$SEED/definitions/lanes" \
    "$SEED/definitions/workflows/fake-job"
  cat >"$SEED/definitions/pools/pools.toml" <<'TOML'
schema = 1

[[pool]]
name = "jobs"
kind = "rw"

[[pool]]
name = "merge"
kind = "mutex"
TOML
  cat >"$SEED/definitions/queues/queues.toml" <<'TOML'
schema = 1

[[queue]]
name = "fixes"
item = { test = { type = "text" } }
max_attempts = 2
unattended = false
TOML
  printf '%s' "$LANE_TABLE" >"$SEED/definitions/lanes/lanes.toml"
  cat >"$SEED/definitions/workflows/fake-job/workflow.toml" <<'TOML'
schema = 1
name = "fake job"
description = "A job that waits while its goal is in the hold file and fails when the fail file says so"
start = "work"

[inputs]
goal = { type = "text", from = "task.goal" }

[nodes.work]
kind = "program"
purpose = "Hold, then pass or fail"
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
needs = ["merge"]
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
  write_job "$SEED" fake-job fake-job
  # The fix job's goal is the fix's own `test` text, which the lane passes as the input `failing`.
  write_flow "$SEED" fix-release "fix release" fix-release 'failing = { type = "text", from = "literal:none" }' '' \
    'json.load(state_file).get("inputs", {}).get("failing", "")'
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the storefront project"
  mkdir -p "$(dirname "$BARE")"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
}

# hold <token> [goal...]: the job of workflow <token> holds ("*" with no goal). release <token> lets it go.
hold() {
  local token=$1
  shift
  # Written aside and renamed, so a job never reads the file empty halfway through a rewrite.
  if [ "$#" = 0 ]; then
    printf '*\n' >"$SCRATCH/.hold-$token"
  else
    printf '%s\n' "$@" >"$SCRATCH/.hold-$token"
  fi
  mv -f "$SCRATCH/.hold-$token" "$SCRATCH/hold-$token"
}
release() { rm -f "$SCRATCH/hold-$1"; }

# The goals of the five code tasks, their ids, and the ones still held in the hold file of the task job.
ALL_GOALS=("Cart totals" "Search index" "Billing page" "Tax rounding" "Shipping label")
HELD_GOALS=("${ALL_GOALS[@]}")
declare -A ID_OF
# release_goal <goal>: lets the job of that task end.
release_goal() {
  local kept=() goal
  for goal in "${HELD_GOALS[@]}"; do
    [ "$goal" = "$1" ] || kept+=("$goal")
  done
  HELD_GOALS=("${kept[@]}")
  if [ "${#HELD_GOALS[@]}" = 0 ]; then
    release fake-job
  else
    hold fake-job "${HELD_GOALS[@]}"
  fi
}
# running_goals: the goals of the lanes that run a task job now, one a line.
running_goals() { jq_get '"\n".join(l["goal"] for l in L.values() if l["workflow"] == "fake job")'; }

# ---------------------------------------------------------------------------------------------
step "setup: the code repository, the project as a repository, added in a window; four code tasks started; a free fix pushed"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-98.json"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$HOME/.gitconfig"
git init -q -b main "$CODE"
printf '# storefront\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
build_seed
ID_OF=(["Cart totals"]=$CART_ID ["Search index"]=$SEARCH_ID ["Billing page"]=$BILLING_ID ["Tax rounding"]=$TAX_ID ["Shipping label"]=$LABEL_ID)
# A `bwrap` that always fails makes the engine run program nodes under the audit hook alone (see
# scenario 51), which these jobs need inside the smoke sandbox.
mkdir -p "$RUN/no-bwrap"
printf '#!/bin/sh\necho "bwrap is not available in this scenario" >&2\nexit 1\n' >"$RUN/no-bwrap/bwrap"
chmod +x "$RUN/no-bwrap/bwrap"
export PATH="$RUN/no-bwrap:$PATH"
cat >"$SETTINGS_FILE" <<'JSON'
{
  "base_keymap": "Emacs",
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": true },
  "work": {
    "repositories": [
      { "name": "storefront", "path": "~/src/storefront", "deployments": true, "merge_is_ship": true, "branch_template": "{slug}" }
    ]
  },
  "lanes": { "reevaluate_interval": 2, "on_interruption": "ask" },
  "queues": { "links": true },
  "workflows": { "programs": { "unsandboxed": "allow" } }
}
JSON
hold fake-job "${ALL_GOALS[@]}"
hold fix-release
launch_drawn
focus_center
wkeys g a
choose "$BARE"
poll 90 "the clone in $PROJ" test -d "$PROJ/repository/.git"
poll 30 "the project list" test -s "$HOME/.local/state/bongos/project-repositories.toml"
wait_listed Storefront
# The last task is left unstarted: a before link holds only a task no one started yet (stage c), and
# the picker takes started tasks first, so no lane takes it before then.
for goal in "${ALL_GOALS[@]:0:4}"; do
  start_task "$(printf '%s' "$goal" | tr 'A-Z' 'a-z')" "${ID_OF[$goal]}"
done
say "smoke: project storefront added from $BARE; four code tasks started, Shipping label left unstarted"
host_mode_is "$PROJ" window || fail "the window is not the writer in window mode: $(cat "$PROJ/state/host.json")"
push_fix free-fix
FREE_REF=$LAST_REF
cli_ok queue list --json
jq_true 'd["schema"] == "queue-items 1" and Q[A[0]]["state"] == "open" and Q[A[0]]["before"] == [] and Q[A[0]]["after"] == []' "$FREE_REF" ||
  fail "the free fix is not an open item with no links: $(cat "$CLI_OUT")"
quit_app
say "smoke: $FREE_REF pushed with no links in window mode; the window is quit"

# ---------------------------------------------------------------------------------------------
step "a: a free fix is taken before the tasks: of three lanes one runs the fix, two run tasks"
lanes_started() { cliq lanes start; }
poll 90 "lanes start to be taken" lanes_started || fail "lanes start: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
say "smoke: lanes start: $(cat "$CLI_OUT")"
host_mode_is "$PROJ" host || fail "host.json does not say host: $(cat "$PROJ/state/host.json")"
HOST_PID=$(host_json "$PROJ" pid)
poll 120 "the free fix to be claimed by a lane" item_is "$FREE_REF" claimed || fail "$FREE_REF is not claimed: $(cat "$CLI_OUT")"
poll 90 "one lane on the fix and two on tasks" st_true 'sum(1 for l in L.values() if l["workflow"] == "fix release") == 1 and sum(1 for l in L.values() if l["workflow"] == "fake job") == 2' ||
  fail "the lanes do not show one fix and two tasks: $(cat "$CLI_OUT")"
say "smoke: $FREE_REF taken before the tasks: $(jq_get 'json.dumps({i: [l["workflow"], l["goal"]] for i, l in L.items()})')"
release fix-release
poll 90 "the free fix to be done" item_is "$FREE_REF" done || fail "$FREE_REF is not done: $(cat "$CLI_OUT")"
poll 90 "all three lanes to run a task" lanes_with "fake job" 3 || fail "the lanes do not all run a task: $(cat "$CLI_OUT")"
say "smoke: $FREE_REF done; the lanes run $(running_goals | tr '\n' ',')"

# ---------------------------------------------------------------------------------------------
step "b: an after fix waits for its predecessor, shows the link and its reason, and runs once the predecessor is done"
hold fix-release
push_fix pred-fix
PRED_REF=$LAST_REF
push_fix succ-fix --after "$PRED_REF"
SUCC_REF=$LAST_REF
cli_ok queue list --json
jq_true 'len(Q[A[0]]["after"]) == 1 and Q[A[0]]["after"][0]["kind"] == "item" and Q[A[0]]["state"] == "open" and Q[A[1]]["after"] == []' "$SUCC_REF" "$PRED_REF" ||
  fail "$SUCC_REF does not show one item link after $PRED_REF: $(cat "$CLI_OUT")"
jq_true 'any("after" in w for w in Q[A[0]].get("waits", []))' "$SUCC_REF" ||
  fail "$SUCC_REF shows no reason for waiting in queue list --json: $(cat "$CLI_OUT")"
say "smoke: $SUCC_REF is linked after $PRED_REF; reasons: $(jq_get 'json.dumps(Q[A[0]].get("waits"))' "$SUCC_REF")"
# Free one lane: it takes the predecessor; the successor stays open while the predecessor runs.
cliq lanes status --json || fail "lanes status: $(cat "$CLI_ERR")"
FIRST_GOAL=$(running_goals | head -n1)
[ -n "$FIRST_GOAL" ] || fail "no lane runs a task: $(cat "$CLI_OUT")"
release_goal "$FIRST_GOAL"
pred_runs_alone() { queue_true 'Q[A[0]]["state"] == "claimed" and Q[A[1]]["state"] == "open"' "$PRED_REF" "$SUCC_REF"; }
poll 90 "the predecessor to run while the successor waits" pred_runs_alone || fail "$PRED_REF does not run alone: $(cat "$CLI_OUT")"
say "smoke: $PRED_REF runs (task $FIRST_GOAL ended) and $SUCC_REF is still open"
release fix-release
poll 90 "the predecessor to be done" item_is "$PRED_REF" done || fail "$PRED_REF is not done: $(cat "$CLI_OUT")"
poll 90 "the successor to be done" item_is "$SUCC_REF" done || fail "$SUCC_REF did not run after its predecessor: $(cat "$CLI_OUT")"
poll 90 "all three lanes to run a task again" lanes_with "fake job" 3 || fail "the lanes do not all run a task: $(cat "$CLI_OUT")"
say "smoke: $SUCC_REF ran after $PRED_REF was done"

# ---------------------------------------------------------------------------------------------
step "e: refused pushes: a link to a missing item and a link cycle exit non-zero with the reason and change nothing"
hold fix-release
cli_ok queue list --json
COUNT_BEFORE=$(jq_get 'len(I)')
cli queue push fixes --field test=orphan-fix --after "fixes#999"
[ "$CLI_CODE" = 1 ] || fail "a push linked after a missing item exited $CLI_CODE: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
grep -q '999' "$CLI_ERR" || fail "the refusal of the missing item does not name it: $(cat "$CLI_ERR")"
say "smoke: push --after fixes#999 refused (exit 1): $(head -n1 "$CLI_ERR")"
push_fix cycle-a
CYCLE_A=$LAST_REF
push_fix cycle-b --after "$CYCLE_A"
CYCLE_B=$LAST_REF
cli queue link "$CYCLE_A" --after "$CYCLE_B"
[ "$CLI_CODE" = 1 ] || fail "a link cycle exited $CLI_CODE: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
[ -s "$CLI_ERR" ] || fail "the link cycle was refused with no reason"
say "smoke: queue link $CYCLE_A --after $CYCLE_B refused (exit 1): $(head -n1 "$CLI_ERR")"
cli_ok queue list --json
jq_true 'Q[A[0]]["after"] == [] and len(I) == int(A[1]) + 2' "$CYCLE_A" "$COUNT_BEFORE" ||
  fail "a refused push or link changed the queue: $(cat "$CLI_OUT")"
cli_ok queue close "$CYCLE_B" --reason "the cycle test is over"
cli_ok queue close "$CYCLE_A" --reason "the cycle test is over"
say "smoke: the two refusals changed nothing; the test items are closed"

# ---------------------------------------------------------------------------------------------
step "c: a before fix holds a task: it is shown held, the task starts only after the fix is done"
cliq lanes status --json || fail "lanes status: $(cat "$CLI_ERR")"
RUNNING=$(running_goals)
HELD_TASK="Shipping label"
if [ "$HELD_TASK" = "$FIRST_GOAL" ] || printf '%s\n' "$RUNNING" | grep -qxF -- "$HELD_TASK"; then
  fail "the unstarted task $HELD_TASK was taken early: running $RUNNING, finished $FIRST_GOAL"
fi
push_fix gate-fix --before "${ID_OF[$HELD_TASK]}"
GATE_REF=$LAST_REF
cli_ok queue list --json
jq_true 'len(Q[A[0]]["before"]) == 1 and Q[A[0]]["before"][0]["kind"] == "task"' "$GATE_REF" ||
  fail "$GATE_REF does not show a task link before it: $(cat "$CLI_OUT")"
jq_true 'len(Q[A[0]].get("holds", [])) >= 1' "$GATE_REF" || fail "$GATE_REF shows no held task in queue list --json: $(cat "$CLI_OUT")"
say "smoke: $GATE_REF holds $HELD_TASK: $(jq_get 'json.dumps(Q[A[0]].get("holds"))' "$GATE_REF")"
cli lanes dry-run
[ "$CLI_CODE" = 0 ] || fail "lanes dry-run exited $CLI_CODE: $(cat "$CLI_ERR")"
say "smoke: lanes dry-run: $(tr '\n' '|' <"$CLI_OUT")"
# Free two lanes: one takes the fix; none takes the held task while the fix is not done.
SECOND_GOAL=$(printf '%s\n' "$RUNNING" | sed -n 1p)
THIRD_GOAL=$(printf '%s\n' "$RUNNING" | sed -n 2p)
release_goal "$SECOND_GOAL"
poll 90 "a lane to take $GATE_REF" item_is "$GATE_REF" claimed || fail "$GATE_REF is not claimed: $(cat "$CLI_OUT")"
release_goal "$THIRD_GOAL"
poll 90 "the job of $THIRD_GOAL to end" st_true 'not any(l["workflow"] == "fake job" and l["goal"] == A[0] for l in L.values())' "$THIRD_GOAL" ||
  fail "the job of $THIRD_GOAL did not end: $(cat "$CLI_OUT")"
# The lanes re-evaluate every 2 seconds; a short settle lets a wrong pick show before the check.
sleep 6
cliq lanes status --json || fail "lanes status: $(cat "$CLI_ERR")"
jq_true 'not any(l["goal"] == A[0] for l in L.values())' "$HELD_TASK" || fail "$HELD_TASK started while $GATE_REF was not done: $(cat "$CLI_OUT")"
item_is "$GATE_REF" claimed || fail "$GATE_REF is not claimed any more: $(cat "$CLI_OUT")"
say "smoke: $HELD_TASK did not start while $GATE_REF ran"
release fix-release
poll 90 "the gate fix to be done" item_is "$GATE_REF" done || fail "$GATE_REF is not done: $(cat "$CLI_OUT")"
poll 90 "the held task to start" lane_runs "$HELD_TASK" || fail "$HELD_TASK did not start after $GATE_REF was done: $(cat "$CLI_OUT")"
say "smoke: $HELD_TASK started after $GATE_REF was done"

# ---------------------------------------------------------------------------------------------
step "d: three fixes over three lanes (fan-out)"
hold fix-release
push_fix fan-a
FAN_A=$LAST_REF
push_fix fan-b
FAN_B=$LAST_REF
push_fix fan-c
FAN_C=$LAST_REF
# Let every task job end: each lane picks, and the three fixes go one to a lane.
release fake-job
HELD_GOALS=()
fan_out() { st_true 'sum(1 for l in L.values() if l["workflow"] == "fix release") == 3' && queue_true 'all(Q[r]["state"] == "claimed" for r in A)' "$FAN_A" "$FAN_B" "$FAN_C"; }
poll 120 "the three fixes to run on three lanes" fan_out || fail "the fixes do not fan out over the lanes: $(cat "$CLI_OUT")"
cliq lanes status --json || fail "lanes status: $(cat "$CLI_ERR")"
say "smoke: three fixes on three lanes: $(jq_get 'json.dumps({i: [l["workflow"], l["goal"]] for i, l in L.items()})')"
release fix-release
for ref in "$FAN_A" "$FAN_B" "$FAN_C"; do
  poll 90 "$ref to be done" item_is "$ref" done || fail "$ref is not done: $(cat "$CLI_OUT")"
done

# ---------------------------------------------------------------------------------------------
step "f: an exhausted fix holds its dependent and notifies; queue close releases the dependent"
hold fix-release bad-fix
printf 'bad-fix\n' >"$SCRATCH/fail-fix-release"
push_fix bad-fix
BAD_REF=$LAST_REF
poll 90 "the bad fix to run" item_is "$BAD_REF" claimed || fail "$BAD_REF is not claimed: $(cat "$CLI_OUT")"
push_fix dependent-fix --after "$BAD_REF"
DEP_REF=$LAST_REF
release fix-release
poll 120 "the bad fix to be exhausted" item_is "$BAD_REF" exhausted || fail "$BAD_REF is not exhausted: $(cat "$CLI_OUT")"
jq_true 'len(Q[A[0]]["failures"]) == 2 and Q[A[0]]["attempts"] == 2' "$BAD_REF" || fail "$BAD_REF does not show two failures: $(cat "$CLI_OUT")"
# A short settle lets a wrong take of the dependent show before the check.
sleep 6
item_is "$DEP_REF" open || fail "$DEP_REF left the open state while $BAD_REF is exhausted: $(cat "$CLI_OUT")"
say "smoke: $BAD_REF is exhausted and $DEP_REF waits: $(jq_get 'json.dumps(Q[A[0]].get("waits"))' "$DEP_REF")"
NOTICE_FILES=$(grep -rls "exhausted its attempts" "$LOGS_DIR" "$DATA_DIR" 2>/dev/null | head -n3 || true)
say "smoke: notice for the exhausted fix in the logs: ${NOTICE_FILES:-not found (no window or desktop in the sandbox)}"
rm -f "$SCRATCH/fail-fix-release"
cli_ok queue close "$BAD_REF" --reason "given up"
poll 90 "the dependent to run once the fix is closed" item_is "$DEP_REF" done || fail "$DEP_REF did not run after $BAD_REF was closed: $(cat "$CLI_OUT")"
item_is "$BAD_REF" closed || fail "$BAD_REF is not closed: $(cat "$CLI_OUT")"
say "smoke: queue close released $DEP_REF"

cli_ok host stop --now
poll 60 "the host to exit" host_gone "$HOST_PID" || fail "the host $HOST_PID did not exit"
cp "$RUN/config-backup/settings-98.json" "$CONFIG_DIR/settings.json"
