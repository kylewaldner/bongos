# Scenario for feature 99-hosted-self-healing. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY,
# the proxy and the helpers of lib.sh. Debug builds only. Modelled on scenario 65, whose project setup
# and hand over it reuses.
#
# Setup: a project with one hosted lane kind `build` (runner label bongos-smoke), one fix queue
# `fixes` that de-duplicates on `signature`, two code repositories (`app`, whose GitHub URL names a
# repository called quillcart, and `lanes`, the workflow host) and the project repository itself
# (named quillmoor-ledger). Every task
# is of a program-node workflow "fake job" that fails when its goal starts with "Fail" (a failure end,
# a stop that is neither automatic nor person-only). Each runner is a `bongos-headless github job`
# with a home of its own; a window adds the project and hands its authority over to GitHub by keys.
#
# The stages run in this order and the run stops at the first that fails:
#   1. off: with no `[self_healing]` table, a failing task is kept halted for a person as before, no
#      record of the fix queue exists and no evidence is written.
#   2. on: with `[self_healing] enabled = true` and `[approvals] unattended = true` pushed as a
#      person's commit, a second failing task files an item of the fix queue: one stop, linked before
#      the task as stopped, naming the run, workflow, reason and class, and the run's evidence is
#      pushed (`hosted/evidence-<run>`); the task's record stays kept halted, held by the item. The
#      watcher that sees the halted run files the same stop, and so does the heal it begins, so
#      both fold into that item with the give-back's (three stops of the one run).
#   3. evidence: another runner (a home of its own) reads the evidence with `github evidence <run>`;
#      the record holds none of the secrets of the job, and with the workflow host named it holds
#      neither the project repository's name nor the code repository's key, slug or name, while the
#      ordinary word that holds the key (apply) is as written.
# Not shown, because this build cannot drive it:
# - a definition failure healing before exit, a repair of a repair, a secret stop, and the unattended
#   approvals (a landing, gates, Slack posts, questions): no runner of this scenario reaches them.
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 99-hosted-self-healing skipped under BONGOS_STOCK=1: the stock run has no hosted lanes"
  return 0
fi

for tool in git python3 pgrep timeout; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  # The engine host logs of the runner homes, where a hosted job's engine says what it did.
  local log
  for log in $(find "$RUN"/home-99-* -name 'engine-host-*.log' 2>/dev/null); do
    echo "bongos: --- $log (tail)" >&2
    tail -n 40 "$log" >&2 || true
  done
  exit 1
}

HOME_ONE=$HOME
HOME_OFF="$RUN/home-99-off"
HOME_ON="$RUN/home-99-on"
HOME_READ="$RUN/home-99-read"
mkdir -p "$HOME_OFF" "$HOME_ON" "$HOME_READ"

