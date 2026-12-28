# Scenario for feature 66-active-runners-mode. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY,
# the proxy and the helpers of lib.sh. Debug builds only: it reads the chart through
# `runners: dump` (<logs>/runners-<project>.txt). Modelled on scenarios 65 and 89.
#
# Setup: two projects added from local bare repositories. Hosted Demo is handed over to GitHub
# authority by keys (as scenario 65 does) and has one hosted lane kind, one task whose goal starts
# with "Slow" (its hosted job runs until the scenario lets it finish), a fake `gh`, and two workflows,
# "fake job" (the hosted job's) and "local job" (a run that does nothing). Local Only stays under local
# authority and has one task and "local job". `runners.enabled` is not set anywhere: the chart is on by
# default. The local runs are started with `bongos run`, which reaches the window. The settings give
# `project_authority.refresh_interval_seconds` 2, so a read of the remote counts as stale after two
# seconds; the scenario never sleeps for it: it polls the dump with a generous bound as a hang guard.
# The stages:
#   1. `C-c f A` in each project opens its own buffer (`*runners: <project>*`); a second `C-c f A`
#      opens no new one. Hosted Demo lists its hosted run and its local run under the task; Local Only
#      lists only its local run.
#   2. The app restarts with a refresh interval of 3600 seconds, so nothing but `g` reads the remote.
#      With the remote moved away one `g` makes the header of Hosted Demo say stale and the hosted bar
#      have the stale fill (`~`); with the remote back the chart is still stale, and `g` clears both.
#   3. Killing Local Only's buffer leaves Hosted Demo's updating: a new local run of its task shows on
#      it without `g`, then `g` shows the end of its hosted job.
#   4. With the window resized (1px nudges when a step changes nothing) until the chart is laid out
#      at exactly 60 columns (the dump's .width file, wider than 60 before), no line of the chart is
#      longer than 60.
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 66-active-runners-mode skipped under BONGOS_STOCK=1: the stock run has no runners chart"
  return 0
fi

for tool in git python3 timeout; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  exit 1
}

HOME_ONE=$HOME
HOME_TWO="$RUN/home2-66"
mkdir -p "$HOME_TWO"

CONFIG_DIR="$HOME_ONE/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME_ONE/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
HOSTED_SEED="$RUN/seed-66-hosted"
LOCAL_SEED="$RUN/seed-66-local"
HOSTED_BARE="$RUN/remote-66/hosted-demo.git"
LOCAL_BARE="$RUN/remote-66/local-only.git"
HOSTED_VIEW="$RUN/remote-66-view/hosted-demo.git"
GONE_BARE="$RUN/remote-66-gone"
CODE_BARE="$RUN/remote-66/demo.git"
CODE="$RUN/code-66/demo"
CODE_URL="https://github.com/bongos-smoke/demo.git"
CHECKOUT="$RUN/checkout-66"
NOTE="$HOME_ONE/note-66.txt"
# Once this file exists, the hosted job's fake job finishes.
FINISH_JOB="$RUN/finish-66-job"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
HEADLESS="$(dirname "$BONGOS_BIN")/bongos-headless"
BONGOS_CLI=${BONGOS_CLI:-$(dirname "$BONGOS_BIN")/cli}
ENGINE_ID=hosted-build-1
LABEL=bongos-smoke
HOSTED_GOAL="Slow hosted note"
LOCAL_GOAL="Local only note"
JOB_OUT="$RUN/job-66.out"
JOB_ERR="$RUN/job-66.err"
CLI_OUT="$RUN/cli-66.out"
CLI_ERR="$RUN/cli-66.err"
BUFFERS_TXT="$LOGS_DIR/buffer-list.txt"
HOSTED_NAME="Hosted Demo"
LOCAL_NAME="Local Only"

# --- Input -----------------------------------------------------------------------------------

wkeys() { act keys ctrl+c w "$@"; }

