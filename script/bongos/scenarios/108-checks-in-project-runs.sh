# Scenario for feature 108-checks-in-project-runs: checks nodes of workflow runs with no task.
# Sourced by script/bongos/smoke after the base flow (the app is quit, final.png exists), inside
# the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the proxy and the helpers of
# lib.sh. Debug builds only: the run page is read through `workflow: dump run view`. The scenario
# is its own fake queue: every run it checks is a project run (no task) that a queue pull starts
# on an item the scenario pushes. `task_checks.project_runs` is named nowhere: it is on by default.
#
# Part one, hosted (modelled on scenarios 96 and 104, whose hand over, fake `gh`, dispatcher and
# fan runner it reuses): a project, Ledger Sweep, with one declared code repository `ledger` whose
# GitHub URL git maps to a local bare repository, a hosted lane kind `build` that pulls the queue
# `sweeps` before its picker with the workflow "spread sweep" on `ledger`, and the named set
# definitions/checks/sets/merge.toml (one check `unit`, a fake runner that fails the items listed
# in a control file). "spread sweep" lists two regions, a spread `fan_out` runs the checks node
# `sweep` (`with.set = "merge"`, `with.item = "{{item}}"`) once per region and a program join
# reads the two verdicts.
#   7. spread: the scenario pushes a `sweeps` item; the lane job pulls it and its taskless run
#      places a fan of two checks branches; as the dispatcher the scenario starts round 1 and as
#      the fan runner runs `github branch` for both. The join reads `east pass; west fail`. With
#      `caps.fan_out = 1` a second item's run keeps the fan inside the run, and its join reads the
#      same verdicts.
# Part two, local (modelled on scenarios 47 and 101): a project, Greenhouse, with one code
# repository, one task (never started), the fix queue `fixes` named by the flaky registry
# definitions/checks/flaky.toml (one entry, `suite: beds::watering`), the named sets
# `merge.toml` (`unit`) and `whole-suite.toml` (`suite`, a fake test runner with a result file
# that fails the keys a control file lists in a whole run and passes them alone), and two
# consuming triggers: `sweeps` items start "sweep" (a program node that holds while a hold file
# exists, then `merge_checks` with `with.set = "merge"`, then `suite_checks` with `with.set =
# "whole-suite"`) and `strays` items start "stray sweep" (one checks node naming the set
# `nightly`, which does not exist). Both runs are on the `greenhouse` repository tree.
#   1. merge: the `merge` set passes in the run's tree.
#   2. whole-suite: the registered `beds::watering` fails the whole run and passes alone; the set
#      passes with a flake note.
#   3. filing: the unregistered `vents::timer` fails the whole run and passes alone at the tip and
#      at the base: one `fixes` item is filed naming the run, and its entry lands on master.
#   4. missing set: the "stray sweep" run fails, its node naming the set `nightly`.
#   5. run page: the run view opened while the run held shows, after the run ended, the Checks
#      section with a line per check and node and the flake notes.
#   6. tasks: the state store's task rows and master's task definitions are as before the runs.
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 108-checks-in-project-runs skipped under BONGOS_STOCK=1: the stock run has no checks"
  return 0
fi

for tool in git python3 pgrep timeout find; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  local log
  for log in $(find "$RUN"/home-108-* -name 'engine-host-*.log' 2>/dev/null); do
    echo "bongos: --- $log (tail)" >&2
    tail -n 60 "$log" >&2 || true
  done
  exit 1
}

HOME_ONE=$HOME
HOME_JOB="$RUN/home-108-job"
HOME_BRANCH="$RUN/home-108-branch"
mkdir -p "$HOME_JOB" "$HOME_BRANCH"

CONFIG_DIR="$HOME_ONE/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME_ONE/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
PROJECTS="$DATA_DIR/projects"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
HEADLESS="$(dirname "$BONGOS_BIN")/bongos-headless"
BONGOS_CLI=${BONGOS_CLI:-$(dirname "$BONGOS_BIN")/cli}
NOTE="$HOME_ONE/note-108.txt"
AGENT_LOG="$RUN/agent-108.log"

# --- Input (as scenario 104) -------------------------------------------------------------------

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

# --- Shared helpers ------------------------------------------------------------------------------

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }
pyrepr() { python3 -I -c 'import sys; print(repr(sys.argv[1]))' "$1"; }

# The signature of test <key> of check <check>, as the registry and the fix queue name it.
signature() {
  python3 -I -c 'import hashlib, sys; print("flaky-" + hashlib.sha256(sys.argv[1].encode() + b"\0" + sys.argv[2].encode()).hexdigest()[:16])' "$1" "$2"
}

# set_list <dir> <name> [line...]: writes the control file <dir>/<name> (aside, then renamed).
set_list() {
  local dir=$1 name=$2
  shift 2
  printf '%s\n' "$@" >"$dir/.$name"
  mv -f "$dir/.$name" "$dir/$name"
}

# write_unit_runner <file> <control dir>: the fake `unit` check. In a run of the items list it
# fails when an item is listed in <control>/broken; a whole run passes. No result file: a failure
# names no test, so nothing is rerun. One line a run in <control>/runs.log: `unit <items>`.
write_unit_runner() {
  {
    printf '#!/usr/bin/env python3\nCONTROL = %s\n' "$(pyrepr "$2")"
    cat <<'PY'
import os
import sys


def listed(name):
    try:
        return [line.strip() for line in open(os.path.join(CONTROL, name)) if line.strip()]
    except OSError:
        return []


if os.environ.get("BONGOS_CHECK_SCOPE") == "items":
    items = [line.strip() for line in open(os.environ["BONGOS_CHECK_ITEMS"]) if line.strip()]
else:
    items = ["*"]
broken = [item for item in items if item in listed("broken")]
with open(os.path.join(CONTROL, "runs.log"), "a") as log:
    log.write("unit %s\n" % " ".join(items))
print("unit over %s" % ", ".join(items))
for item in broken:
    print("FAIL %s" % item)
sys.exit(1 if broken else 0)
PY
  } >"$1"
  chmod +x "$1"
}

write_merge_set() {
  mkdir -p "$1/definitions/checks/sets"
  cat >"$1/definitions/checks/sets/merge.toml" <<'TOML'
[[check]]
name = "unit"
run = "checks/run-unit"
TOML
}

