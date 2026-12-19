# Scenario for feature 65-github-hosted-lanes. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY,
# the proxy and the helpers of lib.sh. Debug builds only. Modelled on scenarios 85 and 86.
#
# Setup: a project, Hosted Demo, with one hosted lane kind `build` (runner label bongos-smoke), its
# hosted settings (definitions/github/github.toml), a runner profile whose [runner.settings] turn the
# lanes, authority and hosted lanes on, one declared code repository `demo` whose URL git maps to a
# local bare repository ($CODE_BARE, through `url.<path>.insteadOf` in the runner's git configuration),
# a program-node workflow "fake job" that commits a note and merges its run into the task branch, and
# one task. The lane kind is attended: the smoke sandbox has no working OS sandbox, and an unattended
# run never runs a program unsandboxed. A window adds it from a bare
# repository and hands its authority over to GitHub by keys (as scenario 85 does).
#
# The stages run in this order and the run stops at the first that fails:
#   1. set up and verify: a fake `gh` first on PATH lists no runs, logs each call and serves each
#      workflow file of the host as generated (its header hash matches its body, and a lane file has
#      its bongos-job and bongos-finish steps), standing in for the files set up lands on the host's
#      default branch. The scenario, acting as the runner, runs `bongos-headless github verify-job
#      --project <clone> --nonce <nonce>` with a fake `claude` and a fake `bwrap` on PATH: with a lane
#      file served without its bongos-finish step the job fails and its record on the remote says
#      failed, naming the step; with the files as generated it exits 0 and hosted/verify holds its
#      nonce, `passed = true` and the header hash and whole-content hash of every file. Its engine
#      host exits.
#   2. dispatcher: with the same fake `gh`, the scenario runs
#      `bongos-headless github dispatch --project <clone>` as the engine hosted-dispatcher. The pass
#      dispatches `bongos-lane-build.yml` with `slot=1` for the ready task, starts the timer, and
#      writes hosted/pass on the remote; `--report` dispatches nothing, and a second pass right
#      after starts neither the same slot nor the timer again. Its engine host exits.
#   3. job: the scenario, acting as the runner, runs `bongos-headless github job --project <clone>
#      --kind build` in a second home with BONGOS_ENGINE_ID=hosted-build-1 and the runner label. The
#      task is claimed by that engine on the remote, worked by the workflow, and its branch is pushed
#      to the code remote; the job exits 0 once its lane has been idle for idle_exit_seconds, its log
#      holds no task text, and the engine host exits.
#   4. time limit and give-back: a second task whose job never ends ("Slow ..." makes the fake job
#      commit its note and sleep) is added to the project with job_minutes = 21, so the job's
#      deadline (job_minutes - 20) comes one minute in. The runner's next `github job` claims it;
#      at the deadline the driver sets the class job-time-limit, cancels the live run, stops the
#      lane and gives the task back: the job exits 0, the task's record has no owner and a note
#      of class job-time-limit with one attempt, and the code remote holds the task's work (its
#      branch or its work-in-progress ref). `github finish` run after it, with no host running,
#      changes nothing and exits 0.
#   5. cancel: the runner's next `github job` (run 6502, a longer time limit) takes the slow task
#      again. While its run is live the scenario writes the record hosted/cancel-6502 on the remote,
#      as the dispatcher's pass would. At its next read of that record the driver cancels the live
#      run, stops the lane and gives the task back: the job exits 0, its log says a cancel record
#      named the run, the task's record has no owner and a note of class cancelled, and the cancel
#      record is gone from the remote (the give-back that honored it deleted it).
#   6. dead job continued: with health_actions on, job_minutes 60 and push_interval_minutes 1, a
#      `github job` (run 6510) on a fresh runner (a home of its own) takes the slow task over, adds a
#      line to its note and pushes a work-in-progress snapshot of its fresh run worktree; then it dies
#      (every process of the job is killed), leaving its claim held. The fake `gh` says run 6510
#      completed. `github dispatch` gives the claim back: its output names it, the task's record is
#      released with a runner-lost note and is not halted, the lane ref is gone and hosted/pass names
#      the give-back. The next `github job` (run 6511, another fresh runner) takes the task, its run
#      starts at the dead job's snapshot, and the fake job, now let finish, adds its line and merges:
#      the task branch on the code remote holds the dead job's note with one more line.
#   7. a trigger job: the record hosted/firing-<id> is written on the remote as the dispatcher's
#      pass writes it for a workflow action, naming a manual trigger; `github job --firing <id>`
#      claims the record by swap and fires the trigger once before its lane starts. The record
#      carries the claim, the job's log says the firing was done, and a second job with the same
#      firing id fires nothing.
# The stages that follow are not built yet; the scenario prints one `stage-pending <name> (step N)`
# line for each and returns 0 after the passing stages. Each later step that passes a stage adds it
# above and removes its line:
#   merged (27), publish, flag, keys and gate not asked (39).
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 65-github-hosted-lanes skipped under BONGOS_STOCK=1: the stock run has no hosted lanes"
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
HOME_TWO=/tmp/h2
mkdir -p "$RUN/home2-65"
ln -sfn "$RUN/home2-65" "$HOME_TWO"

CONFIG_DIR="$HOME_ONE/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME_ONE/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
PROJ="$DATA_DIR/projects/hosted-demo"
SEED="$RUN/seed-65"
BARE="$RUN/remote-65/hosted-demo.git"
CODE_BARE="$RUN/remote-65/demo.git"
CODE="$RUN/code-65/demo"
CODE_URL="https://example.invalid/bongos/demo.git"
CHECKOUT="$RUN/checkout-65"
NOTE="$HOME_ONE/note.txt"
# Once this file exists, the fake job of a slow task finishes.
FINISH_SLOW="$RUN/finish-65-slow"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
HEADLESS="$(dirname "$BONGOS_BIN")/bongos-headless"
ENGINE_ID=hosted-build-1
LABEL=bongos-smoke
GOAL="Write the hosted note"
JOB_OUT="$RUN/job-65.out"
JOB_ERR="$RUN/job-65.err"
# The secrets the job runs with; neither value may reach a log or the checkout's git configuration.
DEMO_TOKEN_VALUE="demo-token-$(cat /proc/sys/kernel/random/uuid)"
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
has_state() { [ -n "$(git -C "$BARE" for-each-ref --format='%(refname)' 'refs/bongos/state/' 2>/dev/null)" ]; }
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
# The branches of the code remote other than main, one per line.
task_branches() { git -C "$CODE_BARE" for-each-ref --format='%(refname:short)' refs/heads/ | grep -vx main || true; }

# --- The project ---------------------------------------------------------------------------------

build_seed() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions/lanes" "$SEED/definitions/github" "$SEED/definitions/profiles/runner" \
    "$SEED/definitions/workflows/fake-job" "$SEED/definitions/tasks/write-note"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  PROJECT_ID=$(new_id)
  TASK_ID=$(new_id)
  cat >"$SEED/definitions/project.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
title = "Hosted Demo"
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
goal = "Hosted Demo"
kind = "other"
created = $(iso_now)
TOML
  # Written as the work store writes it (its todo has an id), so the runner's start of the task
  # changes its state alone and no definition.
  cat >"$SEED/definitions/tasks/write-note/task.toml" <<TOML
schema = 1
id = "$TASK_ID"
goal = "$GOAL"
kind = "pr-ship"
created = $(iso_now)
work_kind = "docs"

[[todos]]
id = "$(new_id)"
name = "implement"
TOML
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
  cat >"$SEED/definitions/github/github.toml" <<'TOML'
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

