# Scenario for feature 128-engine-protocol-crate. Sourced by script/bongos/smoke after the base flow (the
# app is quit), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY and the helpers of
# lib.sh. Debug builds only.
#
# On the hello fixture:
#   1. `bongos host status` reaches the window's writer over the typed client and prints its pid, the
#      pid of the running app.
#   2. `bongos github` with no verb and `bongos github nope` each exit 2 with usage texts and
#      print nothing on stdout.
# The scenario leaves the app quit.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 128-engine-protocol-crate skipped under BONGOS_STOCK=1: the stock run has no engine host"
  return 0
fi

fail() {
  echo "bongos: $*" >&2
  exit 1
}

BONGOS_CLI=${BONGOS_CLI:-$(dirname "$BONGOS_BIN")/cli}
CLI_OUT="$RUN/cli-128.out"
CLI_ERR="$RUN/cli-128.err"
CLI_CODE=0

# cli <args>: runs `bongos <args>` in the project's folder with no display; output to $CLI_OUT and
# $CLI_ERR, the exit code to $CLI_CODE.
cli() {
  CLI_CODE=0
  (cd "$RUN/project" && env -u DISPLAY -u WAYLAND_DISPLAY "$BONGOS_CLI" "$@") >"$CLI_OUT" 2>"$CLI_ERR" || CLI_CODE=$?
}

host_status_has_pid() {
  cli host status
  [ "$CLI_CODE" = 0 ] && grep -qE '^pid: [0-9]+$' "$CLI_OUT"
}

step "128 host status over the typed client"
CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
SEED="$RUN/seed-128"
BARE="$RUN/remote-128/ledger.git"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
mkdir -p "$RUN/config-backup" "$SEED/definitions" "$(dirname "$BARE")"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-128.json"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$HOME/.gitconfig"
PROJECT_ID=$(cat /proc/sys/kernel/random/uuid)
git init -q -b main "$SEED"
: >"$SEED/definitions/plan.md"
printf 'schema = 1\nid = "%s"\ntitle = "Protocol Demo"\nrepositories = []\n' "$PROJECT_ID" >"$SEED/definitions/project.toml"
printf 'schema = 1\nid = "%s"\ngoal = "Protocol Demo"\nkind = "other"\ncreated = 2026-01-01T00:00:00Z\n' "$PROJECT_ID" >"$SEED/definitions/task.toml"
git -C "$SEED" add -A
git -C "$SEED" "${GIT_ID[@]}" commit -qm "the protocol demo project"
git init -q --bare -b main "$BARE"
git -C "$SEED" push -q "$BARE" main
cat >"$SETTINGS_FILE" <<'JSON'
{ "base_keymap": "Emacs", "task_builder": { "enabled": false }, "project_repository": { "enabled": true } }
JSON
printf "a note the editor holds focus in\n" >"$HOME/note-128.txt"
launch "$HOME/note-128.txt"
wait_for_window
poll 60 "a rendered frame" ui_rendered
wait_for_settled
eval "$(xdo getwindowgeometry --shell "$WIN")"
xdo mousemove --window "$WIN" $((WIDTH * 3 / 4)) $((HEIGHT / 3)) click 1
wait_for_settled
act keys ctrl+c w g a
act type_text "$BARE"
act keys Return
poll 90 "the project's clone" compgen -G "$DATA_DIR/projects/*/repository/.git"
poll 30 "the project list" test -s "$HOME/.local/state/bongos/project-repositories.toml"
WRITER_APP_PID=$APP_PID
poll 60 "host status to print the writer's pid" host_status_has_pid ||
  fail "bongos host status did not reach the window's writer (exit $CLI_CODE): $(cat "$CLI_OUT") $(cat "$CLI_ERR")"
PRINTED_PID=$(sed -n 's/^pid: \([0-9][0-9]*\)$/\1/p' "$CLI_OUT" | head -n1)
[ "$PRINTED_PID" = "$WRITER_APP_PID" ] ||
  fail "host status printed pid $PRINTED_PID, not the app's $WRITER_APP_PID: $(cat "$CLI_OUT")"
say "smoke: host status printed the window's pid $PRINTED_PID"
quit_app
cp "$RUN/config-backup/settings-128.json" "$SETTINGS_FILE"

step "128 github usage errors exit 2"
cli github
[ "$CLI_CODE" = 2 ] || fail "bongos github exited $CLI_CODE: $(cat "$CLI_ERR")"
[ ! -s "$CLI_OUT" ] || fail "bongos github printed on stdout: $(cat "$CLI_OUT")"
# With no verb clap prints the word's help on stderr: its summary line and its usage line.
[ "$(head -n1 "$CLI_ERR")" = "GitHub-hosted lanes: what they need, their switches and caps, and their jobs" ] &&
  grep -qxF "Usage: bongos github [OPTIONS] <COMMAND>" "$CLI_ERR" ||
  fail "bongos github: unexpected text: $(cat "$CLI_ERR")"
cli github nope
[ "$CLI_CODE" = 2 ] || fail "bongos github nope exited $CLI_CODE: $(cat "$CLI_ERR")"
[ ! -s "$CLI_OUT" ] || fail "bongos github nope printed on stdout: $(cat "$CLI_OUT")"
grep -qxF "error: unrecognized subcommand 'nope'" "$CLI_ERR" ||
  fail "bongos github nope: unexpected text: $(cat "$CLI_ERR")"
say "smoke: bongos github and bongos github nope exit 2 with usage text"
