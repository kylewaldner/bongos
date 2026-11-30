# Scenario for feature 51-pools-queues-triggers. Sourced by script/bongos/smoke after the base flow
# (the app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Debug builds only.
#
# Setup: `"base_keymap": "Emacs"`, one code repository $HOME/src/storefront in `work.repositories`,
# and two new-format projects built as git repositories and added with `project: add existing` from
# local bare remotes: "storefront" (pools, queues, triggers, a lane table, six fake workflows, eight
# tasks) and "warehouse" (a machine pool and one workflow). Every stage that says "shell" drives the
# `bongos` command line with no display (DISPLAY unset).
# The fake workflows are Python program nodes. Each one waits while the file $SCRATCH/hold-<name>
# lists "*" (everyone) or its task's goal, and answers "fail" (a route to a failure end) while
# $SCRATCH/fail-<name> exists, so a scenario holds a job, lets it end or fails it without a model.
# The scripts only read those files: a program node may not write outside its tree.
# The stages, in order:
#   setup. The project is added from a window (the window is the writer in window mode); five `code`
#      tasks are started (`task: start`); `bongos queue push` reaches the window-mode writer and
#      `queue list --json` shows the item at once; the three documents (`triggers 1`, `queue-items 1`,
#      `pools-status 1`) parse; the second project is added; the window quits and `queue list --json`
#      still answers (read mode) without starting a host.
#   1. A lane table with two `build` lanes holding `jobs` shared, `fixes` pulled before the picker and
#      a `before_job` hook. `bongos lanes start` from a shell with no display starts a host; both
#      lanes run a job; a hook ran through the program hook runner and its working directory and
#      `BONGOS_LANE_DIR_*` values are recorded.
#   2. The timer `nightly-check` (every minute) fires: the release check waits for `jobs` exclusive
#      behind the two running jobs, then both lanes show `waiting` on `jobs` once their jobs end (each
#      had picked its next task before it waited), the check runs, ends failed and the trigger
#      `fixes-on-failure` pushes a `fixes` item; the lanes resume with the tasks they had picked and
#      a lane that already picked keeps its task, so the item stays open while both run; a lane takes
#      it at its next pick, before the last code task.
#   3. The fix job fails twice: the item is `exhausted` with two failures; `bongos queue requeue`
#      reopens it with attempts 0.
#   4. Two checks need `compile` (a slots pool of 1): one runs, the other is first in line; `kill -9`
#      of the running part gives the pool to the waiter within a poll or two.
#   5. The second project declares the machine pool `gpu` of 1 as well: a run in each project; the
#      second waits until the first ends.
#   6. `bongos host stop`; `bongos trigger fire --scheduled` with no host and a slot due starts a host
#      whose start-up sweep fires the slot once; `host stop` again and `bongos trigger fire
#      nightly-check` with no window starts a host and the run.
#   7. The window opens as the writer; finishing the first `feature` task fires nothing, finishing the
#      last starts "build release" once; finishing a task of another kind does not fire it again.
# Where a stage is checked indirectly, each forced by what the build offers today:
# - The memory guard of `compile` is a literal tiny figure: no profile source is registered by the
#   app (only a test can supply a machine profile), so the figure comes from the declaration.
# - "Checks" are workflow nodes naming `compile` in `needs`; the wait text "waiting: compile, place
#   1, held by ..." is drawn only in the run view (no dump), so the scenario reads the same facts
#   (place 1, the holder) from `pool status --json`.
# - Programs run unsandboxed here (the smoke sandbox is itself a sandbox), which a program of a run
#   with no repository refuses, so every trigger action names the repository `storefront` and runs on
#   a run branch of it; lane kinds and triggers are `unattended = false`, because an unattended run
#   never runs a program unsandboxed.
# The scenario leaves the app quit, restores settings.json and never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 51-pools-queues-triggers skipped under BONGOS_STOCK=1: the stock run has no pools"
  return 0
fi

for tool in git python3 find awk; do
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
PROJ2="$PROJECTS/warehouse"
CODE="$HOME/src/storefront"
SEED="$RUN/seed-51"
SEED2="$RUN/seed-51-warehouse"
BARE="$RUN/remote-51/storefront.git"
BARE2="$RUN/remote-51/warehouse.git"
SCRATCH="$RUN/pools-51"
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
CLI_OUT="$RUN/cli-51.out"
CLI_ERR="$RUN/cli-51.err"
CLI_CODE=0

# cli <args>: `bongos --project storefront <args>` with no display; the output goes to $CLI_OUT and
# $CLI_ERR and the exit code to $CLI_CODE. cli2 is the same for the second project.
cli() {
  CLI_CODE=0
  env -u DISPLAY -u WAYLAND_DISPLAY "$BONGOS_CLI" "$@" --project "$PROJ" >"$CLI_OUT" 2>"$CLI_ERR" || CLI_CODE=$?
}
cli2() {
  CLI_CODE=0
  env -u DISPLAY -u WAYLAND_DISPLAY "$BONGOS_CLI" "$@" --project "$PROJ2" >"$CLI_OUT" 2>"$CLI_ERR" || CLI_CODE=$?
}

