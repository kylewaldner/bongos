# Scenario for feature 102-task-group-branches. Sourced by script/bongos/smoke after the base flow
# (the app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Debug builds only. Modelled on scenarios 52 and 98.
#
# Setup: `"base_keymap": "Emacs"`, `graph_edits.enabled`, one code repository $HOME/src/storefront
# whose `origin` is a local bare repository (the code remote; it already has a branch `taken-name`),
# and a new-format project "storefront" added with `project: add existing` from a local bare
# remote: four `build` lanes, the group "Search steps" that declares its branch `search-steps`
# (landing direct, a design workflow "plan steps", a finish workflow "finish demo"), two bare
# groups "Own demo" and "Taken name", and fake workflows that are Python program nodes and the
# shipped `merge`, `land-group`, `group-give-back` and `group-finish-guard` nodes. A fake `gh` on
# PATH keeps pull requests in files. `task_groups.branches` is not set: it is on by default. The
# window writes the group records, so every stage that asks a group command runs with no lanes
# host: a window beside a host is its client, does not hold the local project's state and cannot
# yet forward a group record write to the host (a known limitation, in the README); the host
# stages drive the `bongos` command line with no display.
#   1. own branch: `C-c w g B o` on "Own demo" writes its `[group_branch]` table (the name the
#      template gives, landing direct) to master; on "Taken name" it refuses "branch name
#      taken-name is taken" (the real `git ls-remote` of origin) and writes nothing; `C-c w g B p`
#      on "Own demo" says there is no pull request yet.
#   2. design: `lanes start`; the group's design job runs the program "plan steps", which creates
#      eight steps with edges in one graph change; the group branch `search-steps` is on the code
#      remote (it was cut from main); the steps are in master.
#   3. parallel leaves: four lanes run Step one to Step four together (their jobs are held); the
#      four steps that wait on one of them are not started.
#   4. a racing landing: the holds are released at once; Step one, Step three and Step four land
#      on the group branch together by a compare and swap, each by a merge commit; every landed step
#      has `landed` in its result and its file on the group branch; the steps that waited on them
#      (Step five, Step seven, Step eight) run and land too.
#   5. a failed step holds only its dependent: Step two fails; Step six, which comes after it, waits
#      (the dry run says so) and nothing else is held.
#   6. an update: the host stops, the code remote's main moves, `C-c w g B u` asks an update
#      in the window, the host starts and an update job merges main into the group branch with a
#      merge commit on top of the old head (never a rewrite).
#   7. the finish: with the host stopped again, `C-c w g B s` is refused while Step two is open,
#      Step two and Step six are dropped, and it then starts the finish run directly (no
#      dispatcher): the run updates, checks that every step landed, and opens one pull request
#      from `search-steps` into main through the fake gh; the group's result is that pull request.
#   8. host output: the real workflow generator's files for the project's repository name neither
#      the group branch nor a step's goal.
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 102-task-group-branches skipped under BONGOS_STOCK=1: the stock run has no task groups"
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
REPO="$PROJ/repository"
CODE="$HOME/src/storefront"
SEED="$RUN/seed-102"
BARE="$RUN/remote-102/storefront.git"
CODE_BARE="$RUN/remote-102/storefront-code.git"
SCRATCH="$RUN/groups-102"
FAKE_GH_DIR="$RUN/fake-gh-102"
FAKE_GH_LOG="$RUN/fake-gh-102.log"
GROUP_BRANCH=search-steps
GROUP_DIR=definitions/tasks/search-steps
CODE_SLUG=bongos-smoke/storefront
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
STEPS=("Step one" "Step two" "Step three" "Step four" "Step five" "Step six" "Step seven" "Step eight")

# --- Input -----------------------------------------------------------------------------------

wkeys() { act keys ctrl+c w "$@"; }
# The four group commands, under C-c w g B.
bkeys() { act keys ctrl+c w g shift+b "$@"; }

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

# Every work toast is logged at debug by bongos_work::commands; the window's log keeps them, so a
# stage can read what a command said. The directive names the crate: a module directive alone
# does not raise the logger's level. Unset again at the end of the scenario.
export RUST_LOG="info,bongos_work=debug"

launch_drawn() {
  launch "$@"
  wait_for_window
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

# --- The command line, with no display -------------------------------------------------------------

BONGOS_CLI=${BONGOS_CLI:-$(dirname "$BONGOS_BIN")/cli}
HEADLESS="$(dirname "$BONGOS_BIN")/bongos-headless"
CLI_OUT="$RUN/cli-102.out"
CLI_ERR="$RUN/cli-102.err"
CLI_CODE=0

cli() {
  CLI_CODE=0
  env -u DISPLAY -u WAYLAND_DISPLAY "$BONGOS_CLI" "$@" --project "$PROJ" >"$CLI_OUT" 2>"$CLI_ERR" || CLI_CODE=$?
}

cli_ok() {
  cli "$@"
  [ "$CLI_CODE" = 0 ] || fail "bongos $* exited $CLI_CODE: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
}

cliq() { cli "$@"; [ "$CLI_CODE" = 0 ]; }

# The last JSON document in $CLI_OUT, read by an expression: `L` the lanes by id, `d` the document,
# `A` the extra arguments.
PYJ='import json, sys
d = json.load(open(sys.argv[1]))
L = {l["id"]: l for l in d.get("lanes", [])}
A = sys.argv[3:]
'
jq_get() { python3 -I -c "$PYJ"'print(eval(sys.argv[2]))' "$CLI_OUT" "$@"; }
jq_true() { python3 -I -c "$PYJ"'sys.exit(0 if eval(sys.argv[2]) else 1)' "$CLI_OUT" "$@" 2>/dev/null; }
st_true() { local expr=$1; shift; cliq lanes status --json && jq_true "$expr" "$@"; }

HOST_FILE="$PROJ/state/host.json"
host_json() {
  python3 -I - "$HOST_FILE" "$1" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1]))
