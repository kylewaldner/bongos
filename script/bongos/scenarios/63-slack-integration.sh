# Scenario for feature 63-slack-integration. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Debug builds only: what the status item and the read
# buffers show is read through `slack: dump state` (<logs>/slack-state.txt).
#
# script/bongos/fixtures/fake_slack.py is the Slack Web API on 127.0.0.1 (workspace Fake Team, user
# kyle; #general with 60 messages and a thread, #team, #release). It accepts one token, given to it
# alone through its environment, and logs `<method> <details> auth=<present|absent>` per request to
# $RUN/fake-slack.log, never a header value. The app is started with BONGOS_SLACK_API_URL at it,
# NO_PROXY=127.0.0.1 and ZED_RELEASE_CHANNEL=dev (the debug build's stable channel stores secrets in
# the system keychain, which the sandbox lacks; dev stores them in development_credentials).
#   1. Slack is on by default: before a connect the dump shows no status item and the fake has no
#      request.
#   2. A token Slack refuses: one auth.test, refused; nothing is stored.
#   3. The good token: one auth.test; the status item reads `Slack: Fake Team`; the token is in no
#      file under the run directory (config, data, logs), the credential store file aside, nor in
#      the app's arguments or environment.
#   4. slack: read channel #general: the newest 50 messages; slack: load older messages: the 10
#      before them, and nothing older.
#   5. slack: post of the selected region of a file to #team, confirmed with y: one
#      chat.postMessage with the region's text.
#   6. slack: reply on the thread's parent in the read buffer, confirmed: one chat.postMessage in
#      that thread.
#   7. A 429 burst: a post waits (the status item reads `Slack: waiting`), then goes out once.
#   8. Slack revokes the token: the next read fails and the status item reads `Slack: reconnect`.
#   9. slack: disconnect: connection.toml is gone and the item shows nothing.
# The scenario leaves the app quit, restores settings.json and never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 63-slack-integration skipped under BONGOS_STOCK=1: the stock run has no Slack"
  return 0
fi

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
SLACK_DIR="$DATA_DIR/slack"
STATE_FILE="$LOGS_DIR/slack-state.txt"
FAKE_LOG="$RUN/fake-slack.log"
FAKE_PORT_FILE="$RUN/fake-slack.port"
FAKE_PID=""
TOKEN="xoxp-1111-2222-SmokeToken0123456789abcdef"
BAD_TOKEN="xoxp-1111-2222-RefusedToken0123456789abc"

for tool in python3 curl; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  exit 1
}

# The smoke trap waits for every child, so the fake must go first, with the exit status kept.
scenario_exit() {
  local rc=$?
  set +e
  [ -z "${FAKE_PID:-}" ] || kill "$FAKE_PID" 2>/dev/null
  [ ! -f "$RUN/config-backup/settings-63.json" ] || cp "$RUN/config-backup/settings-63.json" "$SETTINGS_FILE"
  (exit "$rc")
  cleanup
}
trap scenario_exit EXIT

# --- Input -----------------------------------------------------------------------------------

choose() {
  act type_text "$1"
  act keys Return
}

palette() {
  act keys ctrl+shift+p
  choose "$1"
}

focus_editor() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH * 3 / 5)) $((HEIGHT / 3)) click 1
  wait_for_settled
}