# The JSON documents the command line writes, read by an expression: `I` the queue items, `Q` the
# items by ref, `d` the document, `A` the extra arguments.
PYJ='import json, sys
d = json.load(open(sys.argv[1]))
I = d.get("items", [])
Q = {i["ref"]: i for i in I}
A = sys.argv[3:]
'
CLI_OUT="$RUN/cli-108.out"
CLI_ERR="$RUN/cli-108.err"
CLI_CODE=0
# cli <project dir> <args>: `bongos <args> --project <dir>` with no display.
cli() {
  local project=$1
  shift
  CLI_CODE=0
  env -u DISPLAY -u WAYLAND_DISPLAY "$BONGOS_CLI" "$@" --project "$project" >"$CLI_OUT" 2>"$CLI_ERR" || CLI_CODE=$?
}
cli_ok() {
  cli "$@"
  [ "$CLI_CODE" = 0 ] || fail "bongos ${*:2} exited $CLI_CODE: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
}
jq_get() { python3 -I -c "$PYJ"'print(eval(sys.argv[2]))' "$CLI_OUT" "$@"; }
jq_true() { python3 -I -c "$PYJ"'sys.exit(0 if eval(sys.argv[2]) else 1)' "$CLI_OUT" "$@" 2>/dev/null; }

# report <events.jsonl>: the run as JSON: its end, its cost, the agent sessions, each node's last
# result or failure by node name (`nodes`), and the last result of each branch of node `sweep` by
# its region (`regions`, the items the node `list` gave).
report() {
  python3 -I - "$1" <<'PY'
import json, sys
events = [json.loads(line) for line in open(sys.argv[1]) if line.strip()]
items, regions, nodes, cost, sessions, ended = [], {}, {}, 0.0, 0, None
for event in events:
    if event["event"] == "NodeFinished":
        cost += event.get("cost_usd", 0) or 0
        if event.get("session_id") or event.get("turns"):
            sessions += 1
        key = event["key"]
        outcome = event.get("result") or {"failure": event.get("failure")}
        nodes[key["node"]] = outcome
        if key["node"] == "list" and event.get("result"):
            items = event["result"].get("regions", [])
        if key["node"] == "sweep":
            index = key.get("branch", [["list", -1]])[0][1]
            regions[items[index] if 0 <= index < len(items) else str(index)] = outcome
    if event["event"] == "Ended":
        ended = event
print(json.dumps({"ended": ended, "cost": cost, "sessions": sessions, "nodes": nodes, "regions": regions}))
PY
}
# rq <report file> <expression> [args...]: evaluates an expression on the report `r` (`A` the args).
rq() { python3 -I -c 'import json, sys; r = json.load(open(sys.argv[1])); A = sys.argv[3:]; print(eval(sys.argv[2]))' "$@"; }
rq_true() { [ "$(rq "$@")" = True ]; }
ended_as() { rq "$1" 'str((r["ended"] or {}).get("state", "")).lower()'; }

project_dirs() { { find "$PROJECTS" -mindepth 1 -maxdepth 1 -type d 2>/dev/null || true; } | sort; }

mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-108.json"
for home in "$HOME_ONE" "$HOME_JOB" "$HOME_BRANCH"; do
  printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$home/.gitconfig"
done
mkdir -p "$RUN/no-bwrap-108"
printf '#!/bin/sh\necho "bwrap is not available in this scenario" >&2\nexit 1\n' >"$RUN/no-bwrap-108/bwrap"
chmod +x "$RUN/no-bwrap-108/bwrap"
printf 'a note the editor holds focus in\n' >"$NOTE"

# =================================================================================================
# Part one: a spread fan of two taskless checks branches over hosted jobs
# =================================================================================================

SEED_B="$RUN/seed-108-hosted"
BARE_B="$RUN/remote-108/ledger-sweep.git"
CODE_B_BARE="$RUN/remote-108/ledger.git"
CODE_B="$RUN/code-108/ledger"
CODE_B_SLUG=bongos-smoke/ledger
CODE_B_URL="https://github.com/$CODE_B_SLUG.git"
CONTROL_B="$RUN/control-108-hosted"
ENGINE_ID=hosted-build-1
LABEL=bongos-smoke
SLUG=bongos/ledger-sweep
REGIONS=(east west)
DEMO_TOKEN_VALUE="demo-token-$(new_id)"
PROJECT_TOKEN_VALUE="project-token-$(new_id)"

main_names() { git -C "$BARE_B" show main:definitions/project.toml 2>/dev/null | grep -qE "$1"; }
has_state() { [ -n "$(git -C "$BARE_B" for-each-ref --format='%(refname)' 'refs/bongos/state/' 2>/dev/null)" ]; }
fan_requests() {
  git -C "$BARE_B" for-each-ref --format='%(refname)' refs/bongos/state/v1/hosted/ |
    sed -n 's|^refs/bongos/state/v1/hosted/fan-\(f[0-9a-f]*\)$|\1|p'
}
fan_records() { git -C "$BARE_B" for-each-ref --format='%(refname)' 'refs/bongos/state/v1/hosted/fan-*'; }
fan_refs() { git -C "$CODE_B_BARE" for-each-ref --format='%(refname)' refs/bongos/fan/; }
request_states() {
  local text
  text=$(git -C "$BARE_B" show "refs/bongos/state/v1/hosted/fan-$1:record.toml" 2>/dev/null) || return 0
  python3 -I -c '
import sys, tomllib
record = tomllib.loads(tomllib.loads(sys.stdin.read())["body"])
print(" ".join(record.get("indexes", [])))
' <<<"$text"
}
# remote_items <queue>: the items of the remote queue <queue> as `<seq> <state>` lines.
remote_items() {
  local text
  text=$(git -C "$BARE_B" show "refs/bongos/state/v1/queue/$1:record.toml" 2>/dev/null) || return 0
  python3 -I -c '
import sys, tomllib
record = tomllib.loads(tomllib.loads(sys.stdin.read())["body"])
for item in record.get("items", []):
    print(item.get("seq"), item.get("state"))
' <<<"$text"
}

