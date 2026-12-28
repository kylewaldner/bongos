# Scenario for feature 117-hosted-window-commands. Sourced by script/bongos/smoke after the base flow
# (the app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Debug builds only. Its project setup and hand over are
# those of the self-healing scenario.
#
# Setup: a project with one hosted lane kind `build`, handed over to GitHub authority by keys in a
# window, its shared state on a local bare repository. A runner (a home of its own) reads and writes
# it through `bongos-headless github ...` on a clone. The records a lane and the dispatcher leave
# behind are written by hand on the remote: a task kept halted and a recorded pause.
#
# The stages run in this order and the run stops at the first that fails:
#   1. held: with a task kept halted, `github status` lists it as held and may be released, says no
#      pause is recorded and has no released section.
#   2. release: `github release <task> --reason ...` exits 0 and says it released the task; status
#      then has the task in its "released" section, with who released it (the command line) and the
#      reason, and nothing held.
#   3. pause: with a pause written on the remote, status names it with its reason; `github
#      clear-pause --reason ...` exits 0; status then says no pause is recorded and shows the cleared
#      line with who cleared it and the reason.
#   4. json: `github status --json` keeps the keys it had (enabled, switches, caps, timing,
#      self_healing) and adds held, released, pause and pause_cleared, with the released task and
#      the cleared pause in them.
# Not shown, because the harness cannot read a confirmation's answer back: the window commands
# themselves (`github: release task`, `github: clear pause`); their keys are asserted in both Emacs
# keymap files below.
# The scenario leaves the app quit, stops the engine host the words started and restores settings.json.
if [ -n "${stock:-}" ]; then
  say "smoke: scenario 117-hosted-window-commands skipped under BONGOS_STOCK=1: the stock run has no hosted lanes"
  return 0
fi

for tool in git python3 pgrep timeout; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  exit 1
}

HOME_ONE=$HOME
HOME_READ="$RUN/home-117-read"
mkdir -p "$HOME_READ"

CONFIG_DIR="$HOME_ONE/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME_ONE/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
SEED="$RUN/seed-117"
PROJECT_NAME=quillmoor-ledger
BARE="$RUN/remote-117/$PROJECT_NAME.git"
CODE_BARE="$RUN/remote-117/quillcart.git"
HOST_BARE="$RUN/remote-117/lane-host.git"
CODE="$RUN/code-117/quillcart"
CODE_KEY=app
CODE_NAME=quillcart
CODE_SLUG=bongos-smoke/$CODE_NAME
CODE_URL="https://github.com/$CODE_SLUG.git"
HOST_KEY=lanes
HOST_NAME=lane-host
HOST_URL="https://github.com/bongos-smoke/$HOST_NAME.git"
NOTE="$HOME_ONE/note-117.txt"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
HEADLESS="$(dirname "$BONGOS_BIN")/bongos-headless"
ENGINE_ID=hosted-build-1
LABEL=bongos-smoke
STATE=refs/bongos/state/v1
CODE_TOKEN_VALUE="code-token-$(cat /proc/sys/kernel/random/uuid)"
HOST_TOKEN_VALUE="host-token-$(cat /proc/sys/kernel/random/uuid)"
PROJECT_TOKEN_VALUE="project-token-$(cat /proc/sys/kernel/random/uuid)"

# --- Input -----------------------------------------------------------------------------------

wkeys() { act keys ctrl+c w "$@"; }

choose() {
  act type_text "$1"
  act keys Return
}

focus_center() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  # The left editor: the restored layout has a terminal on the right, which would take the keys.
  xdo mousemove --window "$WIN" $((WIDTH / 6)) $((HEIGHT / 3)) click 1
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

# --- The remote ------------------------------------------------------------------------------

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }
main_names() { git -C "$BARE" show main:definitions/project.toml 2>/dev/null | grep -qE "$1"; }
has_state() { [ -n "$(git -C "$BARE" for-each-ref --format='%(refname)' "$STATE/" 2>/dev/null)" ]; }

# The inner record of a shared-state ref as TOML text on stdout (the record's `body`), nothing when
# the ref does not exist.
record_text() {
  local text
  text=$(git -C "$BARE" show "$STATE/$1:record.toml" 2>/dev/null) || return 0
  python3 -I -c '
import sys, tomllib
body = tomllib.loads(sys.stdin.read()).get("body", "")
sys.stdout.write(body if isinstance(body, str) else "")
' <<<"$text"
}

# task_facts <id>: the task's record as one line: owner (owned or released), kept state, the note's
# --- The project ---------------------------------------------------------------------------------

build_seed() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions/lanes" "$SEED/definitions/github" "$SEED/definitions/profiles/runner" \
    "$SEED/definitions/workflows/fake-job" "$SEED/definitions/queues" \
    "$SEED/definitions/tasks/fail-one"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  PROJECT_ID=$(new_id)
  TASK_ONE=$(new_id)
  cat >"$SEED/definitions/project.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
