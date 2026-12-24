# Scenario for feature 104-check-fan-out-hosted: a fan of checks shards spread over hosted jobs.
# Sourced by script/bongos/smoke after the base flow (the app is quit, final.png exists), inside the
# bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the proxy and the helpers of lib.sh.
# Debug builds only. Modelled on scenario 96, whose project setup, hand over, run-time fake `gh` and
# bare remotes it reuses; the scenario acts as the dispatcher and as the fan runner.
#
# Setup: a project, Orchard Shards, with one hosted lane kind `build` (runner label bongos-smoke),
# two code repositories (`orchard`, the tasks' repository, and `lanes`, the workflow host, so every
# other repository is private), its hosted settings with `caps.fan_out = 8` and
# `fan.job_minutes = 180`, a fix queue `fixes`, the flaky registry `definitions/checks/flaky.toml`
# listing `tests: billing::retry` (no item yet), and the workflow "shard checks": a program node
# lists eight shards, a per-item `fan_out` with `spread = true` runs the checks node `suite`
# (`use = "checks"`, `with.item = "{{item}}"`, `max_minutes = 150`) once per shard, a program join
# reads the eight verdicts, commits them as reports/shards.txt and passes or fails the run, and the
# shipped merge brings a passed run into the task branch. The task's check `tests` is not required
# (the workflow routes on the shards; a parameterized run satisfies no task row) and runs a fake
# test runner that fails what the control files in $SCRATCH name for a shard (`flaky`: once per
# tree; `broken`: always) and prints the private repository's slug. The user settings name neither
# `github_lanes.fan_out_checks` nor `task_checks.flaky_parameterized`: both are on by default.
#
# The stages run in this order and the run stops at the first that fails:
#   1. verify: `github verify-job` passes.
#   2. spread: the first task's run places a fan of eight checks branches (`max_minutes = 150`
#      validated under `fan.job_minutes = 180`). As the dispatcher the scenario starts round 1 with
#      the eight indexes; as the fan runner it runs `github branch` for each. Shard 3's registered
#      flaky test fails once and passes on its reruns inside the branch. The run succeeds with eight
#      pass verdicts, no agent started and cost 0; shard 3's parameterized record is classified per
#      test and its output names the cleared test, from which the run view builds its "flaky tests
#      cleared" line; exactly one fix item is filed for the test.
#   3. private names: no hosted record the branch jobs wrote, no branch result and no adopted
#      evidence record or output holds the private slugs or a token.
#   4. local: with `caps.fan_out = 2` the fan of the second task runs whole inside its run, and the
#      same definition gives the same eight verdicts and the same cleared test; still one item.
#   5. unregistered: the third task's shard 5 fails `ledger::sum`, which is not registered; the
#      run fails, and that shard's verdict names its evidence, which the lane job adopted with the
#      failing test, the branch origin and the shard's output; nothing is filed for it.
#   6. programs: the lane rule switches to the workflow "shard programs", whose spread branch is a
#      script program node; the fourth task's eight shards run in eight `github branch` jobs, each
#      branch's state document names the run's task and branch (as the run's own join reads them,
#      never `detached`), and no hosted record or branch result holds a private name.
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 104-check-fan-out-hosted skipped under BONGOS_STOCK=1: the stock run has no hosted lanes"
  return 0
fi

for tool in git python3 pgrep timeout; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  # The engine host logs of the runner homes, where a hosted job's engine says what it did.
  local log
  for log in $(find "$RUN"/home-104-* -name 'engine-host-*.log' 2>/dev/null); do
    echo "bongos: --- $log (tail)" >&2
    tail -n 60 "$log" >&2 || true
  done
  exit 1
}

HOME_ONE=$HOME
HOME_JOB="$RUN/home-104-job"
HOME_BRANCH="$RUN/home-104-branch"
mkdir -p "$HOME_JOB" "$HOME_BRANCH"

CONFIG_DIR="$HOME_ONE/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME_ONE/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
SEED="$RUN/seed-104"
BARE="$RUN/remote-104/orchard-shards.git"
CODE_BARE="$RUN/remote-104/orchard.git"
CODE="$RUN/code-104/orchard"
CODE_SLUG=bongos-smoke/orchard
CODE_URL="https://github.com/$CODE_SLUG.git"
# The workflow host, a second code repository: with it named, every other repository is private.
HOST_BARE="$RUN/remote-104/lane-host.git"
HOST_KEY=lanes
HOST_URL="https://github.com/bongos-smoke/lane-host.git"
NOTE="$HOME_ONE/note-104.txt"
SCRATCH="$RUN/shards-104"
RUNS_LOG="$SCRATCH/runs.log"
AGENT_LOG="$RUN/agent-104.log"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
HEADLESS="$(dirname "$BONGOS_BIN")/bongos-headless"
ENGINE_ID=hosted-build-1
LABEL=bongos-smoke
SLUG=bongos/orchard-shards
PROJECT_URL="https://github.com/$SLUG.git"
SHARDS=(shard-1 shard-2 shard-3 shard-4 shard-5 shard-6 shard-7 shard-8)
DEMO_TOKEN_VALUE="demo-token-$(cat /proc/sys/kernel/random/uuid)"
PROJECT_TOKEN_VALUE="project-token-$(cat /proc/sys/kernel/random/uuid)"
HOST_TOKEN_VALUE="host-token-$(cat /proc/sys/kernel/random/uuid)"
# What no branch result or evidence may carry: the private code repository's slug and the tokens.
PRIVATE=("$CODE_SLUG" "$SLUG" "$DEMO_TOKEN_VALUE" "$PROJECT_TOKEN_VALUE" "$HOST_TOKEN_VALUE")

# --- Input (as scenario 96) ------------------------------------------------------------------

choose() {
  act type_text "$1"
  act keys Return
}

focus_center() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  # The left half: the restored session's right pane may be the base flow's terminal.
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