print(doc.get(sys.argv[2], ""))
PY
}
host_mode_is() { [ -f "$HOST_FILE" ] && [ "$(host_json mode)" = "$1" ]; }
pid_is_gone() { ! kill -0 "$1" 2>/dev/null; }
lanes_started() { cliq lanes start; }

start_host() {
  poll 90 "lanes start to be taken" lanes_started || fail "lanes start: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
  host_mode_is host || fail "host.json does not say host: $(cat "$HOST_FILE")"
  HOST_PID=$(host_json pid)
}

stop_host() {
  cli_ok host stop --now
  poll 60 "the host to exit" pid_is_gone "$HOST_PID" || fail "the host $HOST_PID did not exit"
}

# --- The Work view (see scenarios 03 and 48) ----------------------------------------------------------

VIEW_FILE="$LOGS_DIR/work-view.txt"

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

# --- What the toasts said (the commands log each one) -------------------------------------------------

LOG_FILE="$HOME/$BONGOS_LOG_PATH"
toast_said() { grep -qF -- "work toast: $1" "$LOG_FILE"; }
toast_count() { grep -cF -- "work toast: $1" "$LOG_FILE" || true; }

# The dry run and the lanes, as one text, for a failure message.
lanes_text() {
  cli lanes dry-run
  cat "$CLI_OUT" "$CLI_ERR"
  cli lanes dry-run --json
  head -c 6000 "$CLI_OUT"
  cli lanes status --json
  jq_get '"; ".join(str(l["id"]) + " " + str(l["state"]) + " " + str(l["goal"]) + " " + str(l["workflow"]) + " " + str(l["reason"]) for l in L.values())' 2>/dev/null || true
}

# --- Starting a step (as scenario 67): a lane runs a step only in the tree a person started ------------

STATE_DB="$PROJ/state/state.db"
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

# start_step <goal>: `task: start` on the step, then waits for its worktree, cut from the group branch.
start_step() {
  local id
  id=$(step_id "$1")
  focus_center
  wkeys s
  choose "Search steps / $1"
  poll 60 "the worktree of $1 in the state store" worktree_in_state "$id" || fail "$1 was not started: no worktree in the state store: $(grep -F 'work toast' "$LOG_FILE" | tail -n3)"
  poll 20 "the worktree directory of $1" test -d "$(worktree_in_state "$id")"
}

# --- The project as files ----------------------------------------------------------------------

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }
slug_of() { printf '%s' "$1" | tr 'A-Z ' 'a-z-'; }

# write_bare_group <folder> <goal>: a group with one child no lane takes (its work kind is docs, and the
# lane rule asks for code); the id goes to $LAST_ID.
write_bare_group() {
  local dir="$SEED/definitions/tasks/$1"
  LAST_ID=$(new_id)
  mkdir -p "$dir/tasks/only-step"
  cat >"$dir/task.toml" <<TOML
schema = 1
id = "$LAST_ID"
goal = "$2"
kind = "other"
work_kind = "docs"
created = $(iso_now)
TOML
  cat >"$dir/tasks/only-step/task.toml" <<TOML
schema = 1
id = "$(new_id)"
goal = "Only step"
kind = "pr-ship"
work_kind = "docs"
created = $(iso_now)

[[todos]]
name = "write"
TOML
}

LANE_TABLE='schema = 1
owner = "self"

[[kind]]
name = "build"
count = 4
areas = false
unattended = false
rules = ["build"]

[rules.build]
work_kind = "code"
state = ["ready", "in-progress"]
workflow = "fake step"
'

# The graph edit of "plan steps": eight steps under the group. Step five comes after Step one, Step
# six after Step two, Step seven after Step five and Step eight after Step three.
design_ops() {
  python3 -I - "$1" <<'PY'
import json, sys
names = ["one", "two", "three", "four", "five", "six", "seven", "eight"]
ops = [{"op": "create", "ref": f"s{i}", "parent": sys.argv[1], "goal": f"Step {name}", "work_kind": "code",
        "size": 2, "todos": [{"name": "implement"}]} for i, name in enumerate(names, 1)]
for later, earlier in ((5, 1), (6, 2), (7, 5), (8, 3)):
    ops.append({"op": "add_edge", "from": f"@s{later}", "to": f"@s{earlier}", "kind": "after"})
print(json.dumps({"ops": ops}))
PY
}

build_seed() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions/lanes" "$SEED/definitions/workflows/plan-steps" \
    "$SEED/definitions/workflows/fake-step" "$SEED/definitions/workflows/finish-demo" "$SCRATCH"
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
  GROUP_ID=$(new_id)
  mkdir -p "$SEED/$GROUP_DIR"
  cat >"$SEED/$GROUP_DIR/task.toml" <<TOML
