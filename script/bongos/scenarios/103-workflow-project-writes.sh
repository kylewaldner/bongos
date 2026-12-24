# Scenario for feature 103-workflow-project-writes. Sourced by script/bongos/smoke after the base flow
# (the app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Debug builds only. Modelled on scenarios 51 and 52.
#
# Setup: `"base_keymap": "Emacs"`, `workflows.programs.unsandboxed = "allow"` and
# `workflows.project_writes` at its default (on), one code repository $HOME/src/storefront (with a
# branch `integration` no checkout holds), and a new-format project "Paperworks" added with
# `project: add existing` from a local bare remote. The project declares two queues (`requests`,
# which de-duplicates on `key`, and the fix queue `fixes`, which de-duplicates on `signature`),
# `[self_healing]` on in `github/github.toml`, two triggers whose project runs on `storefront`
# commit a note and pass or fail, and workflows of built-in steps and Python program nodes; no
# model runs. Two tasks are started, the window is opened again and stays open as the writer, and
# `bongos run "<workflow>" --task <id>` and `bongos trigger fire <name>` reach it.
#
# The stages run in this order and the run stops at the first that fails:
#   1. "design" (a `document-write` step) on "Design notes" lands `requirements.md` in the task's
#      `documents/` folder on main of the project repository, with the text the step gave.
#   2. "revise" reads that document through `{{documents.task}}` in a program step and replaces it
#      with a second `document-write`: main holds the new text.
#   3. "escape" writes `../../../workflows/build.toml` (that is `definitions/workflows/build.toml`)
#      on "Escape hatch": the step is refused, the run says why, main does not move.
#   4. "file request" (a `queue-push` step) run twice: the first push adds `requests#1`, the second
#      folds into it (the queue's `key`): one item whose count is two.
#   5. The trigger `fail-note` fires a project run that ends failed: exactly one item of `fixes` is
#      filed for it (self-healing on for the project), and a second failed run folds into it.
#   6. The trigger `ok-note` fires a project run that commits a note and merges at its success end
#      into `integration`: after the document writes the project checkout is clean and the merge is
#      not refused as dirty.
# A failed run stays live until a retry or a cancel, so the window quits with
# `lanes.on_last_window_close = "stop"` rather than ask about the failed runs of stages 3 and 5.
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 103-workflow-project-writes skipped under BONGOS_STOCK=1: the stock run has no project writes"
  return 0
fi

for tool in git python3 find; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
PROJECTS="$DATA_DIR/projects"
PROJ="$PROJECTS/paperworks"
REPO="$PROJ/repository"
CODE="$HOME/src/storefront"
SEED="$RUN/seed-103"
BARE="$RUN/remote-103/paperworks.git"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
DOC=definitions/tasks/design-notes/documents/requirements.md
FIRST_TEXT="Requirements: the ledger exports one CSV per month."
SECOND_TEXT="$FIRST_TEXT Revised: and one per quarter."

fail() {
  echo "bongos: $*" >&2
  exit 1
}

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
CLI_OUT="$RUN/cli-103.out"
CLI_ERR="$RUN/cli-103.err"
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

# The items of `queue list <queue> --json` as one line each: ref, state, count (`healing.count`, 0
# when none) and the fields as JSON.
queue_lines() {
  cliq queue list "$1" --json || return 1
  python3 -I - "$CLI_OUT" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1]))
for item in doc.get("items", []):
    count = (item.get("healing") or {}).get("count", 0)
    print(item["ref"], item["state"], count, json.dumps(item.get("fields", {}), sort_keys=True))
PY
}

# --- The Work view and the state store (see scenarios 03 and 48) -----------------------------------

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

start_task() {
  focus_center
  wkeys s
  choose "$1"
  poll 40 "the worktree of $1 in the state store" worktree_in_state "$2" ||
    fail "$1 was not started: no worktree in the state store"
  poll 20 "the worktree directory of $1" test -d "$(worktree_in_state "$2")"
}

# --- Runs ------------------------------------------------------------------------------------------

# run_events <run id or its short form>: the events.jsonl files of the run, wherever its records are.
run_events() {
  find "$PROJ/files" -path "*/runs/$1/attempts/*/events.jsonl" 2>/dev/null | sort
}

run_said() {
  local file
  for file in $(run_events "$1"); do
    grep -qE -- "$2" "$file" && return 0
  done
  return 1
}

