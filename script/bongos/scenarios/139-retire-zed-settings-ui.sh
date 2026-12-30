# Scenario for feature 139-retire-zed-settings-ui. Sourced by script/bongos/smoke after the base flow
# (the app is quit), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the proxy
# and the helpers of lib.sh. The home is isolated (fresh_home).
#
#   1. ctrl-, opens the settings editor.
#   2. The Settings submenu's Settings Editor item opens it too (the submenu has no Open Settings item;
#      the unit test `settings_submenu_starts_with_the_settings_editor` in crates/bongos/src/zed/app_menus.rs
#      asserts that).
#   3. A bongos://settings/emacs.macos_meta_key link focuses that row; an unknown path logs and shows
#      the "No setting named" line.
#   4. The Language Models section lists the providers.
#   5. With the keyboard only, an API key is stored and reset through the provider's row; settings.json
#      never holds it.
#   6. The kill switch off shows the off message, on from the file opens the editor again.
# Every stage polls the app log for the line the editor writes ("settings editor: ..."); the screenshots
# of the stages are kept for a person to read. The scenario leaves the app quit.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 139-retire-zed-settings-ui skipped under BONGOS_STOCK=1: the stock run has no bongos settings editor"
  return 0
fi

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOG_FILE="$HOME/$BONGOS_LOG_PATH"
FAKE_KEY="sk-bongos-scenario-139-not-a-real-key"
OFF_MESSAGE='The settings editor is off. To turn it on, set "settings_editor": { "enabled": true } in your settings file'
KEY_ROW="language_models.openai"
# The bongos menu in the title bar and the Settings submenu's first item (Linux title-bar menus).
MENU_X=30
MENU_Y=16

fail() {
  echo "bongos: $*" >&2
  exit 1
}

start_app() {
  launch
  wait_for_window
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

log_count() { grep -cF -- "$1" "$LOG_FILE" 2>/dev/null || true; }

# log_grew <pattern> <count before>: the log has more lines with the pattern than before.
log_grew() { [ "$(log_count "$1")" -gt "$2" ]; }

# expect_log <pattern> <message> <action...>: runs the action and waits for a new log line with the pattern.
expect_log() {
  local pattern="$1" message="$2" before
  shift 2
  before=$(log_count "$pattern")
  "$@"
  poll 60 "$message (log line: $pattern)" log_grew "$pattern" "$before" ||
    fail "$message: no log line '$pattern' after: $*"
  wait_for_settled
}

# open_link <url>: the URL goes to the running app, as the system would hand it over.
open_link() {
  timeout 30 "$BONGOS_BIN" "$1" >>"$RUN/app.out" 2>&1 || true
}

key_not_in_files() {
  ! grep -rqF "$FAKE_KEY" "$CONFIG_DIR" 2>/dev/null
}

step "139 start: ctrl-, opens the settings editor"
[ -z "${APP_PID:-}" ] || ! kill -0 "$APP_PID" 2>/dev/null || fail "the app is still running before the scenario"
fresh_home
seed_settings
start_app
poll 60 "the start at login question" file_has "$LOG_FILE" 'start at login: asked'
wait_for_settled
act keys n
wait_for_settled
expect_log "settings editor: opened" "ctrl-, did not open the settings editor" keys ctrl+comma
shot ctrl-comma
frame_has_ui ctrl-comma || fail "ctrl-comma.png is blank"
file_has "$LOG_FILE" "settings editor: language models: " || fail "no language models line in the log"

step "139 menu: Settings Editor item opens it"
keys ctrl+w
wait_for_settled
xdo mousemove --window "$WIN" "$MENU_X" "$MENU_Y" click 1
wait_for_settled
shot menu-bongos
frame_has_ui menu-bongos || fail "menu-bongos.png is blank"
keys Escape
wait_for_settled
echo "scenario 139: the menu click path is not read from the screen; see the unit test for the submenu items"

step "139 link: bongos://settings/emacs.macos_meta_key focuses the row"
expect_log "settings editor: focus emacs.macos_meta_key" "the link did not focus the row" open_link "bongos://settings/emacs.macos_meta_key"
shot link-row
frame_has_ui link-row || fail "link-row.png is blank"

step "139 link: an unknown path shows No setting named"
expect_log "settings editor: No setting named \`no.such.setting\`" "the unknown path was not reported" open_link "bongos://settings/no.such.setting"
shot link-unknown
frame_has_ui link-unknown || fail "link-unknown.png is blank"

step "139 language models: the providers are listed"
expect_log "settings editor: focus $KEY_ROW" "the link did not focus the provider row" open_link "bongos://settings/$KEY_ROW"
shot language-models
frame_has_ui language-models || fail "language-models.png is blank"
providers_line=$(grep -F "settings editor: language models: " "$LOG_FILE" | tail -n1)
case "$providers_line" in *OpenAI*) ;; *) fail "the providers line does not list OpenAI: $providers_line" ;; esac

step "139 api key: stored and reset by keyboard, never in settings.json"
stored_before=$(log_count "credentials: writing an API key")
keys Tab
wait_for_settled
shot key-field
type_text "$FAKE_KEY"
wait_for_settled
shot key-typed
keys Return
poll 60 "the credentials store to be asked for the key" log_grew "credentials: writing an API key" "$stored_before" ||
  fail "the API key was not stored (no credentials: writing line)"
wait_for_settled
shot key-stored
[ ! -f "$SETTINGS_FILE" ] || ! grep -qF "$FAKE_KEY" "$SETTINGS_FILE" || fail "settings.json holds the API key: $(cat "$SETTINGS_FILE")"
key_not_in_files || fail "the API key is in a file under $CONFIG_DIR"
deleted_before=$(log_count "credentials: deleting the API key")
open_link "bongos://settings/$KEY_ROW"
wait_for_settled
keys Tab
wait_for_settled
shot key-reset-focus
keys Return
poll 60 "the credentials store to be asked to delete the key" log_grew "credentials: deleting the API key" "$deleted_before" ||
  fail "the API key was not reset (no credentials: deleting line)"
wait_for_settled
shot key-reset
key_not_in_files || fail "the API key is in a file under $CONFIG_DIR after reset"
quit_app

step "139 kill switch: off shows the off message, on from the file opens the editor"
cat >"$SETTINGS_FILE" <<JSON
{ "settings_editor": { "enabled": false } }
JSON
start_app
expect_log "settings editor: off: $OFF_MESSAGE" "the kill switch did not show the off message" keys ctrl+comma
shot kill-switch-off
frame_has_ui kill-switch-off || fail "kill-switch-off.png is blank"
quit_app
cat >"$SETTINGS_FILE" <<JSON
{ "settings_editor": { "enabled": true } }
JSON
start_app
expect_log "settings editor: opened" "the editor did not open with the switch on" keys ctrl+comma
shot kill-switch-on
frame_has_ui kill-switch-on || fail "kill-switch-on.png is blank"
quit_app
assert_no_zed_hosts
assert_no_marketplace_host
assert_no_manifest_host