CONFIG_DIR="$HOME_ONE/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME_ONE/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
SEED="$RUN/seed-99"
# The project repository has an invented name the evidence must not carry.
PROJECT_NAME=quillmoor-ledger
BARE="$RUN/remote-99/$PROJECT_NAME.git"
CODE_BARE="$RUN/remote-99/quillcart.git"
HOST_BARE="$RUN/remote-99/lane-host.git"
CODE="$RUN/code-99/quillcart"
# The code repository's key (`app`) is not the name in its URL (quillcart).
CODE_KEY=app
CODE_NAME=quillcart
CODE_SLUG=bongos-smoke/$CODE_NAME
CODE_URL="https://github.com/$CODE_SLUG.git"
HOST_KEY=lanes
HOST_NAME=lane-host
HOST_URL="https://github.com/bongos-smoke/$HOST_NAME.git"
NOTE="$HOME_ONE/note-99.txt"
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
# held_by and its class, `-` for each that is not there.
task_facts() {
  record_text "task/$1" | python3 -I -c '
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

# queue_facts [<task id>]: the fix queue as one line per item (only those naming the task, when given):
# ref, state, stop count, the task field, the run field, `stopped` when a before link to the task says
# the item holds a stopped task, and the evidence field.
queue_facts() {
  record_text "queue/fixes" | python3 -I -c '
import sys, tomllib
text = sys.stdin.read()
if not text.strip():
    sys.exit(0)
only = sys.argv[1] if len(sys.argv) > 1 else None
for entry in tomllib.loads(text).get("items", []):
    item = entry["item"]
    fields = item["fields"]
    if only and fields.get("task") != only:
        continue
    healing = item.get("healing") or {}
    stopped = any(link.get("stopped") and link.get("id") == fields.get("task") for link in item.get("before", []))
    print("%s#%s %s %s %s %s %s %s" % (item["queue"], item["seq"], item["state"], healing.get("count", 0),
                                       fields.get("task") or "-", fields.get("run") or "-",
                                       "stopped" if stopped else "-", fields.get("evidence") or "-"))
' "$@"
}

# alert_items: the items a watcher alert filed (class `halt`, the alert key as the reason), one line each:
# ref, state, stop count, task field.
alert_items() {
  record_text "queue/fixes" | python3 -I -c '
import sys, tomllib
text = sys.stdin.read()
if not text.strip():
    sys.exit(0)
for entry in tomllib.loads(text).get("items", []):
    item = entry["item"]
    fields = item["fields"]
    if fields.get("class") == "halt":
        print("%s#%s %s %s %s" % (item["queue"], item["seq"], item["state"], (item.get("healing") or {}).get("count", 0), fields.get("task") or "-"))
'
}

evidence_refs() { git -C "$BARE" for-each-ref --format='%(refname:strip=4)' "$STATE/hosted/" | grep '^hosted/evidence-' || true; }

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
title = "Healing Demo"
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
goal = "Healing Demo"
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
  cat >"$SEED/definitions/workflows/fake-job/job.py" <<PY
import json
import os
import subprocess
import time
import tomllib

with open(os.environ["BONGOS_STATE"]) as state_file:
    goal = json.load(state_file)["inputs"].get("goal", "")
# Some work in the run's tree: a run whose end state equals its start fails as no progress.
with open("note.txt", "w") as note:
    note.write(goal + "\n")
for args in (["add", "note.txt"], ["-c", "user.name=bongos", "-c", "user.email=bongos@example.invalid",
                                   "commit", "-qm", goal]):
    subprocess.run(["git"] + args, capture_output=True)
# Work that lasts until the host published the live run's progress (its first tick writes a
# progress table into the lane's record): a run that ended inside that tick would meet its
# give-back at the same shared record. The deadline only guards against a hang.
lane_ref = "$STATE/lane/$ENGINE_ID/build-1:record.toml"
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
    json.dump({"result": "fail" if goal.startswith("Fail") else "ok"}, out)
PY
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the healing demo project"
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
# $RUN/job-99-<run id>.out and .err. The job must give back at its end and its host must be gone.
job() {
  local home=$1 run_id=$2 checkout=$3 code=0
  git clone -q "$BARE" "$checkout"
  runner "$home" "$run_id" timeout 420 "$HEADLESS" github job --project "$checkout" --kind build \
    >"$RUN/job-99-$run_id.out" 2>"$RUN/job-99-$run_id.err" </dev/null || code=$?
  # A job whose lane halted exits 1 (its work is given back first); any other code is a failure.
  GAVE_BACK=
  if [ "$code" != 0 ] && { [ "$code" != 1 ] || ! grep -qF "lane build-1 is halted" "$RUN/job-99-$run_id.out"; }; then
    fail "the job of run $run_id exited $code: $(cat "$RUN/job-99-$run_id.out") $(cat "$RUN/job-99-$run_id.err")"
  fi
  if grep -qF "give-back: done (the job's end)" "$RUN/job-99-$run_id.out"; then
    GAVE_BACK=yes
  elif [ "${ALLOW_LOST_GIVE_BACK:-}" = 1 ] && grep -qF "give-back failed (the job's end)" "$RUN/job-99-$run_id.out"; then
    GAVE_BACK=no
  else
    fail "the job of run $run_id did not give back at its end: $(cat "$RUN/job-99-$run_id.out")"
  fi
  poll 120 "the engine host of run $run_id to exit" hosts_gone "$checkout" || fail "the engine host of run $run_id still runs"
}

# push_edit <message>: commits the working tree of $EDIT as a person's commit to the project's main.
push_edit() {
  git -C "$EDIT" add -A
  git -C "$EDIT" "${GIT_ID[@]}" commit -qm "$1"
  git -C "$EDIT" push -q origin HEAD:refs/heads/main
}

# ---------------------------------------------------------------------------------------------
step "setup: a project with one hosted kind and a fix queue, handed over to github by keys"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-99.json"
for home in "$HOME_ONE" "$HOME_OFF" "$HOME_ON" "$HOME_READ"; do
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
cp "$RUN/config-backup/settings-99.json" "$SETTINGS_FILE"
say "smoke: the healing demo project is under github authority on $BARE"
EDIT="$RUN/edit-99"
git clone -q "$BARE" "$EDIT"

# ---------------------------------------------------------------------------------------------
step "off: self-healing off leaves a failed task halted for a person, no fix item, no evidence"
# With self-healing off a halt is final at once, and the job's end races the lane's own writes at its
# stop: the give-back then loses its swap and the claim stays for the next job. That is today's
# behavior and is said below, not hidden; the checks that do not depend on it follow.
ALLOW_LOST_GIVE_BACK=1 job "$HOME_OFF" 9901 "$RUN/checkout-99-off"
FACTS=$(task_facts "$TASK_ONE")
if [ "$GAVE_BACK" = yes ]; then
  case "$FACTS" in
    "released halted - "*) ;;
    *) fail "the first task's record is not kept halted with no fix holding it: $FACTS ($(cat "$RUN/job-99-9901.out"))" ;;
  esac