[runner.settings.github_lanes]
enabled = true
TOML
  cat >"$SEED/definitions/workflows/fake-job/workflow.toml" <<'TOML'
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
  cat >"$SEED/definitions/workflows/fake-job/job.py" <<'PY'
import json
import os
import subprocess
import time

with open(os.environ["BONGOS_STATE"]) as state_file:
    goal = json.load(state_file)["inputs"].get("goal", "")
# Some work in the run's tree: a run whose end state equals its start fails as no progress. A run
# that continues earlier work (the note is in its tree) adds a line to it.
existed = os.path.exists("note.txt")
with open("note.txt", "a" if existed else "w") as note:
    note.write(("continued" if existed else goal) + "\n")
for args in (["add", "note.txt"], ["-c", "user.name=bongos", "-c", "user.email=bongos@example.invalid",
                                   "commit", "-qm", goal]):
    subprocess.run(["git"] + args, capture_output=True)
# A slow task's job never ends on its own (its deadline or its death ends it) until the scenario
# lets it finish.
if goal.startswith("Slow") and not os.path.exists("@FINISH_SLOW@"):
    time.sleep(900)
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "ok"}, out)
PY
  sed -i "s|@FINISH_SLOW@|$FINISH_SLOW|" "$SEED/definitions/workflows/fake-job/job.py"
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the hosted demo project"
  mkdir -p "$(dirname "$BARE")"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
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
      { "name": "demo", "path": "$CODE", "deployments": true, "merge_is_ship": true, "branch_template": "{slug}" }
    ]
  },
  "project_authority": { "enabled": true, "fresh_seconds": 5, "refresh_interval_seconds": 5 },
  "lanes": { "reevaluate_interval": 2, "on_interruption": "ask", "host": { "idle_exit_seconds": 600 } }
}
JSON
}

# ---------------------------------------------------------------------------------------------
step "setup: a project with one hosted kind, handed over to github by keys"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-65.json"
for home in "$HOME_ONE" "$HOME_TWO"; do
  printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$home/.gitconfig"
done
# The runner reaches the declared URL through the bare repository.
printf '[url "%s"]\n\tinsteadOf = %s\n' "$CODE_BARE" "$CODE_URL" >>"$HOME_TWO/.gitconfig"
mkdir -p "$(dirname "$CODE_BARE")"
git init -q --bare -b main "$CODE_BARE"
git init -q -b main "$CODE"
printf '# demo\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
git -C "$CODE" push -q "$CODE_BARE" main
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
poll 90 "the clone in $PROJ" test -d "$PROJ/repository/.git"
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
poll 120 "the remote's main to name github" main_names 'github' || fail "the hand over did not reach the remote: $(git -C "$BARE" show main:definitions/project.toml)"
poll 60 "shared state on the remote" has_state || fail "no refs/bongos/state on the remote after the hand over"
quit_app
cp "$RUN/config-backup/settings-65.json" "$SETTINGS_FILE"
say "smoke: the hosted demo project is under github authority on $BARE"

# ---------------------------------------------------------------------------------------------
step "set up and verify: github verify-job writes hosted/verify for its nonce"
DISPATCH_CHECKOUT="$RUN/checkout-65-dispatch"
FAKE_GH_DIR="$RUN/fake-gh-65"
FAKE_GH_LOG="$RUN/fake-gh-65.log"
FAKE_RUNNER_DIR="$RUN/fake-runner-65"
SLUG=bongos/hosted-demo
git clone -q "$BARE" "$DISPATCH_CHECKOUT"
mkdir -p "$FAKE_GH_DIR" "$FAKE_RUNNER_DIR"
: >"$FAKE_GH_LOG"
# The host's files as set up lands them: each with a header hash of its own body. With
# FAKE_GH_NO_FINISH=1 a lane file comes without its bongos-finish step (edited by hand).
cat >"$FAKE_GH_DIR/gh" <<'PY'
#!/usr/bin/env python3
import base64, hashlib, json, os, sys, urllib.parse
args = sys.argv[1:]
with open(os.environ["FAKE_GH_LOG"], "a") as log:
    log.write(" ".join(args) + "\n")
runs = os.environ["FAKE_GH_LOG"] + ".runs"
if args[:2] == ["run", "list"]:
    print("[]")
elif args[:1] == ["api"] and len(args) > 1 and "/actions/runs/" in args[1]:
    # A run the scenario wrote down is answered as written; any other is not found.
    run_file = os.path.join(runs, args[1].rsplit("/", 1)[-1] + ".json")
    if not os.path.exists(run_file):
        sys.stderr.write("gh: Not Found (HTTP 404)\n")
        sys.exit(1)
    print(open(run_file).read())
elif args[:2] == ["workflow", "run"]:
    pass
elif args[:1] == ["api"] and len(args) > 1 and "/contents/" in args[1]:
    path = urllib.parse.unquote(args[1].split("/contents/", 1)[1].split("?", 1)[0])
    name = path.rsplit("/", 1)[-1]
    body = "name: 'fake " + name + "'\non:\n  workflow_dispatch:\njobs:\n  lane:\n    runs-on: x\n    steps:\n"
    body += "      - name: Job\n        id: bongos-job\n        run: 'true'\n"
    if not (name.startswith("bongos-lane-") and os.environ.get("FAKE_GH_NO_FINISH") == "1"):
        body += "      - name: Finish\n        id: bongos-finish\n        if: always()\n        run: 'true'\n"
    text = "# Generated by bongos.\n# bongos-generated: sha256=" + hashlib.sha256(body.encode()).hexdigest() + "\n" + body
    print(json.dumps({"content": base64.b64encode(text.encode()).decode(), "sha": "0"}))
else:
    sys.stderr.write("fake gh: not scripted: " + " ".join(args) + "\n")
    sys.exit(1)
PY
chmod +x "$FAKE_GH_DIR/gh"
# The runner's agent CLI: a version, every flag the runner needs, no auth subcommand.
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
# The runner's node sandbox starts (the smoke sandbox has none of its own).
printf '#!/bin/sh\nexit 0\n' >"$FAKE_RUNNER_DIR/bwrap"
chmod +x "$FAKE_RUNNER_DIR/claude" "$FAKE_RUNNER_DIR/bwrap"
verify_job() {
  env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_TWO" PATH="$FAKE_RUNNER_DIR:$FAKE_GH_DIR:$PATH" \
    BONGOS_ENGINE_ID=hosted-verify BONGOS_RUNNER_LABEL="$LABEL" \
    GITHUB_REPOSITORY="$SLUG" DEFAULT_BRANCH=main FAKE_GH_LOG="$FAKE_GH_LOG" \
    DEMO_TOKEN="$DEMO_TOKEN_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" \
    timeout 300 "$HEADLESS" github verify-job --project "$DISPATCH_CHECKOUT" --nonce "$1" </dev/null
}
# The record on the remote as one line: its nonce, passed and the paths it hashed.
verify_record() {
  local text
  text=$(git -C "$BARE" show refs/bongos/state/v1/hosted/verify:record.toml 2>/dev/null) || return 0
  python3 -I -c '
import sys, tomllib
record = tomllib.loads(tomllib.loads(sys.stdin.read())["body"])
failed = [c["name"] + ": " + c["reason"] for c in record.get("checks", []) if not c.get("passed")]
hashed = sorted(record.get("hashes", {}))
if sorted(record.get("contents", {})) != hashed:
    hashed = ["contents-differ-from-hashes"]
print(record.get("nonce", ""), record.get("passed", False), ",".join(hashed), "|".join(failed))
' <<<"$text"
}
! git -C "$BARE" rev-parse -q --verify refs/bongos/state/v1/hosted/verify >/dev/null || fail "a verify record exists before any verify job"
BAD_NONCE="bad-$(new_id)"
BAD_CODE=0
BAD_OUT=$(FAKE_GH_NO_FINISH=1 verify_job "$BAD_NONCE" 2>&1) || BAD_CODE=$?
[ "$BAD_CODE" != 0 ] || fail "verify-job with an edited lane file exited 0: $BAD_OUT"
BAD_RECORD=$(verify_record)
case "$BAD_RECORD" in
  "$BAD_NONCE False "*bongos-finish*) ;;
  *) fail "the failed verify's record does not say failed for its nonce, naming bongos-finish: $BAD_RECORD ($BAD_OUT)" ;;
