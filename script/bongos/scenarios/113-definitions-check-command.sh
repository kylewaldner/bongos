# Scenario for feature 113-definitions-check-command. Sourced by script/bongos/smoke after the base flow
# (the app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Debug builds only. Modeled on scenario 111, whose
# project setup and window steps it reuses.
#
# Setup: a fixture checkout, a git repository in a folder of its own under $RUN, holding a project's
# `definitions/` with one problem, a file the folder does not know (`definitions/stray/file.md`), and a
# program node and a landing check script that would each write a marker file if anything ran them.
# `bongos-headless project check` runs under an environment of its own (`env -i`: a HOME and a TMPDIR
# made here, no token, no proxy, no network variable).
#   1. problems: the text report exits 1 and lists the stray file under "definitions"; `--json` exits 1
#      and lists the same problem; both name 1 problem; `git status` of the fixture is the same as
#      before; neither marker exists; nothing is left in the TMPDIR.
#   2. a missing checkout exits 2 with nothing on standard output.
#   3. fixed: with the stray file removed (and committed) the text and the JSON reports exit 0; a
#      second run prints exactly the same bytes; `--machine` exits 0 too and its `ran` list names the
#      machine checks that read this machine and none of the four that need settings.
#   4. the engine: with `project_check.refuse_at_start` at its shipped default (on), the fixed fixture is
#      added as a project in a window, listed in the Work view, and listed again after a restart.
# Not shown here, because the sandbox has no cargo: the budget of the 5,000-task tree. The test
# `loading_and_checking_5000_tasks_stays_within_the_budget` of `bongos_definitions_check` is in the
# perf set: run it with `BONGOS_NEXTEST_PROFILE=perf script/bongos/test` (the gate profile skips it).
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 113-definitions-check-command skipped under BONGOS_STOCK=1: the stock run has no definitions check"
  return 0
fi

for tool in git python3 timeout env; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  exit 1
}

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
PROJECTS="$DATA_DIR/projects"
PROJ="$PROJECTS/sample-ledger"
REPO="$PROJ/repository"
CODE="$HOME/src/storefront"
HEADLESS="$(dirname "$BONGOS_BIN")/bongos-headless"
[ -x "$HEADLESS" ] || fail "no bongos-headless at $HEADLESS"
WORK_113="$RUN/check-113"
FIXTURE="$WORK_113/checkout"
BARE="$WORK_113/remote/sample-ledger.git"
CHECK_HOME="$WORK_113/home"
CHECK_TMP="$WORK_113/tmp"
MARKER_PROGRAM="$WORK_113/marker-program"
MARKER_CHECK="$WORK_113/marker-check"
OUT="$WORK_113/out"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
STRAY_LINE="definitions/stray/file.md: schema: not a known file or folder of definitions/"
VIEW_FILE="$LOGS_DIR/work-view.txt"
NOTE="$HOME/note-113.txt"

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }

# --- The command, with nothing of the environment ------------------------------------------------------

CODE_113=0
# check_run <name> <args...>: `bongos-headless project check <args>` with an empty environment but a
# PATH, a HOME and a TMPDIR of its own; the output goes to $OUT/<name>.out and .err, the exit code to
# CODE_113.
check_run() {
  local name=$1
  shift
  CODE_113=0
  env -i PATH="$PATH" HOME="$CHECK_HOME" TMPDIR="$CHECK_TMP" \
    timeout 120 "$HEADLESS" project check "$@" >"$OUT/$name.out" 2>"$OUT/$name.err" </dev/null || CODE_113=$?
}

expect_code() {
  [ "$CODE_113" = "$2" ] || fail "$1: project check exited $CODE_113, not $2: $(cat "$OUT/$1.err") $(head -c 600 "$OUT/$1.out")"
}

tmp_is_empty() { [ -z "$(ls -A "$CHECK_TMP")" ]; }

# json_lines <file>: the problems of a JSON report as "file[:line]: rule: message", one per line.
json_lines() {
  python3 -I - "$1" <<'PY'
import json, sys

document = json.load(open(sys.argv[1]))
assert document["schema"] == "definitions-check 1", document["schema"]
for problem in document["problems"]:
    where = problem["file"] + (":%d" % problem["line"] if problem["line"] is not None else "")
    print("%s: %s: %s" % (where, problem["rule"], problem["message"]))
PY
}

# json_field <file> <python expression over `d`>: prints the value.
json_field() {
  python3 -I -c 'import json, sys; d = json.load(open(sys.argv[1])); print(eval(sys.argv[2]))' "$1" "$2"
}

# --- The fixture ---------------------------------------------------------------------------------------

write_file() {
  mkdir -p "$(dirname "$FIXTURE/$1")"
  cat >"$FIXTURE/$1"
}