title = "Window Commands Demo"
repositories = ["$CODE_KEY", "$HOST_KEY"]

[rebalance]
on_landing = false

[code_repository.$CODE_KEY]
url = "$CODE_URL"
token = "CODE_TOKEN"
merge_is_ship = true

[code_repository.$HOST_KEY]
url = "$HOST_URL"
token = "HOST_TOKEN"
TOML
  cat >"$SEED/definitions/task.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
goal = "Window Commands Demo"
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

[rules.prepare]
work_kind = "docs"
state = ["ready", "in-progress"]
workflow = "fake job"
TOML
  # The fix queue: a stop is filed with these fields and de-duplicates on its signature.
  cat >"$SEED/definitions/queues/queues.toml" <<'TOML'
schema = 1

[[queue]]
name = "fixes"
dedupe = "signature"
max_attempts = 2
unattended = false
item = { run = { type = "text", optional = true }, workflow = { type = "text", optional = true }, task = { type = "text", optional = true }, reason = { type = "text", optional = true }, class = { type = "text", optional = true }, evidence = { type = "text", optional = true }, run_name = { type = "text", optional = true }, failing_tests = { type = "text", optional = true }, signature = { type = "text" } }
TOML
  cat >"$SEED/definitions/github/github.toml" <<TOML
schema = 1
workflow_host = "$HOST_KEY"
trigger_kind = "build"

[switches]
dispatch = true

[tokens]
project = "PROJECT_TOKEN"
actions = "job"

[timing]
idle_exit_seconds = 10
TOML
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
description = "A job that fails when its goal starts with Fail"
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
  # No lane runs in this scenario: the program only has to be a valid one.
  cat >"$SEED/definitions/workflows/fake-job/job.py" <<'PY'
import json
import os

with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "ok"}, out)
PY
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the window commands demo project"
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

# The window's settings: the code repository as a checkout of this machine.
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
      { "name": "$CODE_KEY", "path": "$CODE", "deployments": true, "merge_is_ship": true, "branch_template": "{slug}" }
    ]
  },
  "project_authority": { "enabled": true, "fresh_seconds": 5, "refresh_interval_seconds": 5 },
  "lanes": { "reevaluate_interval": 2, "on_interruption": "ask", "host": { "idle_exit_seconds": 600 } }
}
JSON
}

# --- The runners ---------------------------------------------------------------------------------

# runner <home> <run id> <command...>: runs a bongos-headless command as a hosted runner would, with
# a home of its own and the secrets the job holds in its environment.
runner() {
  local home=$1 run_id=$2
  shift 2
  env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$home" \
    BONGOS_ENGINE_ID="$ENGINE_ID" BONGOS_RUNNER_LABEL="$LABEL" \
    BONGOS_HOSTED_RUN_ID="$run_id" BONGOS_HOSTED_RUN_ATTEMPT=1 BONGOS_HOSTED_RUN_URL="https://example.invalid/runs/$run_id" \
    CODE_TOKEN="$CODE_TOKEN_VALUE" HOST_TOKEN="$HOST_TOKEN_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" "$@"
}

# hosts_gone <checkout>: no engine host runs for that checkout.
hosts_gone() {
  local real pid
  real=$(cd "$1" && pwd -P)
  for pid in $(pgrep -f -- '--engine-host' || true); do
    if tr '\0' '\n' <"/proc/$pid/cmdline" 2>/dev/null | grep -qxF -- "$real"; then
      return 1
    fi
  done
  return 0
}

# job <home> <run id> <checkout>: one `github job` on a fresh clone; the log goes to
# $RUN/job-117-<run id>.out and .err. The job must give back at its end and its host must be gone.
# ---------------------------------------------------------------------------------------------
step "setup: a project with one hosted kind, handed over to github by keys"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-117.json"
for home in "$HOME_ONE" "$HOME_READ"; do
  printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$home/.gitconfig"
  # A runner reaches the declared URL through the bare repository.
  printf '[url "%s"]\n\tinsteadOf = %s\n' "$CODE_BARE" "$CODE_URL" >>"$home/.gitconfig"
  printf '[url "%s"]\n\tinsteadOf = %s\n' "$HOST_BARE" "$HOST_URL" >>"$home/.gitconfig"