esac
NONCE="smoke-$(new_id)"
VERIFY_OUT=$(verify_job "$NONCE" 2>&1) || fail "github verify-job failed: $VERIFY_OUT (gh calls: $(cat "$FAKE_GH_LOG"))"
for name in install sandbox agent "clone demo" profile "edited files" "safety steps" "private names"; do
  grep -qF "github verify-job: $name: passed" <<<"$VERIFY_OUT" || fail "the verify job did not pass $name: $VERIFY_OUT"
done
RECORD=$(verify_record)
EXPECTED_PATHS=".github/workflows/bongos-dispatch.yml,.github/workflows/bongos-lane-build.yml,.github/workflows/bongos-timer.yml,.github/workflows/bongos-verify.yml"
[ "$RECORD" = "$NONCE True $EXPECTED_PATHS " ] || fail "hosted/verify is not the passed record of $NONCE: $RECORD"
! grep -qF -e "$DEMO_TOKEN_VALUE" -e "$PROJECT_TOKEN_VALUE" <<<"$VERIFY_OUT" || fail "a token value is in the verify job's output"
DISPATCH_REAL=$(cd "$DISPATCH_CHECKOUT" && pwd -P)
dispatch_hosts() {
  local pid
  for pid in $(pgrep -f -- '--engine-host' || true); do
    if tr '\0' '\n' <"/proc/$pid/cmdline" 2>/dev/null | grep -qxF -- "$DISPATCH_REAL"; then
      echo "$pid"
    fi
  done
}
dispatch_hosts_gone() { [ -z "$(dispatch_hosts)" ]; }
poll 120 "the verify job's engine host to exit" dispatch_hosts_gone || fail "the verify job's engine host still runs"
say "smoke: github verify-job wrote hosted/verify for nonce $NONCE: passed, $(tr ',' ' ' <<<"$EXPECTED_PATHS")"

# ---------------------------------------------------------------------------------------------
step "dispatcher: github dispatch starts the build job through a fake gh"
: >"$FAKE_GH_LOG"
# The engine id the generated dispatcher workflow sets, read from its golden file, not typed here.
DISPATCHER_ENGINE_ID=$(sed -n 's/^ *BONGOS_ENGINE_ID: *//p' \
  "$BONGOS_ROOT/crates/bongos_hosted_model/src/golden/host_is_project/bongos-dispatch.yml")
