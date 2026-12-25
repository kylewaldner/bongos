# Scenario suite-runs: a suite run in slices, its flakes, and the caches of a warm run. Sourced by
# script/bongos/smoke after the base flow (the app is quit, final.png exists), inside the bwrap
# sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the proxy and the helpers of lib.sh. Debug
# builds only. Modelled on scenarios 101 and 108 (the local project runs a queue pull starts) and on
# scenario 106 (the fake `gh` with the Actions cache API, the cache action stand-in and the warm
# and lane jobs it plays). The four settings it exercises, `workflows.fan_beside`,
# `task_checks.flaky_slices`, `task_checks.flaky_project_close` and `github_lanes.cache_limits`, are
# named nowhere: they are on by default. Every clock and forge is a fake: the scenario controls what
# its check runners fail and when, and plays the Actions cache itself.
#
# Part one, local: a project, Seedbed, with one code repository, no task, a flaky registry that
# names the fix queue `fixes`, the check sets `slices` (one check `suite`, a fake test runner whose
# items are test keys, with `close_repeats = 2`) and `side` (one check `lint`), a trigger `sweeps`
# that starts the workflow "slice sweep" for each item and a trigger `fix-flaky` that consumes each
# `fixes` item with a fake workflow that holds while a hold file exists. "slice sweep" lists three
# test keys; a spread `fan_out` with `beside = ["side"]` runs the checks node `slice` once per key
# and the checks node `side` once beside them, and a join reads all four verdicts. The test
# `beta::two` fails the first time it ever runs and passes after.
#   1. beside: the three slices and the side node run together; the join's verdicts name the
#      three slices and the side node.
#   2. slice flake: the slice of `beta::two` fails once, its reruns pass, and the slice is green
#      with one flaky entry on master and one item in `fixes`; the other slices ran once.
#   3. project close: the fix runs, the item is done, and after two more project runs that pass
#      `beta::two` in its slice the item closes and the entry leaves master.
# Part two, hosted (see the section's own header): a warm run saves caches under a write root,
# a lane restores them, a toolchain change misses and an over-cap cache is skipped.
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario suite-runs skipped under BONGOS_STOCK=1: the stock run has no checks"
  return 0
fi

for tool in git python3 timeout find; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  local log
  for log in $(find "$RUN"/s-suite-runs -name 'engine-host-*.log' 2>/dev/null | tail -n 4); do
    echo "bongos: --- $log (tail)" >&2
    tail -n 30 "$log" >&2 || true
  done
  [ -f "${FAKE_GH_LOG:-}" ] && { echo "bongos: --- gh calls (tail)" >&2; tail -n 30 "$FAKE_GH_LOG" >&2; }
  exit 1
}

W="$RUN/s-suite-runs"
mkdir -p "$W"
HOME_ONE=$HOME
CONFIG_DIR="$HOME_ONE/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME_ONE/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
PROJECTS="$DATA_DIR/projects"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
HEADLESS="$(dirname "$BONGOS_BIN")/bongos-headless"
BONGOS_CLI=${BONGOS_CLI:-$(dirname "$BONGOS_BIN")/cli}
NOTE="$HOME_ONE/note-suite-runs.txt"

# --- Input -------------------------------------------------------------------------------------

