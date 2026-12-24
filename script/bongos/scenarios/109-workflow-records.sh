# Scenario for feature 109-workflow-records. Sourced by script/bongos/smoke after the base flow
# (the app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Debug builds only. Modelled on scenario 103.
#
# Setup: `"base_keymap": "Emacs"` and `workflows.records` at its default (on), one code repository
# $HOME/src/storefront, and a new-format project "Ledgerworks" added with `project: add existing`
# from a local bare remote. The project's `[records.retention]` gives the log `aged` one day; a
# person's commit seeds two logs, `aged` and `kept`, each with one record whose `at` is two days
# old, so no clock is faked. Workflows of built-in `record-append` and `record-read` steps run on a
# started task; no model runs.
#
# The stages run in this order and the run stops at the first that fails:
#   1. A run of "time suite" appends to the log `suite-timings`: `records list` holds one record.
#   2. A run of "read timings" reads the log back: its result carries that one record.
#   3. Five runs of "time suite" at once (on five tasks: a task runs one workflow at a time) leave five more records: seq 2 to 6, in order, each id
#      different.
#   4. A run of "big record" appends a record whose fields are 4097 bytes: it is refused, the
#      failure names the log `suite-timings`, and the log still holds six records.
#   5. The two-day-old record of `aged` (retention one day) is hidden, and the same record of
#      `kept` (the project's default retention) is listed.
#   6. `records list suite-timings --json` matches what a `record-read` run returns, and the plain
#      output has one line for each.
# A failed run stays live until a retry or a cancel, so the window quits with
# `lanes.on_last_window_close = "stop"`. The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 109-workflow-records skipped under BONGOS_STOCK=1: the stock run has no records"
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
SEED="$RUN/seed-109"
BARE="$RUN/remote-109/ledgerworks.git"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
LOG=suite-timings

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
CLI_OUT="$RUN/cli-109.out"
CLI_ERR="$RUN/cli-109.err"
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
        # Compact, as `records list --json` prints, so a stage greps both alike.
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

# seed_log <name> <at>: a person's commit holds a log of one record appended at <at> (a UTC time).
seed_log() {
  local day=${2%%T*}
  mkdir -p "$SEED/definitions/records/$1"
  printf '{"seq":1,"at":"%s","id":"seed-%s","fields":{"note":"two days old"}}\n' "$2" "$1" \
    >"$SEED/definitions/records/$1/$day.jsonl"
}

build_seed() {
  local old big
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  PROJECT_ID=$(new_id)
  printf 'schema = 1\nid = "%s"\ntitle = "Ledgerworks"\nrepositories = ["storefront"]\n\n[rebalance]\non_landing = false\n\n[records.retention]\naged = 1\n' "$PROJECT_ID" >"$SEED/definitions/project.toml"
  cat >"$SEED/definitions/task.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
goal = "Ledgerworks"
kind = "other"
created = $(iso_now)
TOML
  write_task timings "Timings" one two three four five six seven eight nine ten
  TIMINGS_ID=$LAST_ID
  # A task runs one workflow at a time, so the five runs at once are on five tasks; the second todo
  # is for the read of stage 6.
  BURST_IDS=()
  for word in one two three four five; do
    write_task "burst-$word" "Burst $word" run read
    BURST_IDS+=("$LAST_ID")
  done
  big=$(python3 -I -c 'print("x" * 4086)')
  write_records_flow time-suite "time suite" record-append "{ name = \"$LOG\", fields = { suite = \"unit\", seconds = 12 } }" "{{nodes.step.record}}"
  write_records_flow read-timings "read timings" record-read "{ name = \"$LOG\", last = 200 }" "{{nodes.step.records}}"
  write_records_flow big-record "big record" record-append "{ name = \"$LOG\", fields = { text = \"$big\" } }" "nothing"
  old=$(date -u -d '2 days ago' +%Y-%m-%dT%H:%M:%SZ)
  seed_log aged "$old"
  seed_log kept "$old"
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the ledgerworks project"
  mkdir -p "$(dirname "$BARE")"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
}

# ---------------------------------------------------------------------------------------------
step "setup: the code repository, the project as a repository, the project added in a window"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-109.json"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$HOME/.gitconfig"
git init -q -b main "$CODE"
printf '# storefront\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
build_seed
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
launch_drawn
focus_center
wkeys g a
choose "$BARE"
poll 90 "the clone in $PROJ" test -d "$REPO/.git"
poll 30 "the project list" test -s "$HOME/.local/state/bongos/project-repositories.toml"
wait_listed Ledgerworks
start_task "timings" "$TIMINGS_ID"
i=0
for word in one two three four five; do
  start_task "burst $word" "${BURST_IDS[$i]}"
  i=$((i + 1))
done
quit_app
launch_drawn
focus_center
wait_listed Ledgerworks
say "smoke: project Ledgerworks added from $BARE; the task is started; the window is the writer"

# ---------------------------------------------------------------------------------------------
step "Records 1: a run appends to $LOG"
cli_ok records list "$LOG"
[ ! -s "$CLI_OUT" ] || fail "$LOG is not empty before any run: $(cat "$CLI_OUT")"
finish_run "time suite" "$TIMINGS_ID"
one_record() { records_json "$LOG" "$RUN/log-109.json" && [ "$(json_count "$RUN/log-109.json")" = 1 ]; }
poll 60 "one record of $LOG" one_record || fail "$LOG does not hold one record: $(cat "$CLI_OUT") $(cat "$CLI_ERR")"
grep -q '"suite":"unit"' "$RUN/log-109.json" || fail "the record does not carry the fields: $(cat "$RUN/log-109.json")"
say "smoke: the run $RUN_ID appended to $LOG: $(cat "$RUN/log-109.json")"