[ -n "$DISPATCHER_ENGINE_ID" ] || fail "the golden dispatcher workflow sets no BONGOS_ENGINE_ID"
dispatch_pass() {
  env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_TWO" PATH="$FAKE_GH_DIR:$PATH" \
    BONGOS_ENGINE_ID="$DISPATCHER_ENGINE_ID" BONGOS_RUNNER_LABEL="$LABEL" \
    GITHUB_REPOSITORY="$SLUG" DEFAULT_BRANCH=main FAKE_GH_LOG="$FAKE_GH_LOG" \
    timeout 240 "$HEADLESS" github dispatch --project "$DISPATCH_CHECKOUT" "$@" </dev/null
}
lane_runs() { grep -cxF "workflow run bongos-lane-build.yml --repo $SLUG --ref main -f slot=1" "$FAKE_GH_LOG" || true; }
timer_runs() { grep -cxF "workflow run bongos-timer.yml --repo $SLUG --ref main" "$FAKE_GH_LOG" || true; }
REPORT_OUT=$(dispatch_pass --report 2>&1) || fail "github dispatch --report failed: $REPORT_OUT (gh calls: $(cat "$FAKE_GH_LOG"))"
grep -qF -- "--report: nothing is dispatched" <<<"$REPORT_OUT" || fail "--report did not say it dispatches nothing: $REPORT_OUT"
grep -qF "build slot 1 (bongos-lane-build.yml): would start" <<<"$REPORT_OUT" || fail "--report did not name the start: $REPORT_OUT"
! grep -q "^workflow run" "$FAKE_GH_LOG" || fail "--report dispatched a workflow: $(cat "$FAKE_GH_LOG")"
! git -C "$BARE" rev-parse -q --verify refs/bongos/state/v1/hosted/pass >/dev/null || fail "--report wrote the pass record"
PASS_OUT=$(dispatch_pass 2>&1) || fail "github dispatch failed: $PASS_OUT (gh calls: $(cat "$FAKE_GH_LOG"))"
grep -qF "build slot 1 (bongos-lane-build.yml): started" <<<"$PASS_OUT" || fail "the pass did not start build slot 1: $PASS_OUT"
[ "$(lane_runs)" = 1 ] || fail "the lane workflow was not dispatched once with slot=1: $(cat "$FAKE_GH_LOG")"
[ "$(timer_runs)" = 1 ] || fail "the timer was not started once: $(cat "$FAKE_GH_LOG")"
PASS_RECORD=$(git -C "$BARE" show refs/bongos/state/v1/hosted/pass:record.toml 2>/dev/null) || fail "no hosted/pass record on the remote"
STARTED=$(python3 -I -c '
import sys, tomllib
record = tomllib.loads(tomllib.loads(sys.stdin.read())["body"])
print(" ".join("%s-%s" % (start["kind"], start["slot"]) for start in record.get("started", [])))
' <<<"$PASS_RECORD")
[ "$STARTED" = build-1 ] || fail "the pass record does not name the start build-1: $PASS_RECORD"
# Right after, the started run is not listed yet: it is pending, so nothing starts twice.
AGAIN_OUT=$(dispatch_pass 2>&1) || fail "the second github dispatch failed: $AGAIN_OUT"
[ "$(lane_runs)" = 1 ] || fail "the second pass started slot 1 again: $(cat "$FAKE_GH_LOG")"
[ "$(timer_runs)" = 1 ] || fail "the second pass started the timer again: $(cat "$FAKE_GH_LOG")"
poll 120 "the dispatcher's engine host to exit" dispatch_hosts_gone || fail "the dispatcher's engine host still runs"
[ -z "$(task_owner "$TASK_ID")" ] || fail "the dispatcher claimed the task: $(task_owner "$TASK_ID")"
say "smoke: github dispatch started bongos-lane-build.yml slot 1 and the timer once each: $(tr '\n' '|' <<<"$PASS_OUT")"

# ---------------------------------------------------------------------------------------------
step "job: the runner runs github job; the task is claimed, worked and its branch pushed"
git clone -q "$BARE" "$CHECKOUT"
# The runner has no settings file: under the runner label both the command line and the engine host
# read github_lanes.enabled (and every other setting) from the profile's [runner.settings].
[ ! -e "$HOME_TWO/$BONGOS_CONFIG_PATH/settings.json" ] || fail "the runner's home has a settings file"
[ -z "$(task_owner "$TASK_ID")" ] || fail "the task had an owner before the job started: $(task_owner "$TASK_ID")"
env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_TWO" \
  BONGOS_ENGINE_ID="$ENGINE_ID" BONGOS_RUNNER_LABEL="$LABEL" \
  BONGOS_HOSTED_RUN_ID=6500 BONGOS_HOSTED_RUN_ATTEMPT=1 BONGOS_HOSTED_RUN_URL=https://example.invalid/runs/6500 \
  DEMO_TOKEN="$DEMO_TOKEN_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" \
  timeout 300 "$HEADLESS" github job --project "$CHECKOUT" --kind build >"$JOB_OUT" 2>"$JOB_ERR" </dev/null &
JOB_PID=$!
job_running() { kill -0 "$JOB_PID" 2>/dev/null; }
claimed() {
  [ "$(task_owner "$TASK_ID")" = "$ENGINE_ID" ] && return 0
  job_running || fail "github job exited before the task was claimed: $(cat "$JOB_OUT") $(cat "$JOB_ERR")"
  return 1
}
poll 180 "the job's lane to claim the task" claimed || fail "the task was not claimed by $ENGINE_ID: $(cat "$JOB_OUT")"
say "smoke: $ENGINE_ID claimed the task"
# The task branch on the code remote, once it holds the note the workflow committed.
noted_branch() {
  local branch
  for branch in $(task_branches); do
    git -C "$CODE_BARE" show "$branch:note.txt" 2>/dev/null | grep -qxF "$GOAL" && { echo "$branch"; return 0; }
  done
  return 1
}
pushed() { noted_branch >/dev/null; }
poll 180 "the task branch with the workflow's note on the code remote" pushed ||
  fail "no task branch with the note reached $CODE_BARE (branches: $(task_branches | tr '\n' ' ')): $(cat "$JOB_OUT")"
BRANCH=$(noted_branch)
say "smoke: the workflow's work is on $BRANCH of the code remote"
job_done() { ! job_running; }
poll 240 "github job to exit" job_done || fail "github job did not exit: $(cat "$JOB_OUT")"
JOB_CODE=0
wait "$JOB_PID" || JOB_CODE=$?
[ "$JOB_CODE" = 0 ] || fail "github job exited $JOB_CODE: $(cat "$JOB_OUT") $(cat "$JOB_ERR")"
grep -qF "lanes stop sent" "$JOB_OUT" || fail "the job log does not say it stopped the lane: $(cat "$JOB_OUT")"
! grep -qF -e "$GOAL" -e "$TASK_ID" "$JOB_OUT" "$JOB_ERR" || fail "the job log holds task text: $(cat "$JOB_OUT")"
CHECKOUT_REAL=$(cd "$CHECKOUT" && pwd -P)
our_engine_hosts() {
  local pid
  for pid in $(pgrep -f -- '--engine-host' || true); do
    if tr '\0' '\n' <"/proc/$pid/cmdline" 2>/dev/null | grep -qxF -- "$CHECKOUT_REAL"; then
      echo "$pid"
    fi
  done
}
engines_gone() { [ -z "$(our_engine_hosts)" ]; }
poll 120 "the runner's engine host to exit" engines_gone || fail "the engine host still runs after the job"
# The token values stay out of the job's log, the job's detail file, the engine host's log and the
# checkout's git configuration (the credential helper reads them from the environment).
HOME_TWO_REAL=$(cd "$HOME_TWO" && pwd -P)
DETAIL=$(find "$HOME_TWO_REAL" -name hosted-job-build.log -print -quit)
[ -n "$DETAIL" ] || fail "no hosted-job-build.log detail file under $HOME_TWO_REAL"
HOST_LOGS=$(find "$HOME_TWO_REAL/${BONGOS_LOG_PATH%/*}" -name 'engine-host-*.log' 2>/dev/null)
[ -n "$HOST_LOGS" ] || fail "no engine host log under $HOME_TWO_REAL/${BONGOS_LOG_PATH%/*}"
for file in "$JOB_OUT" "$JOB_ERR" "$DETAIL" $HOST_LOGS "$CHECKOUT/.git/config"; do
  [ -f "$file" ] || fail "$file is missing"
  ! grep -qF -e "$DEMO_TOKEN_VALUE" -e "$PROJECT_TOKEN_VALUE" "$file" || fail "a token value is in $file"
done
say "smoke: no token value in the job log, its detail file, the engine host log or the checkout's .git/config"
say "smoke: github job exited 0 with its lane at rest; its log holds no task text: $(tr '\n' '|' <"$JOB_OUT")"

# ---------------------------------------------------------------------------------------------
step "time limit and give-back: a job past its deadline gives its task back with job-time-limit"
SLOW_GOAL="Slow hosted note"
SLOW_ID=$(new_id)
SLOW_CHECKOUT="$RUN/checkout-65-slow"
SLOW_OUT="$RUN/job-65-slow.out"
SLOW_ERR="$RUN/job-65-slow.err"
FINISH_OUT="$RUN/finish-65.out"
PROJECT_BRANCH=main
# The new task and the short job, landed on the project's branch as a person's commit would be.
EDIT="$RUN/edit-65"
git clone -q "$BARE" "$EDIT"
mkdir -p "$EDIT/definitions/tasks/slow-note"
cat >"$EDIT/definitions/tasks/slow-note/task.toml" <<TOML
schema = 1
id = "$SLOW_ID"
goal = "$SLOW_GOAL"
kind = "pr-ship"
created = $(iso_now)
work_kind = "docs"

[[todos]]
id = "$(new_id)"
name = "implement"
TOML
python3 -I - "$EDIT/definitions/github/github.toml" <<'PY'
import sys
path = sys.argv[1]
text = open(path).read()
text = text.replace("[timing]\n", "[timing]\njob_minutes = 21\nstop_new_work_minutes = 15\n", 1)
open(path, "w").write(text)
PY
grep -qx 'job_minutes = 21' "$EDIT/definitions/github/github.toml" || fail "the timing edit did not apply: $(cat "$EDIT/definitions/github/github.toml")"
git -C "$EDIT" add -A
git -C "$EDIT" "${GIT_ID[@]}" commit -qm "a slow task and a short job"
git -C "$EDIT" push -q origin "HEAD:refs/heads/$PROJECT_BRANCH"
code_refs() { git -C "$CODE_BARE" for-each-ref --format='%(refname) %(objectname)' | sort; }
CODE_REFS_BEFORE=$(code_refs)
git clone -q "$BARE" "$SLOW_CHECKOUT"
[ -z "$(task_owner "$SLOW_ID")" ] || fail "the slow task had an owner before its job: $(task_owner "$SLOW_ID")"
runner_env() {
  env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_TWO" \
    BONGOS_ENGINE_ID="$ENGINE_ID" BONGOS_RUNNER_LABEL="$LABEL" \
    BONGOS_HOSTED_RUN_ID=6501 BONGOS_HOSTED_RUN_ATTEMPT=1 BONGOS_HOSTED_RUN_URL=https://example.invalid/runs/6501 \
    DEMO_TOKEN="$DEMO_TOKEN_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" "$@"
}
runner_env timeout 420 "$HEADLESS" github job --project "$SLOW_CHECKOUT" --kind build >"$SLOW_OUT" 2>"$SLOW_ERR" </dev/null &
SLOW_PID=$!
slow_running() { kill -0 "$SLOW_PID" 2>/dev/null; }
slow_claimed() {
  [ "$(task_owner "$SLOW_ID")" = "$ENGINE_ID" ] && return 0
  slow_running || fail "github job exited before the slow task was claimed: $(cat "$SLOW_OUT") $(cat "$SLOW_ERR")"
  return 1
}
poll 180 "the job's lane to claim the slow task" slow_claimed || fail "the slow task was not claimed by $ENGINE_ID: $(cat "$SLOW_OUT")"
say "smoke: $ENGINE_ID claimed the slow task"
slow_done() { ! slow_running; }
# The deadline is one minute after the job started; the cancel, the push and the release follow.
poll 300 "the slow job to reach its deadline and exit" slow_done || fail "github job did not exit after its deadline: $(cat "$SLOW_OUT")"
SLOW_CODE=0
wait "$SLOW_PID" || SLOW_CODE=$?
[ "$SLOW_CODE" = 0 ] || fail "the slow job exited $SLOW_CODE: $(cat "$SLOW_OUT") $(cat "$SLOW_ERR")"
grep -qF "the job's time is up" "$SLOW_OUT" || fail "the job log does not say its time was up: $(cat "$SLOW_OUT")"
grep -qF "give-back: done (the job's end)" "$SLOW_OUT" || fail "the job log does not show its end give-back: $(cat "$SLOW_OUT")"
! grep -qF -e "$SLOW_GOAL" -e "$SLOW_ID" "$SLOW_OUT" "$SLOW_ERR" || fail "the slow job's log holds task text: $(cat "$SLOW_OUT")"
# The record: released (no owner), with the note of a timed-out try, and not kept halted.
# Prints the owner, the note's class, its attempts and the record's kept state.
slow_note() {
  git -C "$BARE" show "refs/bongos/state/v1/task/$SLOW_ID:record.toml" 2>/dev/null | python3 -I -c '
import sys, tomllib
body = tomllib.loads(sys.stdin.read()).get("body", "")
record = tomllib.loads(body) if isinstance(body, str) else body
note = record.get("note") or {}
print("%s %s %s %s" % ("owned" if record.get("lane") else "released", note.get("class", "none"), note.get("attempts", 0), str(record.get("state") or "none").lower()))
'
}
NOTE_NOW=$(slow_note) || fail "the slow task has no record on the remote after the give-back"
NOTE_STATE=${NOTE_NOW##* }
[ "$NOTE_STATE" != halted ] || fail "the slow task's released record is kept halted: $NOTE_NOW"
NOTE_NOW=${NOTE_NOW% *}
[ "$NOTE_NOW" = "released job-time-limit 1" ] || fail "the slow task's record is not released with a job-time-limit note: $NOTE_NOW"
# The work is on the code remote: the task's branch or its work-in-progress ref moved.
CODE_REFS_AFTER=$(code_refs)
[ "$CODE_REFS_AFTER" != "$CODE_REFS_BEFORE" ] || fail "the give-back pushed nothing to the code remote: $CODE_REFS_AFTER"
SLOW_REAL=$(cd "$SLOW_CHECKOUT" && pwd -P)
slow_hosts_gone() {
  local pid
  for pid in $(pgrep -f -- '--engine-host' || true); do
    if tr '\0' '\n' <"/proc/$pid/cmdline" 2>/dev/null | grep -qxF -- "$SLOW_REAL"; then
      return 1
    fi
  done
  return 0
}
poll 120 "the slow job's engine host to exit" slow_hosts_gone || fail "the slow job's engine host still runs"
# The workflow's finish step, with no host running: it finds the claim given back and changes nothing.
RECORD_BEFORE=$(git -C "$BARE" rev-parse "refs/bongos/state/v1/task/$SLOW_ID")
PAUSE_BEFORE=$(git -C "$BARE" rev-parse -q --verify refs/bongos/state/v1/hosted/pause || true)
FINISH_CODE=0
runner_env timeout 240 "$HEADLESS" github finish --project "$SLOW_CHECKOUT" --kind build --class job-time-limit \
  >"$FINISH_OUT" 2>&1 </dev/null || FINISH_CODE=$?
[ "$FINISH_CODE" = 0 ] || fail "github finish exited $FINISH_CODE: $(cat "$FINISH_OUT")"
[ "$(git -C "$BARE" rev-parse "refs/bongos/state/v1/task/$SLOW_ID")" = "$RECORD_BEFORE" ] || fail "github finish rewrote the given-back record: $(slow_note)"
[ "$(git -C "$BARE" rev-parse -q --verify refs/bongos/state/v1/hosted/pause || true)" = "$PAUSE_BEFORE" ] || fail "github finish wrote a pause"
[ "$(code_refs)" = "$CODE_REFS_AFTER" ] || fail "github finish changed the code remote"
poll 120 "the finish step's engine host to exit" slow_hosts_gone || fail "the finish step's engine host still runs"
say "smoke: the slow job gave its task back at its deadline ($NOTE_NOW); github finish after it changed nothing"

# ---------------------------------------------------------------------------------------------
step "cancel: a cancel record for the run ends the job; the claim is released and the record deleted"
CANCEL_RUN_ID=6502
CANCEL_CHECKOUT="$RUN/checkout-65-cancel"
CANCEL_OUT="$RUN/job-65-cancel.out"
CANCEL_ERR="$RUN/job-65-cancel.err"
CANCEL_REF="refs/bongos/state/v1/hosted/cancel-$CANCEL_RUN_ID"
# A longer time limit than the slow stage's, so the deadline is far behind the cancel, and the
# smallest progress interval (1 second), so the lane publishes its progress soon after its run starts.
python3 -I - "$EDIT/definitions/github/github.toml" <<'PY'
import sys
path = sys.argv[1]
text = open(path).read()
text = text.replace("job_minutes = 21\n", "job_minutes = 60\nprogress_seconds = 1\n", 1)
open(path, "w").write(text)
PY
grep -qx 'job_minutes = 60' "$EDIT/definitions/github/github.toml" && grep -qx 'progress_seconds = 1' "$EDIT/definitions/github/github.toml" || fail "the timing edit did not apply: $(cat "$EDIT/definitions/github/github.toml")"
git -C "$EDIT" add -A
git -C "$EDIT" "${GIT_ID[@]}" commit -qm "a longer job"
git -C "$EDIT" push -q origin "HEAD:refs/heads/$PROJECT_BRANCH"
git clone -q "$BARE" "$CANCEL_CHECKOUT"
[ -z "$(task_owner "$SLOW_ID")" ] || fail "the slow task has an owner before the cancel job: $(task_owner "$SLOW_ID")"
cancel_env() {
  env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_TWO" \
    BONGOS_ENGINE_ID="$ENGINE_ID" BONGOS_RUNNER_LABEL="$LABEL" \
    BONGOS_HOSTED_RUN_ID="$CANCEL_RUN_ID" BONGOS_HOSTED_RUN_ATTEMPT=1 BONGOS_HOSTED_RUN_URL="https://example.invalid/runs/$CANCEL_RUN_ID" \
    DEMO_TOKEN="$DEMO_TOKEN_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" "$@"
}
cancel_env timeout 420 "$HEADLESS" github job --project "$CANCEL_CHECKOUT" --kind build >"$CANCEL_OUT" 2>"$CANCEL_ERR" </dev/null &
CANCEL_PID=$!
cancel_running() { kill -0 "$CANCEL_PID" 2>/dev/null; }
cancel_working() {
  grep -qF "lane build-1 is working" "$CANCEL_OUT" && return 0
  cancel_running || fail "github job exited before its lane worked: $(cat "$CANCEL_OUT") $(cat "$CANCEL_ERR")"
  return 1
}
poll 240 "the cancel job's lane to work the slow task" cancel_working || fail "the lane never worked: $(cat "$CANCEL_OUT")"
[ "$(task_owner "$SLOW_ID")" = "$ENGINE_ID" ] || fail "the slow task is not held by $ENGINE_ID while its run is live: $(task_owner "$SLOW_ID")"
# While the run is live the engine publishes its progress in its lane ref (a `progress` table of
# the lane's record); the record is read from the remote, and the cancel is written only after it
# held one, so the cancel cannot end the run before the first publish.
LANE_REF="refs/bongos/state/v1/lane/$ENGINE_ID/build-1"
lane_has_progress() {
  local text
  text=$(git -C "$BARE" show "$LANE_REF:record.toml" 2>/dev/null) || text=""
  if [ -n "$text" ] && python3 -I -c '
import sys, tomllib
body = tomllib.loads(sys.stdin.read()).get("body", "")
claim = tomllib.loads(body) if isinstance(body, str) else body
sys.exit(0 if isinstance(claim.get("progress"), dict) and claim["progress"].get("lifecycle") else 1)
' <<<"$text"; then
    return 0
  fi
  cancel_running || fail "github job exited before its lane published progress: $(cat "$CANCEL_OUT") $(cat "$CANCEL_ERR")"
  return 1
}
poll 240 "the lane ref to hold a progress table" lane_has_progress || fail "the lane ref never held a progress table: $(git -C "$BARE" show "$LANE_REF:record.toml" 2>&1)"
say "smoke: the lane ref of $ENGINE_ID held its progress while the run was live"
# The record the dispatcher's pass writes for a run it cancels, here written by hand.
HANDOFF=$(git -C "$BARE" show main:definitions/project.toml | sed -n 's/^handoff = \([0-9]*\)$/\1/p')
[ -n "$HANDOFF" ] || fail "no handoff number in the remote's project.toml"
FORMAT_BLOB=$(printf 'bongos-state 1\n' | git -C "$BARE" hash-object -w --stdin)
CANCEL_RECORD_TEXT=$(python3 -I -c 'import json, sys; print("schema = 1\nhandoff = %s\nbody = %s" % (sys.argv[1], json.dumps(sys.argv[2])))' \
  "$HANDOFF" "cancel")
CANCEL_BLOB=$(printf '%s\n' "$CANCEL_RECORD_TEXT" | git -C "$BARE" hash-object -w --stdin)
CANCEL_TREE=$(printf '100644 blob %s\tFORMAT\n100644 blob %s\trecord.toml\n' "$FORMAT_BLOB" "$CANCEL_BLOB" | git -C "$BARE" mktree)
CANCEL_COMMIT=$(git -C "$BARE" "${GIT_ID[@]}" commit-tree "$CANCEL_TREE" -m "hosted/cancel-$CANCEL_RUN_ID")
git -C "$BARE" update-ref "$CANCEL_REF" "$CANCEL_COMMIT"
say "smoke: wrote the cancel record for run $CANCEL_RUN_ID while the lane works"
cancel_done() { ! cancel_running; }
poll 240 "the cancelled job to exit" cancel_done || fail "github job did not exit after the cancel record: $(cat "$CANCEL_OUT")"
CANCEL_CODE=0
wait "$CANCEL_PID" || CANCEL_CODE=$?
[ "$CANCEL_CODE" = 0 ] || fail "the cancelled job exited $CANCEL_CODE: $(cat "$CANCEL_OUT") $(cat "$CANCEL_ERR")"
grep -qF "a cancel record names this run" "$CANCEL_OUT" || fail "the job log does not say a cancel record named the run: $(cat "$CANCEL_OUT")"
grep -qF "give-back: done (the job's end)" "$CANCEL_OUT" || fail "the job log does not show its end give-back: $(cat "$CANCEL_OUT")"
! grep -qF -e "$SLOW_GOAL" -e "$SLOW_ID" "$CANCEL_OUT" "$CANCEL_ERR" || fail "the cancelled job's log holds task text: $(cat "$CANCEL_OUT")"
# The claim is released with the note of a cancel, not kept halted, and the record is deleted.
CANCEL_NOTE=$(slow_note) || fail "the slow task has no record on the remote after the cancel"
[ "${CANCEL_NOTE##* }" != halted ] || fail "the cancelled task's record is kept halted: $CANCEL_NOTE"
CANCEL_NOTE=${CANCEL_NOTE% *}
case "$CANCEL_NOTE" in
  "released cancelled "*) ;;
  *) fail "the cancelled task's record is not released with a cancelled note: $CANCEL_NOTE" ;;
