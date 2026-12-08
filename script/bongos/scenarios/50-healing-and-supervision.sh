# Scenario for feature 50-healing-and-supervision. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY,
# the proxy and the helpers of lib.sh. Debug builds only. Modelled on scenarios 48 and 53.
#
# Setup: `"base_keymap": "Emacs"`, one code repository $HOME/src/storefront, and a new-format project
# "storefront" with a lane table of three lanes, added with `project: add existing` from a local bare
# remote. `supervision.enabled` is left at its shipped default (on); the scenario asserts that the
# supervision commands are there to run, which they are not while it is off.
# The stages run in this order and the run stops at the first that fails:
#   1. `supervision: hand off` writes the hand-off note into the project's state folder, with the
#      sections of the Supervision view (wake mode, healing, decisions, heals, rolling changes, asks).
#   2. `watch: add` writes a watcher declaration, turned off, into a new working copy of the project.
#   3. `bongos --watcher-host <project id>` starts on the project, takes the host lock, writes
#      host.json and its log, keeps running with no snapshot to watch, and a second one exits at once.
# Not covered, because the app does not do it yet: the heal and roll coordinators, the alert router,
# the snapshot writer and the watcher host start are not wired into the app, so no run is healed, no
# alert is routed, no snapshot is written and no change rolls; the Supervision view and the settings
# page have no text dump, so only their commands and the files above are asserted.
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
  printf 'schema = 1\nid = "%s"\ntitle = "Storefront"\nrepositories = ["storefront"]\n' "$PROJECT_ID" >"$SEED/definitions/project.toml"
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

# The supervision view opens; it has no text dump, so the picture is only kept.
palette "supervision: show"
wait_for_settled
shot supervision-view
quit_app

# ---------------------------------------------------------------------------------------------
step "Supervision 3: the watcher host starts on the project, keeps running with no snapshot, and a second one exits"
WATCH_DIR="$PROJ/state/watchers"
"$BONGOS_BIN" --watcher-host "$PROJECT_ID" >>"$RUN/watcher-host-50.out" 2>&1 &
WATCHER_PID=$!
poll 60 "host.json of the watcher host" test -s "$WATCH_DIR/host.json" || fail "the watcher host wrote no host.json: $(cat "$RUN/watcher-host-50.out")"
HOST_RECORD_PID=$(python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))["pid"])' "$WATCH_DIR/host.json")
[ "$HOST_RECORD_PID" = "$WATCHER_PID" ] || fail "host.json names pid $HOST_RECORD_PID, not the host $WATCHER_PID"
[ -e "$WATCH_DIR/host.lock" ] || fail "the watcher host holds no host.lock"
kill -0 "$WATCHER_PID" 2>/dev/null || fail "the watcher host exited with no snapshot to watch: $(cat "$RUN/watcher-host-50.out")"
find "$LOGS_DIR" -name 'watcher-host-*.log' | grep -q . || fail "the watcher host wrote no log in $LOGS_DIR"
"$BONGOS_BIN" --watcher-host "$PROJECT_ID" >>"$RUN/watcher-host-50.out" 2>&1 &
SECOND_PID=$!
poll 60 "the second watcher host to exit" pid_gone "$SECOND_PID" || { kill -TERM "$SECOND_PID"; fail "a second watcher host kept running"; }
kill -0 "$WATCHER_PID" 2>/dev/null || fail "the first watcher host died when the second started"
say "smoke: watcher host $WATCHER_PID runs with host.json and host.lock; a second one exited at once"
kill -TERM "$WATCHER_PID"
poll 30 "the watcher host to stop" pid_gone "$WATCHER_PID" || kill -KILL "$WATCHER_PID"

cp "$RUN/config-backup/settings-50.json" "$CONFIG_DIR/settings.json"