build_seed_b() {
  rm -rf "$SEED_B"
  mkdir -p "$SEED_B/definitions/lanes" "$SEED_B/definitions/github" "$SEED_B/definitions/profiles/runner" \
    "$SEED_B/definitions/workflows/spread-sweep" "$SEED_B/definitions/checks" "$SEED_B/definitions/queues"
  git init -q -b main "$SEED_B"
  printf '* text=auto\n' >"$SEED_B/.gitattributes"
  : >"$SEED_B/definitions/plan.md"
  local project_id
  project_id=$(new_id)
  cat >"$SEED_B/definitions/project.toml" <<TOML
schema = 1
id = "$project_id"
title = "Ledger Sweep"
repositories = ["ledger"]

[rebalance]
on_landing = false

[code_repository.ledger]
url = "$CODE_B_URL"
token = "DEMO_TOKEN"
TOML
  # The top task has an id of its own, as in a project the product made.
  cat >"$SEED_B/definitions/task.toml" <<TOML
schema = 1
id = "$(new_id)"
goal = "Ledger Sweep"
kind = "other"
created = $(iso_now)
TOML
  # The kind's picker rule matches no task (the project has none): only the pull gives it work.
  cat >"$SEED_B/definitions/lanes/lanes.toml" <<TOML
schema = 1
owner = "top"

[[kind]]
name = "build"
runner = "$LABEL"
areas = false
rules = ["idle"]
unattended = false
pulls = [{ queue = "sweeps", priority = "before_picker", workflow = "spread sweep", repo = "ledger", unattended = false }]

[rules.idle]
work_kind = "docs"
state = ["ready", "in-progress"]
workflow = "spread sweep"
TOML
  cat >"$SEED_B/definitions/github/github.toml" <<'TOML'
schema = 1
trigger_kind = "build"

[switches]
dispatch = true

[caps]
fan_out = 8

[tokens]
project = "PROJECT_TOKEN"
actions = "job"

[timing]
idle_exit_seconds = 10

[fan]
retries = 1
poll_seconds = 1
job_minutes = 60
TOML
  cat >"$SEED_B/definitions/profiles/runner/profile.toml" <<TOML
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
  cat >"$SEED_B/definitions/queues/queues.toml" <<'TOML'
schema = 1

[[queue]]
name = "sweeps"
max_attempts = 1
unattended = false
item = { note = { type = "text", optional = true } }
TOML
  write_merge_set "$SEED_B"
  write_unit_runner "$SEED_B/definitions/checks/run-unit" "$CONTROL_B"
  cat >"$SEED_B/definitions/workflows/spread-sweep/workflow.toml" <<'TOML'
schema = 1
name = "spread sweep"
description = "Run the merge set once per region, each in a branch of its own"
start = "list"

[nodes.list]
kind = "program"
purpose = "List the regions"
script = "list.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { regions = { type = "list", of = "text" } }
routes = [{ fan_out = { over = "regions", to = "sweep", spread = true } }]

[nodes.sweep]
kind = "program"
purpose = "Run the merge set over one region"
use = "checks"
with = { set = "merge", item = "{{item}}" }
max_minutes = 30
routes = [{ to = "collect" }]

[nodes.collect]
kind = "program"
purpose = "Read the verdicts of the regions"
join = { wait = "all" }
script = "collect.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { result = { type = "choice", values = ["pass", "fail"] }, verdicts = { type = "text" } }
routes = [
  { when = { result = "pass" }, to = "done" },
  { when = { result = "fail" }, to = "failed" },
]

[ends.done]
kind = "success"

[ends.failed]
kind = "failure"
reason = "the join did not get a verdict of each region"
TOML
  cat >"$SEED_B/definitions/workflows/spread-sweep/list.py" <<PY
import json
import os

with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"regions": $(printf '"%s",' "${REGIONS[@]}" | sed 's/^/[/; s/,$/]/')}, out)
PY
  # The join: each branch's verdict in branch order; the run passes when it got both.
  cat >"$SEED_B/definitions/workflows/spread-sweep/collect.py" <<'PY'
import json
import os

state = json.load(open(os.environ["BONGOS_STATE"]))
sweep = state["results"].get("sweep", [])
if isinstance(sweep, dict):
    sweep = [{"branch": "root", "result": sweep}]
verdicts = [entry["result"].get("verdict", "") for entry in sorted(sweep, key=lambda entry: str(entry["branch"]))]
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "pass" if len(verdicts) == 2 and all(verdicts) else "fail",
               "verdicts": "; ".join(verdicts)}, out)
PY
  git -C "$SEED_B" add -A
  git -C "$SEED_B" "${GIT_ID[@]}" commit -qm "the ledger sweep project"
  mkdir -p "$(dirname "$BARE_B")"
  git init -q --bare -b main "$BARE_B"
  git -C "$SEED_B" push -q "$BARE_B" main
}

write_settings_b() {
  mkdir -p "$(dirname "$1")"
  cat >"$1" <<JSON
{
  "base_keymap": "Emacs",
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": true },
  "workflows": { "programs": { "unsandboxed": "allow" } },
  "work": {
    "repositories": [
      { "name": "ledger", "path": "$CODE_B", "deployments": true, "branch_template": "{slug}" }
    ]
  },
  "project_authority": { "enabled": true, "fresh_seconds": 5, "refresh_interval_seconds": 5 },
  "lanes": { "reevaluate_interval": 2, "on_interruption": "ask", "host": { "idle_exit_seconds": 600 } }
}
JSON
}

# ---------------------------------------------------------------------------------------------
step "hosted setup: a project whose lane kind pulls a queue into a taskless spread fan, handed over to github"
mkdir -p "$CONTROL_B"
: >"$CONTROL_B/runs.log"
for home in "$HOME_JOB" "$HOME_BRANCH"; do
  printf '[url "%s"]\n\tinsteadOf = %s\n' "$CODE_B_BARE" "$CODE_B_URL" >>"$home/.gitconfig"
done
mkdir -p "$(dirname "$CODE_B_BARE")"
git init -q --bare -b main "$CODE_B_BARE"
git init -q -b main "$CODE_B"
printf '# ledger\n' >"$CODE_B/README.md"
git -C "$CODE_B" add README.md
git -C "$CODE_B" "${GIT_ID[@]}" commit -qm "first commit"
git -C "$CODE_B" push -q "$CODE_B_BARE" main
build_seed_b
write_settings_b "$SETTINGS_FILE"
PROJECTS_BEFORE=$(project_dirs)
launch_drawn
focus_center
act keys ctrl+c w g a
choose "$BARE_B"
project_b_cloned() { compgen -G "$PROJECTS/*/repository/.git" >/dev/null; }
poll 90 "the hosted project's clone under $PROJECTS" project_b_cloned
quit_app
PROJ_B=$(comm -13 <(printf '%s\n' "$PROJECTS_BEFORE") <(project_dirs) | head -n1)
[ -n "$PROJ_B" ] || fail "no project folder was added for Ledger Sweep"
launch_drawn "$NOTE"
focus_center
keys ctrl+c w g shift+h
wait_for_settled
act keys Return
wait_for_settled
click_confirm
act type_text Confirm
keys Return
poll 120 "the remote's main to name the github authority" main_names '^system = "github"$' ||
  fail "the hand over did not reach the remote: $(git -C "$BARE_B" show main:definitions/project.toml)"
poll 60 "shared state on the remote" has_state || fail "no refs/bongos/state on the remote after the hand over"
quit_app
say "smoke: Ledger Sweep ($PROJ_B) is under github authority on $BARE_B"

