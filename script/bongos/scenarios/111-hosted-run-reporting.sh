# Scenario for feature 111-hosted-run-reporting. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY,
# the proxy and the helpers of lib.sh. Debug builds only. Modelled on scenario 109, whose project setup
# and workflow runs it reuses.
#
# Setup: `"base_keymap": "Emacs"` with every setting at its shipped default (so `workflows.records` is on
# and `workflows.record_limit_bytes` is 65536), one code repository $HOME/src/storefront, and a new-format
# project "Ledgerworks" added with `project: add existing` from a local bare remote. Two tasks each run
# workflows of the built-in `record-append` and `record-read` steps; no model runs.
#
# The stages run in this order and the run stops at the first that fails:
#   1. A run appends a record of 40000 bytes of fields (about 40 KiB) to the log `suite-timings`: it
#      lands, and `records list --json` reads it back with its fields identical.
#   2. A run of "read timings" reads the log back and its result carries the same 40000 bytes.
#   3. A run appends a record of 66000 bytes, over the default limit of 65536: it is refused, the failure
#      names the log `suite-timings` and the limit 65536, and the log still holds the one record.
# Not shown, because this build cannot drive it:
# - a timed-out trigger run plus a health pass giving one item and one alert naming the reason, and a
#   trigger run ended by the job's own deadline giving one item: the filing needs a hosted runner whose
#   forge reports a run cancelled for its time limit, and the smoke sandbox has no fake of that.
# - a failed spread checks run's item naming its failing tests and slices: that needs a checks run on a
#   hosted runner that really runs a test suite, which the sandbox has no forge or toolchain for.
# - the generated warm file (an install step with no secret env) and the lane file placing a
#   clone-relative cache before restoring it: `github generate-files` writes the fixed example plan of a
#   project with no profile, so no cache and no warm file, and `github regenerate --dry-run` prints only
#   the paths, not the content.
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 111-hosted-run-reporting skipped under BONGOS_STOCK=1: the stock run has no records"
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
PROJ="$PROJECTS/ledgerworks"
REPO="$PROJ/repository"
CODE="$HOME/src/storefront"
SEED="$RUN/seed-111"
BARE="$RUN/remote-111/ledgerworks.git"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
RECORD_LOG=suite-timings
NOTE="$HOME/note-111.txt"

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
CLI_OUT="$RUN/cli-111.out"
CLI_ERR="$RUN/cli-111.err"
CLI_CODE=0

cli() {
  CLI_CODE=0
  env -u DISPLAY -u WAYLAND_DISPLAY "$BONGOS_CLI" "$@" --project "$PROJ" >"$CLI_OUT" 2>"$CLI_ERR" || CLI_CODE=$?
}

cli_ok() {
  cli "$@"
  [ "$CLI_CODE" = 0 ] || fail "bongos $* exited $CLI_CODE: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
}

# records_json <log> <file>: `records list <log> --last 200 --json` into <file>.
records_json() {
  cli records list "$1" --last 200 --json || return 1
  [ "$CLI_CODE" = 0 ] || return 1
  cp "$CLI_OUT" "$2"
}

# json_count <file>: how many records the array holds.
json_count() { python3 -I -c 'import json, sys; print(len(json.load(open(sys.argv[1]))))' "$1"; }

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
    tail -n 6 "$file" | cut -c1-400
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

wait_succeeded() {
  poll 120 "the run $1 to end" run_ended "$1" || fail "the run $1 did not end: $(run_tail "$1")"
  run_succeeded "$1" || fail "the run $1 did not succeed: $(run_tail "$1")"
}

# finish_run <workflow> <task id>: starts the run and waits for it to end succeeded.
finish_run() {
  start_run "$1" "$2"
  wait_succeeded "$RUN_ID"
}

# read_result <run id> <file>: the `records` list a record-read step answered, from the run's events,
# as a JSON array of { seq, at, fields }.
read_result() {
  local file
  for file in $(run_events "$1"); do
    python3 -I - "$file" "$2" <<'PY' && return 0
import json, sys

def find(node):
    if isinstance(node, dict):
        records = node.get("records")
        if isinstance(records, list) and all(isinstance(r, dict) and "seq" in r for r in records):
            return records
        for value in node.values():
            found = find(value)
            if found is not None:
                return found
    elif isinstance(node, list):
        for value in node:
            found = find(value)
            if found is not None:
                return found
    return None

for line in open(sys.argv[1]):
    try:
        found = find(json.loads(line))
    except ValueError:
        continue
    if found is not None:
        json.dump(found, open(sys.argv[2], "w"), separators=(",", ":"))
        sys.exit(0)
sys.exit(1)
PY
  done
  return 1
}

# --- The project as files ------------------------------------------------------------------------

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }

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

# write_records_flow <folder> <name> <use> <with> <note>: a workflow of one built-in records step,
# then a `document-write` of <note> (a template naming the step answer), so that a run that
# succeeds has made progress on its task.
write_records_flow() {
  mkdir -p "$SEED/definitions/workflows/$1"
  cat >"$SEED/definitions/workflows/$1/workflow.toml" <<TOML
schema = 1
name = "$2"
description = "One records step"
start = "step"

[nodes.step]
kind = "program"
purpose = "One records step"
use = "$3"
with = $4
routes = [{ to = "note" }]

[nodes.note]
kind = "program"
purpose = "Note what the step answered"
use = "document-write"
with = { path = "notes/$1.md", text = "$2 answered $5" }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
TOML
}

