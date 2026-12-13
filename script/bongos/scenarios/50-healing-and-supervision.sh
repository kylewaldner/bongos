# Scenario for feature 50-healing-and-supervision. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY,
# the proxy and the helpers of lib.sh. Debug builds only. Modelled on scenarios 48 and 53.
#
# Setup: `"base_keymap": "Emacs"`, one code repository $HOME/src/storefront, and a new-format project
# "storefront" with a lane table of three lanes, added with `project: add existing` from a local bare
# remote. `supervision.enabled` is left at its shipped default (on); the scenario asserts that the
# supervision commands are there to run, which they are not while it is off. Each settings layer
# sets one key: the user's settings `heal.max_per_job = 5`, the project's `[watch] stall_minutes = 45`
# and the `greet` workflow's `[heal] max_per_job = 1`.
# The stages run in this order and the run stops at the first that fails:
#   1. `supervision: hand off` writes the hand-off note into the project's state folder, with the
#      sections of the Supervision view (wake mode, healing, decisions, heals, rolling changes, asks).
#   2. `watch: add` writes a watcher declaration, turned off, into a new working copy of the project.
#   3. The Supervision view opens; `supervision: dump view` lists its sections and the shipped
#      watchers' rows.
#   4. `supervision: dump` shows supervision on, the writer started on the project and the rows of
#      the settings page's Supervision section: every key with its value and its layer (EDD stage 6),
#      one key from each of the workflow, project, user and default layers.
#   5. `workflow: run tests` on the case file of the project's `greet` workflow runs its one case in
#      test mode (its agent node scripted): it passes, its merge is refused and recorded, and the
#      project's master gets no commit.
#   6. Every window is closed. `bongos --watcher-host <project id>` starts on the project, takes the
#      host lock, writes host.json and its log, reads the snapshot the window's writer left (which
#      says no work is live), and exits at once, saying the work is over.
#   7. A window reopens (EDD stage 5): the Supervision view shows all its sections (watchers,
#      alerts, heal log, healers, rolling changes, kept working copies, asks) with no error.
# The EDD stages this harness cannot drive are logged as skipped, each with why: the heal of a
# broken prompt and the protected-section proposal with its tool-policy refusal (stages 1 and 2: the
# healer is an agent run and the smoke has no agent CLI to script one), a missing drive by a removed
# bind mount while every window is closed (stage 3: the sandbox cannot mount), and a change rolled
# to running lanes or a lane-table change that asks to stop them (stage 4: no lane runs a job here).
# The scenario leaves the app and the host stopped and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 50-healing-and-supervision skipped under BONGOS_STOCK=1: the stock run has no supervision"
  return 0
fi

for tool in git python3 find awk; do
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
PROJ="$PROJECTS/storefront"
CODE="$HOME/src/storefront"
SEED="$RUN/seed-50"
BARE="$RUN/remote-50/storefront.git"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)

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

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }

# A project of three lanes, one task, and a workflow, committed to a bare remote.
build_seed() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions/lanes" "$SEED/definitions/tasks/setup"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  PROJECT_ID=$(new_id)
  printf 'schema = 1\nid = "%s"\ntitle = "Storefront"\nrepositories = ["storefront"]\n\n[watch]\nstall_minutes = 45\n' "$PROJECT_ID" >"$SEED/definitions/project.toml"
  cat >"$SEED/definitions/task.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
goal = "Storefront"
kind = "other"
created = $(iso_now)
TOML
  cat >"$SEED/definitions/tasks/setup/task.toml" <<TOML
schema = 1
id = "$(new_id)"
goal = "Setup probe"
kind = "pr-ship"
work_kind = "docs"
areas = ["setup"]
created = $(iso_now)

[[todos]]
name = "implement"
TOML
  cat >"$SEED/definitions/lanes/lanes.toml" <<'TOML'
schema = 1
owner = "top"

[[kind]]
name = "main"
count = 3
rules = ["docs"]
unattended = false

[rules.docs]
work_kind = "docs"
state = ["ready", "in-progress"]
workflow = "quick job"
TOML
  mkdir -p "$SEED/definitions/workflows/quick-job"
  cat >"$SEED/definitions/workflows/quick-job/workflow.toml" <<'TOML'
schema = 1
name = "quick job"
description = "Answers at once"
start = "work"

[nodes.work]
kind = "program"
purpose = "Answer"
script = "job.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { result = { type = "choice", values = ["ok"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
TOML
  cat >"$SEED/definitions/workflows/quick-job/job.py" <<'PY'