# ---------------------------------------------------------------------------------------------
step "hosted verify: github verify-job passes with the fan file"
FAKE_GH_DIR="$RUN/fake-gh-108"
FAKE_GH_LOG="$RUN/fake-gh-108.log"
FAKE_RUNNER_DIR="$RUN/fake-runner-108"
FAKE_NODE_DIR="$RUN/fake-node-108"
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
# The agent CLI the runs could find: it answers a probe; any session is logged and refused.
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
VERIFY_CHECKOUT="$RUN/checkout-108-verify"
git clone -q "$BARE_B" "$VERIFY_CHECKOUT"
VERIFY_OUT=$(env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_JOB" \
  PATH="$FAKE_RUNNER_DIR:$FAKE_GH_DIR:$PATH" BONGOS_ENGINE_ID=hosted-verify BONGOS_RUNNER_LABEL="$LABEL" \
  GITHUB_REPOSITORY="$SLUG" DEFAULT_BRANCH=main FAKE_GH_LOG="$FAKE_GH_LOG" \
  DEMO_TOKEN="$DEMO_TOKEN_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" \
  timeout 300 "$HEADLESS" github verify-job --project "$VERIFY_CHECKOUT" --nonce "smoke-108-$(new_id)" </dev/null 2>&1) ||
  fail "github verify-job failed: $VERIFY_OUT (gh calls: $(cat "$FAKE_GH_LOG"))"
say "smoke: github verify-job passed"

# --- The runner, the dispatcher and the fan runner (as scenario 104) ----------------------------

runner_env() {
  env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_JOB" \
    PATH="$RUN/no-bwrap-108:$FAKE_NODE_DIR:$FAKE_GH_DIR:$PATH" FAKE_GH_LOG="$FAKE_GH_LOG" \
    GITHUB_REPOSITORY="$SLUG" DEFAULT_BRANCH=main BONGOS_RUNNER_LABEL="$LABEL" \
    DEMO_TOKEN="$DEMO_TOKEN_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" "$@"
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
  local checkout="$RUN/checkout-108-dispatch-$DISPATCH_N"
  git clone -q "$BARE_B" "$checkout"
  runner_env HOME="$HOME_BRANCH" BONGOS_ENGINE_ID="$DISPATCHER_ENGINE_ID" \
    timeout 240 "$HEADLESS" github dispatch --project "$checkout" </dev/null
}
BRANCH_N=0
branch_job() {
  BRANCH_N=$((BRANCH_N + 1))
  local checkout="$RUN/checkout-108-branch-$BRANCH_N" run_id
  run_id=$(fan_run_id "$1" "$2")
  git clone -q "$BARE_B" "$checkout"
  runner_env HOME="$HOME_BRANCH" BONGOS_ENGINE_ID="hosted-branch-$1-$3" BONGOS_HOSTED_ROLE=branch \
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
run_logs() { find "$HOME_JOB" -name events.jsonl -path '*/runs/*' 2>/dev/null | sort; }

start_job() {
  JOB_TAG=$1
  JOB_OUT="$RUN/job-108-$1.out"
  JOB_ERR="$RUN/job-108-$1.err"
  run_logs >"$RUN/logs-before-108-$1.txt"
  local checkout="$RUN/checkout-108-job-$1"
  git clone -q "$BARE_B" "$checkout"
  lane_run_file "$2" in_progress
  runner_env BONGOS_ENGINE_ID="$ENGINE_ID" \
    BONGOS_HOSTED_RUN_ID="$2" BONGOS_HOSTED_RUN_ATTEMPT=1 BONGOS_HOSTED_RUN_URL="https://example.invalid/runs/$2" \
    timeout 900 "$HEADLESS" github job --project "$checkout" --kind build >"$JOB_OUT" 2>"$JOB_ERR" </dev/null &
  JOB_PID=$!
}
job_running() { kill -0 "$JOB_PID" 2>/dev/null; }
job_said() { echo "$(cat "$JOB_OUT") $(cat "$JOB_ERR")"; }
end_job() {
  job_done() { ! job_running; }
  poll 600 "github job ($JOB_TAG) to exit" job_done || fail "github job ($JOB_TAG) did not exit: $(job_said)"
  JOB_CODE=0
  wait "$JOB_PID" || JOB_CODE=$?
  RUN_LOG=$(comm -13 "$RUN/logs-before-108-$JOB_TAG.txt" <(run_logs) | while read -r log; do
    if grep -q '"node":"list"' "$log"; then echo "$log"; fi
  done | head -n1)
  [ -n "$RUN_LOG" ] || fail "github job ($JOB_TAG) exited $JOB_CODE with no run of spread sweep: $(job_said)"
}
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
run_spread() {
  local index out
  [ "$(request_states "$REQUEST")" = "requested requested" ] ||
    fail "the request does not hold two requested indexes: $(request_states "$REQUEST")"
  out=$(dispatch_pass 2>&1) || fail "github dispatch failed: $out (gh calls: $(cat "$FAKE_GH_LOG"))"
  [ "$(fan_dispatches | tail -n 1)" = "$REQUEST 1 [0,1]" ] ||
    fail "the pass did not start round 1 with the two indexes: $(fan_dispatches) ($out)"
  for index in 0 1; do
    out=$(branch_job "$REQUEST" 1 "$index" 2>&1) || fail "github branch $index failed: $out"
  done
  complete_run "$(fan_run_id "$REQUEST" 1)"
}

# push_sweep <note>: pushes a `sweeps` item from this machine; it lands on the remote queue.
push_sweep() {
  local before
  before=$(remote_items sweeps | wc -l)
  # The engine host the first push starts refuses writes ("the remote cannot be reached") until
  # its first check of the remote; a refused push wrote nothing, so it is pushed again.
  try_push() {
    cli "$PROJ_B" queue push sweeps --field "note=$1"
    [ "$CLI_CODE" = 0 ] && return 0
    grep -q 'the remote cannot be reached' "$CLI_ERR" || fail "queue push sweeps exited $CLI_CODE: $(cat "$CLI_ERR")"
    return 1
  }
  poll 60 "queue push sweeps to be accepted" try_push "$1" || fail "queue push sweeps was refused: $(cat "$CLI_ERR")"
  pushed() { [ "$(remote_items sweeps | wc -l)" -gt "$before" ]; }
  poll 60 "the sweeps item '$1' on the remote queue" pushed ||
    fail "queue push sweeps did not reach the remote: $(cat "$CLI_OUT") $(cat "$CLI_ERR"); remote: $(remote_items sweeps)"
}

# ---------------------------------------------------------------------------------------------
step "7 spread: a queue pull starts a taskless run whose two checks branches run in hosted jobs"
set_list "$CONTROL_B" broken west
: >"$CONTROL_B/runs.log"
push_sweep spread
start_job spread 6800
wait_placed
say "smoke: the taskless run placed request $REQUEST"
run_spread
end_job
[ "$JOB_CODE" = 0 ] || fail "github job exited $JOB_CODE: $(job_said)"
SPREAD_REPORT="$RUN/report-108-spread.json"
report "$RUN_LOG" >"$SPREAD_REPORT"
[ "$(ended_as "$SPREAD_REPORT")" = succeeded ] || fail "the spread run did not succeed: $(cat "$SPREAD_REPORT")"
rq_true "$SPREAD_REPORT" 'r["regions"].get("east", {}).get("verdict") == "pass" and r["regions"].get("west", {}).get("verdict") == "fail"' ||
  fail "the branches do not give east pass and west fail: $(cat "$SPREAD_REPORT")"
rq_true "$SPREAD_REPORT" 'r["cost"] == 0 and r["sessions"] == 0' || fail "the run cost something or ran an agent: $(cat "$SPREAD_REPORT")"
[ ! -e "$AGENT_LOG" ] || fail "an agent was started: $(cat "$AGENT_LOG")"
# Each region ran once, in its branch job; the lane job ran no check itself.
[ "$(grep -c '^unit east$' "$CONTROL_B/runs.log")" = 1 ] && [ "$(grep -c '^unit west$' "$CONTROL_B/runs.log")" = 1 ] ||
  fail "each region did not run its check once: $(cat "$CONTROL_B/runs.log")"
records_gone() { [ -z "$(fan_records)" ] && [ -z "$(fan_refs)" ]; }
poll 60 "the fan's records and refs to be deleted" records_gone || fail "the fan left records or refs: $(fan_records) $(fan_refs)"
SPREAD_JOINED=$(rq "$SPREAD_REPORT" 'r["nodes"]["collect"].get("verdicts")')
say "smoke: two hosted branches of a taskless run joined as '$SPREAD_JOINED'"

# ---------------------------------------------------------------------------------------------
step "7 local: with caps.fan_out = 1 the same fan runs inside the run and joins to the same verdicts"
EDIT="$RUN/edit-108"
git clone -q "$BARE_B" "$EDIT"
python3 -I - "$EDIT/definitions/github/github.toml" <<'PY'
import sys
path = sys.argv[1]
text = open(path).read().replace("[caps]\nfan_out = 8\n", "[caps]\nfan_out = 1\n", 1)
open(path, "w").write(text)
PY
grep -qx 'fan_out = 1' "$EDIT/definitions/github/github.toml" || fail "the cap edit did not apply"
git -C "$EDIT" add definitions/github/github.toml
git -C "$EDIT" "${GIT_ID[@]}" commit -qm "a fan-out cap of 1"
git -C "$EDIT" push -q origin HEAD:refs/heads/main
FAN_RUNS_BEFORE=$(fan_dispatches | wc -l)
: >"$CONTROL_B/runs.log"
push_sweep local
start_job local 6801
inside() {
  [ -z "$(fan_requests)" ] || fail "the capped fan was placed: $(fan_requests)"
  ! job_running
}
poll 600 "the capped job to run its fan inside and exit" inside || fail "the capped job did not exit: $(job_said)"
end_job
[ "$JOB_CODE" = 0 ] || fail "the capped job exited $JOB_CODE: $(job_said)"
[ "$(fan_dispatches | wc -l)" = "$FAN_RUNS_BEFORE" ] || fail "a fan round was dispatched for the capped fan: $(fan_dispatches)"
LOCAL_REPORT="$RUN/report-108-local.json"
report "$RUN_LOG" >"$LOCAL_REPORT"
[ "$(ended_as "$LOCAL_REPORT")" = succeeded ] || fail "the local run did not succeed: $(cat "$LOCAL_REPORT")"
verdicts_of() { rq "$1" 'json.dumps({k: s.get("verdict") for k, s in sorted(r["regions"].items())})'; }
[ "$(verdicts_of "$LOCAL_REPORT")" = "$(verdicts_of "$SPREAD_REPORT")" ] ||
  fail "the local verdicts $(verdicts_of "$LOCAL_REPORT") differ from the spread ones $(verdicts_of "$SPREAD_REPORT")"
LOCAL_JOINED=$(rq "$LOCAL_REPORT" 'r["nodes"]["collect"].get("verdicts")')
[ "$LOCAL_JOINED" = "$SPREAD_JOINED" ] || fail "the join read '$LOCAL_JOINED' inside the run, '$SPREAD_JOINED' spread"
say "smoke: inside the run the join read '$LOCAL_JOINED', as the spread run's join did"

# The hosted project leaves this machine's window: part two works on a local project alone.
# Its definition pins are read-only.
chmod -R u+w "$PROJ_B"
rm -rf "$PROJ_B"

# =================================================================================================
# Part two: checks sets in local project runs started from a queue
# =================================================================================================

SEED_A="$RUN/seed-108-local"
BARE_A="$RUN/remote-108/greenhouse.git"
CODE_A="$HOME_ONE/src/greenhouse"
CONTROL_A="$RUN/control-108-local"
HOLD="$CONTROL_A/hold-sweep"
VIEW_DUMP="$LOGS_DIR/workflow-run-view.txt"

build_seed_a() {
  rm -rf "$SEED_A"
  mkdir -p "$SEED_A/definitions/checks" "$SEED_A/definitions/queues" "$SEED_A/definitions/triggers" \
    "$SEED_A/definitions/workflows/sweep" "$SEED_A/definitions/workflows/stray-sweep"
  git init -q -b main "$SEED_A"
  printf '* text=auto\n' >"$SEED_A/.gitattributes"
  : >"$SEED_A/definitions/plan.md"
  local project_id
  project_id=$(new_id)
  TASK_A_ID=$(new_id)
  printf 'schema = 1\nid = "%s"\ntitle = "Greenhouse"\nrepositories = ["greenhouse"]\n\n[rebalance]\non_landing = false\n' "$project_id" >"$SEED_A/definitions/project.toml"
  printf 'schema = 1\nid = "%s"\ngoal = "Greenhouse"\nkind = "other"\ncreated = %s\n' "$(new_id)" "$(iso_now)" >"$SEED_A/definitions/task.toml"
  mkdir -p "$SEED_A/definitions/tasks/potting-bench"
  cat >"$SEED_A/definitions/tasks/potting-bench/task.toml" <<TOML
schema = 1
id = "$TASK_A_ID"
goal = "Potting bench"
kind = "pr-ship"
work_kind = "code"
created = $(iso_now)

[[todos]]
name = "implement"

[checks]
inherit = "none"

[[checks.check]]
name = "suite"
run = "checks/run-tests"
result_file = true
TOML
  # The registry: one known flaky test of `suite`, with no item yet.
  cat >"$SEED_A/definitions/checks/flaky.toml" <<'TOML'
version = 1

[registry]
queue = "fixes"

[[test]]
check = "suite"
key = "beds::watering"
group = "beds"
first_seen = "seeded"
TOML
  write_merge_set "$SEED_A"
  cat >"$SEED_A/definitions/checks/sets/whole-suite.toml" <<'TOML'
[[check]]
name = "suite"
run = "checks/run-tests"
result_file = true
TOML
  write_unit_runner "$SEED_A/definitions/checks/run-unit" "$CONTROL_A"
  {
    printf '#!/usr/bin/env python3\nCONTROL = %s\n' "$(pyrepr "$CONTROL_A")"
    cat <<'PY'
# A fake test runner: a whole run fails the keys <CONTROL>/fail-full lists; a run of the items
# list fails none. One line a run in runs.log: `suite full|alone <cwd> <keys>`.
import json
import os
import sys


def listed(name):
    try:
        return [line.strip() for line in open(os.path.join(CONTROL, name)) if line.strip()]
    except OSError:
        return []


alone = os.environ.get("BONGOS_CHECK_SCOPE") == "items"
if alone:
    keys = [line.strip() for line in open(os.environ["BONGOS_CHECK_ITEMS"]) if line.strip()]
    failing = []
else:
    keys = ["*"]
    failing = listed("fail-full")
with open(os.path.join(CONTROL, "runs.log"), "a") as log:
    log.write("suite %s %s %s\n" % ("alone" if alone else "full", os.getcwd(), " ".join(keys)))
for key in failing:
    print("FAIL " + key)
summary = "%d failing" % len(failing) if failing else "all passed"
with open(os.environ["BONGOS_CHECK_RESULT"], "w") as out:
    json.dump({"summary": summary, "failing": failing}, out)
sys.exit(1 if failing else 0)
PY
  } >"$SEED_A/definitions/checks/run-tests"
  chmod +x "$SEED_A/definitions/checks/run-tests"
  cat >"$SEED_A/definitions/queues/queues.toml" <<'TOML'
schema = 1

[[queue]]
name = "fixes"
dedupe = "signature"
max_attempts = 3
unattended = false
item = { signature = { type = "text" }, kind = { type = "text", optional = true }, check = { type = "text", optional = true }, test = { type = "text", optional = true }, group = { type = "text", optional = true }, task = { type = "text", optional = true }, run = { type = "text", optional = true }, evidence = { type = "text", optional = true }, title = { type = "text", optional = true } }

[[queue]]
name = "sweeps"
max_attempts = 1
unattended = false
item = { note = { type = "text", optional = true } }

[[queue]]
name = "strays"
max_attempts = 1
unattended = false
item = { note = { type = "text", optional = true } }
TOML
  cat >"$SEED_A/definitions/triggers/triggers.toml" <<'TOML'
schema = 1

[[trigger]]
name = "sweep-on-push"
on = { queue = "sweeps", consume = true }
action = { workflow = "sweep", repo = "greenhouse" }
unattended = false

[[trigger]]
name = "stray-on-push"
on = { queue = "strays", consume = true }
action = { workflow = "stray sweep", repo = "greenhouse" }
unattended = false
TOML
  cat >"$SEED_A/definitions/workflows/sweep/workflow.toml" <<'TOML'
schema = 1
name = "sweep"
description = "Hold, then run the merge set and the whole suite"
start = "hold"

[nodes.hold]
kind = "program"
purpose = "Hold while the hold file exists"
script = "hold.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { result = { type = "choice", values = ["ok"] } }
routes = [{ to = "merge_checks" }]

[nodes.merge_checks]
kind = "program"
purpose = "Run the merge set"
use = "checks"
with = { set = "merge" }
routes = [
  { when = { verdict = "pass" }, to = "suite_checks" },
  { when = { verdict = "fail" }, to = "broken" },
]

[nodes.suite_checks]
kind = "program"
purpose = "Run the whole suite"
use = "checks"
with = { set = "whole-suite" }
routes = [
  { when = { verdict = "pass" }, to = "done" },
  { when = { verdict = "fail" }, to = "broken" },
]

[ends.done]
kind = "success"

[ends.broken]
kind = "failure"
reason = "checks failed"
TOML
  {
    printf 'HOLD = %s\n' "$(pyrepr "$HOLD")"
    cat <<'PY'
import json
import os
import time

while os.path.exists(HOLD):
    time.sleep(0.2)
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "ok"}, out)
PY
  } >"$SEED_A/definitions/workflows/sweep/hold.py"
  cat >"$SEED_A/definitions/workflows/stray-sweep/workflow.toml" <<'TOML'
schema = 1
name = "stray sweep"
description = "Run a check set the project does not have"
start = "stray_checks"

[nodes.stray_checks]
kind = "program"
purpose = "Run the nightly set"
use = "checks"
with = { set = "nightly" }
routes = [
  { when = { verdict = "pass" }, to = "done" },
  { when = { verdict = "fail" }, to = "broken" },
]

[ends.done]
kind = "success"

[ends.broken]
kind = "failure"
reason = "checks failed"
TOML
  git -C "$SEED_A" add -A
  git -C "$SEED_A" "${GIT_ID[@]}" commit -qm "the greenhouse project"
  mkdir -p "$(dirname "$BARE_A")"
  git init -q --bare -b main "$BARE_A"
  git -C "$SEED_A" push -q "$BARE_A" main
}