# ---------------------------------------------------------------------------------------------
step "Records 2: a second run reads the log back"
finish_run "read timings" "$TIMINGS_ID"
read_result "$RUN_ID" "$RUN/read-109.json" || fail "the read run answered no records: $(run_tail "$RUN_ID")"
[ "$(json_count "$RUN/read-109.json")" = 1 ] || fail "the read run answered more or fewer than one record: $(cat "$RUN/read-109.json")"
grep -q '"suite":"unit"' "$RUN/read-109.json" || fail "the read run answered other fields: $(cat "$RUN/read-109.json")"
say "smoke: the read run $RUN_ID answered the record: $(cat "$RUN/read-109.json")"

# ---------------------------------------------------------------------------------------------
step "Records 3: five runs append at once and leave five records in order"
RUN_IDS=()
for task in "${BURST_IDS[@]}"; do
  start_run "time suite" "$task"
  RUN_IDS+=("$RUN_ID")
done
for id in "${RUN_IDS[@]}"; do
  wait_succeeded "$id"
done
six_records() { records_json "$LOG" "$RUN/log-109.json" && [ "$(json_count "$RUN/log-109.json")" = 6 ]; }
poll 60 "six records of $LOG" six_records || fail "$LOG does not hold six records: $(cat "$CLI_OUT") $(cat "$CLI_ERR")"
python3 -I - "$RUN/log-109.json" <<'PY' || fail "the five appended records are not in order: $(cat "$RUN/log-109.json")"
import json, sys
records = json.load(open(sys.argv[1]))
assert [r["seq"] for r in records] == [1, 2, 3, 4, 5, 6], "seq is not 1 to 6"
assert [r["at"] for r in records] == sorted(r["at"] for r in records), "at goes back"
assert len({r["id"] for r in records}) == 6, "an id repeats"
PY
say "smoke: five runs left seq 2 to 6 after the first, in order"

# ---------------------------------------------------------------------------------------------
step "Records 4: a record of 4097 bytes is refused naming the log"
start_run "big record" "$TIMINGS_ID"
BIG_RUN=$RUN_ID
poll 120 "the big record run $BIG_RUN to end" run_ended "$BIG_RUN" || fail "the big record run did not end: $(run_tail "$BIG_RUN")"
! run_succeeded "$BIG_RUN" || fail "the big record run succeeded: $(run_tail "$BIG_RUN")"
run_said "$BIG_RUN" "$LOG: record too large: " || fail "the refusal does not name $LOG: $(run_tail "$BIG_RUN")"
records_json "$LOG" "$RUN/log-109.json" || fail "records list failed: $(cat "$CLI_ERR")"
[ "$(json_count "$RUN/log-109.json")" = 6 ] || fail "the refused record landed: $(cat "$RUN/log-109.json")"
say "smoke: the run $BIG_RUN was refused and $LOG still holds six records"

# ---------------------------------------------------------------------------------------------
step "Records 5: a one-day retention hides a record two days old"
records_json aged "$RUN/aged-109.json" || fail "records list aged failed: $(cat "$CLI_ERR")"
[ "$(json_count "$RUN/aged-109.json")" = 0 ] || fail "aged (retention one day) lists a record two days old: $(cat "$RUN/aged-109.json")"
records_json kept "$RUN/kept-109.json" || fail "records list kept failed: $(cat "$CLI_ERR")"
[ "$(json_count "$RUN/kept-109.json")" = 1 ] || fail "kept (default retention) does not list its record: $(cat "$RUN/kept-109.json")"
git -C "$REPO" log --format=%an -1 -- definitions/records/aged | grep -qx bongos || fail "the aged record was not seeded by a commit"
say "smoke: aged lists nothing; kept lists $(cat "$RUN/kept-109.json")"

# ---------------------------------------------------------------------------------------------
step "Records 6: records list matches what record-read returns"
# The refused big record run of stage 4 stays live on its task, so the read runs on a task of stage 3.
finish_run "read timings" "${BURST_IDS[0]}"
read_result "$RUN_ID" "$RUN/read-109.json" || fail "the read run answered no records: $(run_tail "$RUN_ID")"
records_json "$LOG" "$RUN/log-109.json" || fail "records list failed: $(cat "$CLI_ERR")"
python3 -I - "$RUN/log-109.json" "$RUN/read-109.json" <<'PY' || fail "records list and record-read differ: $(cat "$RUN/log-109.json") / $(cat "$RUN/read-109.json")"
import json, sys
listed = [(r["seq"], r["at"], r["fields"]) for r in json.load(open(sys.argv[1]))]
read = [(r["seq"], r["at"], r["fields"]) for r in json.load(open(sys.argv[2]))]
assert listed == read, "differ"
assert len(listed) == 6, "not six records"
PY
cli_ok records list "$LOG" --last 200
[ "$(grep -c . "$CLI_OUT")" = 6 ] || fail "the plain list does not have six lines: $(cat "$CLI_OUT")"
say "smoke: records list and the read run $RUN_ID agree on six records"

quit_app
cp "$RUN/config-backup/settings-109.json" "$SETTINGS_FILE"