cli_ok() {
  cli "$@"
  [ "$CLI_CODE" = 0 ] || fail "bongos $* exited $CLI_CODE: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
}
cli2_ok() {
  cli2 "$@"
  [ "$CLI_CODE" = 0 ] || fail "bongos (second project) $* exited $CLI_CODE: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
}

cliq() { cli "$@"; [ "$CLI_CODE" = 0 ]; }
cli2q() { cli2 "$@"; [ "$CLI_CODE" = 0 ]; }

# The last JSON document in $CLI_OUT, read by an expression: `L` the lanes by id, `P` the pools by name,
# `I` the queue items, `T` the triggers by name, `d` the document, `A` the extra arguments.
PYJ='import json, sys
d = json.load(open(sys.argv[1]))
L = {l["id"]: l for l in d.get("lanes", [])}
P = {p["name"]: p for p in d.get("pools", [])}
I = d.get("items", [])
T = {t["name"]: t for t in d.get("triggers", [])}
A = sys.argv[3:]
'
jq_get() { python3 -I -c "$PYJ"'print(eval(sys.argv[2]))' "$CLI_OUT" "$@"; }
jq_true() { python3 -I -c "$PYJ"'sys.exit(0 if eval(sys.argv[2]) else 1)' "$CLI_OUT" "$@" 2>/dev/null; }

# st_true <expr>, pool_true, queue_true, trig_true: run the listing, then test the expression on it.
st_true() { local expr=$1; shift; cliq lanes status --json && jq_true "$expr" "$@"; }
pool_true() { local expr=$1; shift; cliq pool status --json && jq_true "$expr" "$@"; }
queue_true() { local expr=$1; shift; cliq queue list --json && jq_true "$expr" "$@"; }
trig_true() { local expr=$1; shift; cliq trigger list --json && jq_true "$expr" "$@"; }
pool2_true() { local expr=$1; shift; cli2q pool status --json && jq_true "$expr" "$@"; }

now_s() { date +%s.%N; }
since() { awk -v a="$1" -v b="$(now_s)" 'BEGIN { printf "%.1f", b - a }'; }

# The host.json of a project: its mode ("host" or "window") and pid.
host_json() {
  python3 -I - "$1/state/host.json" "$2" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1]))
print(doc.get(sys.argv[2], ""))
PY
}
host_mode_is() { [ -f "$1/state/host.json" ] && [ "$(host_json "$1" mode)" = "$2" ]; }
host_gone() { ! kill -0 "$1" 2>/dev/null; }
engine_hosts() { pgrep -f -- '--engine-host' || true; }

# --- The Work view and the state store (see scenarios 03 and 48) ------------------------------------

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

# start_task <goal text> <task id>: `task: start`, then waits for the worktree in the state store.
start_task() {
  focus_center
  wkeys s
  choose "$1"
  poll 40 "the worktree of $1 in the state store" worktree_in_state "$2" ||
    fail "$1 was not started: no worktree in the state store"
  poll 20 "the worktree directory of $1" test -d "$(worktree_in_state "$2")"
}

# --- The projects as files ---------------------------------------------------------------------

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }

# write_task <seed> <folder under definitions/tasks> <goal> <work kind> <areas toml list> <kind>; the id
# goes to $LAST_ID. A task of kind pr-ship has one todo.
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

# write_job <seed> <folder> <token>: the program of a fake workflow. It holds while hold-<token> lists
# "*" or the task's goal and fails while fail-<token> exists.
write_job() {
  mkdir -p "$1/definitions/workflows/$2"
  cat >"$1/definitions/workflows/$2/job.py" <<PY
import json
import os
import time

control = "$SCRATCH"
token = "$3"


def listed(name):
    try:
        return open(control + "/" + name).read().splitlines()
    except OSError:
        return []


with open(os.environ["BONGOS_STATE"]) as state_file:
    goal = json.load(state_file).get("inputs", {}).get("goal", "")
print("job", token, goal, os.getpid(), flush=True)
while "*" in listed("hold-" + token) or (goal != "" and goal in listed("hold-" + token)):
    time.sleep(0.2)
# A failure is the node's answer "fail", which the workflow routes to a failure end: the run ends
# failed whether or not a person attends it (a program that exits non-zero waits on a person).
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "fail" if os.path.exists(control + "/fail-" + token) else "ok"}, out)
PY
}

# write_flow <seed> <folder> <workflow name> <token> <inputs table lines> <needs line>: a one-node
# workflow around write_job.
write_flow() {
  mkdir -p "$1/definitions/workflows/$2"
  cat >"$1/definitions/workflows/$2/workflow.toml" <<TOML
schema = 1
name = "$3"
description = "A fake workflow that holds while its hold file says so and fails when its fail file exists"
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
  write_job "$1" "$2" "$4"
}

# The lane table: two build lanes holding jobs shared, pulling fixes before the picker, with a hook.
LANE_TABLE='schema = 1
owner = "top"

[[kind]]
name = "build"
count = 2
rules = ["build"]
unattended = false
pulls = [{ queue = "fixes", priority = "before_picker", workflow = "fix release", repo = "storefront", inputs = { failing = "item.test" }, unattended = false }]