launch_drawn() {
  launch "$RUN/project"
  wait_for_window
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

quit_any() {
  local pid=$APP_PID
  focus_editor
  keys ctrl+q
  APP_PID=
  if ! poll 4 "the app to quit" pid_gone "$pid"; then
    keys Return
  fi
  if ! poll 30 "the app to quit after the prompt" pid_gone "$pid"; then
    kill -TERM "$pid"
    return 1
  fi
  wait "$pid" || true
}

# --- The fake Slack ------------------------------------------------------------------------------

start_fake() {
  rm -f "$FAKE_PORT_FILE"
  env FAKE_SLACK_TOKEN="$TOKEN" python3 -I -u "$BONGOS_ROOT/script/bongos/fixtures/fake_slack.py" \
    "$FAKE_PORT_FILE" "$FAKE_LOG" >>"$RUN/fake-slack.out" 2>&1 &
  FAKE_PID=$!
  poll 15 "the fake Slack" test -s "$FAKE_PORT_FILE"
  FAKE_PORT=$(cat "$FAKE_PORT_FILE")
}

fake_control() {
  curl -s -f --noproxy '*' -X POST --data "$1" "http://127.0.0.1:$FAKE_PORT/control" >/dev/null ||
    fail "the fake Slack refused $1"
}

fake_count() { grep -c -E -- "$1" "$FAKE_LOG" || true; }
fake_has_count() { [ "$(fake_count "$1")" = "$2" ]; }
fake_at_least() { [ "$(fake_count "$1")" -ge "$2" ]; }
wait_fake() { poll "${3:-30}" "the fake to log $1 ($2 times)" fake_at_least "$1" "$2" || fail "the fake did not log $1: $(cat "$FAKE_LOG")"; }

# --- The dump ----------------------------------------------------------------------------------

dump_state() {
  local i
  for i in 1 2 3 4 5; do
    rm -f "$STATE_FILE"
    palette "slack: dump state"
    if poll 3 "the Slack state dump" test -f "$STATE_FILE" 2>/dev/null; then
      cp "$STATE_FILE" "$RUN/slack-state-$1.txt"
      return 0
    fi
  done
  fail "slack: dump state wrote nothing"
}

state_has() { grep -qxF -- "$1" "$STATE_FILE"; }
need_state() { state_has "$1" || fail "the Slack state lacks '$1': $(cat "$STATE_FILE")"; }

# wait_state <line> <name>: dumps again until the dump has the line.
dumped_has() { dump_state "$2" && state_has "$1"; }
wait_state() { poll "${3:-30}" "the Slack state to read '$1'" dumped_has "$1" "$2" || fail "the Slack state never read '$1': $(cat "$STATE_FILE")"; }

# The 0-based row of the first transcript line of the read buffers that ends with <$1>, as the
# buffer numbers its lines from 1.
buffer_line_of() {
  awk -v want="$1" '/^  \| / { n++; t = substr($0, 5); if (t ~ (want "$")) { print n; exit } }' "$STATE_FILE"
}

# Puts the cursor on line <$1> of the active editor (VS Code keymap: ctrl+g).
go_to_line() {
  act keys ctrl+g
  act type_text "$1"
  act keys Return
}

connect_with() {
  palette "slack: connect"
  act keys p
  act type_text "$1"
  shot "slack-token-modal-$2"
  frame_has_ui "slack-token-modal-$2"
  act keys Return
}

# ---------------------------------------------------------------------------------------------
step "Slack 1: on by default, nothing shown and nothing asked before a connect"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-63.json"
printf '{\n  "session": { "trust_all_worktrees": true }\n}\n' >"$SETTINGS_FILE"
printf 'release notes line one\nrelease notes line two\n' >"$RUN/project/notes.txt"
start_fake
export BONGOS_SLACK_API_URL="http://127.0.0.1:$FAKE_PORT/api/"
export NO_PROXY=127.0.0.1
export ZED_RELEASE_CHANNEL=dev
launch_drawn
focus_editor
dump_state before
need_state "enabled: true"
need_state "state: not connected"
need_state "status item: none"
[ ! -s "$FAKE_LOG" ] || fail "the fake has a request before a connect: $(cat "$FAKE_LOG")"
say "smoke: Slack is on by default; no status item and no request before a connect"

# ---------------------------------------------------------------------------------------------
step "Slack 2: a token Slack refuses is not stored"
connect_with "$BAD_TOKEN" bad
wait_fake '^auth\.test refused auth=present$' 1
wait_for_settled
[ "$(fake_count .)" = 1 ] || fail "the refused token made other requests: $(cat "$FAKE_LOG")"
[ ! -e "$SLACK_DIR/connection.toml" ] || fail "a refused token wrote connection.toml"
if [ -f "$CONFIG_DIR/development_credentials" ] && grep -qF -- "$BAD_TOKEN" "$CONFIG_DIR/development_credentials"; then
  fail "the refused token was stored"
fi
dump_state bad
need_state "state: not connected"
need_state "status item: none"
say "smoke: the refused token made one auth.test and stored nothing"

# ---------------------------------------------------------------------------------------------
step "Slack 3: the good token connects; the token is in no file"
connect_with "$TOKEN" good
wait_fake '^auth\.test auth=present$' 1
assert_file "$SLACK_DIR/connection.toml" 'Fake Team'
assert_file "$CONFIG_DIR/development_credentials"
wait_state "status item: Slack: Fake Team" connected
need_state "state: connected to Fake Team"
leaks=$(grep -rIlF -- "$TOKEN" "$RUN" --exclude=development_credentials 2>/dev/null || true)
[ -z "$leaks" ] || fail "the token is in: $leaks"
for proc_file in cmdline environ; do
  if tr '\0' '\n' <"/proc/$APP_PID/$proc_file" | grep -qF -- "$TOKEN"; then
    fail "the token is in the app's $proc_file"
  fi
done
say "smoke: connected; the status item reads Slack: Fake Team; the token is only in the credential store"

# ---------------------------------------------------------------------------------------------
step "Slack 4: read #general, then load older messages"
palette "slack: read channel"
wait_fake '^conversations\.list ' 1
choose "#general"
wait_fake '^conversations\.history C0GENERAL latest=none count=50 auth=present$' 1
dumped_read() { dump_state read && grep -qE '^  \| .*general message 60$' "$STATE_FILE"; }
poll 30 "the read buffer to show the newest message" dumped_read || fail "the read buffer lacks the newest message: $(cat "$STATE_FILE")"
grep -qE '^  Slack: #general older=yes ' "$STATE_FILE" || fail "the read buffer says nothing is older: $(cat "$STATE_FILE")"
if grep -qE '^  \| .*general message 10$' "$STATE_FILE"; then fail "the first page holds an old message: $(cat "$STATE_FILE")"; fi
shot slack-read-channel
frame_has_ui slack-read-channel
palette "slack: load older messages"
wait_fake '^conversations\.history C0GENERAL latest=1730000011\.000100 count=10 auth=present$' 1
dumped_older() { dump_state older && grep -qE '^  \| .*general message 1$' "$STATE_FILE"; }
poll 30 "the read buffer to show the oldest message" dumped_older || fail "load older did not add the oldest message: $(cat "$STATE_FILE")"
grep -qE '^  Slack: #general older=no ' "$STATE_FILE" || fail "the read buffer still says older messages exist: $(cat "$STATE_FILE")"
say "smoke: #general read 50 messages, then 10 older ones and the start of the conversation"

# ---------------------------------------------------------------------------------------------
step "Slack 5: post the selected region of a file to #team"
act keys ctrl+p
choose "notes.txt"
act keys ctrl+a
palette "slack: post"
choose "#team"
shot slack-post-confirm
frame_has_ui slack-post-confirm
[ "$(fake_count '^chat\.postMessage')" = 0 ] || fail "a post went out before the answer: $(cat "$FAKE_LOG")"
act keys y
wait_fake '^chat\.postMessage C0TEAM thread=none text=release notes line one\\nrelease notes line two(\\n)? auth=present$' 1
say "smoke: the region went to #team once, after y"

# ---------------------------------------------------------------------------------------------
step "Slack 6: reply in the thread at point"
act keys ctrl+w
dump_state thread
row=$(buffer_line_of 'general message 55')
[ -n "$row" ] || fail "no row of the thread's parent: $(cat "$STATE_FILE")"
go_to_line "$row"
palette "slack: reply"
choose "a reply from the smoke"
act keys y
wait_fake '^chat\.postMessage C0GENERAL thread=1730000055\.000100 text=a reply from the smoke auth=present$' 1
say "smoke: the reply went to the thread of general message 55"

# ---------------------------------------------------------------------------------------------
step "Slack 7: a 429 burst: the post waits, the item reads Slack: waiting, then it goes out once"
fake_control '{"op": "ratelimit", "retry_after": 12}'
palette "slack: post"
choose "after the wait"
choose "#team"
act keys y
wait_fake '^chat\.postMessage ratelimited auth=present$' 1
wait_state "status item: Slack: waiting" waiting 10
shot slack-waiting
frame_has_ui slack-waiting
wait_fake '^chat\.postMessage C0TEAM thread=none text=after the wait auth=present$' 1 40
[ "$(fake_count '^chat\.postMessage C0TEAM thread=none text=after the wait ')" = 1 ] || fail "the limited post went out more than once: $(cat "$FAKE_LOG")"
wait_state "status item: Slack: Fake Team" after-wait
say "smoke: the limited post waited behind Slack: waiting and went out once"

# ---------------------------------------------------------------------------------------------
step "Slack 8: a revoked token shows reconnect"
fake_control '{"op": "revoke"}'
palette "slack: read channel"
choose "#release"
wait_fake '^conversations\.history revoked auth=present$' 1
wait_state "status item: Slack: reconnect" reconnect
need_state "state: reconnect Fake Team"
shot slack-reconnect
frame_has_ui slack-reconnect
say "smoke: the revoked token moved the status item to Slack: reconnect"

# ---------------------------------------------------------------------------------------------
step "Slack 9: disconnect"
palette "slack: disconnect"
poll 20 "connection.toml to go" test ! -e "$SLACK_DIR/connection.toml" || fail "connection.toml is still there"
wait_state "status item: none" disconnected
need_state "state: not connected"
if grep -qF -- "$TOKEN" "$CONFIG_DIR/development_credentials" 2>/dev/null; then fail "the token is still in the credential store"; fi
if grep -q 'auth=absent' "$FAKE_LOG"; then fail "a request had no Authorization header: $(cat "$FAKE_LOG")"; fi
if grep -qF -- "$TOKEN" "$FAKE_LOG"; then fail "the fake's log has the token"; fi
cp "$FAKE_LOG" "$RUN/fake-slack-final.log"
say "smoke: disconnected; the fake logged $(grep -c . "$FAKE_LOG") requests, none without the header and none with its value"
quit_any

cp "$RUN/config-backup/settings-63.json" "$SETTINGS_FILE"
unset BONGOS_SLACK_API_URL NO_PROXY ZED_RELEASE_CHANNEL
kill "$FAKE_PID" 2>/dev/null || true
wait "$FAKE_PID" 2>/dev/null || true
FAKE_PID=""
trap cleanup EXIT