esac
[ -z "$(task_owner "$SLOW_ID")" ] || fail "the cancelled task still has an owner: $(task_owner "$SLOW_ID")"
! git -C "$BARE" rev-parse -q --verify "$CANCEL_REF" >/dev/null || fail "the cancel record is still on the remote after the give-back that honored it"
CANCEL_REAL=$(cd "$CANCEL_CHECKOUT" && pwd -P)
cancel_hosts_gone() {
  local pid
  for pid in $(pgrep -f -- '--engine-host' || true); do
    if tr '\0' '\n' <"/proc/$pid/cmdline" 2>/dev/null | grep -qxF -- "$CANCEL_REAL"; then
      return 1
    fi
  done
  return 0
}
poll 120 "the cancelled job's engine host to exit" cancel_hosts_gone || fail "the cancelled job's engine host still runs"
say "smoke: the cancel record ended the job; the task was given back ($CANCEL_NOTE) and the record deleted"

# ---------------------------------------------------------------------------------------------
step "dead job continued: a dead job is given back and the next job continues from pushed work"
DEAD_CHECKOUT="$RUN/checkout-65-dead"
# Each job of this stage runs on a fresh runner: a home of its own, as the runner's first.
HOME_DEAD=/tmp/h3
HOME_NEXT=/tmp/h4
for home in "$HOME_DEAD" "$HOME_NEXT"; do
  mkdir -p "$RUN/home${home#/tmp/h}-65"
  ln -sfn "$RUN/home${home#/tmp/h}-65" "$home"
  cp "$HOME_TWO/.gitconfig" "$home/.gitconfig"