write_settings_a() {
  cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": true },
  "work": {
    "repositories": [
      { "name": "greenhouse", "path": "$CODE_A", "deployments": true, "branch_template": "{slug}" }
    ]
  },
  "workflows": { "programs": { "unsandboxed": "allow" } },
  "confinement": { "task_checks": false },
  "task_checks": { "tree_key_debounce_ms": 200, "kill_grace_seconds": 1, "live_write_ms": 100 }
}
JSON
}

item_is() { cliq_list && jq_true 'A[0] in Q and Q[A[0]]["state"] == A[1]' "$1" "$2"; }
cliq_list() { cli "$PROJ_A" queue list --json; [ "$CLI_CODE" = 0 ]; }

# The project state's task rows, one `<id> <state>` line each, sorted.
task_rows() {
  python3 -I - "$STATE_DB" <<'PY'
import sqlite3, sys
db = sqlite3.connect("file:" + sys.argv[1] + "?mode=ro", uri=True)
for row in sorted(db.execute("select * from tasks").fetchall(), key=repr):
    print(repr(row))
PY
}

# seed_task_row: gives Potting bench a state row (open, a branch named, never started), so the
# runs have a task row they could change.
seed_task_row() {
  python3 -I - "$STATE_DB" "$TASK_A_ID" <<'PY'
import sqlite3, sys
db = sqlite3.connect(sys.argv[1], timeout=30)
state = 'status = "open"\nbranch = "potting-bench"\nbase = "main"\n'
db.execute("insert or replace into tasks (id, state_toml) values (?, ?)", (sys.argv[2], state))
db.commit()
PY
}