build_seed() {
  local forty over
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  PROJECT_ID=$(new_id)
  printf 'schema = 1\nid = "%s"\ntitle = "Ledgerworks"\nrepositories = ["storefront"]\n\n[rebalance]\non_landing = false\n' "$PROJECT_ID" >"$SEED/definitions/project.toml"
  cat >"$SEED/definitions/task.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
goal = "Ledgerworks"
kind = "other"
created = $(iso_now)
TOML
  write_task timings "Timings" one two
  TIMINGS_ID=$LAST_ID
  write_task oversize "Oversize" one
  OVERSIZE_ID=$LAST_ID
  forty=$(python3 -I -c 'print("x" * 40000)')
  over=$(python3 -I -c 'print("x" * 66000)')
  write_records_flow forty-kib "forty kib" record-append "{ name = \"$RECORD_LOG\", fields = { text = \"$forty\" } }" "nothing"
  write_records_flow read-timings "read timings" record-read "{ name = \"$RECORD_LOG\", last = 200 }" "{{nodes.step.records}}"
  write_records_flow too-big "too big" record-append "{ name = \"$RECORD_LOG\", fields = { text = \"$over\" } }" "nothing"
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the ledgerworks project"
  mkdir -p "$(dirname "$BARE")"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
}

# ---------------------------------------------------------------------------------------------
step "setup: the code repository, the project as a repository, the project added in a window"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-111.json"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$HOME/.gitconfig"
git init -q -b main "$CODE"
printf '# storefront\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
build_seed
printf 'a note the editor holds focus in\n' >"$NOTE"
cat >"$SETTINGS_FILE" <<'JSON'
{
  "base_keymap": "Emacs",
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": true },
  "lanes": { "on_last_window_close": "stop" },
  "work": {
    "repositories": [
      { "name": "storefront", "path": "~/src/storefront", "deployments": true, "merge_is_ship": true, "branch_template": "{slug}" }
    ]
  }
}
JSON
launch_drawn "$NOTE"
focus_center
wkeys g a
choose "$BARE"
poll 90 "the clone in $PROJ" test -d "$REPO/.git"
poll 30 "the project list" test -s "$HOME/.local/state/bongos/project-repositories.toml"
wait_listed Ledgerworks
start_task "timings" "$TIMINGS_ID"
start_task "oversize" "$OVERSIZE_ID"
quit_app
launch_drawn "$NOTE"
focus_center
wait_listed Ledgerworks
say "smoke: project Ledgerworks added from $BARE; both tasks are started; the window is the writer"

# ---------------------------------------------------------------------------------------------
step "Limit 1: a record of 40000 bytes lands and reads back identical"
finish_run "forty kib" "$TIMINGS_ID"
one_record() { records_json "$RECORD_LOG" "$RUN/log-111.json" && [ "$(json_count "$RUN/log-111.json")" = 1 ]; }
poll 60 "one record of $RECORD_LOG" one_record || fail "$RECORD_LOG does not hold one record: $(cut -c1-300 "$CLI_OUT") $(cat "$CLI_ERR")"
python3 -I - "$RUN/log-111.json" <<'PY' || fail "the record did not read back as the 40000 bytes written"
import json, sys
fields = json.load(open(sys.argv[1]))[0]["fields"]
assert fields == {"text": "x" * 40000}, "fields differ"
PY
say "smoke: the 40000-byte record landed and records list read it back identical"

# ---------------------------------------------------------------------------------------------
step "Limit 2: a run reads the record back"
finish_run "read timings" "$TIMINGS_ID"
read_result "$RUN_ID" "$RUN/read-111.json" || fail "the read run answered no records: $(run_tail "$RUN_ID")"
python3 -I - "$RUN/read-111.json" <<'PY' || fail "the read run did not carry the 40000 bytes: $(cut -c1-200 "$RUN/read-111.json")"
import json, sys
records = json.load(open(sys.argv[1]))
assert len(records) == 1 and records[0]["fields"] == {"text": "x" * 40000}, "differs"
PY
say "smoke: the read run $RUN_ID answered the 40000-byte record"

# ---------------------------------------------------------------------------------------------
step "Limit 3: a record of 66000 bytes is refused naming the log and the limit"
start_run "too big" "$OVERSIZE_ID"
BIG_RUN=$RUN_ID
poll 120 "the too big run $BIG_RUN to end" run_ended "$BIG_RUN" || fail "the too big run did not end: $(run_tail "$BIG_RUN")"
! run_succeeded "$BIG_RUN" || fail "the too big run succeeded: $(run_tail "$BIG_RUN")"
run_said "$BIG_RUN" "record too large" || fail "the run was not refused as too large: $(run_tail "$BIG_RUN")"
run_said "$BIG_RUN" "$RECORD_LOG" || fail "the refusal does not name $RECORD_LOG: $(run_tail "$BIG_RUN")"
run_said "$BIG_RUN" "limit:? 65536" || fail "the refusal does not name the limit 65536: $(run_tail "$BIG_RUN")"
records_json "$RECORD_LOG" "$RUN/log-111.json" || fail "records list failed: $(cat "$CLI_ERR")"
[ "$(json_count "$RUN/log-111.json")" = 1 ] || fail "the refused record landed: $(cut -c1-200 "$RUN/log-111.json")"
say "smoke: the run $BIG_RUN was refused naming $RECORD_LOG and the limit 65536; $RECORD_LOG still holds one record"

quit_app
cp "$RUN/config-backup/settings-111.json" "$SETTINGS_FILE"
say "smoke: scenario 111-hosted-run-reporting passed"