run_tail() {
  local file
  for file in $(run_events "$1"); do
    echo "--- $file"
    tail -n 6 "$file"
  done
}

run_ended() { run_said "$1" '"event":"Ended"'; }
run_succeeded() { run_said "$1" '"event":"Ended".*"state":"succeeded"'; }

# start_run <workflow> <task id>: `bongos run`; the run's id goes to $RUN_ID.
start_run() {
  cli_ok run "$1" --task "$2" --unattended off
  RUN_ID=$(sed -n 's/^Started the run \([A-Za-z0-9_-]*\).*/\1/p' "$CLI_OUT" | head -n1)
  [ -n "$RUN_ID" ] || fail "bongos run $1 said: $(cat "$CLI_OUT") $(cat "$CLI_ERR")"
}

# finish_run <workflow> <task id>: starts the run and waits for it to end succeeded.
finish_run() {
  start_run "$1" "$2"
  poll 120 "the run $RUN_ID of $1 to end" run_ended "$RUN_ID" || fail "the run $RUN_ID of $1 did not end: $(run_tail "$RUN_ID")"
  run_succeeded "$RUN_ID" || fail "the run $RUN_ID of $1 did not succeed: $(run_tail "$RUN_ID")"
}

# fire <trigger>: `bongos trigger fire`; the run's id (the trigger's last run in `trigger list
# --json`, which the firing names by a short form only) goes to $RUN_ID.
fire() {
  local said last
  cli_ok trigger fire "$1"
  said=$(cat "$CLI_OUT")
  grep -q 'firing, run ' "$CLI_OUT" || fail "bongos trigger fire $1 said: $said $(cat "$CLI_ERR")"
  last_run_of() {
    cliq trigger list --json || return 1
    last=$(python3 -I -c 'import json, sys; d = json.load(open(sys.argv[1])); print(next((t.get("last_run") or "" for t in d["triggers"] if t["name"] == sys.argv[2]), ""))' "$CLI_OUT" "$1")
    [ -n "$last" ] && [ "$last" != "${2:-}" ]
  }
  poll 30 "the run of $1 in trigger list" last_run_of "$1" "${LAST_FIRED:-}" || fail "trigger list names no new run of $1 after: $said"
  RUN_ID=$last
  LAST_FIRED=$last
}

main_head() { git -C "$REPO" rev-parse main; }
doc_on_main() { [ "$(git -C "$REPO" show "main:$DOC" 2>/dev/null)" = "$1" ]; }

# --- The project as files ------------------------------------------------------------------------

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }

# write_task <folder> <goal> <todo>...: the id goes to $LAST_ID. A run that succeeds completes the
# task's next open todo, so the task has one for each run that is to succeed on it.
write_task() {
  local dir="$SEED/definitions/tasks/$1" goal=$2 todo
  shift 2
  LAST_ID=$(new_id)
  mkdir -p "$dir"
  cat >"$dir/task.toml" <<TOML
schema = 1
id = "$LAST_ID"
goal = "$goal"
kind = "pr-ship"
work_kind = "docs"
created = $(iso_now)
TOML
  for todo in "$@"; do
    printf '\n[[todos]]\nname = "%s"\n' "$todo" >>"$dir/task.toml"
  done
}

# write_workflow <folder> <toml>: a workflow definition.
write_workflow() {
  mkdir -p "$SEED/definitions/workflows/$1"
  printf '%s\n' "$2" >"$SEED/definitions/workflows/$1/workflow.toml"
}