# --- The remote ------------------------------------------------------------------------------

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }
main_names() { git -C "$BARE" show main:definitions/project.toml 2>/dev/null | grep -qE "$1"; }
has_state() { [ -n "$(git -C "$BARE" for-each-ref --format='%(refname)' 'refs/bongos/state/' 2>/dev/null)" ]; }
# The fan request records on the project remote (hosted/fan-f<hex>), one id per line.
fan_requests() {
  git -C "$BARE" for-each-ref --format='%(refname)' refs/bongos/state/v1/hosted/ |
    sed -n 's|^refs/bongos/state/v1/hosted/fan-\(f[0-9a-f]*\)$|\1|p'
}
# Every fan record (requests, results and evidence) on the project remote.
fan_records() { git -C "$BARE" for-each-ref --format='%(refname)' 'refs/bongos/state/v1/hosted/fan-*'; }
# Every fan ref (heads and branches) on the code repository.
fan_refs() { git -C "$CODE_BARE" for-each-ref --format='%(refname)' refs/bongos/fan/; }
# The states of request <id>'s indexes, space-separated (requested, dispatched-<round>, ...).
request_states() {
  local text
  text=$(git -C "$BARE" show "refs/bongos/state/v1/hosted/fan-$1:record.toml" 2>/dev/null) || return 0
  python3 -I -c '
import sys, tomllib
record = tomllib.loads(tomllib.loads(sys.stdin.read())["body"])
print(" ".join(record.get("indexes", [])))
' <<<"$text"
}
# Appends every hosted record on the project remote to $RUN/hosted-records-104.txt, so the scan for
# private names reads what each branch job wrote before the run's cleanup deletes it.
keep_hosted_records() {
  local ref
  for ref in $(git -C "$BARE" for-each-ref --format='%(refname)' 'refs/bongos/state/v1/hosted/'); do
    case "$ref" in */hosted/verify) continue ;; esac
    { echo "== $ref"; git -C "$BARE" show "$ref:record.toml" 2>/dev/null || true; } >>"$RUN/hosted-records-104.txt"
  done
}
# The signature of a test of check `tests`, as the registry and the fix queue name it.
signature() {
  python3 -I -c 'import hashlib, sys; print("flaky-" + hashlib.sha256(b"tests\0" + sys.argv[1].encode()).hexdigest()[:16])' "$1"
}
# How many items of the remote queue `fixes` carry signature <signature>.
queue_items_of() {
  local text
  text=$(git -C "$BARE" show "refs/bongos/state/v1/queue/fixes:record.toml" 2>/dev/null) || { echo 0; return 0; }
  python3 -I -c '
import sys, tomllib
record = tomllib.loads(tomllib.loads(sys.stdin.read())["body"])
print(sum(1 for item in record.get("items", []) if sys.argv[1] in repr(item)))
' "$1" <<<"$text"
}

# --- The project ---------------------------------------------------------------------------------

write_task() {
  mkdir -p "$1/definitions/tasks/$2"
  cat >"$1/definitions/tasks/$2/task.toml" <<TOML
schema = 1
id = "$3"
goal = "$4"
kind = "pr-ship"
created = $(iso_now)
work_kind = "docs"
repositories = ["orchard"]

[[todos]]
id = "$(new_id)"
name = "implement"

[checks]
inherit = "none"

[[checks.check]]
name = "tests"
run = "checks/run-tests"
result_file = true
# The workflow routes on the shards' verdicts; a parameterized run satisfies no task row.
required = false
flaky = { rate_percent = 100 }
TOML
}

build_seed() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions/lanes" "$SEED/definitions/github" "$SEED/definitions/profiles/runner" \
    "$SEED/definitions/workflows/shard-checks" "$SEED/definitions/checks" "$SEED/definitions/queues"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  PROJECT_ID=$(new_id)
  TASK_ID=$(new_id)
  cat >"$SEED/definitions/project.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
title = "Orchard Shards"
repositories = ["orchard", "$HOST_KEY"]

[rebalance]
on_landing = false

[code_repository.orchard]
url = "$CODE_URL"
token = "DEMO_TOKEN"

[code_repository.$HOST_KEY]
url = "$HOST_URL"
token = "HOST_TOKEN"
TOML
  cat >"$SEED/definitions/task.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
goal = "Orchard Shards"
kind = "other"
created = $(iso_now)
TOML
  write_task "$SEED" run-shards "$TASK_ID" "Run the shards"
  cat >"$SEED/definitions/lanes/lanes.toml" <<TOML
schema = 1
owner = "top"

[[kind]]
name = "build"
runner = "$LABEL"
areas = false
rules = ["shards"]
unattended = false

[rules.shards]
work_kind = "docs"
state = ["ready", "in-progress"]
workflow = "shard checks"
TOML
  cat >"$SEED/definitions/github/github.toml" <<TOML
schema = 1
workflow_host = "$HOST_KEY"
trigger_kind = "build"

[switches]
dispatch = true

[caps]
fan_out = 8

[tokens]
project = "PROJECT_TOKEN"
project_repository = "PROJECT_REPO_URL"
actions = "job"

[timing]
idle_exit_seconds = 10

[fan]
retries = 1
poll_seconds = 1
job_minutes = 180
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

[runner.settings.confinement]
task_checks = false

[runner.settings.project_authority]
enabled = true
fresh_seconds = 5
refresh_interval_seconds = 5
max_writes_per_minute = 600
TOML
  # The registry: one known flaky test of `tests`, with no item yet.
  cat >"$SEED/definitions/checks/flaky.toml" <<'TOML'
version = 1

[registry]
queue = "fixes"

[[test]]
check = "tests"
key = "billing::retry"
group = "billing"
first_seen = "seeded"
TOML
  {
    printf '#!/usr/bin/env python3\nCONTROL = %s\nNAME = %s\n' \
      "$(python3 -I -c 'import sys; print(repr(sys.argv[1]))' "$SCRATCH")" \
      "$(python3 -I -c 'import sys; print(repr(sys.argv[1]))' "$CODE_SLUG")"
    cat <<'PY'
# A fake test runner for one shard (the items list names it). The control file `flaky` lists
# "<shard> <test>" lines that fail the first time they run in a tree and pass after; `broken`
# lists ones that always fail. It logs one line a run to runs.log: "<shard> <failing...>".
import json
import os
import sys


def listed(name):
    try:
        return [line.split() for line in open(os.path.join(CONTROL, name)) if line.strip()]
    except OSError:
        return []


if os.environ.get("BONGOS_CHECK_SCOPE") == "items":
    items = [line.strip() for line in open(os.environ["BONGOS_CHECK_ITEMS"]) if line.strip()]
else:
    items = ["*"]
shard = items[0] if items else "*"
failing = []
for line_shard, test in listed("flaky"):
    marker = ".flaked-" + test.replace(":", "_")
    if line_shard == shard and not os.path.exists(marker):
        open(marker, "w").close()
        failing.append(test)
for line_shard, test in listed("broken"):
    if line_shard == shard:
        failing.append(test)
with open(os.path.join(CONTROL, "runs.log"), "a") as log:
    log.write("%s %s\n" % (shard, " ".join(failing)))
print("testing %s of %s" % (shard, NAME))
for test in failing:
    print("FAIL " + test)
summary = "%d failing" % len(failing) if failing else "all passed"
with open(os.environ["BONGOS_CHECK_RESULT"], "w") as out:
    json.dump({"summary": summary, "failing": failing}, out)
sys.exit(1 if failing else 0)
PY
  } >"$SEED/definitions/checks/run-tests"
  chmod +x "$SEED/definitions/checks/run-tests"
  cat >"$SEED/definitions/queues/queues.toml" <<'TOML'