[kind.binding]
pools = ["jobs"]
dirs = ["target", "scratch"]

[kind.binding.hooks]
before_job = { run = "lanes/hooks/probe.py", timeout = "2m" }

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
  printf 'schema = 1\nid = "%s"\ntitle = "Storefront"\nrepositories = ["storefront"]\n' "$PROJECT_ID" >"$SEED/definitions/project.toml"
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
  write_task "$SEED" checkout-flow "Checkout flow" feature '[]' other
  CHECKOUT_ID=$LAST_ID
  write_task "$SEED" product-page "Product page" feature '[]' other
  PRODUCT_ID=$LAST_ID
  write_task "$SEED" park-spot "Park spot" park '[]' other
  PARK_ID=$LAST_ID
  mkdir -p "$SEED/definitions/pools" "$SEED/definitions/queues" "$SEED/definitions/triggers" \
    "$SEED/definitions/lanes/hooks" "$SEED/definitions/workflows/fake-job"
  cat >"$SEED/definitions/pools/pools.toml" <<'TOML'
schema = 1

[[pool]]
name = "jobs"
kind = "rw"

[[pool]]
name = "compile"
kind = "slots"
size = 1
guard = { free_memory_gb = 0.001 }
settle_seconds = 0

[[pool]]
name = "merge"
kind = "mutex"

[[pool]]
name = "gpu"
kind = "slots"
scope = "machine"
size = 1
TOML
  cat >"$SEED/definitions/queues/queues.toml" <<'TOML'
schema = 1

[[queue]]
name = "fixes"
item = { test = { type = "text" } }
max_attempts = 2
unattended = false

[[queue]]
name = "notes"
item = { text = { type = "text" } }
TOML
  cat >"$SEED/definitions/triggers/triggers.toml" <<TOML
schema = 1

[[trigger]]
name = "nightly-check"
title = "nightly check"
on = { timer = { every = "1m" } }
action = { workflow = "release check", repo = "storefront" }
unattended = false

[[trigger]]
name = "fixes-on-failure"
on = { run_ended = { workflow = "release check", result = "failed" } }
action = { push = { queue = "fixes", fields = { test = "literal:the release check failed" } } }

[[trigger]]
name = "release-build"
on = { all_done = { work_kind = "feature" } }
action = { workflow = "build release", repo = "storefront" }
unattended = false

[[trigger]]
name = "checkout-seen"
on = { task_done = "$CHECKOUT_ID" }
action = { push = { queue = "fixes", fields = { test = "literal:checkout done" } } }

[[trigger]]
name = "compile-a"
on = { task_done = "$PARK_ID" }
action = { workflow = "compile check", repo = "storefront" }
unattended = false

[[trigger]]
name = "compile-b"
on = { task_done = "$PARK_ID" }
action = { workflow = "compile check", repo = "storefront" }
unattended = false

[[trigger]]
name = "gpu-run"
on = { task_done = "$PARK_ID" }
action = { workflow = "gpu job", repo = "storefront" }
unattended = false
TOML
  printf '%s' "$LANE_TABLE" >"$SEED/definitions/lanes/lanes.toml"
  cat >"$SEED/definitions/lanes/hooks/probe.py" <<'PY'
import json
import os

print(json.dumps({
    "cwd": os.getcwd(),
    "lane": os.environ.get("BONGOS_LANE"),
    "dirs": {key: value for key, value in os.environ.items() if key.startswith("BONGOS_LANE_DIR_")},
}), flush=True)
PY
  # The lane job: the fake job of scenario 48, which also needs the mutex `merge` at its merge node.
  cat >"$SEED/definitions/workflows/fake-job/workflow.toml" <<'TOML'
schema = 1
name = "fake job"
description = "A job that waits while its goal is in the hold file and fails when the fail file exists"
start = "work"

[inputs]
goal = { type = "text", from = "task.goal" }

[nodes.work]
kind = "program"
purpose = "Hold, then pass or fail"
script = "job.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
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
  write_flow "$SEED" fix-release "fix release" fix-release 'failing = { type = "text", from = "literal:none" }' ''
  write_flow "$SEED" release-check "release check" release-check '' 'needs = [{ pool = "jobs", mode = "exclusive" }]'
  write_flow "$SEED" compile-check "compile check" compile-check '' 'needs = ["compile"]'
  write_flow "$SEED" build-release "build release" build-release '' ''
  write_flow "$SEED" gpu-job "gpu job" gpu-storefront '' 'needs = ["gpu"]'
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the storefront project"
  mkdir -p "$(dirname "$BARE")"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
}