done
NEXT_CHECKOUT="$RUN/checkout-65-next"
DEAD_OUT="$RUN/job-65-dead.out"
NEXT_OUT="$RUN/job-65-next.out"
NEXT_ERR="$RUN/job-65-next.err"
LANE_REF="refs/bongos/state/v1/lane/$ENGINE_ID/build-1"
WIP_REF="refs/bongos/wip/$SLOW_ID"
# Health actions on, a job long enough not to reach its deadline, and a snapshot every minute.
EDIT_DEAD="$RUN/edit-65-dead"
git clone -q "$BARE" "$EDIT_DEAD"
python3 -I - "$EDIT_DEAD/definitions/github/github.toml" <<'PY'
import sys
path = sys.argv[1]
text = open(path).read()
text = text.replace("job_minutes = 60\n", "job_minutes = 60\npush_interval_minutes = 1\n", 1)
text = text.replace("[switches]\n", "[switches]\nhealth_actions = true\n", 1)
open(path, "w").write(text)
PY
grep -qx 'health_actions = true' "$EDIT_DEAD/definitions/github/github.toml" && grep -qx 'push_interval_minutes = 1' "$EDIT_DEAD/definitions/github/github.toml" ||
  fail "the health edit did not apply: $(cat "$EDIT_DEAD/definitions/github/github.toml")"