# no_filing_pending: the project state holds no pending flaky filing (see scenario 101).
no_filing_pending() {
  python3 -I - "$STATE_DB" <<'PY'
import sqlite3, sys
db = sqlite3.connect("file:" + sys.argv[1] + "?mode=ro", uri=True)
count = db.execute("select count(*) from kv where namespace = 'checks.flaky.pending'").fetchone()[0]
sys.exit(1 if count else 0)
PY
}

master_keys() {
  git -C "$REPO_A" show "main:definitions/checks/flaky.toml" 2>/dev/null | python3 -I -c '
import sys, tomllib
for test in tomllib.loads(sys.stdin.read()).get("test", []):
    print(test["check"] + ": " + test["key"])'
}
master_has() { master_keys | grep -qxF -- "$1"; }

# run_events <run id>: the event log of local run <run id>.
run_events() { compgen -G "$PROJ_A/files/*/runs/$1/attempts/*/events.jsonl" | tail -n1 || true; }
run_ended() { local log; log=$(run_events "$1"); [ -n "$log" ] && grep -q '"event":"Ended"' "$log"; }

# dump_run_view: shows the run in front again (it reads the run afresh) and dumps its text.
dump_run_view() {
  rm -f "$VIEW_DUMP"
  palette "workflow: show run"
  wait_for_settled
  palette "workflow: dump run view"
  poll 10 "$VIEW_DUMP" file_has "$VIEW_DUMP"
}