schema = 1
id = "$GROUP_ID"
goal = "Search steps"
kind = "other"
work_kind = "code"
created = $(iso_now)

[group_branch]
name = "$GROUP_BRANCH"
landing = "direct"
landing_retries = 8
update_when_behind = false
design_workflow = "plan steps"
finish_workflow = "finish demo"
TOML
  write_bare_group own-demo "Own demo"
  OWN_ID=$LAST_ID
  write_bare_group taken-name "Taken name"
  TAKEN_ID=$LAST_ID
  printf '%s' "$LANE_TABLE" >"$SEED/definitions/lanes/lanes.toml"

  # The design: a program node returns the graph edit, then the run's branch goes back.
  cat >"$SEED/definitions/workflows/plan-steps/workflow.toml" <<'TOML'
schema = 1
name = "plan steps"
description = "Creates the steps of a group in one graph change and gives the run back to the group branch"
start = "edit"

[graph_edits]
scope = "own-subtree"

[inputs]
group_branch = { type = "text", from = "task.group_branch.name" }

[nodes.edit]
kind = "program"
purpose = "Return the graph edit"
script = "edit.py"
language = "python"
permissions = { commands = ["git"], network = [], mcp = [] }
output = { edit = { type = "graph_edits" } }
routes = [{ to = "give_back" }]

[nodes.give_back]
kind = "program"
purpose = "Land the run on the group branch"
use = "group-give-back"
output = { result = { type = "choice", values = ["given-back", "up-to-date"] }, commit = { type = "text", optional = true } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
TOML
  # The design's documents are committed in the run's tree, which the give back lands on the group
  # branch (a run that changed nothing in its tree fails as no progress).
  cat >"$SEED/definitions/workflows/plan-steps/edit.py" <<PY
import json
import os
import subprocess

os.makedirs("design", exist_ok=True)
with open("design/search-steps.md", "w") as note:
    note.write("# Search steps\n\nEight steps, four of them in parallel.\n")
for args in (["add", "design"], ["-c", "user.name=bongos", "-c", "user.email=bongos@example.invalid",
                                 "commit", "-qm", "the design of the search steps"]):
    subprocess.run(["git"] + args, capture_output=True)
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"edit": $(design_ops "$GROUP_ID")}, out)
PY

  # A step: it holds while its goal is in $SCRATCH/hold, fails when its goal is in $SCRATCH/fail,
  # commits one file of its own, brings the run into the task branch and lands it on the group branch.
  cat >"$SEED/definitions/workflows/fake-step/workflow.toml" <<'TOML'
schema = 1
name = "fake step"
description = "A step that holds, fails or commits a file and lands it on its group branch"
start = "work"

[inputs]
goal = { type = "text", from = "task.goal" }
group_branch = { type = "text", from = "task.group_branch.name", required = false }
group_landing_retries = { type = "text", from = "task.group_branch.landing_retries", required = false }

[nodes.work]
kind = "program"
purpose = "Hold, then commit a file or fail"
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
  { when = { result = "merged" }, to = "land" },
  { when = { result = "conflict" }, to = "stuck" },
]

[nodes.land]
kind = "program"
purpose = "Land the task branch on the group branch"
use = "land-group"
output = { result = { type = "choice", values = ["landed", "conflict"] }, group_branch = { type = "text" }, commit = { type = "text", optional = true } }
routes = [
  { when = { result = "landed" }, to = "done" },
  { when = { result = "conflict" }, to = "stuck" },
]

[ends.done]
kind = "success"

[ends.broken]
kind = "failure"
reason = "told to fail"

[ends.stuck]
kind = "failure"
reason = "merge conflict needs a hand"
TOML
  cat >"$SEED/definitions/workflows/fake-step/job.py" <<PY
import json
import os
import re
import subprocess
import time

control = "$SCRATCH"


def listed(name):
    try:
        return open(control + "/" + name).read().splitlines()
    except OSError:
        return []


with open(os.environ["BONGOS_STATE"]) as state_file:
    goal = json.load(state_file).get("inputs", {}).get("goal", "")
print("step", goal, os.getpid(), flush=True)
while "*" in listed("hold") or goal in listed("hold"):
    time.sleep(0.2)
failed = goal in listed("fail")
if not failed:
    slug = re.sub(r"[^a-z0-9]+", "-", goal.lower()).strip("-")
    os.makedirs("steps", exist_ok=True)
    with open("steps/" + slug + ".txt", "w") as out:
        out.write(goal + "\n")
    for args in (["add", "steps"], ["-c", "user.name=bongos", "-c", "user.email=bongos@example.invalid",
                                    "commit", "-qm", goal]):
        subprocess.run(["git"] + args, capture_output=True)
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "fail" if failed else "ok"}, out)
PY

  # The finish: the shipped one's update, give back, guard and publish, without the CI wait and the
  # merge, which the fake gh has no checks for.
  cat >"$SEED/definitions/workflows/finish-demo/workflow.toml" <<TOML
schema = 1
name = "finish demo"
description = "Updates the group branch, checks every step landed and opens one pull request"
start = "update"

[inputs]
group_branch = { type = "text", from = "task.group_branch.name" }
default_branch = { type = "text", from = "task.group_branch.default_branch", required = false }