git -C "$EDIT_DEAD" add definitions/github/github.toml
git -C "$EDIT_DEAD" "${GIT_ID[@]}" commit -qm "health actions on and a snapshot every minute"
git -C "$EDIT_DEAD" push -q origin "HEAD:refs/heads/$PROJECT_BRANCH"
# The pid of every process of a job: the command line's, its engine host's (named by the checkout)
# and all their descendants.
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
# The run id the slow task's claim names, empty when nobody owns it.
claim_run() {
  git -C "$BARE" show "refs/bongos/state/v1/task/$SLOW_ID:record.toml" 2>/dev/null | python3 -I -c '
import sys, tomllib
body = tomllib.loads(sys.stdin.read()).get("body", "")
record = tomllib.loads(body) if isinstance(body, str) else body
print(((record.get("run") or {}).get("run_id", "")) if record.get("lane") else "")
'
}
wip_now() { git -C "$CODE_BARE" rev-parse -q --verify "$WIP_REF" 2>/dev/null || true; }
WIP_BEFORE=$(wip_now)
git clone -q "$BARE" "$DEAD_CHECKOUT"
DEAD_REAL=$(cd "$DEAD_CHECKOUT" && pwd -P)
env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_DEAD" \
  BONGOS_ENGINE_ID="$ENGINE_ID" BONGOS_RUNNER_LABEL="$LABEL" \
  BONGOS_HOSTED_RUN_ID=6510 BONGOS_HOSTED_RUN_ATTEMPT=1 BONGOS_HOSTED_RUN_URL=https://example.invalid/runs/6510 \
  DEMO_TOKEN="$DEMO_TOKEN_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" \
  timeout 420 "$HEADLESS" github job --project "$DEAD_CHECKOUT" --kind build >"$DEAD_OUT" 2>&1 </dev/null &
DEAD_PID=$!
dead_running() { kill -0 "$DEAD_PID" 2>/dev/null; }
dead_claimed() {
  [ "$(task_owner "$SLOW_ID")" = "$ENGINE_ID" ] && [ "$(claim_run)" = 6510 ] && return 0
  dead_running || fail "the dead job exited before it claimed the slow task: $(cat "$DEAD_OUT")"
  return 1
}
poll 180 "run 6510 to take the slow task over" dead_claimed || fail "run 6510 did not claim the slow task: $(cat "$DEAD_OUT")"
dead_snapshot() {
  [ "$(wip_now)" != "$WIP_BEFORE" ] && [ -n "$(wip_now)" ] && return 0
  dead_running || fail "the dead job exited before its snapshot: $(cat "$DEAD_OUT")"
  return 1
}
poll 240 "run 6510's work-in-progress snapshot on the code remote" dead_snapshot ||
  fail "run 6510 pushed no snapshot to $WIP_REF: $(cat "$DEAD_OUT")"
DEAD_NOTE=$(git -C "$CODE_BARE" show "$(wip_now):note.txt" 2>&1) || true
[ "$(head -n1 <<<"$DEAD_NOTE")" = "$SLOW_GOAL" ] && [ "$(tail -n1 <<<"$DEAD_NOTE")" = continued ] ||
  fail "run 6510's snapshot does not hold the note it added to: $DEAD_NOTE"
# The runner dies: every process of the job, at once, with no give-back.
DEAD_PIDS=$(job_tree "$DEAD_REAL" "$DEAD_PID" | sort -u | tr '\n' ' ')
kill -KILL $DEAD_PIDS 2>/dev/null || true
wait "$DEAD_PID" 2>/dev/null || true
poll 60 "every process of run 6510 to be gone" hosts_of_gone "$DEAD_REAL" || fail "run 6510's engine host survived the kill"
[ "$(task_owner "$SLOW_ID")" = "$ENGINE_ID" ] || fail "the dead job's claim is gone before any give-back"
git -C "$BARE" rev-parse -q --verify "$LANE_REF" >/dev/null || fail "the dead job's lane ref is gone before any give-back"
say "smoke: run 6510 died holding the slow task, its work in $WIP_REF"
# The provider says run 6510 completed: the dispatcher's health step gives the claim back.
mkdir -p "$FAKE_GH_LOG.runs"
cat >"$FAKE_GH_LOG.runs/6510" <<JSON
{"id": 6510, "status": "completed", "conclusion": "failure", "run_attempt": 1, "path": ".github/workflows/bongos-lane-build.yml",
 "html_url": "https://example.invalid/runs/6510", "created_at": "$(iso_now)", "display_title": "bongos build-1"}
JSON
mv "$FAKE_GH_LOG.runs/6510" "$FAKE_GH_LOG.runs/6510.json"
: >"$FAKE_GH_LOG"
DISPATCH_CHECKOUT="$RUN/checkout-65-dispatch-dead"
git clone -q "$BARE" "$DISPATCH_CHECKOUT"
DISPATCH_REAL=$(cd "$DISPATCH_CHECKOUT" && pwd -P)
HEALTH_OUT=$(dispatch_pass 2>&1) || fail "github dispatch failed: $HEALTH_OUT (gh calls: $(cat "$FAKE_GH_LOG"))"
grep -qF "gave back: task $SLOW_ID of $ENGINE_ID (run 6510 attempt 1): runner-lost" <<<"$HEALTH_OUT" ||
  fail "the pass did not give the dead job's claim back: $HEALTH_OUT (gh calls: $(cat "$FAKE_GH_LOG"))"
grep -qxF "api repos/$SLUG/actions/runs/6510" "$FAKE_GH_LOG" || fail "the pass did not ask about run 6510: $(cat "$FAKE_GH_LOG")"
poll 120 "the dispatcher's engine host to exit" dispatch_hosts_gone || fail "the dispatcher's engine host still runs"
GIVEN=$(slow_note) || fail "the slow task has no record after the give-back"
case "$GIVEN" in
  "released runner-lost "*" none") ;;
  *) fail "the slow task's record is not released with a runner-lost note, unhalted: $GIVEN" ;;