# ---------------------------------------------------------------------------------------------
step "local setup: a project with check sets, a flaky registry and two queue consumers"
mkdir -p "$CONTROL_A"
: >"$CONTROL_A/runs.log"
git init -q -b main "$CODE_A"
printf '# greenhouse\n' >"$CODE_A/README.md"
git -C "$CODE_A" add README.md
git -C "$CODE_A" "${GIT_ID[@]}" commit -qm "first commit"
build_seed_a
: >"$HOLD"
export PATH="$RUN/no-bwrap-108:$PATH"
write_settings_a
PROJECTS_BEFORE=$(project_dirs)
launch_drawn
focus_center
act keys ctrl+c w g a
choose "$BARE_A"
project_a_added() { [ -n "$(comm -13 <(printf '%s\n' "$PROJECTS_BEFORE") <(project_dirs))" ]; }
poll 90 "the local project's folder under $PROJECTS" project_a_added
PROJ_A=$(comm -13 <(printf '%s\n' "$PROJECTS_BEFORE") <(project_dirs) | head -n1)
REPO_A="$PROJ_A/repository"
STATE_DB="$PROJ_A/state/state.db"
poll 90 "the clone in $PROJ_A" test -d "$REPO_A/.git"
poll 60 "the state store of $PROJ_A" test -f "$STATE_DB"
cli_ok "$PROJ_A" queue list --json
jq_true 'd["schema"] == "queue-items 1" and I == []' || fail "the queues are not empty at the start: $(cat "$CLI_OUT")"
seed_task_row
TASK_ROWS_BEFORE=$(task_rows)
grep -qF "$TASK_A_ID" <<<"$TASK_ROWS_BEFORE" || fail "Potting bench has no task row before the runs: $TASK_ROWS_BEFORE"
TASKS_TREE_BEFORE=$(git -C "$REPO_A" rev-parse main:definitions/tasks)
say "smoke: Greenhouse added in $PROJ_A; $(printf '%s' "$TASK_ROWS_BEFORE" | grep -c . || true) task rows in its state"

# ---------------------------------------------------------------------------------------------
step "1-3 sweep: a queue pull starts a taskless run of the merge and whole-suite sets"
set_list "$CONTROL_A" fail-full beds::watering vents::timer
cli_ok "$PROJ_A" queue push sweeps --field note=first
grep -q 'sweeps#1' "$CLI_OUT" || fail "the push is not sweeps#1: $(cat "$CLI_OUT")"
poll 90 "the sweep trigger to take sweeps#1" item_is sweeps#1 claimed || fail "no trigger took sweeps#1: $(cat "$CLI_OUT")"
SWEEP_RUN=$(jq_get 'Q["sweeps#1"]["claim"]["run"]')
[ -n "$SWEEP_RUN" ] || fail "sweeps#1 names no run: $(cat "$CLI_OUT")"
sweep_started() { [ -n "$(run_events "$SWEEP_RUN")" ]; }
poll 60 "the event log of run $SWEEP_RUN" sweep_started || fail "run $SWEEP_RUN has no event log"
# The run page, opened while the run holds (the only active run), stays open past its end.
palette "workflow: show run"
wait_for_settled
rm -f "$VIEW_DUMP"
palette "workflow: dump run view"
poll 10 "$VIEW_DUMP" file_has "$VIEW_DUMP" || fail "workflow: dump run view wrote nothing while run $SWEEP_RUN held"
head -n1 "$VIEW_DUMP" | grep -q '^Run sweep ' || fail "the run view in front is not the sweep run: $(cat "$VIEW_DUMP")"
rm -f "$HOLD"
poll 300 "run $SWEEP_RUN to end" run_ended "$SWEEP_RUN" || fail "run $SWEEP_RUN did not end: $(tail -n 20 "$(run_events "$SWEEP_RUN")")"
SWEEP_REPORT="$RUN/report-108-sweep.json"
report "$(run_events "$SWEEP_RUN")" >"$SWEEP_REPORT"
[ "$(ended_as "$SWEEP_REPORT")" = succeeded ] || fail "the sweep run did not succeed: $(cat "$SWEEP_REPORT")"
# 1. merge
rq_true "$SWEEP_REPORT" 'r["nodes"]["merge_checks"].get("verdict") == "pass" and r["nodes"]["merge_checks"].get("failing") == []' ||
  fail "the merge set did not pass: $(rq "$SWEEP_REPORT" 'r["nodes"].get("merge_checks")')"