build_seed2() {
  rm -rf "$SEED2"
  mkdir -p "$SEED2/definitions"
  git init -q -b main "$SEED2"
  printf '* text=auto\n' >"$SEED2/.gitattributes"
  : >"$SEED2/definitions/plan.md"
  PROJECT2_ID=$(new_id)
  printf 'schema = 1\nid = "%s"\ntitle = "Warehouse"\nrepositories = ["storefront"]\n' "$PROJECT2_ID" >"$SEED2/definitions/project.toml"
  cat >"$SEED2/definitions/task.toml" <<TOML
schema = 1
id = "$PROJECT2_ID"
goal = "Warehouse"
kind = "other"
created = $(iso_now)
TOML
  write_task "$SEED2" park-spot "Park spot" park '[]' other
  PARK2_ID=$LAST_ID
  mkdir -p "$SEED2/definitions/pools" "$SEED2/definitions/triggers"
  cat >"$SEED2/definitions/pools/pools.toml" <<'TOML'
schema = 1

[[pool]]
name = "gpu"
kind = "slots"
scope = "machine"
size = 1
TOML
  cat >"$SEED2/definitions/triggers/triggers.toml" <<TOML
schema = 1

[[trigger]]
name = "gpu-run"
on = { task_done = "$PARK2_ID" }
action = { workflow = "gpu job", repo = "storefront" }
unattended = false
TOML
  write_flow "$SEED2" gpu-job "gpu job" gpu-warehouse '' 'needs = ["gpu"]'
  git -C "$SEED2" add -A
  git -C "$SEED2" "${GIT_ID[@]}" commit -qm "the warehouse project"
  git init -q --bare -b main "$BARE2"
  git -C "$SEED2" push -q "$BARE2" main
}

# hold <token> [goal...]: the job of workflow <token> holds ("*" with no goal). release <token> lets it go.
hold() {
  local token=$1
  shift
  if [ "$#" = 0 ]; then
    printf '*\n' >"$SCRATCH/hold-$token"
  else
    printf '%s\n' "$@" >"$SCRATCH/hold-$token"
  fi
}
release() { rm -f "$SCRATCH/hold-$1"; }

# The run records of a project: the workflow of each, one a line.
run_workflows() {
  python3 -I - "$1/files" <<'PY'
import pathlib, sys, tomllib
for record in sorted(pathlib.Path(sys.argv[1]).rglob("runs/*/run.toml")):
    print(tomllib.loads(record.read_text())["workflow"])
PY
}
runs_of() { run_workflows "$1" | grep -cxF "$2" || true; }

# ---------------------------------------------------------------------------------------------
step "setup: the code repository, the projects as repositories, the first project added in a window"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-51.json"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$HOME/.gitconfig"
git init -q -b main "$CODE"
printf '# storefront\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
build_seed
build_seed2
# The smoke sandbox is itself a bubblewrap sandbox whose /tmp/h is a symlink, so a program node's own
# sandbox cannot see the run's files. A `bwrap` that always fails makes the engine run the node under
# the audit hook alone ("not sandboxed"), which is what these jobs need. A hook is run only with that
# setting on (`workflows.programs.unsandboxed` is "allow"): with it off the hook is refused, so the
# lane job does not start.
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
  "workflows": { "programs": { "unsandboxed": "allow" } }
}
JSON
launch_drawn
focus_center
wkeys g a
choose "$BARE"
poll 90 "the clone in $PROJ" test -d "$PROJ/repository/.git"
poll 30 "the project list" test -s "$HOME/.local/state/bongos/project-repositories.toml"
wait_listed Storefront
# A lane job runs in the task's own tree, so the code tasks are started first (`task: start`).
for pair in "cart totals:$CART_ID" "search index:$SEARCH_ID" "billing page:$BILLING_ID" "tax rounding:$TAX_ID" "shipping label:$LABEL_ID"; do
  start_task "${pair%%:*}" "${pair#*:}"
done
say "smoke: project storefront added from $BARE; five code tasks started"

# The window is the writer in window mode: the three commands reach it.
host_mode_is "$PROJ" window || fail "the window is not the writer in window mode: $(cat "$PROJ/state/host.json")"
cli_ok queue push notes --field text=hello
grep -q 'notes#1' "$CLI_OUT" || fail "queue push said: $(cat "$CLI_OUT")"
cli_ok queue list --json
jq_true 'd["schema"] == "queue-items 1" and len(I) == 1 and I[0]["ref"] == "notes#1" and I[0]["state"] == "open" and I[0]["fields"]["text"] == "hello"' ||
  fail "the pushed item is not in queue list --json at once: $(cat "$CLI_OUT")"
cli_ok trigger list --json
jq_true 'd["schema"] == "triggers 1" and sorted(T) == ["checkout-seen", "compile-a", "compile-b", "fixes-on-failure", "gpu-run", "nightly-check", "release-build"]' ||
  fail "trigger list --json: $(cat "$CLI_OUT")"
cli_ok pool status --json
jq_true 'd["schema"] == "pools-status 1" and sorted(P) == ["compile", "gpu", "jobs", "merge"] and P["compile"]["size"] == 1 and P["jobs"]["kind"] == "rw" and P["gpu"]["scope"] == "machine" and P["merge"]["kind"] == "mutex"' ||
  fail "pool status --json: $(cat "$CLI_OUT")"
[ -z "$(engine_hosts)" ] || fail "an engine host runs while the window is the writer: $(engine_hosts)"
say "smoke: queue push reached the window-mode writer (notes#1 open at once); triggers 1, queue-items 1 and pools-status 1 parse; no engine host started"