build_fixture() {
  local project_id task_id lane_id
  project_id=$(new_id)
  task_id=$(new_id)
  lane_id=$(new_id)
  rm -rf "$FIXTURE"
  mkdir -p "$FIXTURE"
  git init -q -b main "$FIXTURE"
  printf '* text=auto\n' >"$FIXTURE/.gitattributes"
  mkdir -p "$FIXTURE/definitions"
  : >"$FIXTURE/definitions/plan.md"
  write_file definitions/project.toml <<TOML
schema = 1
id = "$project_id"
title = "Sample Ledger"
repositories = ["storefront"]

[rebalance]
on_landing = false

[[landing.checks]]
name = "mark"
run = { script = "checks/mark.sh" }
TOML
  write_file definitions/task.toml <<TOML
schema = 1
id = "$project_id"
goal = "Sample Ledger"
kind = "other"
created = $(iso_now)
TOML
  write_file definitions/tasks/build/task.toml <<TOML
schema = 1
id = "$task_id"
goal = "Build the ledger"
kind = "pr-ship"
work_kind = "docs"
created = $(iso_now)

[[todos]]
name = "one"
TOML
  write_file definitions/lanes/lanes.toml <<'TOML'
schema = 1

[[kind]]
name = "build"
count = 2
rules = ["implement"]

[rules.implement]
workflow = "implement"
TOML
  write_file definitions/workflows/implement/workflow.toml <<'TOML'
schema = 1
name = "implement"
start = "work"

[nodes.work]
kind = "agent"
prompt = "work.md"
routes = [{ to = "done" }]

[ends.done]
kind = "success"
TOML
  printf 'Read the plan.\n' | write_file definitions/workflows/implement/work.md
  # The program node and the landing check: each would write a marker if anything ran it.
  write_file definitions/workflows/mark/workflow.toml <<'TOML'
schema = 1
name = "mark"
start = "mark"

[nodes.mark]
kind = "program"
script = "mark.py"
routes = [{ to = "done" }]

[ends.done]
kind = "success"
TOML
  printf 'open(%s, "w").write("ran")\n' "\"$MARKER_PROGRAM\"" | write_file definitions/workflows/mark/mark.py
  printf '#!/bin/sh\ntouch %s\n' "'$MARKER_CHECK'" | write_file definitions/checks/mark.sh
  chmod +x "$FIXTURE/definitions/checks/mark.sh"
  # The one problem: a file definitions/ does not know.
  printf 'x\n' | write_file definitions/stray/file.md
  git -C "$FIXTURE" add -A
  git -C "$FIXTURE" "${GIT_ID[@]}" commit -qm "the sample project"
}

# --- Input and the Work view (see scenario 111) ----------------------------------------------------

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
  poll 40 "$1 in the Work view" view_lists "$1" ||
    fail "$1 is not in the Work view: $(cat "$VIEW_FILE") $(grep 'work toast' "$LOGS_DIR/bongos.log" | grep -v Wrote | tail -n 3 | cut -c1-400)"
}

# --- 1. Problems ---------------------------------------------------------------------------------------

step "Check 1: the fixture with a stray file exits 1 and lists it; nothing is changed or run"
rm -rf "$WORK_113"
mkdir -p "$CHECK_HOME" "$CHECK_TMP" "$OUT"
build_fixture
STATUS_BEFORE=$(git -C "$FIXTURE" status --porcelain --ignored)
[ -z "$STATUS_BEFORE" ] || fail "the fixture is not clean before the check: $STATUS_BEFORE"
HEAD_BEFORE=$(git -C "$FIXTURE" rev-parse HEAD)

check_run text-problems "$FIXTURE"
expect_code text-problems 1
grep -qxF -- "$STRAY_LINE" "$OUT/text-problems.out" || fail "the text report lacks the stray file: $(cat "$OUT/text-problems.out")"
grep -qxF "1 problems (definitions 1, machine 0, hosted offline 0)" "$OUT/text-problems.out" ||
  fail "the text report does not end on one definitions problem: $(tail -n 3 "$OUT/text-problems.out")"
[ ! -s "$OUT/text-problems.err" ] || fail "the text report wrote to standard error: $(cat "$OUT/text-problems.err")"

check_run json-problems "$FIXTURE" --json
expect_code json-problems 1
[ "$(json_lines "$OUT/json-problems.out")" = "$STRAY_LINE" ] ||
  fail "the JSON problems differ from the text: $(json_lines "$OUT/json-problems.out")"
[ "$(json_field "$OUT/json-problems.out" 'd["clean"]')" = False ] || fail "the JSON report says clean"
[ "$(json_field "$OUT/json-problems.out" 'd["counts"]')" = "{'definitions': 1, 'machine': 0, 'hosted_offline': 0}" ] ||
  fail "the JSON counts are wrong: $(json_field "$OUT/json-problems.out" 'd["counts"]')"

[ "$(git -C "$FIXTURE" status --porcelain --ignored)" = "$STATUS_BEFORE" ] ||
  fail "git status of the fixture changed: $(git -C "$FIXTURE" status --porcelain --ignored)"