done
mkdir -p "$(dirname "$CODE_BARE")"
git init -q --bare -b main "$CODE_BARE"
git init -q -b main "$CODE"
printf '# quillcart\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
git -C "$CODE" push -q "$CODE_BARE" main
# The workflow host: a repository the runner clones and nothing else uses.
git init -q --bare -b main "$HOST_BARE"
git -C "$CODE" push -q "$HOST_BARE" main
build_seed
# A program node's own sandbox cannot see the run's files inside the smoke sandbox (see scenario 85).
mkdir -p "$RUN/no-bwrap"
printf '#!/bin/sh\necho "bwrap is not available in this scenario" >&2\nexit 1\n' >"$RUN/no-bwrap/bwrap"
chmod +x "$RUN/no-bwrap/bwrap"
export PATH="$RUN/no-bwrap:$PATH"
printf 'a note the editor holds focus in\n' >"$NOTE"
write_settings "$SETTINGS_FILE"
launch_drawn
focus_center
wkeys g a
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
cp "$RUN/config-backup/settings-117.json" "$SETTINGS_FILE"
say "smoke: the window commands demo project is under github authority on $BARE"
EDIT="$RUN/edit-117"
git clone -q "$BARE" "$EDIT"


# ---------------------------------------------------------------------------------------------
# cli <args...>: one bongos-headless word on the clone, as a person at a terminal on another
# machine would run it (a home of its own, no job variables); the output is in $OUT, the code in
# $CODE_117.
CHECKOUT="$RUN/checkout-117"
OUT="$RUN/out-117"
mkdir -p "$OUT"
git clone -q "$BARE" "$CHECKOUT"
CODE_117=0
cli() {
  CODE_117=0
  env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR -u BONGOS_RUN_ID -u BONGOS_RUN_NODE -u BONGOS_TASK_ID -u BONGOS_LANE \
    -u BONGOS_LANE_KIND -u BONGOS_HOOK -u BONGOS_JOB_RUN -u BONGOS_TASK -u BONGOS_CHAT_ID -u BONGOS_CHAT_AGENT HOME="$HOME_READ" \
    CODE_TOKEN="$CODE_TOKEN_VALUE" HOST_TOKEN="$HOST_TOKEN_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" \
    timeout 240 "$HEADLESS" "$@" --project "$CHECKOUT" >"$OUT/last.out" 2>"$OUT/last.err" </dev/null || CODE_117=$?
}
story() { printf 'exit %s: %s | %s' "$CODE_117" "$(tr '\n' '|' <"$OUT/last.out")" "$(tr '\n' '|' <"$OUT/last.err")"; }
# expect_line <fixed text>: the last output has a line containing it.
expect_line() { grep -qF -- "$1" "$OUT/last.out" || fail "the output has no line with '$1': $(story)"; }
refute_line() { ! grep -qF -- "$1" "$OUT/last.out" || fail "the output has a line with '$1': $(story)"; }
status() { cli github status "$@"; [ "$CODE_117" = 0 ] || fail "github status failed: $(story)"; }

# write_record <name> <body>: a record of the shared state on the remote, written by hand as the
# lane and the dispatcher write theirs (a task is `task/<id>`, a hosted record `hosted/<name>`).
HANDOFF=$(git -C "$BARE" show main:definitions/project.toml | sed -n 's/^handoff = \([0-9]*\)$/\1/p')
[ -n "$HANDOFF" ] || fail "no handoff number in the remote's project.toml"
write_record() {
  local format blob tree commit text
  format=$(printf 'bongos-state 1\n' | git -C "$BARE" hash-object -w --stdin)
  text=$(python3 -I -c 'import json, sys; print("schema = 1\nhandoff = %s\nbody = %s" % (sys.argv[1], json.dumps(sys.argv[3])))' \
    "$HANDOFF" "$1" "$2")
  blob=$(printf '%s\n' "$text" | git -C "$BARE" hash-object -w --stdin)
  tree=$(printf '100644 blob %s\tFORMAT\n100644 blob %s\trecord.toml\n' "$format" "$blob" | git -C "$BARE" mktree)
  commit=$(git -C "$BARE" "${GIT_ID[@]}" commit-tree "$tree" -m "$1")
  git -C "$BARE" update-ref "$STATE/$1" "$commit"
}
# The engine host a word started stays for the checkout; stop it at the end.
stop_hosts() {
  local real pid
  real=$(cd "$CHECKOUT" && pwd -P)
  for pid in $(pgrep -f -- '--engine-host' || true); do
    if tr '\0' '\n' <"/proc/$pid/cmdline" 2>/dev/null | grep -qxF -- "$real"; then
      kill "$pid" 2>/dev/null || true
    fi
  done
  poll 60 "the engine host of the words to exit" hosts_gone "$CHECKOUT" || fail "the engine host of the words still runs"
}

# ---------------------------------------------------------------------------------------------
step "held: a task kept halted is listed as held, may be released"
write_record "task/$TASK_ONE" 'state = "halted"