focus_center
wkeys g a
choose "$BARE2"
poll 90 "the clone in $PROJ2" test -d "$PROJ2/repository/.git"
wait_listed Warehouse
shot pools-two-projects
quit_app
say "smoke: project warehouse added from $BARE2"

# With no writer the listing runs in the read mode and starts no host.
cli_ok queue list --json
jq_true 'd["schema"] == "queue-items 1" and [i["ref"] for i in I] == ["notes#1"]' || fail "queue list --json with no writer: $(cat "$CLI_OUT") $(cat "$CLI_ERR")"
[ -z "$(engine_hosts)" ] || fail "queue list started an engine host: $(engine_hosts)"
say "smoke: with no window or host, queue list --json answers from the store and starts nothing"

GOALS=("Cart totals" "Search index" "Billing page" "Tax rounding" "Shipping label")

# ---------------------------------------------------------------------------------------------
step "Pools 1: lanes start from a shell with no display; two build lanes run, the hook ran with its directories"
hold fake-job "${GOALS[@]}"
hold fix-release
: >"$SCRATCH/fail-fix-release"
lanes_started() { cliq lanes start; }
poll 90 "lanes start to be taken" lanes_started || fail "lanes start: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
say "smoke: lanes start: $(cat "$CLI_OUT")"
host_mode_is "$PROJ" host || fail "host.json does not say host: $(cat "$PROJ/state/host.json")"
HOST_PID=$(host_json "$PROJ" pid)
poll 90 "both build lanes to run a code job" st_true 'L["build-1"]["state"] == "running" and L["build-2"]["state"] == "running" and L["build-1"]["workflow"] == "fake job" and L["build-2"]["workflow"] == "fake job"' ||
  fail "the build lanes do not run: $(cat "$CLI_OUT") $(cat "$CLI_ERR")"
[ "$(jq_get 'len(L)')" = 2 ] || fail "status does not list two lanes: $(cat "$CLI_OUT")"
GOAL1=$(jq_get 'L["build-1"]["goal"]')
GOAL2=$(jq_get 'L["build-2"]["goal"]')
[ "$GOAL1" != "$GOAL2" ] || fail "both lanes work on $GOAL1"
cli_ok pool status --json
jq_true 'len(P["jobs"]["holds"]) == 2 and all(h["level"] is not None for h in P["jobs"]["holds"])' ||
  fail "the two lane jobs do not both hold jobs: $(cat "$CLI_OUT")"
say "smoke: host pid $HOST_PID; build-1 runs $GOAL1 and build-2 runs $GOAL2, each holding jobs shared"
# The before_job hook ran through the program hook runner; its output is in its log.
hook_log() { find "$LOGS_DIR" "$DATA_DIR" -name 'build-1-before_job.log' 2>/dev/null | head -n1; }
hook_logged() { [ -n "$(hook_log)" ] && grep -q '^{' "$(hook_log)"; }
poll 60 "the before_job hook log of build-1" hook_logged || fail "no hook log: $(find "$LOGS_DIR" -path '*hooks*' | head)"
HOOK_JSON=$(grep -h '^{' "$(hook_log)" | head -n1)
[ -n "$HOOK_JSON" ] || fail "the hook printed no record: $(cat "$(hook_log)")"
printf '%s' "$HOOK_JSON" >"$RUN/hook-51.json"
python3 -I - "$RUN/hook-51.json" <<'PY' || fail "the hook saw other directories than the lane's: $HOOK_JSON"
import json, os, sys
seen = json.load(open(sys.argv[1]))
dirs = seen["dirs"]
assert seen["lane"] == "build-1", seen
assert sorted(dirs) == ["BONGOS_LANE_DIR_SCRATCH", "BONGOS_LANE_DIR_TARGET"], seen
# The working directory is the lane's first named directory (by name), a real directory.
assert os.path.realpath(seen["cwd"]) == os.path.realpath(dirs[min(dirs)]), seen
assert os.path.isdir(seen["cwd"]), seen
PY
say "smoke: before_job hook through the program hook runner: $HOOK_JSON"

# ---------------------------------------------------------------------------------------------
step "Pools 2: the timer fires; the release check waits for jobs exclusive; both lanes wait on jobs after their jobs; the check fails and pushes a fixes item; the lanes keep their picked tasks and a lane takes the item at its next pick"
hold release-check
: >"$SCRATCH/fail-release-check"
# The timer fires within a minute or two; its check asks for jobs exclusive behind the two shared holds.
check_waits() { pool_true 'len(P["jobs"]["waiters"]) >= 1 and len(P["jobs"]["holds"]) == 2'; }
poll 200 "the release check to wait for jobs" check_waits || fail "no release check waits for jobs: $(cat "$CLI_OUT")"
say "smoke: the timer fired; jobs: $(jq_get 'json.dumps([[w["position"], w["holder"], w["need"]] for w in P["jobs"]["waiters"]])')"
# The two running jobs end; each lane wants a next job and waits on jobs; the check holds it.
hold fake-job "${GOALS[@]}"
for goal in "$GOAL1" "$GOAL2"; do
  python3 -I - "$SCRATCH/hold-fake-job" "$goal" <<'PY'
