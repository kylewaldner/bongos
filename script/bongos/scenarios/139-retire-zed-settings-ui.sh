# Scenario for feature 139-retire-zed-settings-ui. Sourced by script/bongos/smoke after the base flow
# (the app is quit), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the proxy
# and the helpers of lib.sh. The home is isolated (fresh_home).
#
#   1. ctrl-, opens the settings editor.
#   2. The bongos menu's Settings Editor item (the Settings submenu's first item) opens it too; the
#      submenu has no Open Settings item (the unit test `settings_submenu_starts_with_the_settings_editor` in crates/bongos/src/zed/app_menus.rs
#      asserts that).
#   3. A bongos://settings/emacs.macos_meta_key link focuses that row; an unknown path logs and shows
#      the "No setting named" line.
#   4. The Language Models section lists the providers, a seeded OpenAI-compatible one among them.
#   5. An API key is stored and reset through that provider's sub page (the link and Tab reach its
#      Configure button; the key field and Reset button are clicked); settings.json never holds it.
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
# An OpenAI-compatible provider seeded into settings.json; its id is the settings key, and so is its row.
COMPAT_ID="ScenarioCompat"
KEY_ROW="language_models.$COMPAT_ID"
# The bongos menu in the title bar (Linux title-bar menus).
MENU_X=18
MENU_Y=16
# The Settings Editor item of that menu once open.
ITEM_X=60
ITEM_Y=43
# The API key field of a provider sub page.
FIELD_X=400
FIELD_Y=143
# The Reset API Key button of a provider sub page.
RESET_X=1222
RESET_Y=123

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

log_count_re() { grep -cE -- "$1" "$LOG_FILE" 2>/dev/null || true; }
log_grew_re() { [ "$(log_count_re "$1")" -gt "$2" ]; }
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
cat >"$SETTINGS_FILE" <<JSON
{
  "language_models": {
    "openai_compatible": {
      "$COMPAT_ID": {
        "api_url": "http://127.0.0.1:9/v1?token=scenario-secret",
        "available_models": [{ "name": "scenario-model", "max_tokens": 4096 }]
      }
    }
  }
}
JSON
start_app
poll 60 "the start at login question" file_has "$LOG_FILE" 'start at login: asked'
wait_for_settled
act keys n
wait_for_settled
expect_log "settings editor: opened" "ctrl-, did not open the settings editor" keys ctrl+comma
shot ctrl-comma
frame_has_ui ctrl-comma || fail "ctrl-comma.png is blank"
file_has "$LOG_FILE" "settings editor: language models: " || fail "no language models line in the log"

step "139 menu: the bongos menu's Settings Editor item opens it"
# The editor logs "opened" on every open, also when it is already open, so the line the menu causes is
# a new one (expect_log counts the lines before and after).
#
# Close the editor first (ctrl+w), so the next "opened" line can only come from the menu item. The close
# is checked by the log count not growing and by a settled frame that is not blank.
opened_before=$(log_count_re "settings editor: opened")
keys ctrl+w
wait_for_settled
shot editor-closed
frame_has_ui editor-closed || fail "editor-closed.png is blank"
[ "$(log_count_re "settings editor: opened")" = "$opened_before" ] || fail "closing the editor logged an open"
xdo mousemove --window "$WIN" "$MENU_X" "$MENU_Y" click 1
wait_for_settled
shot menu-bongos
frame_has_ui menu-bongos || fail "menu-bongos.png is blank"
# The Linux title-bar menu lists the Settings submenu's items flat, Settings Editor first (see
# menu-bongos.png); click that item.
expect_log "settings editor: opened" "the menu's Settings Editor item did not open the editor" xdo mousemove --window "$WIN" "$ITEM_X" "$ITEM_Y" click 1
shot menu-settings-editor
frame_has_ui menu-settings-editor || fail "menu-settings-editor.png is blank"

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
case "$providers_line" in *OpenAI*"$COMPAT_ID"* | *"$COMPAT_ID"*OpenAI*) ;; *) fail "the providers line does not list OpenAI and $COMPAT_ID: $providers_line" ;; esac

step "139 api key: stored and reset through the sub page, never in settings.json"
# The stage reaches the sub page by link, Tab and Return, then uses xdo clicks on the key field and the
# Reset button. Clicking is a known gap: the OpenAI-compatible key field takes no Tab focus, and it should
# be reachable by keyboard. Switch this stage to keys once it is.
# The sandbox has no secret service, so the credentials store may fail there. The result line of either
# kind ("stored" or "could not store") proves the UI called store/delete with the right host, not that the
# keychain accepted the key. The key is never logged.
stored_pattern="credentials: .*store.* the API key for 127.0.0.1"
stored_before=$(log_count_re "$stored_pattern")
keys Tab
wait_for_settled
keys Return
wait_for_settled
shot key-subpage
# The key field of the sub page takes no focus from Tab, so it is clicked (coordinates from key-subpage.png).
xdo mousemove --window "$WIN" "$FIELD_X" "$FIELD_Y" click 1
wait_for_settled
shot key-field
type_text "$FAKE_KEY"
wait_for_settled
shot key-typed
keys Return
poll 60 "the credentials store to finish storing the key" log_grew_re "$stored_pattern" "$stored_before" ||
  fail "the API key was not stored (no credentials: stored / could not store line)"
! grep -qF "$FAKE_KEY" "$LOG_FILE" || fail "the log holds the API key"
! grep -qF "scenario-secret" "$LOG_FILE" || fail "the log holds the token of the API URL"
wait_for_settled
shot key-stored
[ ! -f "$SETTINGS_FILE" ] || ! grep -qF "$FAKE_KEY" "$SETTINGS_FILE" || fail "settings.json holds the API key: $(cat "$SETTINGS_FILE")"
key_not_in_files || fail "the API key is in a file under $CONFIG_DIR"
deleted_pattern="credentials: .*delete.* the API key for 127.0.0.1"
deleted_before=$(log_count_re "$deleted_pattern")
open_link "bongos://settings/$KEY_ROW"
wait_for_settled
keys Tab
wait_for_settled
keys Return
wait_for_settled
shot key-reset-focus
# The Reset API Key button, top right (coordinates from key-reset-focus.png).
xdo mousemove --window "$WIN" "$RESET_X" "$RESET_Y" click 1
poll 60 "the credentials store to finish deleting the key" log_grew_re "$deleted_pattern" "$deleted_before" ||
  fail "the API key was not reset (no credentials: deleted / could not delete line)"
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