import json
import os

with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "ok"}, out)
PY
  # A workflow with one test case: its agent node is scripted, its merge is refused in test mode.
  GREET="$SEED/definitions/workflows/greet"
  mkdir -p "$GREET/tests/fixtures/small"
  cat >"$GREET/workflow.toml" <<'TOML'
schema = 1
name = "greet"
description = "Writes a greeting, then merges it"
start = "work"

[heal]
max_per_job = 1

[nodes.work]
kind = "agent"
purpose = "Write a greeting"
prompt = "work.md"
output = { summary = { type = "text" } }
routes = [{ to = "merge" }]

[nodes.merge]
kind = "program"
purpose = "Merge the greeting"
use = "merge"
output = { result = { type = "choice", values = ["merged"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
TOML
  printf 'Write a greeting in GREETING.md.\n' >"$GREET/work.md"
  printf 'small\n' >"$GREET/tests/fixtures/small/README"
  cat >"$GREET/tests/ships.toml" <<'TOML'
description = "the agent answers and the merge is refused"
[repo]
fixture = "fixtures/small"
[script.work]
results = [ { summary = "hello" } ]
[expect]
end = "succeeded"
reached = ["merge"]
TOML
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the storefront project"
  mkdir -p "$(dirname "$BARE")"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
}

# ---------------------------------------------------------------------------------------------
step "setup: the storefront project of three lanes is added from a local remote"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-50.json"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$HOME/.gitconfig"
git init -q -b main "$CODE"
printf '# storefront\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
build_seed
cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": true },
  "supervision": { "heal": { "max_per_job": 5 } },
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
poll 90 "the clone in $PROJ" test -d "$PROJ/repository/.git"
poll 30 "the project list" test -s "$HOME/.local/state/bongos/project-repositories.toml"
poll 30 "the project's state folder" test -d "$PROJ/state"
wait_for_settled
say "smoke: project storefront ($PROJECT_ID) added from $BARE; three lanes in its table"

# ---------------------------------------------------------------------------------------------
step "Supervision 1: supervision: hand off writes the hand-off note into the project's state folder"
focus_center
HAND_OFF_DIR="$PROJ/state/supervision"
palette "supervision: hand off"
hand_off_file() { find "$HAND_OFF_DIR" -maxdepth 1 -name 'hand-off-*.md' 2>/dev/null | head -n1; }
hand_off_written() { [ -n "$(hand_off_file)" ]; }
poll 60 "the hand-off note in $HAND_OFF_DIR" hand_off_written || fail "supervision: hand off wrote no note in $HAND_OFF_DIR"
NOTE=$(hand_off_file)
for heading in "# Hand-off" "Wake mode:" "Healing:" "## Open decisions" "## Heals in progress" "## Rolling changes" "## Asks to stop every lane first"; do
  grep -qF -- "$heading" "$NOTE" || fail "the hand-off note has no \"$heading\": $(cat "$NOTE")"
done
shot hand-off
say "smoke: supervision: hand off wrote $(basename "$NOTE"): $(grep -h 'Healing:' "$NOTE")"

# ---------------------------------------------------------------------------------------------
step "Supervision 2: watch: add writes a watcher declaration, turned off, into a new working copy"
focus_center
palette "watch: add"
choose "missing-drive"
declaration_written() { find "$PROJ/working-copies" -path '*/watchers/missing-drive.toml' 2>/dev/null | head -n1 | grep -q .; }
poll 60 "the declaration of missing-drive in a working copy" declaration_written ||
  fail "watch: add wrote no watchers/missing-drive.toml under $PROJ/working-copies"
DECL=$(find "$PROJ/working-copies" -path '*/watchers/missing-drive.toml' | head -n1)
grep -qx 'enabled = false' "$DECL" || fail "the declaration is not turned off: $(cat "$DECL")"
say "smoke: watch: add wrote $DECL turned off"

# ---------------------------------------------------------------------------------------------
step "Supervision 3: the Supervision view shows its sections and the shipped watchers, read with supervision: dump view"
focus_center
palette "supervision: show"
wait_for_settled
shot supervision-view
VIEW_DUMP="$LOGS_DIR/supervision-view.txt"
rm -f "$VIEW_DUMP"
palette "supervision: dump view"
poll 30 "$VIEW_DUMP" file_has "$VIEW_DUMP" '^view:' || fail "supervision: dump view wrote no $VIEW_DUMP"
grep -q '^error:' "$VIEW_DUMP" && fail "the Supervision view has an error: $(cat "$VIEW_DUMP")"
for heading in "Watchers" "Rolling changes" "Asks to stop every lane first"; do
  grep -qE -- "^[ >] $heading" "$VIEW_DUMP" || fail "the Supervision view has no \"$heading\" section: $(cat "$VIEW_DUMP")"
done
WATCHER_ROWS=$(grep -cE '^[ >] [a-z-]+ \(built-in\): ' "$VIEW_DUMP" || true)
[ "$WATCHER_ROWS" = 10 ] || fail "the Supervision view lists $WATCHER_ROWS shipped watchers, not 10: $(cat "$VIEW_DUMP")"
grep -qE '^[ >] missing-drive \(built-in\): running' "$VIEW_DUMP" || fail "the missing-drive watcher is not running: $(cat "$VIEW_DUMP")"
grep -qE '^[ >] [0-9]+ running, .*healing: off$' "$VIEW_DUMP" || fail "the Supervision view has no status line: $(cat "$VIEW_DUMP")"
say "smoke: the Supervision view has its sections and $WATCHER_ROWS watcher rows"

# ---------------------------------------------------------------------------------------------
step "Supervision 4: the settings page and the writer, read with supervision: dump"
DUMP="$LOGS_DIR/supervision.txt"
rm -f "$DUMP"
palette "supervision: dump"
poll 30 "$DUMP" file_has "$DUMP" '^supervision: ' || fail "supervision: dump wrote no $DUMP"
for line in "supervision: on" "writer: registered" "  project $PROJECT_ID: " "settings (project "; do
  grep -qF -- "$line" "$DUMP" || fail "supervision: dump has no \"$line\": $(cat "$DUMP")"
done
SETTINGS_TEXT=$(sed -n '/^settings (/,$p' "$DUMP" | tail -n +2)
SETTINGS_ROWS=$(printf '%s\n' "$SETTINGS_TEXT" | grep -c '^  ' || true)
NO_LAYER=$(printf '%s\n' "$SETTINGS_TEXT" | grep -vE '^  .+: .* \((workflow|project|user|default)\)(, capped by .+)?$' || true)
[ -z "$NO_LAYER" ] || fail "settings rows without a layer: $NO_LAYER"
settings_row() {
  printf '%s\n' "$SETTINGS_TEXT" | grep -qE -- "^  $1\$" || fail "the settings page has no row matching \"$1\": $SETTINGS_TEXT"
}
# One key of each layer, with its value.
settings_row 'supervision\.enabled: true \(default\)'
settings_row 'heal\.max_per_job: 5 \(user\)'
settings_row 'heal\.same_key_limit: 2 \(default\)'
settings_row 'watch\.stall_minutes: 45 \(project\)'
settings_row '\[greet\] heal\.max_per_job: 1 \(workflow\)'
# Every project-wide key is listed with a layer.
for key in enabled max_per_job same_key_limit fix_rounds timeout_minutes rerun context_limit_percent \
  notes_path notes_max_lines recurrence_runs recurrence_days triage_tier fix_tier overrun_cancel \
  review.rounds review.tier; do
  settings_row "heal\.${key//./\\.}: .+ \((project|user|default)\)"
done
for key in interval_seconds stall_minutes heartbeat_minutes disk_floor.min_bytes disk_floor.min_percent \
  disk_rearm_percent repeat_minutes wake debounce_seconds linger_minutes script_seconds \
  host_restarts_per_hour alert_retention_days stuck_hold_hours starved_minutes estimate_history estimate_min_jobs \
  estimate_margin_percent overrun_cold_minutes overrun_extend_factor overrun_wait_extra \
  overrun_silence_minutes overrun_stale_minutes overrun_limit_guard_minutes; do
  settings_row "watch\.${key//./\\.}: .+ \((project|user|default)\)"
done
for key in canary_jobs automatic; do
  settings_row "roll\.$key: .+ \((project|user|default)\)"
done
say "smoke: supervision: dump has the writer of $PROJECT_ID and $SETTINGS_ROWS settings rows, each with its layer"
quit_app

# ---------------------------------------------------------------------------------------------
step "Supervision 5: workflow: run tests runs the case of greet in test mode: it passes and its merge is refused"
CASE_FILE="$PROJ/repository/definitions/workflows/greet/tests/ships.toml"
[ -f "$CASE_FILE" ] || fail "the project's repository has no $CASE_FILE"
launch_drawn "$CASE_FILE"
wait_for_title "ships.toml"
TESTS_OUT="$LOGS_DIR/workflow-tests.txt"
rm -f "$TESTS_OUT"
palette "workflow: run tests"
poll 120 "$TESTS_OUT" test -s "$TESTS_OUT" || { shot run-tests-failure; fail "workflow: run tests wrote no $TESTS_OUT"; }
grep -qx 'workflow greet: 1 passed, 0 failed, 0 skipped, 0 with no verdict' "$TESTS_OUT" ||
  fail "the case of greet did not pass: $(cat "$TESTS_OUT")"
grep -qx '  ships: passed; refused: merge' "$TESTS_OUT" || fail "the case recorded no refused merge: $(cat "$TESTS_OUT")"
[ "$(git -C "$PROJ/repository" rev-list --count main)" = 1 ] || fail "the test run landed something: $(git -C "$PROJ/repository" log --oneline)"
shot run-tests
say "smoke: $(head -n1 "$TESTS_OUT")"
quit_app

# ---------------------------------------------------------------------------------------------
say "smoke: EDD stage 1 (a broken prompt healed and landed) skipped: the healer is an agent run and this harness has no agent CLI to script it"
say "smoke: EDD stage 2 (a protected-section proposal and the healer's refused cap raise in workflow: tool policy) skipped: it needs the same agent run"
say "smoke: EDD stage 4 (a safe change rolled lane by lane, a lane-table change asking to stop every lane) skipped: no lane runs a job in this harness"

# ---------------------------------------------------------------------------------------------
step "Supervision 6: every window is closed; the watcher host starts on the project, reads the writer's snapshot with no live work, and exits"
say "smoke: EDD stage 3 (a missing drive by a removed bind mount while every window is closed) skipped: the bwrap sandbox cannot mount or unmount"
WATCH_DIR="$PROJ/state/watchers"
[ -s "$WATCH_DIR/snapshot.json" ] || fail "the window's writer wrote no watch snapshot in $WATCH_DIR"
"$BONGOS_BIN" --watcher-host "$PROJECT_ID" >>"$RUN/watcher-host-50.out" 2>&1 &
WATCHER_PID=$!
host_json_names_it() {
  [ -s "$WATCH_DIR/host.json" ] &&
    [ "$(python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))["pid"])' "$WATCH_DIR/host.json")" = "$WATCHER_PID" ]
}
poll 60 "host.json naming the watcher host" host_json_names_it || fail "the watcher host wrote no host.json naming it: $(cat "$RUN/watcher-host-50.out")"
[ -e "$WATCH_DIR/host.lock" ] || fail "the watcher host made no host.lock"
poll 60 "the watcher host to exit with no live work" pid_gone "$WATCHER_PID" || { kill -TERM "$WATCHER_PID"; fail "the watcher host kept running with no run or lane live"; }
HOST_LOG=$(find "$LOGS_DIR" -name 'watcher-host-*.log' | head -n1)
[ -n "$HOST_LOG" ] || fail "the watcher host wrote no log in $LOGS_DIR"
grep -qF "the work is over; the watcher host exits" "$HOST_LOG" || fail "the watcher host did not say why it exited: $(cat "$HOST_LOG")"
say "smoke: watcher host $WATCHER_PID wrote host.json and host.lock, read the snapshot and exited: the work is over"

# ---------------------------------------------------------------------------------------------
step "Supervision 7: a window reopens and the Supervision view shows every section"
launch_drawn
focus_center
palette "supervision: show"
wait_for_settled
shot supervision-view-reopened
rm -f "$VIEW_DUMP"
palette "supervision: dump view"
poll 30 "$VIEW_DUMP" file_has "$VIEW_DUMP" '^view:' || fail "supervision: dump view wrote no $VIEW_DUMP after the reopen"
grep -q '^error:' "$VIEW_DUMP" && fail "the reopened Supervision view has an error: $(cat "$VIEW_DUMP")"
for heading in "Watchers" "Alerts" "Heal log" "Healers" "Rolling changes" "Kept working copies" "Asks to stop every lane first"; do
  grep -qE -- "^[ >] $heading\$" "$VIEW_DUMP" || fail "the reopened Supervision view has no \"$heading\" section: $(cat "$VIEW_DUMP")"
done
say "smoke: the reopened Supervision view shows its seven sections"
quit_app

cp "$RUN/config-backup/settings-50.json" "$CONFIG_DIR/settings.json"