[note]
attempts = 3
class = "runner-lost"
tree = "abc"
cancels = 0'
# A clone has no state of its own to read: an engine host of it (which a hosted kind's lanes do not
# make work for) answers `status`, and the words that write go through it.
# The host starts before the dispatcher run does, which a restoring project refuses: the exit is not
# the point, the host is.
cli lanes start
say "smoke: lanes start exited $CODE_117: $(story)"
status
expect_line "held"
expect_line "    $TASK_ONE: class runner-lost, attempts 3"
expect_line "may be released"
expect_line "    no pause recorded"
refute_line "released by"
say "smoke: the halted task $TASK_ONE is held and may be released"

# ---------------------------------------------------------------------------------------------
step "release: releasing it with a reason shows who released it and why"
cli github release "$TASK_ONE" --reason "fixed by hand"
[ "$CODE_117" = 0 ] || fail "github release failed: $(story)"
expect_line "task $TASK_ONE is released"
status
refute_line "    $TASK_ONE: class"
expect_line "released"
expect_line "    $TASK_ONE released by the command line at "
expect_line "(fixed by hand)"
# The task has no owner and is no longer halted on the remote.
RELEASED_STATE=$(record_text "task/$TASK_ONE")
case "$RELEASED_STATE" in *'state = "halted"'*) fail "the task is still halted on the remote: $RELEASED_STATE" ;; esac
# Releasing it again is refused: it is not halted any more.
cli github release "$TASK_ONE"
[ "$CODE_117" = 1 ] || fail "a second release exited $CODE_117, not 1: $(story)"
grep -qF "is not halted" "$OUT/last.err" || fail "a second release does not say the task is not halted: $(story)"
say "smoke: task $TASK_ONE released by the command line with its reason, a second release is refused"

# ---------------------------------------------------------------------------------------------
step "pause: a recorded pause is cleared with a reason, status shows the cleared line"
NOW_117=$(date +%s)
write_record "hosted/pause" "until = $((NOW_117 + 7200))
since = $((NOW_117 - 60))
reason = \"the usage limit\""
status
expect_line "    ends "
expect_line "minutes left"
expect_line "    reason: the usage limit"
cli github clear-pause --reason "limits reset"
[ "$CODE_117" = 0 ] || fail "github clear-pause failed: $(story)"
expect_line "the recorded pause is cleared"
status
expect_line "    no pause recorded"
expect_line "    last cleared: the pause until "
expect_line "(the usage limit), cleared by the command line at "
expect_line "(limits reset)"
git -C "$BARE" rev-parse -q --verify "$STATE/hosted/pause" >/dev/null && fail "the pause record is still on the remote"
git -C "$BARE" rev-parse -q --verify "$STATE/hosted/pause-cleared" >/dev/null || fail "no pause-cleared record on the remote"
say "smoke: the pause was cleared by the command line with its reason and status shows the cleared line"

# ---------------------------------------------------------------------------------------------
step "json: status --json keeps its keys and adds the held, released and pause keys"
status --json
python3 -I - "$OUT/last.out" "$TASK_ONE" <<'PY' || fail "the status JSON is not as expected: $(story)"
import json, sys
doc = json.load(open(sys.argv[1]))
task = sys.argv[2]
for key in ("enabled", "switches", "caps", "timing", "self_healing"):
    assert key in doc, "missing old key " + key
for key in ("held", "released", "pause", "pause_cleared"):
    assert key in doc, "missing new key " + key
assert doc["held"] == [], doc["held"]
assert [entry["task"] for entry in doc["released"]] == [task], doc["released"]
released = doc["released"][0]["released"]
assert released["reason"] == "fixed by hand", released
assert doc["pause"] is None, doc["pause"]
assert doc["pause_cleared"]["reason"] == "the usage limit", doc["pause_cleared"]
assert doc["pause_cleared"]["cleared_by"]["reason"] == "limits reset", doc["pause_cleared"]
PY
say "smoke: status --json keeps its old keys and has held, released, pause and pause_cleared"
stop_hosts

# ---------------------------------------------------------------------------------------------
step "keys: the Emacs keymaps bind release, clear pause and the status buffer's enter"
for platform in linux macos; do
  KEYMAP="$BONGOS_ROOT/assets/keymaps/$platform/emacs.json"
  [ -f "$KEYMAP" ] || fail "no keymap at $KEYMAP"
  python3 -I - "$KEYMAP" <<'PY' || fail "$platform keymap does not bind the github window commands"
import re, sys
text = open(sys.argv[1]).read()
rows = dict(re.findall(r'"ctrl-c f G ([a-z])": "(github::[A-Za-z]+)"', text))
assert rows.get("l") == "github::ReleaseTask", rows
assert rows.get("p") == "github::ClearPause", rows
assert '"enter": "github::ActOnStatusLine"' in text
assert "github::ShowEvidence" not in text
PY
done
say "smoke: both Emacs keymaps bind C-c f G l and p and enter in the status buffer"
cp "$RUN/config-backup/settings-117.json" "$SETTINGS_FILE"