[ "$(git -C "$FIXTURE" rev-parse HEAD)" = "$HEAD_BEFORE" ] || fail "the fixture's HEAD moved"
[ ! -e "$MARKER_PROGRAM" ] || fail "the program node ran: $MARKER_PROGRAM exists"
[ ! -e "$MARKER_CHECK" ] || fail "the landing check ran: $MARKER_CHECK exists"
tmp_is_empty || fail "the command left something in its TMPDIR: $(ls -A "$CHECK_TMP")"
say "smoke: project check lists $STRAY_LINE, exits 1, and leaves the fixture, the markers and the TMPDIR alone"

# --- 2. A missing checkout -----------------------------------------------------------------------------

step "Check 2: a missing checkout exits 2"
check_run missing "$WORK_113/no-such-checkout"
expect_code missing 2
[ ! -s "$OUT/missing.out" ] || fail "a missing checkout printed a report: $(cat "$OUT/missing.out")"
grep -q "not an existing folder" "$OUT/missing.err" || fail "the missing checkout is not named: $(cat "$OUT/missing.err")"
tmp_is_empty || fail "the command left something in its TMPDIR: $(ls -A "$CHECK_TMP")"

# --- 3. Fixed ------------------------------------------------------------------------------------------

step "Check 3: with the stray file removed the command exits 0 and prints the same twice"
git -C "$FIXTURE" rm -q -r definitions/stray
git -C "$FIXTURE" "${GIT_ID[@]}" commit -qm "remove the stray file"
for mode in text json; do
  flags=()
  [ "$mode" = json ] && flags=(--json)
  check_run "$mode-clean-1" "$FIXTURE" "${flags[@]}"
  expect_code "$mode-clean-1" 0
  check_run "$mode-clean-2" "$FIXTURE" "${flags[@]}"
  expect_code "$mode-clean-2" 0
  cmp -s "$OUT/$mode-clean-1.out" "$OUT/$mode-clean-2.out" || fail "the two $mode runs differ: $(diff "$OUT/$mode-clean-1.out" "$OUT/$mode-clean-2.out" | head -n 10)"
done
tail -n 1 "$OUT/text-clean-1.out" | grep -qxF "definitions are clean" || fail "the clean text does not end on the clean line: $(tail -n 3 "$OUT/text-clean-1.out")"
[ "$(json_field "$OUT/json-clean-1.out" 'd["clean"]')" = True ] || fail "the clean JSON says not clean"
[ -z "$(git -C "$FIXTURE" status --porcelain --ignored)" ] || fail "git status of the fixture is not clean after the runs"
[ ! -e "$MARKER_PROGRAM" ] && [ ! -e "$MARKER_CHECK" ] || fail "a marker was written by a clean check"

check_run machine "$FIXTURE" --json --machine
expect_code machine 0
RAN=$(json_field "$OUT/machine.out" 'sorted(d["machine_checks"]["ran"])')
for name in mcp-servers profile-layer protected-locations; do
  case "$RAN" in *"'$name'"*) ;; *) fail "--machine did not run $name: $RAN" ;; esac
done
# The checks that read settings are not run by this command.
for name in mcp-exclude spread-limit open-projects active-profile; do
  case "$RAN" in *"'$name'"*) fail "--machine ran $name, which needs settings: $RAN" ;; esac
done
[ ! -e "$MARKER_PROGRAM" ] && [ ! -e "$MARKER_CHECK" ] || fail "a marker was written by the --machine run"
tmp_is_empty || fail "the command left something in its TMPDIR: $(ls -A "$CHECK_TMP")"
say "smoke: the fixed fixture is clean, prints the same twice, and --machine ran: $RAN"

# --- 4. The engine ---------------------------------------------------------------------------------------

step "Check 4: the engine opens the fixed project with project_check.refuse_at_start at its default"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-113.json"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$HOME/.gitconfig"
git init -q -b main "$CODE"
printf '# storefront\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
mkdir -p "$(dirname "$BARE")"
git init -q --bare -b main "$BARE"
git -C "$FIXTURE" push -q "$BARE" main
printf 'a note the editor holds focus in\n' >"$NOTE"
# No project_check key: the shipped default decides, and it is on.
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
# Every work toast is logged at debug by bongos_work::commands, so a refusal is in the log.
export RUST_LOG="info,bongos_work=debug"
launch_drawn "$NOTE"
focus_center
act keys ctrl+c w g a
choose "$BARE"
poll 90 "the clone in $PROJ" test -d "$REPO/.git"
poll 30 "the project list" test -s "$HOME/.local/state/bongos/project-repositories.toml"
wait_listed "Sample Ledger"
quit_app
launch_drawn "$NOTE"
focus_center
wait_listed "Sample Ledger"
say "smoke: the engine opened the project Sample Ledger twice with project_check.refuse_at_start at its default"

quit_app
unset RUST_LOG
cp "$RUN/config-backup/settings-113.json" "$SETTINGS_FILE"
rm -rf "$WORK_113"
say "smoke: scenario 113-definitions-check-command passed"