schema = 1

[[queue]]
name = "fixes"
dedupe = "signature"
max_attempts = 3
unattended = false
item = { signature = { type = "text" }, kind = { type = "text", optional = true }, check = { type = "text", optional = true }, test = { type = "text", optional = true }, group = { type = "text", optional = true }, task = { type = "text", optional = true }, run = { type = "text", optional = true }, evidence = { type = "text", optional = true }, title = { type = "text", optional = true } }
TOML
  cat >"$SEED/definitions/workflows/shard-checks/workflow.toml" <<'TOML'
schema = 1
name = "shard checks"
description = "Run the checks of each shard in a branch of its own"
start = "list"

[nodes.list]
kind = "program"
purpose = "List the shards"
script = "list.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { shards = { type = "list", of = "text" } }
routes = [{ fan_out = { over = "shards", to = "suite", spread = true } }]

[nodes.suite]
kind = "program"
purpose = "Run the checks of one shard"
use = "checks"
with = { checks = ["tests"], item = "{{item}}" }
max_minutes = 150
routes = [{ to = "collect" }]

[nodes.collect]
kind = "program"
purpose = "Read the verdicts of the shards"
join = { wait = "all" }
script = "collect.py"
language = "python"
permissions = { commands = ["git"], network = [], mcp = [] }
output = { result = { type = "choice", values = ["pass", "fail"] }, verdicts = { type = "text" } }
routes = [
  { when = { result = "pass" }, to = "merge" },
  { when = { result = "fail" }, to = "failed" },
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

[ends.failed]
kind = "failure"
reason = "a shard failed its checks"

[ends.stuck]
kind = "failure"
reason = "merge conflict needs a hand"
TOML
  cat >"$SEED/definitions/workflows/shard-checks/list.py" <<PY
import json
import os

with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"shards": $(printf '"%s",' "${SHARDS[@]}" | sed 's/^/[/; s/,$/]/')}, out)
PY
  cat >"$SEED/definitions/workflows/shard-checks/collect.py" <<'PY'
import json
import os
import subprocess

state = json.load(open(os.environ["BONGOS_STATE"]))
suite = state["results"].get("suite", [])
if isinstance(suite, dict):
    suite = [{"branch": "root", "result": suite}]
verdicts = sorted((entry["branch"], entry["result"].get("verdict", "")) for entry in suite)
passed = len(verdicts) == 8 and all(verdict == "pass" for _, verdict in verdicts)
text = "; ".join("%s %s" % pair for pair in verdicts)
# The verdicts as the run's change: reports/shards.txt, committed in the run's tree.
tree = state["paths"]["worktree"]
os.makedirs(os.path.join(tree, "reports"), exist_ok=True)
with open(os.path.join(tree, "reports", "shards.txt"), "w") as report:
    report.write(text + "\n")
for git in (["add", "reports"], ["-c", "user.name=bongos", "-c", "user.email=bongos@example.invalid",
                                 "commit", "-qm", "the shard verdicts"]):
    subprocess.run(["git", "-C", tree] + git, capture_output=True)
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "pass" if passed else "fail",
               "verdicts": text}, out)
PY
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the orchard shards project"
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
      { "name": "orchard", "path": "$CODE", "deployments": true, "branch_template": "{slug}" }
    ]
  },
  "project_authority": { "enabled": true, "fresh_seconds": 5, "refresh_interval_seconds": 5 },
  "lanes": { "reevaluate_interval": 2, "on_interruption": "ask", "host": { "idle_exit_seconds": 600 } }
}
JSON
}

# set_list <name> [line...]: writes the control file <name> (aside, then renamed).
set_list() {
  local name=$1
  shift
  printf '%s\n' "$@" >"$SCRATCH/.$name"
  mv -f "$SCRATCH/.$name" "$SCRATCH/$name"
}

# ---------------------------------------------------------------------------------------------
step "setup: a project with a spread fan of checks shards, handed over to github by keys"
mkdir -p "$RUN/config-backup" "$SCRATCH"
: >"$RUNS_LOG"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-104.json"
for home in "$HOME_ONE" "$HOME_JOB" "$HOME_BRANCH"; do
  printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$home/.gitconfig"
done
for home in "$HOME_JOB" "$HOME_BRANCH"; do
  printf '[url "%s"]\n\tinsteadOf = %s\n' "$CODE_BARE" "$CODE_URL" >>"$home/.gitconfig"
  printf '[url "%s"]\n\tinsteadOf = %s\n' "$HOST_BARE" "$HOST_URL" >>"$home/.gitconfig"
  printf '[url "%s"]\n\tinsteadOf = %s\n' "$BARE" "$PROJECT_URL" >>"$home/.gitconfig"
done
mkdir -p "$(dirname "$CODE_BARE")"
git init -q --bare -b main "$CODE_BARE"
git init -q -b main "$CODE"
printf '# orchard\n' >"$CODE/README.md"
# The runner's flaky markers stay out of every tree's changes.
printf '.flaked-*\n' >"$CODE/.gitignore"
git -C "$CODE" add README.md .gitignore
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
git -C "$CODE" push -q "$CODE_BARE" main
git init -q --bare -b main "$HOST_BARE"
git -C "$CODE" push -q "$HOST_BARE" main
build_seed
mkdir -p "$RUN/no-bwrap-104"
printf '#!/bin/sh\necho "bwrap is not available in this scenario" >&2\nexit 1\n' >"$RUN/no-bwrap-104/bwrap"
chmod +x "$RUN/no-bwrap-104/bwrap"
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
cp "$RUN/config-backup/settings-104.json" "$SETTINGS_FILE"
say "smoke: the orchard shards project is under github authority on $BARE"