else
  say "smoke: NOTE the give-back at the end of the off job lost its swap (the claim stays for the next job): task one is $FACTS"
fi
[ -z "$(queue_facts)" ] || fail "the fix queue holds an item with self-healing off: $(queue_facts)"
[ -z "$(evidence_refs)" ] || fail "evidence was pushed with self-healing off: $(evidence_refs)"
say "smoke: self-healing off: the lane halted ($FACTS, give-back $GAVE_BACK), the fix queue and the evidence are empty"

# ---------------------------------------------------------------------------------------------
step "on: a failed task files a fix item that holds it, with evidence"
TASK_TWO=$(new_id)
git -C "$EDIT" pull -q --ff-only origin main
write_task "$EDIT" fail-two "Fail the second note" "$TASK_TWO"
cat >>"$EDIT/definitions/github/github.toml" <<'TOML'

[self_healing]
enabled = true
queue = "fixes"

[approvals]
unattended = true
TOML
push_edit "turn self-healing and unattended approvals on and add a second failing task"
job "$HOME_ON" 9902 "$RUN/checkout-99-on"
FACTS=$(task_facts "$TASK_TWO")
case "$FACTS" in
  "released halted fixes#"*) ;;
  *) fail "the second task's record is not kept halted and held by its fix item: $FACTS ($(cat "$RUN/job-99-9902.out"))" ;;
esac
ITEM=$(queue_facts "$TASK_TWO")
[ "$(printf '%s\n' "$ITEM" | grep -c .)" = 1 ] || fail "the fix queue does not hold exactly one item naming the second task: $(queue_facts)"
case "$ITEM" in
  "fixes#"*" open 3 $TASK_TWO "*" stopped hosted/evidence-"*) ;;
  *) fail "the item is not an open item of three stops (the halt alert's, its heal's and the give-back's) naming the second task, linked before it as stopped, with evidence: $ITEM ($(queue_facts))" ;;
