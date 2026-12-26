# Scenario for feature 114-fan-branch-files. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY,
# the proxy and the helpers of lib.sh. Debug builds only. Modeled on the local half of scenario
# suite-runs (a local project whose queue pull starts a workflow run); `workflows.branch_files` is
# on by default, so no setting names it.
#
# Setup: one code repository $HOME/src/shelf and a new-format project "Shelf" added with `project: add
# existing` from a local bare remote. A trigger starts the workflow "perf files" for each item of the
# queue `runs`: a spread `fan_out` over two items runs the program node `slice` once per item and the
# program node `perf` once beside them (`beside = ["perf"]`). `perf` writes target/perf/timings.json
# in its worktree and declares it as the file `timings`; the program node `report`, after the join,
# prints the content of $BONGOS_FILES/perf/timings and the state document's `files.perf` into its
# result. No model runs.
#
# The stages run in this order and the run stops at the first that fails:
#   1. A run whose `perf` writes a small file succeeds: the report node read the text, the state
#      document lists one entry for `timings` (a round, the byte count, `missing` false), and no
#      branch of either repository holds target/perf.
#   2. A run whose `perf` writes 1.3 MiB, over the default limit of 256 KiB, fails `perf` with
#      `output_file_invalid` and the detail the collection writes, naming the real size.
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 114-fan-branch-files skipped under BONGOS_STOCK=1: the stock run has no workflow runs"
  return 0
fi

for tool in git python3 timeout find; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  local log
  for log in $(find "$RUN"/s-114-files -name 'engine-host-*.log' 2>/dev/null | tail -n 4); do
    echo "bongos: --- $log (tail)" >&2
    tail -n 30 "$log" >&2 || true
  done
  exit 1
}

W="$RUN/s-114-files"
mkdir -p "$W"
HOME_ONE=$HOME
CONFIG_DIR="$HOME_ONE/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME_ONE/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
PROJECTS="$DATA_DIR/projects"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
BONGOS_CLI=${BONGOS_CLI:-$(dirname "$BONGOS_BIN")/cli}
NOTE="$HOME_ONE/note-114-files.txt"
SEED="$W/seed-shelf"
BARE="$W/remote/shelf.git"
CODE="$HOME_ONE/src/shelf"
CONTROL="$W/control-shelf"
SMALL_TEXT='{"suite_ms": 4210}'
BIG_BYTES=1363148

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

launch_drawn() {
  launch "$@"
  wait_for_window
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

# --- Helpers -------------------------------------------------------------------------------------

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }
pyrepr() { python3 -I -c 'import sys; print(repr(sys.argv[1]))' "$1"; }
project_dirs() { { find "$PROJECTS" -mindepth 1 -maxdepth 1 -type d 2>/dev/null || true; } | sort; }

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
cliq_list() { cli "$PROJ" queue list --json; [ "$CLI_CODE" = 0 ]; }
item_is() { cliq_list && jq_true 'A[0] in Q and Q[A[0]]["state"] == A[1]' "$1" "$2"; }

# report <events.jsonl>: the run as JSON: its end (`ended`), the last result of the node `report`
# (`report`), and every failure the log holds (`failures`, each as {node, reason, detail}).
report() {
  python3 -I - "$1" <<'PY'
import json, sys
events = [json.loads(line) for line in open(sys.argv[1]) if line.strip()]
ended, report, failures = None, None, []
for event in events:
    if event["event"] == "NodeFinished":
        if event["key"]["node"] == "report" and event.get("result"):
            report = event["result"]
        failure = event.get("failure")
        if failure:
            failures.append({"node": event["key"]["node"], "reason": failure.get("reason"), "detail": failure.get("detail", "")})
    if event["event"] == "Ended":
        ended = event
print(json.dumps({"ended": ended, "report": report, "failures": failures}))
PY
}
# rq <report file> <expression> [args...]: evaluates an expression on the report `r` (`A` the args).
rq() { python3 -I -c 'import json, sys; r = json.load(open(sys.argv[1])); A = sys.argv[3:]; print(eval(sys.argv[2]))' "$@"; }
rq_true() { [ "$(rq "$@")" = True ]; }
ended_as() { rq "$1" 'str((r["ended"] or {}).get("state", "")).lower()'; }

# run_events <run id>: the event log of local run <run id>.
run_events() { compgen -G "$PROJ/files/*/runs/$1/attempts/*/events.jsonl" | tail -n1 || true; }
run_ended() { local log; log=$(run_events "$1"); [ -n "$log" ] && grep -q '"event":"Ended"' "$log"; }