# ---------------------------------------------------------------------------------------------
step "verify: github verify-job passes with the fan file"
FAKE_GH_DIR="$RUN/fake-gh-104"
FAKE_GH_LOG="$RUN/fake-gh-104.log"
FAKE_RUNNER_DIR="$RUN/fake-runner-104"
FAKE_NODE_DIR="$RUN/fake-node-104"
mkdir -p "$FAKE_GH_DIR" "$FAKE_RUNNER_DIR" "$FAKE_NODE_DIR" "$FAKE_GH_LOG.runs"
: >"$FAKE_GH_LOG"
# Scenario 96's fake gh, unchanged.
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
    if args[2] == "bongos-fan.yml":
        inputs = dict(value.split("=", 1) for flag_name, value in zip(args, args[1:]) if flag_name == "-f")
        number = 7000 + len([name for name in os.listdir(runs) if name.startswith("7")])
        run = {"id": number, "workflow": "bongos-fan.yml", "status": "in_progress", "conclusion": None,
               "url": "https://example.invalid/runs/%d" % number,
               "created_at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
               "name": "bongos fan %s r%s" % (inputs["request"], inputs["round"])}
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
chmod +x "$FAKE_GH_DIR/gh"
# The verify job's agent CLI and sandbox, as scenario 96 has them.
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
# The agent CLI the runs could find: it answers a version or help probe, and any session it is
# asked for is logged to $AGENT_LOG and refused. A fan of checks starts none.
cat >"$FAKE_NODE_DIR/claude" <<SH
#!/bin/sh
case "\$1" in
  --version) echo "2.1.400 (Claude Code)"; exit 0 ;;
  --help)
    for flag in --print --output-format --verbose --model --permission-mode --allowedTools \\
      --max-turns --json-schema --append-system-prompt-file --session-id --resume \\
      --disallowedTools --max-budget-usd --settings --mcp-config; do
      echo "  \$flag <value>  a flag"
    done
    exit 0 ;;