choose() {
  act type_text "$1"
  act keys Return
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

mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-suite-runs.json"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$HOME_ONE/.gitconfig"
mkdir -p "$W/no-bwrap"
printf '#!/bin/sh\necho "bwrap is not available in this scenario" >&2\nexit 1\n' >"$W/no-bwrap/bwrap"
chmod +x "$W/no-bwrap/bwrap"
printf 'a note the editor holds focus in\n' >"$NOTE"

# =================================================================================================
# Part one: slices, a side node, a slice's flake and its close, in local project runs
# =================================================================================================

SEED_A="$W/seed-seedbed"
BARE_A="$W/remote/seedbed.git"
CODE_A="$HOME_ONE/src/seedbed"
CONTROL_A="$W/control-seedbed"
HOLD="$CONTROL_A/hold-fix"
SLICES=(alpha::one beta::two gamma::three)
FLAKY_KEY=beta::two

# The JSON documents the command line writes, read by an expression: `I` the queue items, `Q` the
# items by ref, `d` the document, `A` the extra arguments.
PYJ='import json, sys
d = json.load(open(sys.argv[1]))
I = d.get("items", [])
Q = {i["ref"]: i for i in I}
A = sys.argv[3:]
'
CLI_OUT="$W/cli.out"
CLI_ERR="$W/cli.err"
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

# report <events.jsonl>: the run as JSON: its end, each node's last result or failure by name
# (`nodes`), the last result of each branch of node `slice` by its test key (`slices`), and the
# result of the node `side` (`side`).
report() {
  python3 -I - "$1" <<'PY'
import json, sys
events = [json.loads(line) for line in open(sys.argv[1]) if line.strip()]
items, slices, side, nodes, ended = [], {}, None, {}, None
for event in events:
    if event["event"] == "NodeFinished":
        key = event["key"]
        outcome = event.get("result") or {"failure": event.get("failure")}
        node = key["node"]
        if node == "list" and event.get("result"):
            items = event["result"].get("slices", [])
        if node == "slice":
            index = key.get("branch", [["list", -1]])[0][1]
            slices[items[index] if 0 <= index < len(items) else str(index)] = outcome
        elif node == "side":
            side = outcome
        else:
            nodes[node] = outcome
    if event["event"] == "Ended":
        ended = event
print(json.dumps({"ended": ended, "nodes": nodes, "slices": slices, "side": side}))
PY
}
# rq <report file> <expression> [args...]: evaluates an expression on the report `r` (`A` the args).
rq() { python3 -I -c 'import json, sys; r = json.load(open(sys.argv[1])); A = sys.argv[3:]; print(eval(sys.argv[2]))' "$@"; }
rq_true() { [ "$(rq "$@")" = True ]; }
ended_as() { rq "$1" 'str((r["ended"] or {}).get("state", "")).lower()'; }

project_dirs() { { find "$PROJECTS" -mindepth 1 -maxdepth 1 -type d 2>/dev/null || true; } | sort; }

# write_runner <file> <body>: the fake check runners, one line a run in <control>/runs.log.
write_runner() {
  {
    printf '#!/usr/bin/env python3\nCONTROL = %s\n' "$(pyrepr "$CONTROL_A")"
    cat
  } >"$1"
  chmod +x "$1"
}

build_seed_a() {
  rm -rf "$SEED_A"
  mkdir -p "$SEED_A/definitions/checks/sets" "$SEED_A/definitions/queues" "$SEED_A/definitions/triggers" \
    "$SEED_A/definitions/workflows/slice-sweep" "$SEED_A/definitions/workflows/fix-flaky"
  git init -q -b main "$SEED_A"
  printf '* text=auto\n' >"$SEED_A/.gitattributes"
  : >"$SEED_A/definitions/plan.md"
  local project_id
  project_id=$(new_id)
  printf 'schema = 1\nid = "%s"\ntitle = "Seedbed"\nrepositories = ["seedbed"]\n\n[rebalance]\non_landing = false\n' "$project_id" >"$SEED_A/definitions/project.toml"
  printf 'schema = 1\nid = "%s"\ngoal = "Seedbed"\nkind = "other"\ncreated = %s\n' "$(new_id)" "$(iso_now)" >"$SEED_A/definitions/task.toml"
  # The registry: one entry of a test that never runs, so the file is valid and the queue is named.
  cat >"$SEED_A/definitions/checks/flaky.toml" <<'TOML'
version = 1

[registry]
queue = "fixes"

[[test]]
check = "suite"
key = "legacy::noop"
group = "legacy"
first_seen = "seeded"
TOML
  cat >"$SEED_A/definitions/checks/sets/slices.toml" <<'TOML'
[[check]]
name = "suite"
run = "checks/run-slices"
result_file = true
flaky = { close_repeats = 2 }
TOML
  cat >"$SEED_A/definitions/checks/sets/side.toml" <<'TOML'
[[check]]
name = "lint"
run = "checks/run-side"
TOML
  # A fake test runner whose items are test keys. A key listed in <control>/flaky-once fails the
  # first time it runs anywhere (a marker file says it did) and passes after, so a rerun alone, at
  # the tip or at the base, passes. One line a run in runs.log: `slice <keys>`.
  write_runner "$SEED_A/definitions/checks/run-slices" <<'PY'
import json
import os
import sys


def listed(name):
    try:
        return [line.strip() for line in open(os.path.join(CONTROL, name)) if line.strip()]
    except OSError:
        return []


if os.environ.get("BONGOS_CHECK_SCOPE") == "items":
    keys = [line.strip() for line in open(os.environ["BONGOS_CHECK_ITEMS"]) if line.strip()]
else:
    keys = ["*"]
failing = []
for key in keys:
    marker = os.path.join(CONTROL, ".flaked-" + key.replace(":", "_"))
    if key in listed("flaky-once") and not os.path.exists(marker):
        open(marker, "w").close()
        failing.append(key)
with open(os.path.join(CONTROL, "runs.log"), "a") as log:
    log.write("slice %s\n" % " ".join(keys))
for key in failing:
    print("FAIL " + key)
summary = "%d failing" % len(failing) if failing else "all passed"
with open(os.environ["BONGOS_CHECK_RESULT"], "w") as out:
    json.dump({"summary": summary, "failing": failing}, out)
sys.exit(1 if failing else 0)
PY
  write_runner "$SEED_A/definitions/checks/run-side" <<'PY'
import os

with open(os.path.join(CONTROL, "runs.log"), "a") as log:
    log.write("side\n")
print("lint passed")
PY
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
TOML
  cat >"$SEED_A/definitions/triggers/triggers.toml" <<'TOML'
schema = 1

[[trigger]]
name = "sweep-on-push"
on = { queue = "sweeps", consume = true }
action = { workflow = "slice sweep", repo = "seedbed" }
unattended = false

[[trigger]]
name = "fix-flaky"
on = { queue = "fixes", consume = true }
action = { workflow = "fix flaky", repo = "seedbed" }
unattended = false
TOML
  cat >"$SEED_A/definitions/workflows/slice-sweep/workflow.toml" <<'TOML'
schema = 1
name = "slice sweep"
description = "Check each slice of the suite, and a side node beside them"
start = "list"

[nodes.list]
kind = "program"
purpose = "List the slices"
script = "list.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { slices = { type = "list", of = "text" } }
routes = [{ fan_out = { over = "slices", to = "slice", spread = true, beside = ["side"] } }]

[nodes.slice]
kind = "program"
purpose = "Check one slice"
use = "checks"
with = { set = "slices", item = "{{item}}" }
max_minutes = 30
routes = [{ to = "gather" }]

[nodes.side]
kind = "program"
purpose = "Check the side"
use = "checks"
with = { set = "side" }
max_minutes = 30
routes = [{ to = "gather" }]

[nodes.gather]
kind = "program"
purpose = "Read the verdicts of the slices and the side"
join = { wait = "all" }
script = "gather.py"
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
reason = "a slice or the side did not pass"
TOML
  cat >"$SEED_A/definitions/workflows/slice-sweep/list.py" <<PY
import json
import os

with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"slices": $(printf '"%s",' "${SLICES[@]}" | sed 's/^/[/; s/,$/]/')}, out)
PY
  cat >"$SEED_A/definitions/workflows/slice-sweep/gather.py" <<'PY'