import sys
path, goal = sys.argv[1:]
lines = [line for line in open(path).read().splitlines() if line != goal]
open(path, "w").write("\n".join(lines) + "\n")
PY
done
lanes_wait() { st_true 'L["build-1"]["state"] == "waiting" and L["build-2"]["state"] == "waiting" and "jobs" in (L["build-1"]["reason"] or "") and "jobs" in (L["build-2"]["reason"] or "")'; }
poll 120 "both build lanes to wait on jobs" lanes_wait || fail "the lanes do not wait on jobs: $(cat "$CLI_OUT")"
say "smoke: both lanes waiting after their jobs: build-1 '$(jq_get 'L["build-1"]["reason"]')', build-2 '$(jq_get 'L["build-2"]["reason"]')'"
cli_ok pool status --json
jq_true 'len(P["jobs"]["holds"]) == 1' || fail "jobs is not held by the check alone: $(cat "$CLI_OUT")"
# The check ends and fails; its failure becomes a fixes item.
release release-check
poll 90 "the failed check to push a fixes item" queue_true 'any(i["ref"] == "fixes#1" for i in I)' || fail "no fixes item after the check failed: $(cat "$CLI_OUT")"
rm -f "$SCRATCH/fail-release-check"
# The lanes had picked their next tasks before they waited, so they resume with those and keep them
# (the item does not jump ahead of a pick already made); the item is taken at a lane's next pick,
# before the last code task.
poll 90 "both lanes to resume" st_true 'L["build-1"]["state"] == "running" and L["build-2"]["state"] == "running"' || fail "the lanes did not resume: $(cat "$CLI_OUT")"
queue_true '[i for i in I if i["ref"] == "fixes#1"][0]["state"] == "open"' || fail "the item is not open while both lanes run their picked tasks: $(cat "$CLI_OUT")"
cli_ok lanes status --json
GOAL3=$(jq_get 'L["build-1"]["goal"]')
GOAL4=$(jq_get 'L["build-2"]["goal"]')
say "smoke: the lanes resumed with the tasks they had picked ($GOAL3 and $GOAL4); fixes#1 is open"
LEFT=()
for goal in "${GOALS[@]}"; do
  [ "$goal" = "$GOAL1" ] || [ "$goal" = "$GOAL2" ] || [ "$goal" = "$GOAL3" ] || [ "$goal" = "$GOAL4" ] || LEFT+=("$goal")
done
[ "${#LEFT[@]}" = 1 ] || fail "not one code task left: ${LEFT[*]}"
hold fake-job "${LEFT[@]}"
poll 90 "one lane to take the item" queue_true '[i for i in I if i["ref"] == "fixes#1"][0]["state"] == "claimed"' || fail "the fixes item is not claimed: $(cat "$CLI_OUT")"
item_taken() { st_true '[l["workflow"] for l in L.values()].count("fix release") == 1'; }
poll 60 "exactly one lane to run the fix" item_taken || fail "the lanes do not show one fix job: $(cat "$CLI_OUT")"
FIX_LANE=$(jq_get '[i for i, l in L.items() if l["workflow"] == "fix release"][0]')
say "smoke: the release check failed and pushed fixes#1; $FIX_LANE took it at its next pick, before ${LEFT[0]}: $(jq_get 'json.dumps({i: [l["workflow"], l["goal"]] for i, l in L.items()})')"

# ---------------------------------------------------------------------------------------------
step "Pools 3: the fix job fails twice; the item is exhausted with two failures; requeue reopens it with attempts 0"
release fake-job
release fix-release
poll 120 "the fixes item to be exhausted" queue_true '[i for i in I if i["ref"] == "fixes#1"][0]["state"] == "exhausted"' || fail "the fixes item is not exhausted: $(cat "$CLI_OUT")"
jq_true 'len([i for i in I if i["ref"] == "fixes#1"][0]["failures"]) == 2 and [i for i in I if i["ref"] == "fixes#1"][0]["attempts"] == 2' ||
  fail "the exhausted item does not show two failures: $(cat "$CLI_OUT")"
say "smoke: fixes#1 is exhausted after two failed attempts: $(jq_get 'json.dumps([f["reason"] for i in I if i["ref"] == "fixes#1" for f in i["failures"]])')"
rm -f "$SCRATCH/fail-fix-release"
hold fix-release
cli_ok queue requeue fixes#1
poll 60 "the requeued item to be open or claimed" queue_true '[i for i in I if i["ref"] == "fixes#1"][0]["state"] in ("open", "claimed") and [i for i in I if i["ref"] == "fixes#1"][0]["attempts"] == 0' ||
  fail "requeue did not reopen the item with attempts 0: $(cat "$CLI_OUT")"
say "smoke: bongos queue requeue fixes#1 reopened it with attempts 0"
release fix-release
poll 90 "the requeued item to finish" queue_true '[i for i in I if i["ref"] == "fixes#1"][0]["state"] == "done"' || fail "the requeued item did not finish: $(cat "$CLI_OUT")"

