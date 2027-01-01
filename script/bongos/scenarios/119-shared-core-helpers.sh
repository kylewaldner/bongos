# Scenario for feature 119-shared-core-helpers. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY,
# the proxy and the helpers of lib.sh. Emacs keymap (settings.json); `project_repository.enabled` on.
# The temporary home is the smoke run's own.
#
# The helpers of bongos_core (the atomic file writer, the process identity) sit under the files the
# engine host and the scratch store write. After a project is added and the app is started again on
# the hello fixture:
#   1. The project's `state/host.json` parses as JSON, names the app's pid and the start time that
#      /proc/<pid>/stat gives for it, and no `.*.tmp*` file sits beside it.
#   2. A scratch note is saved (`buffer: scratch`, C-x C-s, a new quick project); no `.*.tmp*` file is
#      left in the scratch store or beside host.json.
#   3. `bongos host status` reads host.json and finds the host (it prints `mode: window`).
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 119-shared-core-helpers skipped under BONGOS_STOCK=1: the stock run has no engine host"
  return 0
fi

for tool in git python3; do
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
SCRATCH_DIR="$DATA_DIR/scratch"
WORK_119="$RUN/core-119"
SEED="$WORK_119/seed"
BARE="$WORK_119/remote/core-sample.git"
RECORD="$HOME/.local/state/bongos/project-repositories.toml"
NOTE="$HOME/note-119.txt"
NOTE_TEXT="text saved by the core helpers scenario"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
BONGOS_CLI=${BONGOS_CLI:-$(dirname "$BONGOS_BIN")/cli}
CLI_OUT="$RUN/cli-119.out"
CLI_ERR="$RUN/cli-119.err"

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }

# project_field <field>: that field of the one registered project, empty when none is.
project_field() {
  [ -f "$RECORD" ] || return 0
  python3 -I - "$RECORD" "$1" <<'PY'
import sys, tomllib

found = []
def walk(value):
    if isinstance(value, dict):
        if "id" in value and "folder" in value:
            found.append(value)
        for item in value.values():
            walk(item)
    elif isinstance(value, list):
        for item in value:
            walk(item)

walk(tomllib.load(open(sys.argv[1], "rb")))
if len(found) > 1:
    sys.exit("more than one project is registered: %r" % [item["id"] for item in found])
if found:
    print(found[0][sys.argv[2]])
PY
}

build_remote() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions" "$(dirname "$BARE")"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  printf 'a plan\n' >"$SEED/definitions/plan.md"
  printf 'schema = 1\nid = "%s"\ntitle = "Core Sample"\nrepositories = []\n\n[rebalance]\non_landing = false\n' "$(new_id)" >"$SEED/definitions/project.toml"
  printf 'schema = 1\nid = "%s"\ngoal = "Core Sample"\nkind = "other"\ncreated = %s\n' "$(new_id)" "$(iso_now)" >"$SEED/definitions/task.toml"
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the sample project"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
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

palette() {
  act keys alt+x
  act type_text "$1"
  act keys Return
}

answer() {
  act type_text "$1"
  act keys Return
}

# host_field <name>: that field of host.json, printed as a string.
host_field() {
  python3 -I - "$HOST_FILE" "$1" <<'PY'
import json, sys
print(json.load(open(sys.argv[1]))[sys.argv[2]])
PY
}

# start_ticks <pid>: field 22 of /proc/<pid>/stat, the start time in clock ticks since boot (the
# command name, field 2, may hold spaces, so the fields are counted after its closing bracket).
start_ticks() {
  python3 -I - "$1" <<'PY'
import sys
stat = open("/proc/%s/stat" % sys.argv[1]).read()
print(stat[stat.rindex(")") + 2:].split()[19])
PY
}

repository_cloned() { local repo; repo=$(project_field repository); [ -n "$repo" ] && [ -e "$repo/.git" ]; }
# The file must name the app just launched, so a host.json left by the first run cannot satisfy it.
host_file_there() { [ -s "$HOST_FILE" ] && [ "$(host_field pid)" = "$APP_PID" ]; }