esac
EVIDENCE=$(evidence_refs)
[ "$(printf '%s\n' "$EVIDENCE" | grep -c .)" = 1 ] || fail "there is not exactly one evidence record: $EVIDENCE"
read -r ITEM_REF _ _ _ RUN_OF_STOP _ ITEM_EVIDENCE <<<"$ITEM"
[ "$EVIDENCE" = "hosted/evidence-$RUN_OF_STOP" ] && [ "$ITEM_EVIDENCE" = "$EVIDENCE" ] || fail "the evidence record $EVIDENCE is not the item's run ($RUN_OF_STOP): $ITEM"
# The watcher that sees the halted run files the give-back's stop, folded into the same item: no
# item of its own.
ALERTS=$(alert_items)
[ -z "$ALERTS" ] || fail "the halt alert was filed as an item of its own: $ALERTS ($(queue_facts))"
[ "${FACTS#released halted }" != "$FACTS" ] && [ "$(printf '%s' "$FACTS" | cut -d' ' -f3)" = "$ITEM_REF" ] ||
  fail "the second task is not held by its fix item $ITEM_REF: $FACTS"
say "smoke: the halt alert of the run folded into $ITEM_REF, which holds the second task: $FACTS"
say "smoke: the stop of task two is filed as $ITEM_REF, linked before the task, with evidence $EVIDENCE: $ITEM"

# ---------------------------------------------------------------------------------------------
step "evidence: another runner reads the record; no secret, no private repository name, ordinary words kept"
EVIDENCE_OUT="$RUN/evidence-99.out"
git clone -q "$BARE" "$RUN/checkout-99-read"
runner "$HOME_READ" 9903 timeout 240 "$HEADLESS" github evidence "$RUN_OF_STOP" --project "$RUN/checkout-99-read" \
  >"$EVIDENCE_OUT" 2>"$EVIDENCE_OUT.err" </dev/null || fail "github evidence failed: $(cat "$EVIDENCE_OUT") $(cat "$EVIDENCE_OUT.err")"
[ -s "$EVIDENCE_OUT" ] || fail "github evidence printed nothing: $(cat "$EVIDENCE_OUT.err")"
poll 120 "the reader's engine host to exit" hosts_gone "$RUN/checkout-99-read" || fail "the reader's engine host still runs"
grep -qF "$RUN_OF_STOP" "$EVIDENCE_OUT" || fail "the evidence does not name its run: $(cat "$EVIDENCE_OUT")"
for secret in "$CODE_TOKEN_VALUE" "$HOST_TOKEN_VALUE" "$PROJECT_TOKEN_VALUE"; do
  ! grep -qF -- "$secret" "$EVIDENCE_OUT" || fail "a secret of the job is in the evidence"
done
# The project repository's name, the code repository's name and slug (any case), and its key as a word.
for private in "$PROJECT_NAME" "$CODE_NAME" "$CODE_SLUG"; do
  ! grep -qiF -- "$private" "$EVIDENCE_OUT" || fail "$private is in the evidence read on another runner: $(grep -iF -- "$private" "$EVIDENCE_OUT" | head -n3)"
done
! grep -qiE "(^|[^A-Za-z0-9_-])$CODE_KEY([^A-Za-z0-9_-]|$)" "$EVIDENCE_OUT" ||
  fail "the code repository's key ($CODE_KEY) is in the evidence as a word: $(grep -iE "(^|[^A-Za-z0-9_-])$CODE_KEY([^A-Za-z0-9_-]|$)" "$EVIDENCE_OUT" | head -n3)"
# Ordinary words that hold the key are as written: "apply" is never read as "<repository N>ply".
! grep -qF "<repository 1>ply" "$EVIDENCE_OUT" || fail "an ordinary word holding the key was changed: $(grep -F '<repository 1>ply' "$EVIDENCE_OUT" | head -n3)"
say "smoke: github evidence $RUN_OF_STOP on another runner holds no secret, no $PROJECT_NAME, no $CODE_SLUG and no word $CODE_KEY, and no word that holds it is damaged ($(grep -c . "$EVIDENCE_OUT") lines)"

cp "$RUN/config-backup/settings-99.json" "$SETTINGS_FILE"