esac
echo "claude \$*" >>"$AGENT_LOG"
exit 1
SH
chmod +x "$FAKE_RUNNER_DIR/claude" "$FAKE_RUNNER_DIR/bwrap" "$FAKE_NODE_DIR/claude"
VERIFY_CHECKOUT="$RUN/checkout-104-verify"
git clone -q "$BARE" "$VERIFY_CHECKOUT"
VERIFY_OUT=$(env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_JOB" \
  PATH="$FAKE_RUNNER_DIR:$FAKE_GH_DIR:$PATH" BONGOS_ENGINE_ID=hosted-verify BONGOS_RUNNER_LABEL="$LABEL" \
  GITHUB_REPOSITORY="$SLUG" DEFAULT_BRANCH=main FAKE_GH_LOG="$FAKE_GH_LOG" \
  DEMO_TOKEN="$DEMO_TOKEN_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" HOST_TOKEN="$HOST_TOKEN_VALUE" PROJECT_REPO_URL="$PROJECT_URL" \
  timeout 300 "$HEADLESS" github verify-job --project "$VERIFY_CHECKOUT" --nonce "smoke-104-$(new_id)" </dev/null 2>&1) ||
  fail "github verify-job failed: $VERIFY_OUT (gh calls: $(cat "$FAKE_GH_LOG"))"
say "smoke: github verify-job passed"

# --- The runner, the dispatcher and the fan runner (as scenario 96) ----------------------------

runner_env() {
  env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_JOB" \
    PATH="$RUN/no-bwrap-104:$FAKE_NODE_DIR:$FAKE_GH_DIR:$PATH" FAKE_GH_LOG="$FAKE_GH_LOG" \
    GITHUB_REPOSITORY="$SLUG" DEFAULT_BRANCH=main BONGOS_RUNNER_LABEL="$LABEL" \
    DEMO_TOKEN="$DEMO_TOKEN_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" HOST_TOKEN="$HOST_TOKEN_VALUE" PROJECT_REPO_URL="$PROJECT_URL" "$@"
}
lane_run_file() {
  printf '{"id": %s, "workflow": "bongos-lane-build.yml", "status": "%s", "conclusion": null, "url": "https://example.invalid/runs/%s", "created_at": "%s", "name": "bongos build-1"}\n' \
    "$1" "$2" "$1" "$(iso_now)" >"$FAKE_GH_LOG.runs/$1.json"
}
DISPATCHER_ENGINE_ID=$(sed -n 's/^ *BONGOS_ENGINE_ID: *//p' \
  "$BONGOS_ROOT/crates/bongos_hosted_model/src/golden/host_is_project/bongos-dispatch.yml")
[ -n "$DISPATCHER_ENGINE_ID" ] || fail "the golden dispatcher workflow sets no BONGOS_ENGINE_ID"
DISPATCH_N=0
dispatch_pass() {
  DISPATCH_N=$((DISPATCH_N + 1))
  local checkout="$RUN/checkout-104-dispatch-$DISPATCH_N"
  git clone -q "$BARE" "$checkout"
  runner_env HOME="$HOME_BRANCH" BONGOS_ENGINE_ID="$DISPATCHER_ENGINE_ID" \
    timeout 240 "$HEADLESS" github dispatch --project "$checkout" </dev/null
}
BRANCH_N=0
branch_job() {
  BRANCH_N=$((BRANCH_N + 1))
  local checkout="$RUN/checkout-104-branch-$BRANCH_N" run_id
  run_id=$(fan_run_id "$1" "$2")
  git clone -q "$BARE" "$checkout"
  # BRANCH_PATH, when set, is the branch job's PATH (the program stage gives it the real bwrap).
  runner_env ${BRANCH_PATH:+PATH="$BRANCH_PATH"} HOME="$HOME_BRANCH" BONGOS_ENGINE_ID="hosted-branch-$1-$3" BONGOS_HOSTED_ROLE=branch \
    BONGOS_HOSTED_RUN_ID="$run_id" BONGOS_HOSTED_RUN_ATTEMPT=1 BONGOS_HOSTED_RUN_URL="https://example.invalid/runs/$run_id" \
    timeout 300 "$HEADLESS" github branch --project "$checkout" --request "$1" --round "$2" --index "$3" </dev/null
}
fan_run_id() {
  python3 -I - "$FAKE_GH_LOG.runs" "bongos fan $1 r$2" <<'PY'
import json, os, sys
for name in sorted(os.listdir(sys.argv[1])):
    run = json.load(open(os.path.join(sys.argv[1], name)))
    if run.get("name") == sys.argv[2]:
        print(run["id"])
PY
}
complete_run() {
  python3 -I - "$FAKE_GH_LOG.runs/$1.json" <<'PY'
import json, sys
run = json.load(open(sys.argv[1]))
run.update(status="completed", conclusion="success")
json.dump(run, open(sys.argv[1], "w"))
PY
}
fan_dispatches() {
  sed -n 's/^workflow run bongos-fan.yml .* -f request=\([^ ]*\) -f round=\([^ ]*\) -f indexes=\([^ ]*\) .*$/\1 \2 \3/p' "$FAKE_GH_LOG"
}

# The event logs of the lane job's runs, one path per line.
run_logs() { find "$HOME_JOB" -name events.jsonl -path '*/runs/*' 2>/dev/null | sort; }
# evidence_text [id]: the evidence records in the lane jobs' checks state (each job's checkout has
# a state store of its own), or the one whose key ends in <id>, each with the output it names.
evidence_text() {
  python3 -I - "$HOME_JOB" "$@" <<'PY'
import os, sqlite3, sys, tomllib
stores = sorted(os.path.join(top, "state.db") for top, _, files in os.walk(sys.argv[1])
                if "state.db" in files and os.path.basename(top) == "state")
for store in stores:
    db = sqlite3.connect("file:" + store + "?mode=ro", uri=True)
    for key, value in db.execute("select key, value_toml from kv where namespace = 'checks.evidence'"):
        if len(sys.argv) > 2 and not key.endswith(sys.argv[2]):
            continue
        print("== %s" % key)
        print(value)
        path = (tomllib.loads(value).get("value", {}).get("output") or {}).get("Path")
        if path and os.path.isdir(path):
            for name in sorted(os.listdir(path)):
                print("-- %s" % name)
                print(open(os.path.join(path, name), errors="replace").read())
PY
}

# start_job <tag> <lane run id>: starts `github job` in the background as JOB_PID, with its output
# in $RUN/job-104-<tag>.out and .err, and notes the run logs that exist before it.
start_job() {
  JOB_TAG=$1
  JOB_OUT="$RUN/job-104-$1.out"
  JOB_ERR="$RUN/job-104-$1.err"
  run_logs >"$RUN/logs-before-104-$1.txt"
  local checkout="$RUN/checkout-104-job-$1"
  git clone -q "$BARE" "$checkout"
  lane_run_file "$2" in_progress
  runner_env BONGOS_ENGINE_ID="$ENGINE_ID" \
    BONGOS_HOSTED_RUN_ID="$2" BONGOS_HOSTED_RUN_ATTEMPT=1 BONGOS_HOSTED_RUN_URL="https://example.invalid/runs/$2" \
    timeout 900 "$HEADLESS" github job --project "$checkout" --kind build >"$JOB_OUT" 2>"$JOB_ERR" </dev/null &
  JOB_PID=$!
}
job_running() { kill -0 "$JOB_PID" 2>/dev/null; }
job_said() { echo "$(cat "$JOB_OUT") $(cat "$JOB_ERR")"; }
# end_job: waits for the job to exit; JOB_CODE holds its code and RUN_LOG the event log of its run.
end_job() {
  job_done() { ! job_running; }
  poll 600 "github job ($JOB_TAG) to exit" job_done || fail "github job ($JOB_TAG) did not exit: $(job_said)"
  JOB_CODE=0
  wait "$JOB_PID" || JOB_CODE=$?
  # The lane's dispatcher run has a log too; the task's run is the one with the fan's node.
  RUN_LOG=$(comm -13 "$RUN/logs-before-104-$JOB_TAG.txt" <(run_logs) | while read -r log; do
    if grep -q '"node":"list"' "$log"; then echo "$log"; fi
  done | head -n1)
  [ -n "$RUN_LOG" ] || fail "github job ($JOB_TAG) exited $JOB_CODE with no run log: $(job_said)"
}
# placed_request: waits for the job's run to place its fan and prints the request id.
wait_placed() {
  placed() {
    [ -n "$(fan_requests)" ] && return 0
    job_running || fail "github job exited before its run placed the fan: $(job_said)"
    return 1
  }
  poll 300 "the job's run to place its fan (a hosted/fan request on the remote)" placed ||
    fail "no fan request reached the remote: $(job_said)"
  REQUEST=$(fan_requests)
  [ "$(wc -l <<<"$REQUEST")" = 1 ] || fail "more than one fan request: $REQUEST"
}
# run_spread: dispatches round 1 of $REQUEST with the eight indexes and runs each branch job,
# keeping the hosted records each one wrote.
run_spread() {
  local expected index out
  expected="requested requested requested requested requested requested requested requested"
  [ "$(request_states "$REQUEST")" = "$expected" ] ||
    fail "the request does not hold eight requested indexes: $(request_states "$REQUEST")"
  out=$(dispatch_pass 2>&1) || fail "github dispatch failed: $out (gh calls: $(cat "$FAKE_GH_LOG"))"
  [ "$(fan_dispatches | tail -n 1)" = "$REQUEST 1 [0,1,2,3,4,5,6,7]" ] ||
    fail "the pass did not start round 1 with the eight indexes: $(fan_dispatches) ($out)"
  for index in 0 1 2 3 4 5 6 7; do
    out=$(branch_job "$REQUEST" 1 "$index" 2>&1) || fail "github branch $index failed: $out"
    keep_hosted_records
  done
  complete_run "$(fan_run_id "$REQUEST" 1)"
}

# report <events.jsonl>: the run as JSON: its end, its cost, the agent sessions, the collect
# node's result and the last result of each shard by its item.
report() {
  python3 -I - "$1" <<'PY'
import json, sys
events = [json.loads(line) for line in open(sys.argv[1]) if line.strip()]
items, last, cost, sessions, ended, collect = [], {}, 0.0, 0, None, None
for event in events:
    if event["event"] == "NodeFinished":
        cost += event.get("cost_usd", 0) or 0
        if event.get("session_id") or event.get("turns"):
            sessions += 1
        key = event["key"]
        if key["node"] == "list" and event.get("result"):
            items = event["result"].get("shards", [])
        if key["node"] == "collect":
            collect = event.get("result")
        if key["node"] == "suite":
            index = key.get("branch", [["list", -1]])[0][1]
            last[index] = event.get("result") or {"failure": event.get("failure")}
    if event["event"] == "Ended":
        ended = event
shards = {items[index] if 0 <= index < len(items) else str(index): result for index, result in last.items()}
print(json.dumps({"ended": ended, "cost": cost, "sessions": sessions, "collect": collect, "shards": shards}))
PY
}
# rq <report file> <expression> [args...]: evaluates an expression on the report `r` (`A` the args).
rq() { python3 -I -c 'import json, sys; r = json.load(open(sys.argv[1])); A = sys.argv[3:]; print(eval(sys.argv[2]))' "$@"; }
rq_true() { [ "$(rq "$@")" = True ]; }
ended_as() { rq "$1" 'str((r["ended"] or {}).get("state", "")).lower()'; }

RETRY_SIG=$(signature billing::retry)
CLEARED="tests: billing::retry (shard-3)"

# ---------------------------------------------------------------------------------------------
step "spread: eight checks shards in eight branch jobs; a registered flake clears in its branch"
set_list flaky "shard-3 billing::retry"
set_list broken
: >"$RUNS_LOG"
: >"$RUN/hosted-records-104.txt"
start_job spread 6600
wait_placed
SPREAD_REQUEST=$REQUEST
say "smoke: the run placed request $REQUEST (max_minutes 150 under fan.job_minutes 180)"
run_spread
end_job
[ "$JOB_CODE" = 0 ] || fail "github job exited $JOB_CODE: $(job_said)"
SPREAD_REPORT="$RUN/report-104-spread.json"
report "$RUN_LOG" >"$SPREAD_REPORT"
[ "$(ended_as "$SPREAD_REPORT")" = succeeded ] || fail "the spread run did not succeed: $(cat "$SPREAD_REPORT")"
rq_true "$SPREAD_REPORT" 'sorted(r["shards"]) == sorted(A) and all(s.get("verdict") == "pass" for s in r["shards"].values())' "${SHARDS[@]}" ||
  fail "the run does not hold eight pass verdicts: $(cat "$SPREAD_REPORT")"
rq_true "$SPREAD_REPORT" 'r["cost"] == 0 and r["sessions"] == 0' || fail "the run cost something or ran an agent: $(cat "$SPREAD_REPORT")"
[ ! -e "$AGENT_LOG" ] || fail "an agent was started: $(cat "$AGENT_LOG")"
rq_true "$SPREAD_REPORT" 'r["shards"]["shard-3"].get("cleared") == [A[0]] and "flaky" in r["shards"]["shard-3"].get("summary", "")' "$CLEARED" ||
  fail "shard 3 does not name its cleared flaky test: $(rq "$SPREAD_REPORT" 'r["shards"].get("shard-3")')"
rq_true "$SPREAD_REPORT" 'all(not s.get("cleared") for k, s in r["shards"].items() if k != "shard-3")' ||
  fail "a shard other than 3 cleared a test: $(cat "$SPREAD_REPORT")"
# The parameterized record of shard 3 was classified per test: its failing test reran in the
# branch (its first run failed it, the reruns passed), and no other shard reran anything.
[ "$(grep -c '^shard-3 billing::retry$' "$RUNS_LOG")" = 1 ] || fail "shard 3 did not fail billing::retry once: $(cat "$RUNS_LOG")"
[ "$(grep -c '^shard-3 $' "$RUNS_LOG")" -ge 2 ] || fail "billing::retry was not rerun in shard 3: $(cat "$RUNS_LOG")"
for shard in "${SHARDS[@]}"; do
  [ "$shard" = shard-3 ] || [ "$(grep -c "^$shard " "$RUNS_LOG")" = 1 ] || fail "$shard ran other than once: $(cat "$RUNS_LOG")"
done
one_item() { [ "$(queue_items_of "$RETRY_SIG")" = 1 ]; }
poll 120 "one fix item for billing::retry on the remote queue" one_item ||
  fail "the queue does not hold exactly one item for billing::retry: $(git -C "$BARE" show refs/bongos/state/v1/queue/fixes:record.toml 2>&1)"
records_gone() { [ -z "$(fan_records)" ] && [ -z "$(fan_refs)" ]; }
poll 60 "the fan's records and refs to be deleted" records_gone || fail "the fan left records or refs: $(fan_records) $(fan_refs)"
say "smoke: eight pass verdicts, cost 0, no agent; shard 3 cleared '$CLEARED'; one fix item"

# ---------------------------------------------------------------------------------------------
step "no private name in any hosted record, branch result or adopted evidence"
grep -q 'fan-' "$RUN/hosted-records-104.txt" || fail "no fan record was kept for the scan"
evidence_text >"$RUN/evidence-104-spread.txt"
grep -q '^\[value.origin\]' "$RUN/evidence-104-spread.txt" || fail "no adopted evidence names its origin: $(head -c 2000 "$RUN/evidence-104-spread.txt")"
grep -q '^testing shard-3 of ' "$RUN/evidence-104-spread.txt" || fail "the adopted evidence holds no output of shard 3: $(head -c 2000 "$RUN/evidence-104-spread.txt")"
rq "$SPREAD_REPORT" 'json.dumps(r["shards"])' >"$RUN/results-104-spread.txt"
for name in "${PRIVATE[@]}"; do
  for file in "$RUN/hosted-records-104.txt" "$RUN/evidence-104-spread.txt" "$RUN/results-104-spread.txt"; do
    ! grep -qF -- "$name" "$file" || fail "$(basename "$file") holds the private name $name: $(grep -F -- "$name" "$file" | head -n 3)"
  done
done
say "smoke: no repository name or token in $(grep -c '^== ' "$RUN/hosted-records-104.txt") hosted records or the adopted evidence"

# ---------------------------------------------------------------------------------------------
step "local: with caps.fan_out = 2 the same definition runs inside the run, with equal verdicts"
EDIT="$RUN/edit-104"
git clone -q "$BARE" "$EDIT"
LOCAL_ID=$(new_id)
write_task "$EDIT" run-shards-locally "$LOCAL_ID" "Run the shards locally"
python3 -I - "$EDIT/definitions/github/github.toml" <<'PY'
import sys
path = sys.argv[1]
text = open(path).read().replace("[caps]\nfan_out = 8\n", "[caps]\nfan_out = 2\n", 1)
open(path, "w").write(text)
PY
grep -qx 'fan_out = 2' "$EDIT/definitions/github/github.toml" || fail "the cap edit did not apply"
git -C "$EDIT" add -A
git -C "$EDIT" "${GIT_ID[@]}" commit -qm "a second task and a fan-out cap of 2"
git -C "$EDIT" push -q origin HEAD:refs/heads/main
FAN_RUNS_BEFORE=$(fan_dispatches | wc -l)
: >"$RUNS_LOG"
start_job local 6601
inside() {
  [ -z "$(fan_requests)" ] || fail "the capped fan was placed: $(fan_requests)"
  ! job_running
}
poll 600 "the capped job to run its fan inside and exit" inside || fail "the capped job did not exit: $(job_said)"
end_job
[ "$JOB_CODE" = 0 ] || fail "the capped job exited $JOB_CODE: $(job_said)"
[ "$(fan_dispatches | wc -l)" = "$FAN_RUNS_BEFORE" ] || fail "a fan round was dispatched for the capped fan: $(fan_dispatches)"
LOCAL_REPORT="$RUN/report-104-local.json"
report "$RUN_LOG" >"$LOCAL_REPORT"
[ "$(ended_as "$LOCAL_REPORT")" = succeeded ] || fail "the local run did not succeed: $(cat "$LOCAL_REPORT")"
verdicts_of() { rq "$1" 'json.dumps({k: [s.get("verdict"), s.get("cleared")] for k, s in sorted(r["shards"].items())})'; }
[ "$(verdicts_of "$LOCAL_REPORT")" = "$(verdicts_of "$SPREAD_REPORT")" ] ||
  fail "the local verdicts $(verdicts_of "$LOCAL_REPORT") differ from the spread ones $(verdicts_of "$SPREAD_REPORT")"
[ "$(rq "$LOCAL_REPORT" 'r["collect"]["verdicts"]')" = "$(rq "$SPREAD_REPORT" 'r["collect"]["verdicts"]')" ] ||
  fail "the join read other verdicts locally: $(rq "$LOCAL_REPORT" 'r["collect"]') vs $(rq "$SPREAD_REPORT" 'r["collect"]')"
poll 60 "still one fix item for billing::retry" one_item || fail "the local flake filed a second item"
say "smoke: inside the run: $(verdicts_of "$LOCAL_REPORT"), equal to the spread run's"

# ---------------------------------------------------------------------------------------------
step "unregistered: shard 5 fails ledger::sum, which no entry lists; the run fails with its evidence"
EDIT="$RUN/edit-104-broken"
git clone -q "$BARE" "$EDIT"
BROKEN_ID=$(new_id)
write_task "$EDIT" run-shards-broken "$BROKEN_ID" "Run the shards once more"
python3 -I - "$EDIT/definitions/github/github.toml" <<'PY'
import sys
path = sys.argv[1]
text = open(path).read().replace("[caps]\nfan_out = 2\n", "[caps]\nfan_out = 8\n", 1)
open(path, "w").write(text)
PY
git -C "$EDIT" add -A
git -C "$EDIT" "${GIT_ID[@]}" commit -qm "a third task and the cap of 8 again"
git -C "$EDIT" push -q origin HEAD:refs/heads/main
set_list flaky
set_list broken "shard-5 ledger::sum"
: >"$RUNS_LOG"
start_job broken 6602
wait_placed
[ "$REQUEST" != "$SPREAD_REQUEST" ] || fail "the third task reused the first request $REQUEST"
run_spread
end_job
BROKEN_REPORT="$RUN/report-104-broken.json"
report "$RUN_LOG" >"$BROKEN_REPORT"
[ "$(ended_as "$BROKEN_REPORT")" = failed ] || fail "the run with an unregistered failure did not fail (job exit $JOB_CODE): $(cat "$BROKEN_REPORT")"
rq_true "$BROKEN_REPORT" 'r["shards"]["shard-5"].get("verdict") == "fail" and r["shards"]["shard-5"].get("failing") == ["tests"]' ||
  fail "shard 5 does not fail its check tests: $(rq "$BROKEN_REPORT" 'r["shards"].get("shard-5")')"
rq_true "$BROKEN_REPORT" 'all(s.get("verdict") == "pass" for k, s in r["shards"].items() if k != "shard-5")' ||
  fail "a shard other than 5 did not pass: $(cat "$BROKEN_REPORT")"
EVIDENCE_ID=$(rq "$BROKEN_REPORT" '(r["shards"]["shard-5"].get("evidence") or [""])[0]')
[ -n "$EVIDENCE_ID" ] || fail "shard 5's verdict names no evidence: $(rq "$BROKEN_REPORT" 'r["shards"]["shard-5"]')"
evidence_text "$EVIDENCE_ID" >"$RUN/evidence-104-broken.txt"
# The record names the failing test, its origin is the branch, and its output is the shard's.
grep -qx 'failing = \["ledger::sum"\]' "$RUN/evidence-104-broken.txt" && grep -q '^\[value.origin\]' "$RUN/evidence-104-broken.txt" &&
  grep -q '^FAIL ledger::sum$' "$RUN/evidence-104-broken.txt" && grep -q '^testing shard-5 of ' "$RUN/evidence-104-broken.txt" ||
  fail "the lane job holds no evidence $EVIDENCE_ID naming ledger::sum: $(head -c 2000 "$RUN/evidence-104-broken.txt")"
[ "$(queue_items_of "$(signature ledger::sum)")" = 0 ] || fail "the unregistered failure filed an item"
poll 60 "the fan's records and refs to be deleted" records_gone || fail "the fan left records or refs: $(fan_records) $(fan_refs)"
say "smoke: the run failed; shard 5 failed ledger::sum with its adopted evidence $EVIDENCE_ID; nothing filed for it"

# ---------------------------------------------------------------------------------------------
step "programs: eight script program shards in eight branch jobs read the run's task and branch"
EDIT="$RUN/edit-104-programs"
git clone -q "$BARE" "$EDIT"
PROGRAM_ID=$(new_id)
write_task "$EDIT" run-shards-programs "$PROGRAM_ID" "Run the program shards"
FLOW="$EDIT/definitions/workflows/shard-programs"
mkdir -p "$FLOW"
cp "$EDIT/definitions/workflows/shard-checks/list.py" "$FLOW/list.py"
sed -e 's/^name = "shard checks"$/name = "shard programs"/' -e '/^\[nodes.suite\]$/,/^routes/d' \
  "$EDIT/definitions/workflows/shard-checks/workflow.toml" >"$FLOW/workflow.toml"
cat >>"$FLOW/workflow.toml" <<'TOML'

[nodes.suite]
kind = "program"
purpose = "Read one shard's branch document"
script = "probe.py"
language = "python"
with = { shard = "{{item}}" }
max_minutes = 30
permissions = { commands = [], network = [], mcp = [] }
output = { verdict = { type = "choice", values = ["pass"] }, shard = { type = "text" }, task = { type = "text" }, branch = { type = "text" }, run = { type = "text" } }
routes = [{ to = "collect" }]
TOML
cat >"$FLOW/probe.py" <<'PY'
import json
import os

state = json.load(open(os.environ["BONGOS_STATE"]))
run = state["run"]
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"verdict": "pass", "shard": state["settings"]["shard"], "task": run["task_id"],
               "branch": run["branch"], "run": run["id"]}, out)