# write_note_flow <folder> <name> <result>: a project run's workflow whose program commits a note in
# its run tree and answers <result> (ok routes to success, fail to a failure end).
write_note_flow() {
  write_workflow "$1" "schema = 1
name = \"$2\"
description = \"Commits a note and answers $3\"
start = \"work\"

[nodes.work]
kind = \"program\"
purpose = \"Commit a note\"
script = \"job.py\"
language = \"python\"
permissions = { commands = [\"git\"], network = [], mcp = [] }
output = { result = { type = \"choice\", values = [\"ok\", \"fail\"] } }
routes = [
  { when = { result = \"ok\" }, to = \"done\" },
  { when = { result = \"fail\" }, to = \"broken\" },
]

[ends.done]
kind = \"success\"

[ends.broken]
kind = \"failure\"
reason = \"the note was refused\""
  cat >"$SEED/definitions/workflows/$1/job.py" <<PY
import json
import os
import subprocess
import uuid

name = "note-%s.txt" % uuid.uuid4().hex
with open(name, "w") as note:
    note.write("$2\n")
for args in (["add", name], ["-c", "user.name=bongos", "-c", "user.email=bongos@example.invalid",
                             "commit", "-qm", "$2"]):
    subprocess.run(["git"] + args, check=True, capture_output=True)
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "$3"}, out)
PY
}

build_seed() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions/queues" "$SEED/definitions/triggers" "$SEED/definitions/github"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  PROJECT_ID=$(new_id)
  printf 'schema = 1\nid = "%s"\ntitle = "Paperworks"\nrepositories = ["storefront"]\n\n[rebalance]\non_landing = false\n' "$PROJECT_ID" >"$SEED/definitions/project.toml"
  cat >"$SEED/definitions/task.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
goal = "Paperworks"
kind = "other"
created = $(iso_now)
TOML
  write_task design-notes "Design notes" design revise "first request" "second request"
  DESIGN_ID=$LAST_ID
  write_task escape-hatch "Escape hatch" escape
  ESCAPE_ID=$LAST_ID
  cat >"$SEED/definitions/queues/queues.toml" <<'TOML'
schema = 1

[[queue]]
name = "requests"
dedupe = "key"
unattended = false
item = { key = { type = "text" }, text = { type = "text" } }

[[queue]]
name = "fixes"
dedupe = "signature"
max_attempts = 2
unattended = false
item = { run = { type = "text", optional = true }, workflow = { type = "text", optional = true }, task = { type = "text", optional = true }, reason = { type = "text", optional = true }, class = { type = "text", optional = true }, evidence = { type = "text", optional = true }, run_name = { type = "text", optional = true }, failing_tests = { type = "text", optional = true }, signature = { type = "text" } }
TOML
  # Self-healing on for the project: a failed trigger run is filed in `fixes`.
  cat >"$SEED/definitions/github/github.toml" <<'TOML'
schema = 1

[self_healing]
enabled = true
queue = "fixes"
TOML
  # Fired by hand only: the task they wait on is never done.
  cat >"$SEED/definitions/triggers/triggers.toml" <<TOML
schema = 1

[[trigger]]
name = "fail-note"
on = { task_done = "$ESCAPE_ID" }
action = { workflow = "fail note", repo = "storefront", merge_into = "integration" }
unattended = false

[[trigger]]
name = "ok-note"
on = { task_done = "$ESCAPE_ID" }
action = { workflow = "ok note", repo = "storefront", merge_into = "integration" }
unattended = false
TOML
  write_workflow design 'schema = 1
name = "design"
description = "Writes the requirements of the task"
start = "doc"

[nodes.doc]
kind = "program"
purpose = "Write the requirements"
use = "document-write"
with = { path = "requirements.md", text = "'"$FIRST_TEXT"'" }
routes = [{ to = "done" }]

[ends.done]
kind = "success"'
  write_workflow revise 'schema = 1
name = "revise"
description = "Reads the requirements and replaces them"
start = "read"

[nodes.read]
kind = "program"
purpose = "Read the requirements"
script = "read.py"
language = "python"
with = { doc = "{{documents.task}}/requirements.md" }
permissions = { commands = [], network = [], mcp = [] }
output = { text = { type = "text" } }
routes = [{ to = "doc" }]

[nodes.doc]
kind = "program"
purpose = "Replace the requirements"
use = "document-write"
with = { path = "requirements.md", text = "{{nodes.read.text}}" }
routes = [{ to = "done" }]

[ends.done]
kind = "success"'
  cat >"$SEED/definitions/workflows/revise/read.py" <<'PY'
import json
import os

with open(os.environ["BONGOS_STATE"]) as state_file:
    path = json.load(state_file)["settings"]["doc"]
with open(path) as doc:
    text = doc.read().strip()
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"text": text + " Revised: and one per quarter."}, out)
PY
  write_workflow escape 'schema = 1
name = "escape"
description = "Tries to write a workflow definition"
start = "doc"

[nodes.doc]
kind = "program"
purpose = "Write outside the documents folder"
use = "document-write"
with = { path = "../../../workflows/build.toml", text = "schema = 1" }
routes = [{ to = "done" }]

[ends.done]
kind = "success"'
  write_workflow file-request 'schema = 1
name = "file request"
description = "Files a request"
start = "push"

[nodes.push]
kind = "program"
purpose = "File the request"
use = "queue-push"
with = { queue = "requests", fields = { key = "monthly-csv", text = "export the ledger monthly" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"'
  write_note_flow fail-note "fail note" fail
  write_note_flow ok-note "ok note" ok
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the paperworks project"
  mkdir -p "$(dirname "$BARE")"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
}

# ---------------------------------------------------------------------------------------------
step "setup: the code repository, the project as a repository, the project added in a window"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-103.json"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$HOME/.gitconfig"
git init -q -b main "$CODE"
printf '# storefront\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
git -C "$CODE" branch integration
build_seed
# The smoke sandbox is itself a bubblewrap sandbox: a `bwrap` that always fails makes the engine run a
# program node under the audit hook alone (see scenario 48).
mkdir -p "$RUN/no-bwrap"
printf '#!/bin/sh\necho "bwrap is not available in this scenario" >&2\nexit 1\n' >"$RUN/no-bwrap/bwrap"
chmod +x "$RUN/no-bwrap/bwrap"
export PATH="$RUN/no-bwrap:$PATH"
cat >"$SETTINGS_FILE" <<'JSON'
{
  "base_keymap": "Emacs",
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": true },
  "workflows": { "programs": { "unsandboxed": "allow" } },
  "lanes": { "on_last_window_close": "stop" },
  "work": {
    "repositories": [
      { "name": "storefront", "path": "~/src/storefront", "deployments": true, "merge_is_ship": true, "branch_template": "{slug}" }
    ]
  }
}
JSON
launch_drawn
focus_center
wkeys g a
choose "$BARE"
poll 90 "the clone in $PROJ" test -d "$REPO/.git"
poll 30 "the project list" test -s "$HOME/.local/state/bongos/project-repositories.toml"
wait_listed Paperworks
start_task "design notes" "$DESIGN_ID"
start_task "escape hatch" "$ESCAPE_ID"
quit_app
launch_drawn
focus_center
wait_listed Paperworks
say "smoke: project Paperworks added from $BARE; two tasks started; the window is the writer"

# ---------------------------------------------------------------------------------------------
step "Project writes 1: a design run writes requirements.md into the task's documents folder"
! git -C "$REPO" cat-file -e "main:$DOC" 2>/dev/null || fail "$DOC is on main before any run"
finish_run design "$DESIGN_ID"
poll 60 "$DOC on main" doc_on_main "$FIRST_TEXT" ||
  fail "main does not hold $DOC with the design text: $(git -C "$REPO" show "main:$DOC" 2>&1) ($(run_tail "$RUN_ID"))"
say "smoke: the design run $RUN_ID landed $DOC on main at $(main_head)"

# ---------------------------------------------------------------------------------------------
step "Project writes 2: a second run reads the document through documents.task and replaces it"
finish_run revise "$DESIGN_ID"
poll 60 "the revised $DOC on main" doc_on_main "$SECOND_TEXT" ||
  fail "main does not hold the revised $DOC: $(git -C "$REPO" show "main:$DOC" 2>&1) ($(run_tail "$RUN_ID"))"
say "smoke: the revise run $RUN_ID read the document and replaced it on main"

# ---------------------------------------------------------------------------------------------
step "Project writes 3: a document write to definitions/workflows/build.toml is refused"
BEFORE=$(main_head)
start_run escape "$ESCAPE_ID"
refused() { run_said "$RUN_ID" "only this task's documents folder"; }
poll 120 "the refusal of the escape run" refused || fail "the escape run did not report the refusal: $(run_tail "$RUN_ID")"
! run_succeeded "$RUN_ID" || fail "the escape run succeeded: $(run_tail "$RUN_ID")"
[ "$(main_head)" = "$BEFORE" ] || fail "main moved after the refused write: $(git -C "$REPO" log --oneline -3 main)"
! git -C "$REPO" cat-file -e main:definitions/workflows/build.toml 2>/dev/null ||
  fail "definitions/workflows/build.toml is on main"
run_said "$RUN_ID" '"reason":"document_refused"' || fail "the escape run's failure is not document_refused: $(run_tail "$RUN_ID")"
say "smoke: the escape run $RUN_ID was refused (document_refused: $(grep -ohF "only this task's documents folder" $(run_events "$RUN_ID") | head -n1)); main is unchanged"

# ---------------------------------------------------------------------------------------------
step "Project writes 4: a queue-push files an item; a second push folds into it"
finish_run "file request" "$DESIGN_ID"
one_request() { [ "$(queue_lines requests | grep -c .)" = 1 ]; }
poll 30 "one item of requests" one_request || fail "requests does not hold one item: $(cat "$CLI_OUT") $(cat "$CLI_ERR")"
run_said "$RUN_ID" '"duplicate":false' || say "smoke: NOTE the first push's result is not in its events: $(run_tail "$RUN_ID")"
finish_run "file request" "$DESIGN_ID"
folded_request() { queue_lines requests >"$RUN/requests-103.txt" && [ "$(grep -c . "$RUN/requests-103.txt")" = 1 ] && grep -q '^requests#1 open 2 ' "$RUN/requests-103.txt"; }
poll 30 "requests#1 folded twice" folded_request || fail "requests does not hold one item of two pushes: $(cat "$RUN/requests-103.txt" 2>/dev/null) $(cat "$CLI_OUT")"
run_said "$RUN_ID" '"duplicate":true' || fail "the second push did not answer duplicate: $(run_tail "$RUN_ID")"
say "smoke: requests holds one item of two pushes: $(cat "$RUN/requests-103.txt")"

# ---------------------------------------------------------------------------------------------
step "Project writes 5: a failing trigger run files exactly one fix item"
fixes_for() { queue_lines fixes >"$RUN/fixes-103.txt" && [ "$(grep -c . "$RUN/fixes-103.txt")" = 1 ] && grep -q "^fixes#1 open $1 " "$RUN/fixes-103.txt"; }
fire fail-note
FIRST_FAIL=$RUN_ID
poll 120 "the failed run $FIRST_FAIL to end" run_ended "$FIRST_FAIL" || fail "the fail-note run did not end: $(run_tail "$FIRST_FAIL")"
! run_succeeded "$FIRST_FAIL" || fail "the fail-note run succeeded"
poll 60 "one fix item for the failed run" fixes_for 1 || fail "fixes does not hold one item for the failed run: $(cat "$RUN/fixes-103.txt" 2>/dev/null) $(cat "$CLI_OUT") $(cat "$CLI_ERR")"
grep -q '"class": "trigger_run"' "$RUN/fixes-103.txt" || fail "the fix item is not of class trigger_run: $(cat "$RUN/fixes-103.txt")"
fire fail-note
poll 120 "the second failed run $RUN_ID to end" run_ended "$RUN_ID" || fail "the second fail-note run did not end: $(run_tail "$RUN_ID")"
poll 60 "the second failure folded into fixes#1" fixes_for 2 || fail "the second failure did not fold into the one fix item: $(cat "$RUN/fixes-103.txt" 2>/dev/null)"
say "smoke: the failed trigger runs $FIRST_FAIL and $RUN_ID are one fix item: $(cat "$RUN/fixes-103.txt")"

# ---------------------------------------------------------------------------------------------
step "Project writes 6: after the writes the project checkout is clean and a project run merges"
DIRTY=$(git -C "$REPO" status --porcelain)
[ -z "$DIRTY" ] || fail "the project checkout is dirty after the document writes: $DIRTY"
BEFORE=$(git -C "$CODE" rev-parse integration)
fire ok-note
poll 120 "the ok-note run $RUN_ID to end" run_ended "$RUN_ID" || fail "the ok-note run did not end: $(run_tail "$RUN_ID")"
run_succeeded "$RUN_ID" || fail "the ok-note run did not succeed: $(run_tail "$RUN_ID")"
! run_said "$RUN_ID" "uncommitted changes" || fail "the project run's merge was refused as dirty: $(run_tail "$RUN_ID")"
[ "$(git -C "$CODE" rev-parse integration)" != "$BEFORE" ] || fail "the ok-note run did not merge into integration: $(run_tail "$RUN_ID")"
git -C "$CODE" log --format=%s integration | grep -qxF "ok note" || fail "integration does not hold the note commit: $(git -C "$CODE" log --oneline -3 integration)"
say "smoke: the ok-note run $RUN_ID merged into integration at $(git -C "$CODE" rev-parse --short integration)"

quit_app
cp "$RUN/config-backup/settings-103.json" "$SETTINGS_FILE"