grep -qx 'unit \*' "$CONTROL_A/runs.log" || fail "the merge set's check did not run whole: $(cat "$CONTROL_A/runs.log")"
say "smoke: 1 merge: $(rq "$SWEEP_REPORT" 'r["nodes"]["merge_checks"]["summary"]')"
# 2. whole-suite with a registered flake
rq_true "$SWEEP_REPORT" 'r["nodes"]["suite_checks"].get("verdict") == "pass" and "flaky" in r["nodes"]["suite_checks"].get("summary", "")' ||
  fail "the whole-suite set did not pass with a flake note: $(rq "$SWEEP_REPORT" 'r["nodes"].get("suite_checks")')"
[ "$(grep -c '^suite alone .* beds::watering$' "$CONTROL_A/runs.log")" -ge 1 ] ||
  fail "the registered flake was not rerun alone: $(cat "$CONTROL_A/runs.log")"
say "smoke: 2 whole-suite: $(rq "$SWEEP_REPORT" 'r["nodes"]["suite_checks"]["summary"]')"
# 3. the unregistered test, rerun at the tip and at the base, is filed naming the run
TIMER_TREES=$(sed -n 's/^suite alone \(.*\) vents::timer$/\1/p' "$CONTROL_A/runs.log" | sort -u | wc -l)
[ "$TIMER_TREES" -ge 2 ] || fail "vents::timer was not rerun alone in the run's tree and at the base: $(cat "$CONTROL_A/runs.log")"
poll 60 "the filing of the sweep run to end" no_filing_pending || fail "a flaky filing is still pending"
TIMER_SIG=$(signature suite vents::timer)
timer_filed() {
  cliq_list && jq_true 'len([i for i in I if i["queue"] == "fixes" and i["fields"].get("signature") == A[0]]) == 1' "$TIMER_SIG"
}
poll 60 "one fixes item for vents::timer" timer_filed || fail "vents::timer did not file exactly one item: $(cat "$CLI_OUT")"
TIMER_FIELDS=$(jq_get 'json.dumps([i for i in I if i["fields"].get("signature") == A[0]][0]["fields"], sort_keys=True)' "$TIMER_SIG")
grep -qF "$SWEEP_RUN" <<<"$TIMER_FIELDS" || fail "the filed item does not name run $SWEEP_RUN: $TIMER_FIELDS"
poll 120 "the entry of vents::timer on master" master_has "suite: vents::timer" ||
  fail "no registry entry for vents::timer landed on master: $(master_keys)"
say "smoke: 3 filing: one item for vents::timer naming the run: $TIMER_FIELDS"

# ---------------------------------------------------------------------------------------------
step "5 run page: the ended run's page shows its Checks section"
checks_shown() { dump_run_view && grep -qx 'Checks' "$VIEW_DUMP"; }
poll 60 "the Checks section in the run view" checks_shown || fail "the ended run's page shows no Checks section: $(cat "$VIEW_DUMP")"
cp "$VIEW_DUMP" "$RUN/run-view-108.txt"
grep -qE '^  unit: pass \(node merge_checks#1\)' "$VIEW_DUMP" || fail "no Checks line for unit of merge_checks: $(cat "$VIEW_DUMP")"
grep -qE '^  suite: pass \(node suite_checks#1\); flaky: known beds::watering' "$VIEW_DUMP" ||
  fail "no Checks line for suite with the known flake: $(cat "$VIEW_DUMP")"
grep -qE '^  suite: .*flaky: first time vents::timer, filed' "$VIEW_DUMP" ||
  fail "the Checks line of suite does not name the filed first-time flake: $(cat "$VIEW_DUMP")"
shot checks-in-project-runs
say "smoke: 5 run page: $(sed -n '/^Checks$/,/^[^ ]/p' "$VIEW_DUMP" | tr '\n' '|')"

# ---------------------------------------------------------------------------------------------
step "4 missing set: a run whose checks node names a set the project lacks fails naming it"
cli_ok "$PROJ_A" queue push strays --field note=nightly
grep -q 'strays#1' "$CLI_OUT" || fail "the push is not strays#1: $(cat "$CLI_OUT")"
stray_ended() { cliq_list && jq_true 'Q["strays#1"]["state"] in ("exhausted", "done")'; }
poll 120 "strays#1 to end" stray_ended || fail "strays#1 did not end: $(cat "$CLI_OUT")"
STRAY_RUN=$(jq_get '(Q["strays#1"].get("failures") or [{}])[-1].get("run", "")')
[ -n "$STRAY_RUN" ] || fail "strays#1 names no failed run: $(cat "$CLI_OUT")"
poll 60 "run $STRAY_RUN to end" run_ended "$STRAY_RUN" || fail "run $STRAY_RUN has no end"
STRAY_REPORT="$RUN/report-108-stray.json"
report "$(run_events "$STRAY_RUN")" >"$STRAY_REPORT"
[ "$(ended_as "$STRAY_REPORT")" = failed ] || fail "the stray run did not fail: $(cat "$STRAY_REPORT")"
rq_true "$STRAY_REPORT" '"check set '"'"'nightly'"'"' does not exist" in json.dumps(r["nodes"].get("stray_checks"))' ||
  fail "the stray node does not name the missing set: $(rq "$STRAY_REPORT" 'r["nodes"]')"
say "smoke: 4 missing set: $(rq "$STRAY_REPORT" 'json.dumps(r["nodes"]["stray_checks"])')"

# ---------------------------------------------------------------------------------------------
step "6 tasks: no task row changed"
[ "$(task_rows)" = "$TASK_ROWS_BEFORE" ] || fail "the task rows changed: before $TASK_ROWS_BEFORE; after $(task_rows)"
[ "$(git -C "$REPO_A" rev-parse main:definitions/tasks)" = "$TASKS_TREE_BEFORE" ] ||
  fail "master's task definitions changed: $(git -C "$REPO_A" log --oneline -5 -- definitions/tasks)"
task_evidence() {
  python3 -I - "$STATE_DB" "$TASK_A_ID" <<'PY'
import sqlite3, sys
db = sqlite3.connect("file:" + sys.argv[1] + "?mode=ro", uri=True)
print(db.execute("select count(*) from kv where namespace = 'checks.evidence' and key like ?", ("%" + sys.argv[2] + "%",)).fetchone()[0])
PY
}
[ "$(task_evidence)" = 0 ] || fail "the runs wrote checks evidence under the task Potting bench"
say "smoke: 6 tasks: the task rows and master's task definitions are as before"

quit_app
cp "$RUN/config-backup/settings-108.json" "$SETTINGS_FILE"