import json
import os

state = json.load(open(os.environ["BONGOS_STATE"]))


def verdicts(name):
    got = state["results"].get(name, [])
    if isinstance(got, dict):
        got = [{"branch": "root", "result": got}]
    return sorted(str(entry["result"].get("verdict", "")) for entry in got)


sliced, sided = verdicts("slice"), verdicts("side")
passed = len(sliced) == 3 and len(sided) == 1 and set(sliced + sided) == {"pass"}
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "pass" if passed else "fail",
               "verdicts": "slices: %s; side: %s" % (" ".join(sliced), " ".join(sided))}, out)
PY
  cat >"$SEED_A/definitions/workflows/fix-flaky/workflow.toml" <<'TOML'
schema = 1
name = "fix flaky"
description = "A fake fix that holds while its hold file exists, then succeeds"
start = "work"

[inputs]

[nodes.work]
kind = "program"
purpose = "Hold, then succeed"
script = "job.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { result = { type = "choice", values = ["ok"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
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
  } >"$SEED_A/definitions/workflows/fix-flaky/job.py"
  git -C "$SEED_A" add -A
  git -C "$SEED_A" "${GIT_ID[@]}" commit -qm "the seedbed project"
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
      { "name": "seedbed", "path": "$CODE_A", "deployments": true, "branch_template": "{slug}" }
    ]
  },
  "workflows": { "programs": { "unsandboxed": "allow" } },
  "confinement": { "task_checks": false },
  "task_checks": { "tree_key_debounce_ms": 200, "kill_grace_seconds": 1, "live_write_ms": 100 }
}
JSON
}