[nodes.update]
kind = "program"
purpose = "Merge the default branch into the group branch on the remote"
use = "group-update"
output = { result = { type = "choice", values = ["up-to-date", "merged", "conflict", "halted"] }, oid = { type = "text", optional = true }, files = { type = "list", of = "path", optional = true }, message = { type = "text", optional = true } }
routes = [
  { when = { result = "conflict" }, to = "stuck" },
  { when = { result = "halted" }, to = "stuck" },
  { default = true, to = "give_back" },
]

[nodes.give_back]
kind = "program"
purpose = "Land this run's branch on the group branch"
use = "group-give-back"
output = { result = { type = "choice", values = ["given-back", "up-to-date"] }, commit = { type = "text", optional = true } }
routes = [{ to = "guard" }]

[nodes.guard]
kind = "program"
purpose = "Check that every step of the group landed in the group branch"
use = "group-finish-guard"
retries = 0
output = { result = { type = "choice", values = ["passed"] }, head = { type = "text" } }
routes = [{ to = "publish" }]

[nodes.publish]
kind = "program"
purpose = "Make sure the group branch has an open pull request into the default branch"
use = "publish"
with = { group_finish = true, repo = "$CODE_SLUG" }
output = { pr = { type = "text", outcome = "pr" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"

[ends.stuck]
kind = "failure"
reason = "the group branch could not be brought up to date"
TOML
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the storefront project"
  mkdir -p "$(dirname "$BARE")"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
}

# set_hold [goals...]: the steps that hold ("*" holds every one). set_fail [goals...]: the steps that fail.
# Written aside and renamed, so a job never reads a file empty halfway through a rewrite.
set_list() {
  local name=$1
  shift
  if [ "$#" = 0 ]; then
    : >"$SCRATCH/.$name"
  else
    printf '%s\n' "$@" >"$SCRATCH/.$name"
  fi
  mv -f "$SCRATCH/.$name" "$SCRATCH/$name"
}
set_hold() { set_list hold "$@"; }
set_fail() { set_list fail "$@"; }

# --- The code remote -----------------------------------------------------------------------------

branch_has() { git -C "$CODE_BARE" cat-file -e "$GROUP_BRANCH:$1" 2>/dev/null; }
branch_lacks() { ! branch_has "$1"; }
branch_head() { git -C "$CODE_BARE" rev-parse "refs/heads/$GROUP_BRANCH"; }
branch_is_on_remote() { git -C "$CODE_BARE" rev-parse -q --verify "refs/heads/$GROUP_BRANCH" >/dev/null; }
# Whether the group branch holds the file of every step in the argument list.
branch_holds_steps() {
  local goal
  for goal in "$@"; do
    branch_has "steps/$(slug_of "$goal").txt" || return 1
  done
}

# --- The project's master --------------------------------------------------------------------------

task_toml() { git -C "$REPO" show "main:$1/task.toml" 2>/dev/null; }
step_dir() { printf '%s/tasks/%s' "$GROUP_DIR" "$(slug_of "$1")"; }
step_toml() { task_toml "$(step_dir "$1")"; }
step_id() { step_toml "$1" | sed -n 's/^id = "\(.*\)"$/\1/p' | head -n1; }
steps_in_master() { git -C "$REPO" ls-tree -r --name-only main "$GROUP_DIR/tasks" 2>/dev/null | grep -c 'task.toml$' || true; }
eight_steps() { [ "$(steps_in_master)" = 8 ]; }
# The task's own state (its branch, result and status), kept in the state store.
step_state() {
  python3 -I - "$STATE_DB" "$(step_id "$1")" <<'PY'
import sqlite3, sys
db = sqlite3.connect("file:" + sys.argv[1] + "?mode=ro", uri=True)
row = db.execute("select state_toml from tasks where id = ?", (sys.argv[2],)).fetchone()
print(row[0] if row else "")
PY
}
step_landed() { step_state "$1" | grep -q '^\[result.landed\]'; }
all_landed() {
  local goal
  for goal in "$@"; do
    step_landed "$goal" || return 1
  done
}

# ---------------------------------------------------------------------------------------------
step "setup: the code repository with a remote, the project as a repository, added in a window"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-102.json"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$HOME/.gitconfig"
mkdir -p "$(dirname "$CODE_BARE")"
git init -q --bare -b main "$CODE_BARE"
git init -q -b main "$CODE"
printf '# storefront\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
git -C "$CODE" remote add origin "$CODE_BARE"
git -C "$CODE" push -q origin main
git -C "$CODE" push -q origin main:refs/heads/taken-name
git -C "$CODE" fetch -q origin
git -C "$CODE" remote set-head origin main
build_seed
# The smoke sandbox is itself a bubblewrap sandbox: a `bwrap` that always fails makes the engine run a
# program node under the audit hook alone (see scenario 48).
mkdir -p "$RUN/no-bwrap-102"
printf '#!/bin/sh\necho "bwrap is not available in this scenario" >&2\nexit 1\n' >"$RUN/no-bwrap-102/bwrap"
chmod +x "$RUN/no-bwrap-102/bwrap"
# The fake gh keeps pull requests in files, one each (scenario 65's pull request commands).
mkdir -p "$FAKE_GH_DIR"
: >"$FAKE_GH_LOG"
cat >"$FAKE_GH_DIR/gh" <<'PY'
#!/usr/bin/env python3
import json, os, sys
args = sys.argv[1:]
LOG = "@FAKE_GH_LOG@"
with open(LOG, "a") as log:
    log.write(" ".join(args) + "\n")
def flag(name):
    return args[args.index(name) + 1] if name in args else ""
if args[:1] == ["pr"] and len(args) > 1:
    prs = LOG + ".prs"
    os.makedirs(prs, exist_ok=True)
    def stored():
        return [json.load(open(os.path.join(prs, name))) for name in sorted(os.listdir(prs))]
    def save(pr):
        with open(os.path.join(prs, "%d.json" % pr["number"]), "w") as out:
            json.dump(pr, out)
    def find(target):
        number = target.rstrip("/").rsplit("/", 1)[-1]
        found = [pr for pr in stored() if str(pr["number"]) == number]
        if not found:
            sys.stderr.write("GraphQL: Could not resolve to a PullRequest (HTTP 404)\n")
            sys.exit(1)
        return found[0]
    if args[1] == "list":
        print(json.dumps([pr for pr in stored() if pr["repo"] == flag("--repo") and pr["headRefName"] == flag("--head")][:1]))
    elif args[1] == "create":
        number = len(stored()) + 1
        pr = {"number": number, "url": "https://github.com/%s/pull/%d" % (flag("--repo"), number), "state": "OPEN",
              "headRefName": flag("--head"), "baseRefName": flag("--base"), "repo": flag("--repo"), "title": flag("--title")}
        save(pr)
        print(pr["url"])
    elif args[1] == "view":
        print(json.dumps(find(args[2])))
    elif args[1] == "checks":
        find(args[2])
        print(json.dumps([{"bucket": "pass", "name": "ci"}]))
    elif args[1] == "merge":
        pr = find(args[2])
        pr["state"] = "MERGED"
        save(pr)
    else:
        sys.stderr.write("fake gh: not scripted: " + " ".join(args) + "\n")
        sys.exit(1)
elif args[:2] == ["repo", "view"]:
    print(json.dumps({"defaultBranchRef": {"name": "main"}}))
else:
    sys.stderr.write("fake gh: not scripted: " + " ".join(args) + "\n")
    sys.exit(1)
PY
sed -i "s|@FAKE_GH_LOG@|$FAKE_GH_LOG|" "$FAKE_GH_DIR/gh"
chmod +x "$FAKE_GH_DIR/gh"
# The agent CLI of the shipped update workflow's conflict node: a version and every flag it checks for
# (the update here merges clean, so no agent ever runs).
mkdir -p "$RUN/fake-claude-102"
cat >"$RUN/fake-claude-102/claude" <<'SH'
#!/bin/sh
case "$1" in
  --version) echo "2.1.400 (Claude Code)" ;;
  --help)
    for flag in --print --output-format --verbose --model --permission-mode --allowedTools \
      --max-turns --json-schema --append-system-prompt-file --session-id --resume --disallowedTools \
      --max-budget-usd --settings --mcp-config; do
      echo "  $flag <value>  a flag"
    done ;;
  *) exit 1 ;;