PY
# The join of the checks workflow, plus the run's own task and branch from its state document.
sed -e 's/^output = { result = \(.*\), verdicts = { type = "text" } }$/output = { result = \1, verdicts = { type = "text" }, task = { type = "text" }, branch = { type = "text" } }/' \
  -i "$FLOW/workflow.toml"
sed -e 's/^               "verdicts": text}, out)$/               "verdicts": text, "task": state["run"]["task_id"], "branch": state["run"]["branch"]}, out)/' \
  "$EDIT/definitions/workflows/shard-checks/collect.py" >"$FLOW/collect.py"
grep -q 'task = { type = "text" }, branch' "$FLOW/workflow.toml" && grep -q '"task": state' "$FLOW/collect.py" &&
  [ "$(grep -c '^\[nodes.suite\]$' "$FLOW/workflow.toml")" = 1 ] || fail "the program workflow edit did not apply: $(cat "$FLOW/workflow.toml")"
sed -i 's/^workflow = "shard checks"$/workflow = "shard programs"/' "$EDIT/definitions/lanes/lanes.toml"
grep -qx 'workflow = "shard programs"' "$EDIT/definitions/lanes/lanes.toml" || fail "the lane rule edit did not apply"
git -C "$EDIT" add -A
git -C "$EDIT" "${GIT_ID[@]}" commit -qm "a fourth task and a fan of program shards"
git -C "$EDIT" push -q origin HEAD:refs/heads/main
: >"$RUNS_LOG"
: >"$RUN/hosted-records-104.txt"
start_job programs 6603
wait_placed
# A branch job's run is unattended, so its program runs only in the OS sandbox: the branch jobs
# get the real bwrap (the lane job keeps the stub).
BRANCH_PATH="$FAKE_NODE_DIR:$FAKE_GH_DIR:$PATH"
run_spread
unset BRANCH_PATH
end_job
! grep -q '^unavailable = ' "$RUN/hosted-records-104.txt" ||
  fail "a program branch did not run in its branch job: $(grep '^unavailable = ' "$RUN/hosted-records-104.txt" | sort -u)"