# ---------------------------------------------------------------------------------------------
step "Pools 4: two checks need compile; one runs, the other is first in line; kill -9 of the running part starts the waiter"
hold compile-check
cli_ok trigger fire compile-a
say "smoke: $(cat "$CLI_OUT")"
poll 90 "the first check to hold compile" pool_true 'len(P["compile"]["holds"]) == 1' || fail "no check holds compile: $(cat "$CLI_OUT")"
FIRST_HOLD=$(jq_get 'P["compile"]["holds"][0]["id"]')
FIRST_OWNER=$(jq_get 'P["compile"]["holds"][0]["owner"]')
FIRST_PID=$(jq_get 'P["compile"]["holds"][0]["process"]')
cli_ok trigger fire compile-b
poll 90 "the second check to wait for compile" pool_true 'len(P["compile"]["waiters"]) == 1 and P["compile"]["waiters"][0]["position"] == 1' || fail "no check waits for compile: $(cat "$CLI_OUT")"
say "smoke: compile held by $FIRST_HOLD (pid $FIRST_PID); the waiter: $(jq_get 'json.dumps(P["compile"]["waiters"][0])')"
[ "$FIRST_PID" != None ] && [ "$FIRST_PID" != 0 ] || fail "the hold of compile names no process: $FIRST_PID"
kill -9 "$FIRST_PID"
KILLED_AT=$(now_s)
# The killed node is tried again and queues behind the waiter, so the waiter holds compile and the
# killed run's second try is first in line.
waiter_started() { pool_true 'len(P["compile"]["holds"]) == 1 and P["compile"]["holds"][0]["owner"] != A[0]' "$FIRST_OWNER"; }
poll 60 "the waiting check to start after the kill" waiter_started || fail "the waiter did not start: $(cat "$CLI_OUT")"
TOOK=$(since "$KILLED_AT")
awk -v t="$TOOK" 'BEGIN { exit !(t < 8) }' || fail "the waiter took $TOOK seconds to start after kill -9"
say "smoke: kill -9 of the running part (pid $FIRST_PID): the waiter holds compile after $TOOK seconds"
release compile-check
poll 60 "compile to be free" pool_true 'len(P["compile"]["holds"]) == 0 and len(P["compile"]["waiters"]) == 0' || fail "compile is not free: $(cat "$CLI_OUT")"

# ---------------------------------------------------------------------------------------------
step "Pools 5: a machine pool of 1 shared by two projects: a run in each, the second waits for the first"
hold gpu-storefront
hold gpu-warehouse
cli_ok trigger fire gpu-run
say "smoke: storefront: $(cat "$CLI_OUT")"
poll 90 "the storefront run to hold gpu" pool_true 'P["gpu"]["scope"] == "machine" and len(P["gpu"]["holds"]) == 1' || fail "no run holds gpu: $(cat "$CLI_OUT")"
GPU_HOLDER=$(jq_get 'P["gpu"]["holds"][0]["project"]')
# No host runs the second project: the trigger starts one.
cli2_ok trigger fire gpu-run
say "smoke: warehouse: $(cat "$CLI_OUT")"
host_mode_is "$PROJ2" host || fail "no host runs the warehouse: $(cat "$PROJ2/state/host.json")"
HOST2_PID=$(host_json "$PROJ2" pid)
poll 90 "the warehouse run to wait for gpu" pool2_true 'len(P["gpu"]["waiters"]) == 1 and P["gpu"]["waiters"][0]["project"] != A[0] and P["gpu"]["holds"][0]["project"] == A[0]' "$GPU_HOLDER" ||
  fail "the warehouse run does not wait for gpu: $(cat "$CLI_OUT")"
say "smoke: the warehouse run waits for gpu, held by the storefront run: $(jq_get 'json.dumps(P["gpu"])')"
release gpu-storefront
poll 90 "gpu to pass to the warehouse run" pool2_true 'len(P["gpu"]["holds"]) == 1 and P["gpu"]["holds"][0]["project"] != A[0] and len(P["gpu"]["waiters"]) == 0' "$GPU_HOLDER" ||
  fail "gpu did not pass to the warehouse run: $(cat "$CLI_OUT")"
release gpu-warehouse
poll 60 "gpu to be free" pool2_true 'len(P["gpu"]["holds"]) == 0' || fail "gpu is not free: $(cat "$CLI_OUT")"
say "smoke: gpu passed from the storefront run to the warehouse run and was freed"
cli2_ok host stop --now
poll 60 "the warehouse host to exit" host_gone "$HOST2_PID" || fail "the warehouse host $HOST2_PID did not exit"