esac
SH
chmod +x "$RUN/fake-claude-102/claude"
export PATH="$RUN/no-bwrap-102:$RUN/fake-claude-102:$FAKE_GH_DIR:$PATH"
cat >"$SETTINGS_FILE" <<'JSON'
{
  "base_keymap": "Emacs",
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": true },
  "graph_edits": { "enabled": true },
  "workflows": { "programs": { "unsandboxed": "allow" } },
  "work": {
    "repositories": [
      { "name": "storefront", "path": "~/src/storefront", "deployments": true, "merge_is_ship": true, "branch_template": "{slug}" }
    ]
  },
  "lanes": { "reevaluate_interval": 2, "on_interruption": "ask", "on_last_window_close": "stop" }
}
JSON
set_hold "${STEPS[0]}" "${STEPS[1]}" "${STEPS[2]}" "${STEPS[3]}"
set_fail
launch_drawn
focus_center
wkeys g a
choose "$BARE"
poll 90 "the clone in $PROJ" test -d "$PROJ/repository/.git"
poll 30 "the project list" test -s "$HOME/.local/state/bongos/project-repositories.toml"
wait_listed Storefront
say "smoke: project storefront added from $BARE; the group Search steps declares the branch $GROUP_BRANCH"

# ---------------------------------------------------------------------------------------------
step "own branch: the key gives Own demo its branch, refuses a name the remote has, and says there is no pull request"
focus_center
bkeys o
choose "Own demo"
# The branch name the template gives (the slug) and then the landing mode, both as offered.
act keys Return
act keys Return
own_declared() { task_toml definitions/tasks/own-demo | grep -q '^\[group_branch\]'; }
poll 60 "Own demo's group_branch table in master" own_declared || fail "own branch wrote no table: $(task_toml definitions/tasks/own-demo) $(grep -F 'work toast' "$LOG_FILE" | tail -n3)"
task_toml definitions/tasks/own-demo | grep -qx 'name = "own-demo"' || fail "the branch of Own demo is not own-demo: $(task_toml definitions/tasks/own-demo)"
say "smoke: task: own branch wrote the table of Own demo: $(task_toml definitions/tasks/own-demo | sed -n '/group_branch/,$p' | tr '\n' ' ')"
focus_center
bkeys o
choose "Taken name"
act keys Return
act keys Return
poll 60 "the refusal of a taken name" toast_said "branch name taken-name is taken" || fail "no refusal for a taken name: $(grep -F 'work toast' "$LOG_FILE" | tail -n5)"
! task_toml definitions/tasks/taken-name | grep -q 'group_branch' || fail "the taken name was written: $(task_toml definitions/tasks/taken-name)"
say "smoke: task: own branch on Taken name refused: branch name taken-name is taken (the remote's own branch)"
focus_center
bkeys p
choose "Own demo"
poll 60 "the open pull request message" toast_said "no pull request yet: " || fail "open group pull request said nothing: $(grep -F 'work toast' "$LOG_FILE" | tail -n5)"
say "smoke: task: open group pull request: $(grep -F 'work toast: no pull request yet' "$LOG_FILE" | tail -n1 | sed 's/.*work toast: //')"
quit_app