# temp_files <dir>...: the `.*.tmp*` files left in the directories (not below them).
temp_files() {
  find "$@" -maxdepth 1 -name '.*.tmp*' -print 2>/dev/null
}

# ---------------------------------------------------------------------------------------------
step "core helpers: a project is added, then the app starts again on the hello fixture"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-119.json"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$HOME/.gitconfig"
rm -rf "$WORK_119"
build_remote
cat >"$SETTINGS_FILE" <<'JSON'
{
  "base_keymap": "Emacs",
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": true }
}
JSON
printf 'a note the editor holds focus in\n' >"$NOTE"
launch_drawn "$NOTE"
focus_center
act keys ctrl+c w g a
act type_text "$BARE"
act keys Return
poll 90 "the project's repository" repository_cloned
quit_app
STATE=$(project_field state)
PROJECT_ID=$(project_field id)
[ -n "$STATE" ] && [ -n "$PROJECT_ID" ] || fail "the project is not registered: $(cat "$RECORD" 2>/dev/null)"
HOST_FILE="$STATE/host.json"
launch_drawn "$RUN/project/Main.kt"
focus_center
poll 60 "host.json in $STATE" host_file_there || fail "the app wrote no host.json in $STATE: $(ls -A "$STATE" 2>&1)"
say "smoke: project $PROJECT_ID is served by pid $APP_PID"

# ---------------------------------------------------------------------------------------------
step "core helpers: host.json names this process and its start time, with no temporary file"
[ "$(host_field pid)" = "$APP_PID" ] || fail "host.json names pid $(host_field pid), not the app $APP_PID: $(cat "$HOST_FILE")"
EXPECTED_START=$(start_ticks "$APP_PID")
[ "$(host_field start_time)" = "$EXPECTED_START" ] || fail "host.json has start_time $(host_field start_time), /proc says $EXPECTED_START: $(cat "$HOST_FILE")"
[ -z "$(temp_files "$STATE")" ] || fail "a temporary file sits beside host.json: $(temp_files "$STATE")"
say "smoke: host.json names pid $APP_PID and start time $EXPECTED_START; no temporary file beside it"

# ---------------------------------------------------------------------------------------------
step "core helpers: a scratch save leaves no temporary file in the scratch store"
palette "buffer: scratch"
act type_text "$NOTE_TEXT"
act keys ctrl+x ctrl+s
act type_text "Make"
act keys Return
answer "core-a"
answer "core-note"
# Dot-files are skipped: a writer's `.<name>.tmp-*` file exists before its rename.
note_saved() { grep -rqF --exclude='.*' -- "$NOTE_TEXT" "$SCRATCH_DIR" "$DATA_DIR" 2>/dev/null; }
poll 30 "the saved note" note_saved || fail "no note holds the saved text under $DATA_DIR"
[ -d "$SCRATCH_DIR" ] || fail "no scratch store at $SCRATCH_DIR"
[ -z "$(temp_files "$SCRATCH_DIR")" ] || fail "a temporary file sits in the scratch store: $(temp_files "$SCRATCH_DIR")"
[ -z "$(temp_files "$STATE")" ] || fail "a temporary file sits beside host.json after the save: $(temp_files "$STATE")"
say "smoke: the scratch note was saved; no temporary file in $SCRATCH_DIR or $STATE"

# ---------------------------------------------------------------------------------------------
step "core helpers: bongos host status reads host.json and finds the host"
CODE=0
env -u DISPLAY -u WAYLAND_DISPLAY HOME="$HOME" "$BONGOS_CLI" host status --project "$PROJECT_ID" >"$CLI_OUT" 2>"$CLI_ERR" || CODE=$?
[ "$CODE" = 0 ] || fail "bongos host status exited $CODE: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
grep -q "^mode: window" "$CLI_OUT" || fail "host status does not find the window host: $(cat "$CLI_OUT")"
say "smoke: host status found the host: $(tr '\n' ' ' <"$CLI_OUT")"

quit_app || fail "the app did not quit: a dialog may be open"
cp "$RUN/config-backup/settings-119.json" "$SETTINGS_FILE"
rm -rf "$WORK_119"
say "smoke: scenario 119-shared-core-helpers passed"