choose() {
  act type_text "$1"
  act keys Return
}

palette() {
  act keys alt+x
  choose "$1"
}

focus_center() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH * 3 / 4)) $((HEIGHT / 3)) click 1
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

# cli <args>: `bongos <args>` with no display; the output goes to $CLI_OUT and $CLI_ERR.
cli_ok() {
  local code=0
  env -u DISPLAY -u WAYLAND_DISPLAY "$BONGOS_CLI" "$@" >"$CLI_OUT" 2>"$CLI_ERR" || code=$?
  [ "$code" = 0 ] || fail "bongos $* exited $code: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
}

# --- The projects as files -----------------------------------------------------------------------

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }
main_names() { git -C "$HOSTED_BARE" show main:definitions/project.toml 2>/dev/null | grep -qE "$1"; }
has_state() { [ -n "$(git -C "$HOSTED_BARE" for-each-ref --format='%(refname)' 'refs/bongos/state/' 2>/dev/null)" ]; }
# The engine that owns the task ref of <task id>, empty when nobody does.
task_owner() {
  local text
  text=$(git -C "$HOSTED_BARE" show "refs/bongos/state/v1/task/$1:record.toml" 2>/dev/null) || return 0
  python3 -I -c '
import sys, tomllib
body = tomllib.loads(sys.stdin.read()).get("body", "")
record = tomllib.loads(body) if isinstance(body, str) else body
print(record.get("engine", "") if record.get("lane") else "")
' <<<"$text"
}

# write_task <seed> <dir name> <task id> <goal>
write_task() {
  mkdir -p "$1/definitions/tasks/$2"
  cat >"$1/definitions/tasks/$2/task.toml" <<TOML
schema = 1
id = "$3"
goal = "$4"
kind = "pr-ship"
created = $(iso_now)
work_kind = "docs"

[[todos]]
id = "$(new_id)"
name = "implement"
TOML
}

# write_local_job <seed>: the workflow "local job", a program node that does nothing.
write_local_job() {
  mkdir -p "$1/definitions/workflows/local-job"
  cat >"$1/definitions/workflows/local-job/workflow.toml" <<'TOML'
schema = 1
name = "local job"
description = "A run that does nothing"
start = "work"

[nodes.work]
kind = "program"
purpose = "Do nothing"
script = "job.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { result = { type = "choice", values = ["ok"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
TOML
  cat >"$1/definitions/workflows/local-job/job.py" <<'PY'
import json
import os

with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "ok"}, out)
PY
}

# publish <seed> <bare>: commits the seed and pushes it to a new bare repository.
publish() {
  git -C "$1" add -A
  git -C "$1" "${GIT_ID[@]}" commit -qm "the seed"
  mkdir -p "$(dirname "$2")"
  git init -q --bare -b main "$2"
  git -C "$1" push -q "$2" main
}