# ---------------------------------------------------------------------------------------------
step "Pools 6: host stop; trigger fire --scheduled at a slot and a manual trigger fire with no window start a host and the run"
cli_ok host stop
poll 120 "the host to exit after host stop" host_gone "$HOST_PID" || fail "the host $HOST_PID did not exit after bongos host stop"
[ -z "$(engine_hosts)" ] || fail "an engine host still runs: $(engine_hosts)"
# A slot is due once a minute has passed since the last firing; the call waits until it is due and the
# next one is at least half a minute off, so the start-up sweep and the call meet one slot.
cli_ok trigger list --json
LAST_FIRED=$(jq_get 'T["nightly-check"]["last_fired"]')
[ "$LAST_FIRED" != None ] || fail "the timer never fired: $(cat "$CLI_OUT")"
LAST_EPOCH=$(date -u -d "$LAST_FIRED" +%s)
slot_due() {
  local age=$(( $(date +%s) - LAST_EPOCH ))
  [ "$age" -ge 65 ] && [ "$((age % 60))" -ge 5 ] && [ "$((age % 60))" -le 30 ]
}
poll 200 "a due slot of nightly-check with the next one far off" slot_due || fail "no slot came due"
SCHEDULED_FROM=$(iso_now)
cli trigger fire nightly-check --scheduled
[ "$CLI_CODE" = 0 ] || fail "trigger fire --scheduled exited $CLI_CODE: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
say "smoke: trigger fire --scheduled with no host: $(cat "$CLI_OUT")"
host_mode_is "$PROJ" host || fail "no host started for the scheduled firing: $(cat "$PROJ/state/host.json")"
HOST_PID=$(host_json "$PROJ" pid)
scheduled_once() { trig_true 'sum(1 for h in T["nightly-check"]["history"] if h["firing"] == "scheduled" and h["at"] >= A[0]) == 1' "$SCHEDULED_FROM"; }
poll 60 "the slot to fire once" scheduled_once || fail "the slot did not fire exactly once: $(cat "$CLI_OUT")"
say "smoke: the slot fired once: $(jq_get 'json.dumps([h for h in T["nightly-check"]["history"] if h["at"] >= A[0]], sort_keys=True)' "$SCHEDULED_FROM")"
cli_ok host stop
poll 120 "the host to exit after the second host stop" host_gone "$HOST_PID" || fail "the host $HOST_PID did not exit"
cli trigger fire nightly-check
[ "$CLI_CODE" = 0 ] || fail "trigger fire exited $CLI_CODE: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
grep -q 'firing, run ' "$CLI_OUT" || fail "trigger fire said: $(cat "$CLI_OUT")"
FIRE_SAID=$(head -n1 "$CLI_OUT")
host_mode_is "$PROJ" host || fail "trigger fire started no host: $(cat "$PROJ/state/host.json")"
HOST_PID=$(host_json "$PROJ" pid)
manual_run() { trig_true 'any(h["firing"] == "manual" and h.get("by") == "cli" and h.get("run") for h in T["nightly-check"]["history"])'; }
poll 60 "the manual firing in the history" manual_run || fail "no manual firing in the history: $(cat "$CLI_OUT")"
say "smoke: trigger fire nightly-check with no window started host $HOST_PID and the run: $FIRE_SAID"
cli_ok host stop --now
poll 60 "the host to exit" host_gone "$HOST_PID" || fail "the host $HOST_PID did not exit"

# ---------------------------------------------------------------------------------------------
step "Pools 7: the last feature task done fires all_done once; another task's change does not fire it again"
launch_drawn
focus_center
poll 30 "the window to take the writer" host_mode_is "$PROJ" window || fail "host.json does not say window: $(cat "$PROJ/state/host.json")"
BEFORE_RELEASE=$(runs_of "$PROJ" "build release")
focus_center
wkeys c
choose "Checkout flow"
wait_for_settled
# The extra trigger `checkout-seen` fires on this very task change; its history entry shows the
# trigger scheduler has evaluated the change, so the check below cannot pass without the change seen.
checkout_seen() { trig_true 'any(h["firing"] == "event" for h in T["checkout-seen"]["history"])'; }
poll 120 "the triggers to see Checkout flow done" checkout_seen || fail "no trigger saw Checkout flow done: $(cat "$CLI_OUT")"
[ "$(runs_of "$PROJ" "build release")" = "$BEFORE_RELEASE" ] || fail "build release started with a feature task still open"
focus_center
wkeys c
choose "Product page"
release_started() { [ "$(runs_of "$PROJ" "build release")" -gt "$BEFORE_RELEASE" ]; }
poll 90 "build release to start" release_started || fail "build release did not start when the last feature task was done: $(run_workflows "$PROJ" | sort | uniq -c)"
[ "$(runs_of "$PROJ" "build release")" = "$((BEFORE_RELEASE + 1))" ] || fail "build release started more than once"
say "smoke: finishing Product page, the last feature task, started build release once"
focus_center
wkeys c
choose "Park spot"
# compile-a fires on Park spot done; its history entry shows the change was evaluated.
park_seen() { trig_true 'any(h["firing"] == "event" for h in T["compile-a"]["history"])'; }
poll 120 "the triggers to see Park spot done" park_seen || fail "no trigger saw Park spot done: $(cat "$CLI_OUT")"
wait_for_settled
[ "$(runs_of "$PROJ" "build release")" = "$((BEFORE_RELEASE + 1))" ] || fail "build release fired again after another task changed"
cli_ok trigger list --json
jq_true 'sum(1 for h in T["release-build"]["history"] if h["firing"] == "event") == 1' || fail "the history of release-build does not show one firing: $(cat "$CLI_OUT")"
say "smoke: finishing Park spot did not fire release-build again (one run of build release, one event firing)"
quit_app
cp "$RUN/config-backup/settings-51.json" "$CONFIG_DIR/settings.json"