cliq_list() { cli "$PROJ_A" queue list --json; [ "$CLI_CODE" = 0 ]; }
item_is() { cliq_list && jq_true 'A[0] in Q and Q[A[0]]["state"] == A[1]' "$1" "$2"; }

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

# sweep <n>: pushes the n-th item of `sweeps`, waits for its run to end and reports it to
# $W/report-sweep-<n>.json; SWEEP_RUN is the run's id.
sweep() {
  local ref="sweeps#$1"
  cli_ok "$PROJ_A" queue push sweeps --field "note=sweep $1"
  grep -q "$ref" "$CLI_OUT" || fail "the push is not $ref: $(cat "$CLI_OUT")"
  poll 90 "the sweep trigger to take $ref" item_is "$ref" claimed || fail "no trigger took $ref: $(cat "$CLI_OUT")"
  SWEEP_RUN=$(jq_get "Q['$ref']['claim']['run']")
  [ -n "$SWEEP_RUN" ] || fail "$ref names no run: $(cat "$CLI_OUT")"
  poll 600 "run $SWEEP_RUN to end" run_ended "$SWEEP_RUN" ||
    fail "run $SWEEP_RUN did not end: $(tail -n 20 "$(run_events "$SWEEP_RUN")")"
  report "$(run_events "$SWEEP_RUN")" >"$W/report-sweep-$1.json"
  [ "$(ended_as "$W/report-sweep-$1.json")" = succeeded ] ||
    fail "sweep $1 did not succeed: $(cat "$W/report-sweep-$1.json")"
}

runs_of() { grep -c -- "$1" "$CONTROL_A/runs.log" || true; }

# ---------------------------------------------------------------------------------------------
step "setup: a project with check sets, a registry, a fix queue and a sweep trigger"
mkdir -p "$CONTROL_A"
: >"$CONTROL_A/runs.log"
: >"$HOLD"
git init -q -b main "$CODE_A"
printf '# seedbed\n' >"$CODE_A/README.md"
git -C "$CODE_A" add README.md
git -C "$CODE_A" "${GIT_ID[@]}" commit -qm "first commit"
build_seed_a
export PATH="$W/no-bwrap:$PATH"
write_settings_a
PROJECTS_BEFORE=$(project_dirs)
launch_drawn
focus_center
act keys ctrl+c w g a
choose "$BARE_A"
project_a_added() { [ -n "$(comm -13 <(printf '%s\n' "$PROJECTS_BEFORE") <(project_dirs))" ]; }
poll 90 "the project's folder under $PROJECTS" project_a_added
PROJ_A=$(comm -13 <(printf '%s\n' "$PROJECTS_BEFORE") <(project_dirs) | head -n1)
REPO_A="$PROJ_A/repository"
STATE_DB="$PROJ_A/state/state.db"
poll 90 "the clone in $PROJ_A" test -d "$REPO_A/.git"
poll 60 "the state store of $PROJ_A" test -f "$STATE_DB"
cli_ok "$PROJ_A" queue list --json
jq_true 'd["schema"] == "queue-items 1" and I == []' || fail "the queues are not empty at the start: $(cat "$CLI_OUT")"
say "smoke: Seedbed added in $PROJ_A"

# ---------------------------------------------------------------------------------------------
step "1 beside: three slices and a side node run together, and the join shows both"
set_list "$CONTROL_A" flaky-once "$FLAKY_KEY"
sweep 1
for key in "${SLICES[@]}"; do
  [ "$(runs_of "^slice $key\$")" -ge 1 ] || fail "the slice $key never ran: $(cat "$CONTROL_A/runs.log")"
done
[ "$(runs_of '^side$')" = 1 ] || fail "the side node did not run exactly once: $(cat "$CONTROL_A/runs.log")"
rq_true "$W/report-sweep-1.json" 'sorted(r["slices"]) == sorted(A) and r["side"] and r["side"].get("verdict") == "pass"' "${SLICES[@]}" ||
  fail "the branches are not the three slices and the side: $(cat "$W/report-sweep-1.json")"