build_hosted_seed() {
  rm -rf "$HOSTED_SEED"
  mkdir -p "$HOSTED_SEED/definitions/lanes" "$HOSTED_SEED/definitions/github" "$HOSTED_SEED/definitions/profiles/runner" \
    "$HOSTED_SEED/definitions/workflows/fake-job"
  git init -q -b main "$HOSTED_SEED"
  printf '* text=auto\n' >"$HOSTED_SEED/.gitattributes"
  : >"$HOSTED_SEED/definitions/plan.md"
  PROJECT_ID=$(new_id)
  HOSTED_TASK_ID=$(new_id)
  cat >"$HOSTED_SEED/definitions/project.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
title = "$HOSTED_NAME"
repositories = ["demo"]

[rebalance]
on_landing = false

[code_repository.demo]
url = "$CODE_URL"
token = "DEMO_TOKEN"
merge_is_ship = true
TOML
  cat >"$HOSTED_SEED/definitions/task.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
goal = "$HOSTED_NAME"
kind = "other"
created = $(iso_now)
TOML
  write_task "$HOSTED_SEED" slow-note "$HOSTED_TASK_ID" "$HOSTED_GOAL"
  cat >"$HOSTED_SEED/definitions/lanes/lanes.toml" <<TOML
schema = 1
owner = "top"

[[kind]]
name = "build"
runner = "$LABEL"
areas = false
rules = ["prepare"]
unattended = false

[rules.prepare]
work_kind = "docs"
state = ["ready", "in-progress"]
workflow = "fake job"
TOML
  cat >"$HOSTED_SEED/definitions/github/github.toml" <<'TOML'
schema = 1
trigger_kind = "build"

[switches]
dispatch = true

[tokens]
project = "PROJECT_TOKEN"
actions = "job"

[timing]
idle_exit_seconds = 10
TOML
  cat >"$HOSTED_SEED/definitions/profiles/runner/profile.toml" <<TOML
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
  cat >"$HOSTED_SEED/definitions/workflows/fake-job/workflow.toml" <<'TOML'
schema = 1
name = "fake job"
description = "A job that commits a note"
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
  { when = { result = "merged" }, to = "done" },
  { when = { result = "conflict" }, to = "stuck" },
]

[ends.done]
kind = "success"

[ends.stuck]
kind = "failure"
reason = "merge conflict needs a hand"
TOML
  cat >"$HOSTED_SEED/definitions/workflows/fake-job/job.py" <<'PY'
import json
import os
import subprocess
import time

with open(os.environ["BONGOS_STATE"]) as state_file:
    goal = json.load(state_file)["inputs"].get("goal", "")
existed = os.path.exists("note.txt")
with open("note.txt", "a" if existed else "w") as note:
    note.write(("continued" if existed else goal) + "\n")
for args in (["add", "note.txt"], ["-c", "user.name=bongos", "-c", "user.email=bongos@example.invalid",
                                   "commit", "-qm", goal]):
    subprocess.run(["git"] + args, capture_output=True)
# A slow task's job runs until the scenario lets it finish.
if goal.startswith("Slow"):
    while not os.path.exists("@FINISH_JOB@"):
        time.sleep(0.5)
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "ok"}, out)
PY
  sed -i "s|@FINISH_JOB@|$FINISH_JOB|" "$HOSTED_SEED/definitions/workflows/fake-job/job.py"
  write_local_job "$HOSTED_SEED"
  publish "$HOSTED_SEED" "$HOSTED_BARE"
}

build_local_seed() {
  rm -rf "$LOCAL_SEED"
  mkdir -p "$LOCAL_SEED/definitions"
  git init -q -b main "$LOCAL_SEED"
  printf '* text=auto\n' >"$LOCAL_SEED/.gitattributes"
  : >"$LOCAL_SEED/definitions/plan.md"
  LOCAL_PROJECT_ID=$(new_id)
  LOCAL_TASK_ID=$(new_id)
  cat >"$LOCAL_SEED/definitions/project.toml" <<TOML
schema = 1
id = "$LOCAL_PROJECT_ID"
title = "$LOCAL_NAME"
repositories = []

[rebalance]
on_landing = false
TOML
  cat >"$LOCAL_SEED/definitions/task.toml" <<TOML
schema = 1
id = "$LOCAL_PROJECT_ID"
goal = "$LOCAL_NAME"
kind = "other"
created = $(iso_now)
TOML
  write_task "$LOCAL_SEED" local-note "$LOCAL_TASK_ID" "$LOCAL_GOAL"
  write_local_job "$LOCAL_SEED"
  publish "$LOCAL_SEED" "$LOCAL_BARE"
}

# --- The chart -------------------------------------------------------------------------------------

DUMP_ANY="$LOGS_DIR/runners-*.txt"
HOSTED_SLUG=""
LOCAL_SLUG=""
dump_file() { echo "$LOGS_DIR/runners-$1.txt"; }