[ "$JOB_CODE" = 0 ] || fail "the program job exited $JOB_CODE: $(job_said)"
PROGRAM_REPORT="$RUN/report-104-programs.json"
report "$RUN_LOG" >"$PROGRAM_REPORT"
[ "$(ended_as "$PROGRAM_REPORT")" = succeeded ] || fail "the program run did not succeed: $(cat "$PROGRAM_REPORT")"
rq_true "$PROGRAM_REPORT" 'sorted(r["shards"]) == sorted(A) and all(s.get("shard") == k for k, s in r["shards"].items())' "${SHARDS[@]}" ||
  fail "the run does not hold the eight program shards: $(cat "$PROGRAM_REPORT")"
# Each branch read the run's task and branch, the same the run's own join read, never `detached`.
rq_true "$PROGRAM_REPORT" 'r["collect"]["task"] == A[0] and r["collect"]["branch"] not in ("", "detached")' "$PROGRAM_ID" ||
  fail "the run's join did not read the fourth task and a branch: $(rq "$PROGRAM_REPORT" 'r["collect"]')"
rq_true "$PROGRAM_REPORT" 'all(s.get("task") == r["collect"]["task"] and s.get("branch") == r["collect"]["branch"] and s.get("run") not in ("", "detached") for s in r["shards"].values())' ||
  fail "a branch document does not name the run's task and branch: $(cat "$PROGRAM_REPORT")"