JOINED=$(rq "$W/report-sweep-1.json" 'r["nodes"]["gather"].get("verdicts")')
[ "$JOINED" = "slices: pass pass pass; side: pass" ] || fail "the join read '$JOINED'"
say "smoke: 1 beside: the join read '$JOINED'"

# ---------------------------------------------------------------------------------------------
step "2 slice flake: the first-time flake of a slice passes its rerun; one entry, one item"
rq_true "$W/report-sweep-1.json" 'r["slices"][A[0]].get("verdict") == "pass" and "flaky" in r["slices"][A[0]].get("summary", "")' "$FLAKY_KEY" ||
  fail "the slice of $FLAKY_KEY is not green with a flake note: $(rq "$W/report-sweep-1.json" 'r["slices"]')"
[ "$(runs_of "^slice $FLAKY_KEY\$")" -ge 3 ] ||
  fail "$FLAKY_KEY was not rerun alone at the tip and at the base: $(cat "$CONTROL_A/runs.log")"
[ "$(runs_of '^slice alpha::one$')" = 1 ] && [ "$(runs_of '^slice gamma::three$')" = 1 ] ||
  fail "a slice that passed was rerun: $(cat "$CONTROL_A/runs.log")"
poll 60 "the filing of the sweep run to end" no_filing_pending || fail "a flaky filing is still pending"
FLAKY_SIG=$(signature suite "$FLAKY_KEY")
one_item() {
  cliq_list && jq_true 'len([i for i in I if i["queue"] == "fixes" and i["fields"].get("signature") == A[0]]) == 1' "$FLAKY_SIG"
}
poll 60 "one fixes item for $FLAKY_KEY" one_item || fail "$FLAKY_KEY did not file exactly one item: $(cat "$CLI_OUT")"
FIX_REF=$(jq_get '[i["ref"] for i in I if i["fields"].get("signature") == A[0]][0]' "$FLAKY_SIG")
poll 120 "the entry of $FLAKY_KEY on master" master_has "suite: $FLAKY_KEY" ||
  fail "no registry entry for $FLAKY_KEY landed on master: $(master_keys)"
[ "$(master_keys | grep -c "$FLAKY_KEY")" = 1 ] || fail "master lists $FLAKY_KEY more than once: $(master_keys)"
say "smoke: 2 slice flake: $FLAKY_KEY passed in its slice ($(rq "$W/report-sweep-1.json" 'r["slices"][A[0]].get("summary")' "$FLAKY_KEY")); item $FIX_REF and one entry on master"

# ---------------------------------------------------------------------------------------------
step "3 project close: after its passes in project runs the entry closes"
poll 90 "the fix trigger to take $FIX_REF" item_is "$FIX_REF" claimed || fail "no trigger took $FIX_REF: $(cat "$CLI_OUT")"
rm -f "$HOLD"
poll 120 "$FIX_REF to be done" item_is "$FIX_REF" done || fail "$FIX_REF did not become done: $(cat "$CLI_OUT")"
master_has "suite: $FLAKY_KEY" || fail "the entry left master before its passes: $(master_keys)"
for n in 2 3 4; do
  sweep "$n"
  rq_true "$W/report-sweep-$n.json" 'r["slices"][A[0]].get("verdict") == "pass"' "$FLAKY_KEY" ||
    fail "the slice of $FLAKY_KEY did not pass in sweep $n: $(rq "$W/report-sweep-$n.json" 'r["slices"]')"
done
closed() { cliq_list && jq_true 'Q[A[0]]["state"] == "closed"' "$FIX_REF"; }
poll 300 "$FIX_REF to close" closed || fail "$FIX_REF did not close: $(cat "$CLI_OUT")"
WHY=$(jq_get '(Q[A[0]].get("ended") or {}).get("why")' "$FIX_REF")
case "$WHY" in
  *"in project runs"*) ;;
  *) fail "$FIX_REF closed for '$WHY', not after passing project runs" ;;
esac
entry_gone() { ! master_has "suite: $FLAKY_KEY"; }
poll 120 "the entry of $FLAKY_KEY to leave master" entry_gone || fail "master still lists: $(master_keys)"
master_has "suite: legacy::noop" || fail "the unrelated entry left master: $(master_keys)"
say "smoke: 3 project close: $FIX_REF closed ('$WHY') and the entry left master"

quit_app
cp "$RUN/config-backup/settings-suite-runs.json" "$SETTINGS_FILE"
say "smoke: scenario suite-runs passed"