# ---------------------------------------------------------------------------------------------
step "design: the design job creates eight steps with edges in one change; the group branch is cut from main"
start_host
say "smoke: host pid $HOST_PID"
poll 180 "the design job's eight steps in master" eight_steps || {
  cli lanes dry-run
  fail "the design created no eight steps: $(steps_in_master) in master; dry run: $(cat "$CLI_OUT" "$CLI_ERR"); $(cliq lanes status --json && cat "$CLI_OUT")"
}
# The design's four edges are in master: each later step's `after` names the earlier sibling.
step_after() {
  step_toml "$1" | python3 -I -c 'import sys, tomllib
print(" ".join(sorted(edge.get("task", "") for edge in tomllib.loads(sys.stdin.read()).get("after", []))))'
}
for pair in "Step five:step-one" "Step six:step-two" "Step seven:step-five" "Step eight:step-three"; do
  later=${pair%%:*}
  earlier=${pair#*:}
  [ "$(step_after "$later")" = "$earlier" ] || fail "$later does not come after $earlier in master: after = [$(step_after "$later")]: $(step_toml "$later" | tr '\n' ' ')"
done
say "smoke: the design's edges are in master: Step five after Step one, Step six after Step two, Step seven after Step five, Step eight after Step three"
poll 60 "the group branch on the code remote" branch_is_on_remote || fail "$GROUP_BRANCH is not on the code remote"
design_given_back() { branch_has design/search-steps.md; }
poll 90 "the design's document on the group branch" design_given_back || fail "the design's document did not reach $GROUP_BRANCH: $(git -C "$CODE_BARE" ls-tree -r --name-only "$GROUP_BRANCH" | tr '\n' ' ')"
MAIN_SHA=$(git -C "$CODE_BARE" rev-parse refs/heads/main)
git -C "$CODE_BARE" merge-base --is-ancestor "$MAIN_SHA" "refs/heads/$GROUP_BRANCH" || fail "$GROUP_BRANCH was not cut from main"
say "smoke: eight steps in master, $GROUP_BRANCH on the code remote at $(branch_head | cut -c1-10), cut from main"
for goal in "${STEPS[@]}"; do
  [ -n "$(step_id "$goal")" ] || fail "no id for $goal: $(step_toml "$goal")"
done

# A window beside the running host is its client; it starts the eight steps, each in a worktree cut from
# the group branch as the remote has it.
launch_drawn
focus_center
wait_listed Storefront
# Only the four that wait on nothing: a step that waits on another cannot be started yet.
for goal in "${STEPS[@]:0:4}"; do
  start_step "$goal"
done
quit_app
say "smoke: Step one to Step four are started, each in a tree cut from $GROUP_BRANCH"

# ---------------------------------------------------------------------------------------------
step "parallel leaves: four lanes run Step one to Step four together; the others wait"
four_run() {
  st_true 'sorted(l["goal"] for l in L.values() if l["workflow"] == "fake step") == sorted(A)' "${STEPS[@]:0:4}"
}
poll 180 "four lanes on Step one to Step four" four_run || {
  cli lanes dry-run
  fail "the lanes do not run the four steps: dry run: $(cat "$CLI_OUT" "$CLI_ERR")"
}
say "smoke: four lanes run $(jq_get '", ".join(sorted(l["goal"] for l in L.values() if l["workflow"] == "fake step"))')"
cli lanes dry-run
[ "$CLI_CODE" = 0 ] || fail "lanes dry-run exited $CLI_CODE: $(cat "$CLI_ERR")"
say "smoke: dry run while the four steps run: $(tr '\n' '|' <"$CLI_OUT" | cut -c1-600)"

# ---------------------------------------------------------------------------------------------
step "a racing landing and a failed step: the holds go at once; three steps land on the group branch, Step two fails"
set_fail "Step two"
set_hold
landed_first() { branch_holds_steps "Step one" "Step three" "Step four"; }
poll 180 "Step one, Step three and Step four on the group branch" landed_first ||
  fail "the first three steps are not all on $GROUP_BRANCH: $(git -C "$CODE_BARE" ls-tree -r --name-only "$GROUP_BRANCH" | tr '\n' ' ')"
poll 120 "the landed result of the first three steps in master" all_landed "Step one" "Step three" "Step four" ||
  fail "a landed step has no landed in its result: $(step_state "Step one")"
MERGES=$(git -C "$CODE_BARE" log --merges --format=%s "$GROUP_BRANCH" | wc -l)
[ "$MERGES" -ge 3 ] || fail "$GROUP_BRANCH holds $MERGES merge commits for the landings: $(git -C "$CODE_BARE" log --oneline --graph "$GROUP_BRANCH")"
say "smoke: Step one, Step three and Step four landed together on $GROUP_BRANCH ($MERGES merge commits): $(step_state "Step one" | sed -n '/result.landed/,$p' | tr '\n' ' ')"
# A step that waited on a landed step can be started now (a window beside the host is its client).
start_steps() {
  launch_drawn
  focus_center
  wait_listed Storefront
  local goal
  for goal in "$@"; do
    start_step "$goal"
  done
  quit_app
}
start_steps "Step five" "Step eight"
branch_holds_steps_now() { branch_holds_steps "$@"; }
poll 240 "Step five and Step eight on the group branch" branch_holds_steps_now "Step five" "Step eight" ||
  fail "the steps that waited did not land: $(git -C "$CODE_BARE" ls-tree -r --name-only "$GROUP_BRANCH" | tr '\n' ' '): $(lanes_text)"
poll 120 "the landed result of Step five and Step eight in master" all_landed "Step five" "Step eight" ||
  fail "a later step has no landed in its result"
start_steps "Step seven"
poll 240 "Step seven on the group branch" branch_holds_steps_now "Step seven" || fail "Step seven did not land"
poll 120 "the landed result of Step seven in master" all_landed "Step seven" || fail "Step seven has no landed in its result"
branch_lacks "steps/step-two.txt" || fail "Step two failed and still has a file on $GROUP_BRANCH"
branch_lacks "steps/step-six.txt" || fail "Step six ran although Step two failed"
say "smoke: Step five, Step seven and Step eight (which waited on landed steps) landed too"
# Step six waits on the failed Step two: a person cannot start it either.
launch_drawn
focus_center
wait_listed Storefront
focus_center
wkeys s
choose "Search steps / Step six"
poll 60 "the refusal to start Step six" toast_said "step-six is Blocked" || fail "Step six was not refused as blocked: $(grep -F 'work toast' "$LOG_FILE" | tail -n3)"
quit_app
say "smoke: task: start on Step six is refused: step-six is Blocked"
step_landed "Step two" && fail "Step two has landed in its result although it failed"
step_landed "Step six" && fail "Step six has landed in its result"
cli lanes dry-run
[ "$CLI_CODE" = 0 ] || fail "lanes dry-run exited $CLI_CODE: $(cat "$CLI_ERR")"
TWO_ID=$(step_id "Step two")
SIX_ID=$(step_id "Step six")
grep -qE "$SIX_ID.*$TWO_ID|$SIX_ID waits" "$CLI_OUT" || fail "the dry run does not say Step six waits on Step two: $(cat "$CLI_OUT")"
say "smoke: Step two failed; Step six alone waits on it: $(grep -F "$SIX_ID" "$CLI_OUT" | head -n1)"
git -C "$CODE_BARE" ls-tree -r --name-only "$GROUP_BRANCH" | grep '^steps/' | sort | tr '\n' ' ' >"$RUN/branch-steps-102.txt"
say "smoke: the group branch holds $(cat "$RUN/branch-steps-102.txt")"
stop_host

# ---------------------------------------------------------------------------------------------
step "an update: a window asks it, the host merges main into the group branch with a merge commit"
UPSTREAM="$RUN/upstream-102"
git clone -q "$CODE_BARE" "$UPSTREAM"
printf 'upstream\n' >"$UPSTREAM/upstream.txt"
git -C "$UPSTREAM" add upstream.txt
git -C "$UPSTREAM" "${GIT_ID[@]}" commit -qm "a change on main"
git -C "$UPSTREAM" push -q origin main
UPSTREAM_SHA=$(git -C "$UPSTREAM" rev-parse HEAD)
OLD_HEAD=$(branch_head)
git -C "$CODE_BARE" merge-base --is-ancestor "$UPSTREAM_SHA" "refs/heads/$GROUP_BRANCH" && fail "the group branch already has the new commit of main"
launch_drawn
focus_center
wait_listed Storefront
focus_center
bkeys u
choose "Search steps"
poll 60 "the update request" toast_said "update requested for the branch of search-steps" || fail "no update request: $(grep -F 'work toast' "$LOG_FILE" | tail -n5)"
quit_app
start_host
updated() { git -C "$CODE_BARE" merge-base --is-ancestor "$UPSTREAM_SHA" "refs/heads/$GROUP_BRANCH"; }
poll 180 "the update job to merge main into $GROUP_BRANCH" updated || fail "main was not merged into $GROUP_BRANCH: $(cat "$CLI_OUT") $(git -C "$CODE_BARE" log --oneline --graph "$GROUP_BRANCH" | head -n12)"
git -C "$CODE_BARE" merge-base --is-ancestor "$OLD_HEAD" "refs/heads/$GROUP_BRANCH" || fail "the update rewrote $GROUP_BRANCH: the old head $OLD_HEAD is gone"
[ "$(git -C "$CODE_BARE" rev-list --parents -n1 "refs/heads/$GROUP_BRANCH" | wc -w)" = 3 ] || fail "the head of $GROUP_BRANCH is not a merge commit"
branch_has upstream.txt || fail "the new file of main is not on $GROUP_BRANCH"
say "smoke: the update merged main ($UPSTREAM_SHA) into $GROUP_BRANCH: head $(branch_head | cut -c1-10) is a merge over the old head $(printf '%s' "$OLD_HEAD" | cut -c1-10)"
# The merge is on the remote before the run's give_back node ends; stopping the host earlier
# leaves the update run open on the group, and the finish would wait on it.
update_ended() { st_true 'not any(l.get("workflow") == "update group branch" for l in L.values())'; }
poll 120 "the update run to end" update_ended || fail "the update run did not end: $(cat "$CLI_OUT")"
stop_host

# ---------------------------------------------------------------------------------------------
step "the finish: refused while a step is open; then, with no dispatcher, it starts directly and opens one pull request"
REFUSED_HEAD=$(branch_head)
launch_drawn
focus_center
wait_listed Storefront
focus_center
bkeys s
choose "Search steps"
poll 60 "the refusal naming an open step" toast_said "step-" || fail "ship group did not name an open step: $(grep -F 'work toast' "$LOG_FILE" | tail -n5)"
grep -E 'work toast: step-[a-z]+ is open$' "$LOG_FILE" >/dev/null || fail "ship group did not say a step is open: $(grep -F 'work toast' "$LOG_FILE" | tail -n5)"
say "smoke: task: ship group refused: $(grep -E 'work toast: step-[a-z]+ is open$' "$LOG_FILE" | tail -n1 | sed 's/.*work toast: //')"
# The pull request watch's sign-in probe (`gh auth status`) may run while the app is open; the
# refused finish itself must neither touch a pull request nor push.
! grep -q '^pr ' "$FAKE_GH_LOG" || fail "the refused finish reached gh: $(grep '^pr ' "$FAKE_GH_LOG")"
[ "$(branch_head)" = "$REFUSED_HEAD" ] || fail "the refused finish moved $GROUP_BRANCH"
for goal in "Step two" "Step six"; do
  focus_center
  palette "task: drop"
  choose "Search steps / $goal"
  wait_for_settled
  cancelled() { step_state "$goal" | grep -q '^status = "cancelled"'; }
  poll 60 "$goal to be cancelled in master" cancelled || fail "$goal was not cancelled: $(step_state "$goal")"
done
say "smoke: Step two and Step six dropped"
focus_center
bkeys s
choose "Search steps"
poll 60 "the finish to start" toast_said "finish started" || fail "ship group did not start the finish: $(grep -F 'work toast' "$LOG_FILE" | tail -n5)"
say "smoke: task: ship group with no dispatcher: finish started"
pr_opened() { [ "$(grep -c '^pr create ' "$FAKE_GH_LOG")" -ge 1 ]; }
poll 180 "the finish run to open the pull request" pr_opened || fail "the finish opened no pull request: gh calls: $(tr '\n' '|' <"$FAKE_GH_LOG") $(grep -F 'work toast' "$LOG_FILE" | tail -n3)"
[ "$(grep -c '^pr create ' "$FAKE_GH_LOG")" = 1 ] || fail "more than one pull request was opened: $(tr '\n' '|' <"$FAKE_GH_LOG")"
grep -q "^pr create --repo $CODE_SLUG --head $GROUP_BRANCH --base main " "$FAKE_GH_LOG" || fail "the pull request is not from $GROUP_BRANCH into main: $(grep '^pr create' "$FAKE_GH_LOG")"
group_state() {
  python3 -I - "$STATE_DB" "$GROUP_ID" <<'PY'
import sqlite3, sys
db = sqlite3.connect("file:" + sys.argv[1] + "?mode=ro", uri=True)
row = db.execute("select state_toml from tasks where id = ?", (sys.argv[2],)).fetchone()
print(row[0] if row else "")
PY
}
group_has_pr() { group_state | grep -q "github.com/$CODE_SLUG/pull/1"; }
poll 90 "the group's result to be the pull request" group_has_pr || fail "the group's result is not the pull request: $(group_state)"
say "smoke: one pull request: $(grep '^pr create' "$FAKE_GH_LOG" | cut -c1-160); the group's result: $(group_state | grep -F 'pull/1' | head -n1)"
quit_app

# ---------------------------------------------------------------------------------------------
step "host output: the real workflow generator's files name neither the group branch nor a step"
GENERATED_DIR="$RUN/generated-102"
rm -rf "$GENERATED_DIR"
mkdir -p "$GENERATED_DIR"
timeout 120 "$HEADLESS" github generate-files "bongos-smoke/storefront" "$GENERATED_DIR" >"$RUN/generated-102.list" </dev/null ||
  fail "the real workflow generator failed"
GENERATED_COUNT=0
LEAK_FILES=("$FAKE_GH_DIR/gh")
while IFS= read -r file; do
  [ -s "$file" ] || fail "a generated workflow file is missing or empty: $file"
  LEAK_FILES+=("$file")
  GENERATED_COUNT=$((GENERATED_COUNT + 1))
done <"$RUN/generated-102.list"
[ "$GENERATED_COUNT" -gt 0 ] || fail "the generator produced no workflow files to search"
LEAKS=$(grep -liF -e "$GROUP_BRANCH" -e "Step one" -e "Search steps" "${LEAK_FILES[@]:1}" 2>/dev/null || true)
[ -z "$LEAKS" ] || fail "the group branch or a step's goal is in a generated workflow file: $LEAKS"
say "smoke: none of the $GENERATED_COUNT generated workflow files names $GROUP_BRANCH, Search steps or a step"
unset RUST_LOG

cp "$RUN/config-backup/settings-102.json" "$CONFIG_DIR/settings.json"