esac
! git -C "$BARE" rev-parse -q --verify "$LANE_REF" >/dev/null || fail "the dead job's lane ref survived the give-back"
PASS_GAVE=$(git -C "$BARE" show refs/bongos/state/v1/hosted/pass:record.toml | python3 -I -c '
import sys, tomllib
record = tomllib.loads(tomllib.loads(sys.stdin.read())["body"])
print("|".join(record.get("gave_back", [])))
')
grep -qF "task $SLOW_ID of $ENGINE_ID" <<<"$PASS_GAVE" || fail "hosted/pass does not name the give-back: $PASS_GAVE"
say "smoke: github dispatch gave the dead job's claim back ($GIVEN): $(tr '\n' '|' <<<"$HEALTH_OUT")"
# The next job takes the task and continues from the dead job's snapshot.
git clone -q "$BARE" "$NEXT_CHECKOUT"
NEXT_REAL=$(cd "$NEXT_CHECKOUT" && pwd -P)
touch "$FINISH_SLOW"
env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_NEXT" \
  BONGOS_ENGINE_ID="$ENGINE_ID" BONGOS_RUNNER_LABEL="$LABEL" \
  BONGOS_HOSTED_RUN_ID=6511 BONGOS_HOSTED_RUN_ATTEMPT=1 BONGOS_HOSTED_RUN_URL=https://example.invalid/runs/6511 \
  DEMO_TOKEN="$DEMO_TOKEN_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" \
  timeout 420 "$HEADLESS" github job --project "$NEXT_CHECKOUT" --kind build >"$NEXT_OUT" 2>"$NEXT_ERR" </dev/null &
NEXT_PID=$!
next_done() { ! kill -0 "$NEXT_PID" 2>/dev/null; }
poll 300 "run 6511 to finish the slow task and exit" next_done || fail "run 6511 did not exit: $(cat "$NEXT_OUT")"
NEXT_CODE=0
wait "$NEXT_PID" || NEXT_CODE=$?
[ "$NEXT_CODE" = 0 ] || fail "run 6511 exited $NEXT_CODE: $(cat "$NEXT_OUT") $(cat "$NEXT_ERR")"
poll 120 "run 6511's engine host to exit" hosts_of_gone "$NEXT_REAL" || fail "run 6511's engine host still runs"
# The dead job's note, continued: run 6511 started at its snapshot and added one line.
CONTINUED_NOTE=$(printf '%s\ncontinued' "$DEAD_NOTE")
continued_branch() {
  local branch
  for branch in $(task_branches); do
    [ "$(git -C "$CODE_BARE" show "$branch:note.txt" 2>/dev/null)" = "$CONTINUED_NOTE" ] && { echo "$branch"; return 0; }
  done
  return 1
}
CONTINUED=$(continued_branch) || fail "no task branch holds the dead job's work continued by run 6511 (branches: $(task_branches | tr '\n' ' '); $(for branch in $(task_branches); do printf '%s: %s; ' "$branch" "$(git -C "$CODE_BARE" show "$branch:note.txt" 2>/dev/null | tr '\n' '|')"; done)): $(cat "$NEXT_OUT")"
! grep -qF -e "$SLOW_GOAL" -e "$SLOW_ID" "$NEXT_OUT" "$NEXT_ERR" || fail "run 6511's log holds task text: $(cat "$NEXT_OUT")"
say "smoke: run 6511 continued the dead job's pushed work; $CONTINUED holds it with one more line"

# ---------------------------------------------------------------------------------------------
step "a trigger job: a firing record is claimed by one job, which fires the trigger once"
FIRING_ID=demo-1
FIRING_REF="refs/bongos/state/v1/hosted/firing-$FIRING_ID"
# The project declares one trigger (its timer never comes due here) and the slow task becomes a
# quick one, so the lane that follows the firing finishes it and the job ends.
# The branch moved since this checkout last pushed (the dead job's work and its continuation).
git -C "$EDIT" fetch -q origin "$PROJECT_BRANCH"
git -C "$EDIT" checkout -q --detach FETCH_HEAD
mkdir -p "$EDIT/definitions/triggers"
cat >"$EDIT/definitions/triggers/triggers.toml" <<TOML
schema = 1

[[trigger]]
name = "demo-note"
on = { timer = { at = ["03:00"] } }
action = { workflow = "fake job", task = "$TASK_ID" }
TOML
sed -i 's/^goal = "Slow hosted note"$/goal = "Quick hosted note"/' "$EDIT/definitions/tasks/slow-note/task.toml"
grep -qx 'goal = "Quick hosted note"' "$EDIT/definitions/tasks/slow-note/task.toml" || fail "the task edit did not apply"
git -C "$EDIT" add -A
git -C "$EDIT" "${GIT_ID[@]}" commit -qm "a trigger and a quick task"
git -C "$EDIT" push -q origin "HEAD:refs/heads/$PROJECT_BRANCH"
# The record the dispatcher's pass writes for a workflow action, here written by hand.
FIRING_BODY=$(python3 -I -c 'import json, sys; print(json.dumps(sys.argv[1]))' 'trigger = "demo-note"
due = 1
')
FIRING_TEXT=$(printf 'schema = 1\nhandoff = %s\nbody = %s' "$HANDOFF" "$FIRING_BODY")
FIRING_BLOB=$(printf '%s\n' "$FIRING_TEXT" | git -C "$BARE" hash-object -w --stdin)
FIRING_TREE=$(printf '100644 blob %s\tFORMAT\n100644 blob %s\trecord.toml\n' "$FORMAT_BLOB" "$FIRING_BLOB" | git -C "$BARE" mktree)
FIRING_COMMIT=$(git -C "$BARE" "${GIT_ID[@]}" commit-tree "$FIRING_TREE" -m "hosted/firing-$FIRING_ID")
git -C "$BARE" update-ref "$FIRING_REF" "$FIRING_COMMIT"
firing_claim_run() {
  git -C "$BARE" show "$FIRING_REF:record.toml" 2>/dev/null | python3 -I -c '
import sys, tomllib
body = tomllib.loads(sys.stdin.read()).get("body", "")
record = tomllib.loads(body) if isinstance(body, str) else body
print((record.get("claimed") or {}).get("run_id", ""))
'
}
[ -z "$(firing_claim_run)" ] || fail "the firing record is claimed before any job"
run_firing_job() {
  local run_id=$1 checkout=$2 out=$3
  git clone -q "$BARE" "$checkout"
  env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_TWO" \
    BONGOS_ENGINE_ID="$ENGINE_ID" BONGOS_RUNNER_LABEL="$LABEL" BONGOS_HOSTED_ROLE=lane \
    BONGOS_HOSTED_RUN_ID="$run_id" BONGOS_HOSTED_RUN_ATTEMPT=1 BONGOS_HOSTED_RUN_URL="https://example.invalid/runs/$run_id" \
    DEMO_TOKEN="$DEMO_TOKEN_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" \
    timeout 420 "$HEADLESS" github job --project "$checkout" --kind build --firing "$FIRING_ID" >"$out" 2>"$out.err" </dev/null
}
FIRE_ONE_OUT="$RUN/job-65-fire-1.out"
FIRE_ONE_CODE=0
run_firing_job 6503 "$RUN/checkout-65-fire-1" "$FIRE_ONE_OUT" || FIRE_ONE_CODE=$?
[ "$FIRE_ONE_CODE" = 0 ] || fail "the trigger job exited $FIRE_ONE_CODE: $(cat "$FIRE_ONE_OUT") $(cat "$FIRE_ONE_OUT.err")"
grep -qF "firing $FIRING_ID" "$FIRE_ONE_OUT" || fail "the job log does not name its firing: $(cat "$FIRE_ONE_OUT")"
grep -qF "github job: firing: done (the trigger)" "$FIRE_ONE_OUT" || fail "the job log does not show the firing: $(cat "$FIRE_ONE_OUT")"
[ "$(firing_claim_run)" = 6503 ] || fail "the firing record is not claimed by run 6503: $(git -C "$BARE" show "$FIRING_REF:record.toml" 2>&1)"
FIRE_ONE_REAL=$(cd "$RUN/checkout-65-fire-1" && pwd -P)
fire_one_hosts_gone() {
  local pid
  for pid in $(pgrep -f -- '--engine-host' || true); do
    if tr '\0' '\n' <"/proc/$pid/cmdline" 2>/dev/null | grep -qxF -- "$FIRE_ONE_REAL"; then
      return 1
    fi
  done
  return 0
}
poll 120 "the trigger job's engine host to exit" fire_one_hosts_gone || fail "the trigger job's engine host still runs"
# A second job with the same firing id finds the record claimed and fires nothing.
FIRE_TWO_OUT="$RUN/job-65-fire-2.out"
FIRE_TWO_CODE=0
run_firing_job 6504 "$RUN/checkout-65-fire-2" "$FIRE_TWO_OUT" || FIRE_TWO_CODE=$?
[ "$FIRE_TWO_CODE" = 0 ] || fail "the second trigger job exited $FIRE_TWO_CODE: $(cat "$FIRE_TWO_OUT") $(cat "$FIRE_TWO_OUT.err")"
[ "$(firing_claim_run)" = 6503 ] || fail "the second job took the claim: $(firing_claim_run)"
DETAILS=$(find "$HOME_TWO_REAL" -name hosted-job-build.log -print)
[ -n "$DETAILS" ] && grep -hF "firing: not fired: ClaimedElsewhere" $DETAILS >/dev/null </dev/null || fail "no detail file says the second job did not fire: $DETAILS"
say "smoke: the trigger job claimed firing $FIRING_ID and fired once; a second job with the same id fired nothing"

# ---------------------------------------------------------------------------------------------
# The stages that are not built yet, each with the step that passes it.
for pending in "merged (step 27: waits for results shared with the hosted dispatcher)" \
  "publish, flag, keys and gate not asked (step 39)"; do
  say "stage-pending $pending"
done