[ ! -s "$RUNS_LOG" ] || fail "a program shard ran the checks: $(cat "$RUNS_LOG")"
rq_true "$PROGRAM_REPORT" 'r["cost"] == 0 and r["sessions"] == 0' || fail "the program run cost something or ran an agent: $(cat "$PROGRAM_REPORT")"
[ ! -e "$AGENT_LOG" ] || fail "an agent was started: $(cat "$AGENT_LOG")"
grep -q 'fan-' "$RUN/hosted-records-104.txt" || fail "no fan record of the program shards was kept for the scan"
rq "$PROGRAM_REPORT" 'json.dumps(r["shards"])' >"$RUN/results-104-programs.txt"
for name in "${PRIVATE[@]}"; do
  for file in "$RUN/hosted-records-104.txt" "$RUN/results-104-programs.txt"; do
    ! grep -qF -- "$name" "$file" || fail "$(basename "$file") holds the private name $name: $(grep -F -- "$name" "$file" | head -n 3)"
  done
done
poll 60 "the fan's records and refs to be deleted" records_gone || fail "the fan left records or refs: $(fan_records) $(fan_refs)"
say "smoke: eight program shards read task $PROGRAM_ID on branch $(rq "$PROGRAM_REPORT" 'r["collect"]["branch"]'); no private name in their records"

cp "$RUN/config-backup/settings-104.json" "$SETTINGS_FILE"