# drive <n>: pushes the n-th item of `runs`, waits for its run to end and reports it to
# $W/report-<n>.json.
drive() {
  local ref="runs#$1" run
  cli_ok "$PROJ" queue push runs --field "note=run $1"
  grep -q "$ref" "$CLI_OUT" || fail "the push is not $ref: $(cat "$CLI_OUT")"
  poll 90 "the trigger to take $ref" item_is "$ref" claimed || fail "no trigger took $ref: $(cat "$CLI_OUT")"
  run=$(jq_get "Q['$ref']['claim']['run']")
  [ -n "$run" ] || fail "$ref names no run: $(cat "$CLI_OUT")"
  poll 600 "run $run to end" run_ended "$run" ||
    fail "run $run did not end: $(tail -n 20 "$(run_events "$run")")"
  report "$(run_events "$run")" >"$W/report-$1.json"
}

# branches_hold <repository> [path]: succeeds when a branch tip of <repository> holds a file under
# <path> (default target/perf).
branches_hold() {
  local ref
  for ref in $(git -C "$1" for-each-ref --format='%(refname)' refs/heads refs/remotes); do
    [ -z "$(git -C "$1" ls-tree -r --name-only "$ref" -- "${2:-target/perf}" 2>/dev/null)" ] || { echo "$ref"; return 0; }
  done
  return 1
}

build_seed() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions/queues" "$SEED/definitions/triggers" "$SEED/definitions/workflows/perf-files"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  printf 'schema = 1\nid = "%s"\ntitle = "Shelf"\nrepositories = ["shelf"]\n\n[rebalance]\non_landing = false\n' "$(new_id)" >"$SEED/definitions/project.toml"
  printf 'schema = 1\nid = "%s"\ngoal = "Shelf"\nkind = "other"\ncreated = %s\n' "$(new_id)" "$(iso_now)" >"$SEED/definitions/task.toml"
  cat >"$SEED/definitions/queues/queues.toml" <<'TOML'
schema = 1

[[queue]]
name = "runs"
max_attempts = 1
unattended = false
item = { note = { type = "text", optional = true } }
TOML
  cat >"$SEED/definitions/triggers/triggers.toml" <<'TOML'
schema = 1

[[trigger]]
name = "run-on-push"
on = { queue = "runs", consume = true }
action = { workflow = "perf files", repo = "shelf" }
unattended = false
TOML
  cat >"$SEED/definitions/workflows/perf-files/workflow.toml" <<'TOML'
schema = 1
name = "perf files"
description = "A side node beside a fan hands a file to the node after the join"
start = "list"

[nodes.list]
kind = "program"
purpose = "List the items"
script = "list.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { items = { type = "list", of = "text" } }
routes = [{ fan_out = { over = "items", to = "slice", spread = true, beside = ["perf"] } }]

[nodes.slice]
kind = "program"
purpose = "Work on one item"
script = "slice.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { note = { type = "text" } }
routes = [{ to = "gather" }]

[nodes.perf]
kind = "program"
purpose = "Time the suite and leave the timings in the worktree"
script = "perf.py"
language = "python"
permissions = { commands = ["git"], network = [], mcp = [] }
output = { note = { type = "text" } }
files = [{ name = "timings", path = "target/perf/timings.json" }]
routes = [{ to = "gather" }]

[nodes.gather]
kind = "program"
purpose = "Join the slices and the side node"
join = { wait = "all" }
script = "gather.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { note = { type = "text" } }
routes = [{ to = "report" }]

[nodes.report]
kind = "program"
purpose = "Print the timings the side node left"
script = "report.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { text = { type = "text" }, entry = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
TOML
  local dir="$SEED/definitions/workflows/perf-files"
  cat >"$dir/list.py" <<'PY'
import json
import os

with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"items": ["one", "two"]}, out)
PY
  for name in slice gather; do
    cat >"$dir/$name.py" <<'PY'
import json
import os

with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"note": "ok"}, out)
PY
  done
  {
    printf 'CONTROL = %s\nSMALL = %s\nBIG_BYTES = %s\n' "$(pyrepr "$CONTROL")" "$(pyrepr "$SMALL_TEXT")" "$BIG_BYTES"
    cat <<'PY'
import json
import os
import subprocess

os.makedirs("target/perf", exist_ok=True)
with open("target/perf/timings.json", "w") as out:
    out.write("x" * BIG_BYTES if os.path.exists(os.path.join(CONTROL, "big")) else SMALL)
with open("perf-marker.txt", "w") as out:
    out.write("perf ran\\n")
subprocess.run(["git", "add", "perf-marker.txt"], check=True)
subprocess.run(["git", "-c", "user.name=perf", "-c", "user.email=perf@example.invalid", "commit", "-q", "-m", "perf marker"], check=True)
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"note": "timed"}, out)
PY
  } >"$dir/perf.py"
  cat >"$dir/report.py" <<'PY'
import json
import os

state = json.load(open(os.environ["BONGOS_STATE"]))
with open(os.path.join(os.environ["BONGOS_FILES"], "perf", "timings")) as source:
    text = source.read()
entry = state.get("files", {}).get("perf", [])
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"text": text, "entry": json.dumps(entry)}, out)
PY
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the shelf project"
  mkdir -p "$(dirname "$BARE")"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
}