# chart_dump <slug>: the text of the chart in front, in its dump file.
chart_dump() {
  rm -f "$(dump_file "$1")" "$(width_file "$1")"
  palette "runners: dump"
  assert_file "$(dump_file "$1")"
  assert_file "$(width_file "$1")"
}

# The width the chart is laid out at, beside its dump.
width_file() { echo "$LOGS_DIR/runners-$1.width"; }

# learn_slug: dumps the chart in front and prints the slug of its project.
learn_slug() {
  local file
  rm -f $DUMP_ANY
  palette "runners: dump"
  poll 30 "a runners dump" compgen -G "$DUMP_ANY" >/dev/null
  file=$(compgen -G "$DUMP_ANY" | head -n1)
  file=${file##*/runners-}
  echo "${file%.txt}"
}

# to_chart <slug>: the chart of the project in front, by the buffer switcher.
to_chart() {
  act keys ctrl+x b
  choose "runners: $1"
}

# show_chart <project name>: the chart of the project, from its project view.
show_chart() {
  # The projects list keeps its filter while it lives: kill it, so the list opens unfiltered.
  wkeys p a
  act keys ctrl+x k
  wkeys p a
  act type_text "/"
  choose "$1"
  act keys Return
  act keys ctrl+c f shift+a
}

# rows <dump file> <system>: how many rows of the system ("gh" or "local") the chart has.
rows() { grep -cE "^[^[:alnum:]]{0,4}$2( |\$)" "$1" || true; }
row_line() { grep -nE "^[^[:alnum:]]{0,4}$2( |\$)" "$1" | head -n1 | cut -d: -f1; }
heading_line() { grep -nF -- "$2" "$1" | head -n1 | cut -d: -f1; }

# longest <file>: the length of the longest line.
longest() { python3 -I -c 'import sys; print(max((len(l.rstrip("\n")) for l in open(sys.argv[1])), default=0))' "$1"; }

# runners_buffers <slug>: how many buffers named for the project's chart the buffer list has.
runners_buffers() {
  act keys ctrl+x ctrl+b
  rm -f "$BUFFERS_TXT"
  palette "buffer list: dump"
  assert_file "$BUFFERS_TXT"
  act keys q
  grep -cF -- "*runners: $1*" "$BUFFERS_TXT" || true
}

# ---------------------------------------------------------------------------------------------
step "setup: two projects, one handed over to github by keys"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-66.json"
for home in "$HOME_ONE" "$HOME_TWO"; do
  printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$home/.gitconfig"
done
printf '[url "%s"]\n\tinsteadOf = %s\n' "$CODE_BARE" "$CODE_URL" >>"$HOME_TWO/.gitconfig"
mkdir -p "$(dirname "$CODE_BARE")"
git init -q --bare -b main "$CODE_BARE"
git init -q -b main "$CODE"
printf '# demo\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
git -C "$CODE" push -q "$CODE_BARE" main
build_hosted_seed
build_local_seed
# A program node's own sandbox cannot see the run's files inside the smoke sandbox (see scenario 85).
mkdir -p "$RUN/no-bwrap"
printf '#!/bin/sh\necho "bwrap is not available in this scenario" >&2\nexit 1\n' >"$RUN/no-bwrap/bwrap"
chmod +x "$RUN/no-bwrap/bwrap"
export PATH="$RUN/no-bwrap:$PATH"
printf 'a note the editor holds focus in\n' >"$NOTE"
mkdir -p "$CONFIG_DIR"
# `runners` is not named: the chart is on by default.
cat >"$SETTINGS_FILE" <<JSON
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
  "project_authority": { "enabled": true, "fresh_seconds": 5, "refresh_interval_seconds": 2 },
  "lanes": { "reevaluate_interval": 2, "on_interruption": "ask", "host": { "idle_exit_seconds": 600 } }
}
JSON
launch_drawn "$NOTE"
focus_center
wkeys g a
# The app reads the remote through a link, so that stage 2 can take the remote away from the app by
# moving the link, while the hosted job keeps pushing to the real repository.
mkdir -p "$(dirname "$HOSTED_VIEW")"
ln -s "$HOSTED_BARE" "$HOSTED_VIEW"
choose "$HOSTED_VIEW"
project_cloned() { compgen -G "$DATA_DIR/projects/*/repository/.git" >/dev/null; }
poll 90 "the Hosted Demo clone under $DATA_DIR/projects" project_cloned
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
poll 120 "the remote's main to name the github authority" main_names '^system = "github"$' || fail "the hand over did not reach the remote: $(git -C "$HOSTED_BARE" show main:definitions/project.toml)"
poll 60 "shared state on the remote" has_state || fail "no refs/bongos/state on the remote after the hand over"
quit_app
say "smoke: Hosted Demo is under github authority on $HOSTED_BARE"
launch_drawn "$NOTE"
focus_center
wkeys g a
choose "$LOCAL_BARE"
two_clones() { [ "$(compgen -G "$DATA_DIR/projects/*/repository/.git" | wc -l)" = 2 ]; }
poll 90 "the Local Only clone under $DATA_DIR/projects" two_clones
say "smoke: Local Only is added under local authority from $LOCAL_BARE"

# The local runs: `bongos run` reaches the window, which is the writer of each project.
cli_ok run "local job" --task "$HOSTED_TASK_ID" --project hosted-demo
grep -q '^Started the run ' "$CLI_OUT" || fail "bongos run in Hosted Demo said: $(cat "$CLI_OUT")"
cli_ok run "local job" --task "$LOCAL_TASK_ID" --project local-only
grep -q '^Started the run ' "$CLI_OUT" || fail "bongos run in Local Only said: $(cat "$CLI_OUT")"

# The hosted job: a runner of the project's kind claims the slow task and holds it.
git clone -q "$HOSTED_BARE" "$CHECKOUT"
env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_TWO" \
  BONGOS_ENGINE_ID="$ENGINE_ID" BONGOS_RUNNER_LABEL="$LABEL" \
  BONGOS_HOSTED_RUN_ID=6600 BONGOS_HOSTED_RUN_ATTEMPT=1 BONGOS_HOSTED_RUN_URL=https://example.invalid/runs/6600 \
  DEMO_TOKEN="demo-token-66" PROJECT_TOKEN="project-token-66" \
  timeout 1200 "$HEADLESS" github job --project "$CHECKOUT" --kind build >"$JOB_OUT" 2>"$JOB_ERR" </dev/null &
JOB_PID=$!
job_running() { kill -0 "$JOB_PID" 2>/dev/null; }
claimed() {
  [ "$(task_owner "$HOSTED_TASK_ID")" = "$ENGINE_ID" ] && return 0
  job_running || fail "github job exited before the task was claimed: $(cat "$JOB_OUT") $(cat "$JOB_ERR")"
  return 1
}
poll 180 "the job's lane to claim the task" claimed || fail "the task was not claimed by $ENGINE_ID: $(cat "$JOB_OUT")"
say "smoke: $ENGINE_ID holds the slow task"

# ---------------------------------------------------------------------------------------------
step "1: C-c f A opens each project's own chart, once; the chart lists the runs under the task"
show_chart "$HOSTED_NAME"
HOSTED_SLUG=$(learn_slug)
[ "$HOSTED_SLUG" = hosted-demo ] || fail "the dump of Hosted Demo is for '$HOSTED_SLUG'"
HOSTED_TXT=$(dump_file "$HOSTED_SLUG")
# The hosted run and the local run, both under the task's heading (the hosted run's first ledger
# rows may come before its lane and task are known, so the chart is polled until they are).
hosted_lists_both() {
  chart_dump "$HOSTED_SLUG"
  local heading hosted local_run
  heading=$(heading_line "$HOSTED_TXT" "$HOSTED_GOAL")
  hosted=$(row_line "$HOSTED_TXT" gh)
  local_run=$(row_line "$HOSTED_TXT" local)
  [ -n "$heading" ] && [ -n "$hosted" ] && [ -n "$local_run" ] && [ "$hosted" -gt "$heading" ] && [ "$local_run" -gt "$heading" ]
}
poll 180 "Hosted Demo's chart to list its hosted and local runs under the task" hosted_lists_both || fail "Hosted Demo's chart: $(cat "$HOSTED_TXT")"
cp "$HOSTED_TXT" "$RUN/runners-66-hosted.txt"
[ "$(rows "$HOSTED_TXT" local)" = 1 ] || fail "Hosted Demo lists not one local run: $(cat "$HOSTED_TXT")"
# The chart stays as it is, so the screen need not change.
keys ctrl+c f shift+a
wait_for_settled
[ "$(runners_buffers "$HOSTED_SLUG")" = 1 ] || fail "a second C-c f A opened another chart: $(cat "$BUFFERS_TXT")"
say "smoke: Hosted Demo's chart ($HOSTED_SLUG) lists $(rows "$HOSTED_TXT" gh) hosted and 1 local run under its task; a second C-c f A opened no new buffer"

show_chart "$LOCAL_NAME"
LOCAL_SLUG=$(learn_slug)
[ "$LOCAL_SLUG" = local-only ] || fail "Local Only's chart is not its own: '$LOCAL_SLUG'"
LOCAL_TXT=$(dump_file "$LOCAL_SLUG")
local_lists_its_run() {
  chart_dump "$LOCAL_SLUG"
  [ "$(rows "$LOCAL_TXT" local)" -ge 1 ]
}
poll 120 "Local Only's chart to list its local run" local_lists_its_run || fail "Local Only's chart: $(cat "$LOCAL_TXT")"
cp "$LOCAL_TXT" "$RUN/runners-66-local.txt"
[ "$(rows "$LOCAL_TXT" gh)" = 0 ] || fail "Local Only lists a hosted run: $(cat "$LOCAL_TXT")"
[ "$(rows "$LOCAL_TXT" local)" = 1 ] || fail "Local Only lists not one local run: $(cat "$LOCAL_TXT")"
[ "$(row_line "$LOCAL_TXT" local)" -gt "$(heading_line "$LOCAL_TXT" "$LOCAL_GOAL")" ] || fail "the run is not under the task's heading: $(cat "$LOCAL_TXT")"
# The chart stays as it is, so the screen need not change.
keys ctrl+c f shift+a
wait_for_settled
[ "$(runners_buffers "$LOCAL_SLUG")" = 1 ] || fail "a second C-c f A opened another chart for Local Only: $(cat "$BUFFERS_TXT")"
[ "$(runners_buffers "$HOSTED_SLUG")" = 1 ] || fail "Hosted Demo lost its chart: $(cat "$BUFFERS_TXT")"
say "smoke: Local Only has its own chart ($LOCAL_SLUG) with its one local run and no hosted run"

# ---------------------------------------------------------------------------------------------
step "2: the remote moved away: the header says stale and the hosted bar ends open; g clears both"
# The refresh interval of the automatic refresh is fixed when a project opens, so for this stage the
# app restarts with a long one: nothing but g reads the remote again (the header's own age check
# would pass too).
quit_app
sed -i 's/"refresh_interval_seconds": 2/"refresh_interval_seconds": 3600/' "$SETTINGS_FILE"
grep -q '"refresh_interval_seconds": 3600' "$SETTINGS_FILE" || fail "the long refresh interval is not in $SETTINGS_FILE"
launch_drawn "$NOTE"
focus_center
show_chart "$HOSTED_NAME"
fresh_chart() {
  chart_dump "$HOSTED_SLUG"
  ! grep -q '(stale)' "$HOSTED_TXT" && ! grep -qE '^[^[:alnum:]]{0,4}gh( |$).*~' "$HOSTED_TXT"
}
is_stale_chart() {
  chart_dump "$HOSTED_SLUG"
  grep -q '(stale)' "$HOSTED_TXT" && grep -qE '^[^[:alnum:]]{0,4}gh( |$).*~' "$HOSTED_TXT"
}
# No refresh runs at open with this interval: the first g reads the remote.
keys g
poll 120 "Hosted Demo's chart to be fresh" fresh_chart || fail "the chart is stale with the remote in place: $(cat "$HOSTED_TXT")"
has_remote_age() {
  chart_dump "$HOSTED_SLUG"
  grep -qE 'remote read [^ ]+ ago' "$HOSTED_TXT"
}
poll 120 "the header to show the remote's age" has_remote_age || fail "the header has no remote age: $(cat "$HOSTED_TXT")"
# Only the app's link moves; the hosted job's repository stays where it is.
mv "$HOSTED_VIEW" "$GONE_BARE"
# g refreshes without taking the chart off screen: no switch back is needed to read it.
# One g only: the poll reads the dump without pressing g again, so no sync is in flight once the
# stale state shows (the dump is taken after the refresh that made it).
keys g
poll 180 "the header to say stale and the hosted bar to end open" is_stale_chart || fail "the chart did not go stale: $(cat "$HOSTED_TXT")"
cp "$HOSTED_TXT" "$RUN/runners-66-stale.txt"
say "smoke: with the remote gone the header says stale and the hosted bar ends in ~"
mv "$GONE_BARE" "$HOSTED_VIEW"
# With the remote back and no g yet, nothing reads it again: the chart is still stale.
is_stale_chart || fail "the chart cleared its stale marks before g: $(cat "$HOSTED_TXT")"
keys g
poll 180 "g to clear the stale header and the open bar" fresh_chart || fail "g did not clear the stale marks: $(cat "$HOSTED_TXT")"
say "smoke: with the remote back, g alone cleared the stale header and the open bar"

# ---------------------------------------------------------------------------------------------
step "3: killing Local Only's buffer leaves Hosted Demo's chart updating"
show_chart "$LOCAL_NAME"
act keys ctrl+x k
[ "$(runners_buffers "$LOCAL_SLUG")" = 0 ] || fail "Local Only's chart is still listed after C-x k: $(cat "$BUFFERS_TXT")"
[ "$(runners_buffers "$HOSTED_SLUG")" = 1 ] || fail "Hosted Demo's chart went with it: $(cat "$BUFFERS_TXT")"
to_chart "$HOSTED_SLUG"
# A new local run and the end of the hosted job both reach the chart.
cli_ok run "local job" --task "$HOSTED_TASK_ID" --project hosted-demo
grep -q '^Started the run ' "$CLI_OUT" || fail "the second bongos run said: $(cat "$CLI_OUT")"
: >"$FINISH_JOB"
# Local data updates by itself, so the second local run shows without g: it proves the chart is
# still updating after Local Only's buffer was killed. Only then g reads the remote for the hosted end.
second_local_run() {
  chart_dump "$HOSTED_SLUG"
  [ "$(rows "$HOSTED_TXT" local)" -ge 2 ]
}
poll 240 "Hosted Demo's chart to show the new local run by itself" second_local_run || fail "Hosted Demo's chart did not update by itself: $(cat "$HOSTED_TXT")"
hosted_ended() {
  keys g
  chart_dump "$HOSTED_SLUG"
  [ "$(rows "$HOSTED_TXT" local)" -ge 2 ] && ! grep -qE '^[^[:alnum:]]{0,4}gh( |$).*[>~]' "$HOSTED_TXT"
}
poll 240 "Hosted Demo's chart to show the ended hosted run" hosted_ended || fail "Hosted Demo's chart did not show the ended hosted run: $(cat "$HOSTED_TXT")"
cp "$HOSTED_TXT" "$RUN/runners-66-updated.txt"
say "smoke: Hosted Demo's chart shows the new local run and the ended hosted run after Local Only's buffer was killed"

# ---------------------------------------------------------------------------------------------
step "4: at 60 columns no line of the chart is longer than 60"
chart_dump "$HOSTED_SLUG"
WIDE=$(longest "$HOSTED_TXT")
COLUMNS_START=$(cat "$(width_file "$HOSTED_SLUG")")
[ "$COLUMNS_START" -gt 60 ] || fail "the chart is laid out at $COLUMNS_START columns before the resize; the scenario needs a wider window"
{
  WINDOW=""
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  START_WIDTH=$WIDTH
  START_HEIGHT=$HEIGHT
}
PX_PER_COLUMN=$((START_WIDTH / COLUMNS_START))
[ "$PX_PER_COLUMN" -ge 2 ] || PX_PER_COLUMN=2
# Resizes toward exactly 60 columns, one step per call: the width the view reports follows the
# window, so each call dumps it, and moves the window by the missing columns (half a column
# when one is missing, so a step cannot jump past 60).
LAST_COLUMNS=0
NOW_WIDTH=$START_WIDTH
narrow_chart() {
  chart_dump "$HOSTED_SLUG"
  local columns step
  columns=$(cat "$(width_file "$HOSTED_SLUG")")
  [ "$columns" = 60 ] && return 0
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  # The real width, which differs from the one asked for when the window manager clamped it.
  NOW_WIDTH=$WIDTH
  if [ "$columns" = "$LAST_COLUMNS" ]; then
    # The last step did not change the columns (a half column landed on the same floor, or the
    # window was clamped): nudge one pixel toward 60 instead of waiting.
    if [ "$columns" -lt 60 ]; then step=1; else step=-1; fi
  else
    step=$(((60 - columns) * PX_PER_COLUMN))
    if [ "$step" = "$PX_PER_COLUMN" ] || [ "$step" = "-$PX_PER_COLUMN" ]; then
      step=$((step / 2))
    fi
  fi
  LAST_COLUMNS=$columns
  NOW_WIDTH=$((NOW_WIDTH + step))
  xdo windowsize "$WIN" "$NOW_WIDTH" "$START_HEIGHT"
  return 1
}
poll 240 "the chart to be laid out at 60 columns" narrow_chart || fail "the chart is laid out at $(cat "$(width_file "$HOSTED_SLUG")") columns at ${NOW_WIDTH}px (was $COLUMNS_START at ${START_WIDTH}px): $(cat "$HOSTED_TXT")"
[ "$(cat "$(width_file "$HOSTED_SLUG")")" = 60 ] || fail "the chart is not laid out at 60 columns"
NARROW_LONGEST=$(longest "$HOSTED_TXT")
[ "$NARROW_LONGEST" -le 60 ] || fail "at 60 columns the chart has a line of $NARROW_LONGEST (was $WIDE at $COLUMNS_START columns): $(cat "$HOSTED_TXT")"
[ "$NARROW_LONGEST" -ge 40 ] || fail "at 60 columns the chart is only $NARROW_LONGEST wide: $(cat "$HOSTED_TXT")"
cp "$HOSTED_TXT" "$RUN/runners-66-narrow.txt"
say "smoke: at 60 columns (${NOW_WIDTH}px) the longest line of the chart is $NARROW_LONGEST columns"
act xdo windowsize "$WIN" "$START_WIDTH" "$START_HEIGHT"

job_done() { ! job_running; }
poll 240 "github job to exit" job_done || fail "github job did not exit: $(cat "$JOB_OUT")"
wait "$JOB_PID" || true
quit_app
cp "$RUN/config-backup/settings-66.json" "$SETTINGS_FILE"