write_settings() {
  cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": true },
  "work": {
    "repositories": [
      { "name": "shelf", "path": "$CODE", "deployments": true, "branch_template": "{slug}" }
    ]
  },
  "workflows": { "programs": { "unsandboxed": "allow" } },
  "confinement": { "task_checks": false }
}
JSON
}

mkdir -p "$RUN/config-backup" "$W/no-bwrap" "$CONTROL"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-114-files.json"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$HOME_ONE/.gitconfig"
printf '#!/bin/sh\necho "bwrap is not available in this scenario" >&2\nexit 1\n' >"$W/no-bwrap/bwrap"
chmod +x "$W/no-bwrap/bwrap"
printf 'a note the editor holds focus in\n' >"$NOTE"

# ---------------------------------------------------------------------------------------------
step "setup: a project whose workflow fans over two items with a side node declaring a file"
git init -q -b main "$CODE"
printf '# shelf\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
build_seed
export PATH="$W/no-bwrap:$PATH"
write_settings
PROJECTS_BEFORE=$(project_dirs)
launch_drawn
focus_center
act keys ctrl+c w g a
choose "$BARE"
project_added() { [ -n "$(comm -13 <(printf '%s\n' "$PROJECTS_BEFORE") <(project_dirs))" ]; }
poll 90 "the project's folder under $PROJECTS" project_added
PROJ=$(comm -13 <(printf '%s\n' "$PROJECTS_BEFORE") <(project_dirs) | head -n1)
REPO="$PROJ/repository"
poll 90 "the clone in $PROJ" test -d "$REPO/.git"
poll 60 "the state store of $PROJ" test -f "$PROJ/state/state.db"
cli_ok "$PROJ" queue list --json
jq_true 'd["schema"] == "queue-items 1" and I == []' || fail "the queues are not empty at the start: $(cat "$CLI_OUT")"
say "smoke: Shelf added in $PROJ"

# ---------------------------------------------------------------------------------------------
step "1 landed: the report node reads the side node's file; the state document lists it; no branch holds it"
drive 1
[ "$(ended_as "$W/report-1.json")" = succeeded ] || fail "run 1 did not succeed: $(cat "$W/report-1.json")"
rq_true "$W/report-1.json" 'r["report"] is not None and r["report"]["text"] == A[0]' "$SMALL_TEXT" ||
  fail "the report node did not read the text '$SMALL_TEXT': $(cat "$W/report-1.json")"
rq_true "$W/report-1.json" '(lambda e: len(e) == 1 and e[0]["name"] == "timings" and isinstance(e[0]["round"], int) and e[0]["round"] >= 1 and e[0]["bytes"] == len(A[0]) and not e[0].get("missing", False) and e[0]["path"].endswith("/perf/timings"))(__import__("json").loads(r["report"]["entry"]))' "$SMALL_TEXT" ||
  fail "the state document's files.perf is not the one landed file: $(rq "$W/report-1.json" 'r["report"]["entry"]')"
# perf committed a tracked marker in its worktree; bongos imports a program's own commits into the
# shared repository as a branch, so the marker must be on a branch there (the check is not vacuous).
MARK=$(branches_hold "$CODE" perf-marker.txt || branches_hold "$REPO" perf-marker.txt || true)
[ -n "$MARK" ] || fail "no branch of $CODE or $REPO holds perf-marker.txt, the commit of perf"
HELD=$(branches_hold "$CODE" || true)
[ -z "$HELD" ] || fail "the branch $HELD of $CODE holds target/perf"
HELD=$(branches_hold "$REPO" || true)
[ -z "$HELD" ] || fail "the branch $HELD of $REPO holds target/perf"
say "smoke: 1 landed: the report read '$SMALL_TEXT'; entry $(rq "$W/report-1.json" 'r["report"]["entry"]')"

# ---------------------------------------------------------------------------------------------
step "2 over the limit: a file of 1.3 MiB fails the side node with its real size"
: >"$CONTROL/big"
drive 2
[ "$(ended_as "$W/report-2.json")" = failed ] || fail "run 2 did not fail: $(cat "$W/report-2.json")"
WANT="timings: target/perf/timings.json is 1.3 MiB, above max_bytes 256.0 KiB"
rq_true "$W/report-2.json" 'any(f["node"] == "perf" and f["reason"] == "output_file_invalid" and A[0] in f["detail"] for f in r["failures"])' "$WANT" ||
  fail "no OutputFileInvalid failure of perf with '$WANT': $(rq "$W/report-2.json" 'r["failures"]')"
rq_true "$W/report-2.json" 'r["report"] is None' || fail "the report node ran after the failed file: $(cat "$W/report-2.json")"
say "smoke: 2 over the limit: perf failed output_file_invalid ('$WANT')"

quit_app
cp "$RUN/config-backup/settings-114-files.json" "$SETTINGS_FILE"
say "smoke: scenario 114-fan-branch-files passed"
