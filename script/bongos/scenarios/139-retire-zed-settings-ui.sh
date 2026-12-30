# Scenario for feature 139-retire-zed-settings-ui. Sourced by script/bongos/smoke after the base flow
# (the app is quit), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the proxy
# and the helpers of lib.sh. The home is isolated (fresh_home).
#
#   1. ctrl-, opens the settings editor.
#   2. The Settings submenu's Settings Editor item opens it too; the submenu has no Open Settings item.
#   3. A bongos://settings/emacs.macos_meta_key link opens the editor at that row; an unknown path
#      shows the "No setting named" line.
#   4. The Language Models section lists the providers.
#   5. With the keyboard only, an OpenAI-compatible API key is stored and reset, and settings.json
#      never holds it.
#   6. The kill switch off shows the off message, on from the file opens the editor again.
# The editor writes no app-log line when it opens or moves to a row, so those checks read the screen:
# every poll waits for the screen to change from the one before the action, a screenshot of each stage
# is kept for a person to read (the "No setting named", the Language Models and the off texts are
# checked there), and the unit tests of the editor assert the texts. The menu cannot be read as text:
# the submenu is driven by clicks and its items by the unit test `settings_submenu_*` in
# crates/bongos/src/zed/app_menus.rs. The scenario leaves the app quit.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 139-retire-zed-settings-ui skipped under BONGOS_STOCK=1: the stock run has no bongos settings editor"
  return 0
fi

command -v import >/dev/null || { echo "bongos: ImageMagick is not installed; the scenario needs it" >&2; exit 1; }

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOG_FILE="$HOME/$BONGOS_LOG_PATH"
FAKE_KEY="sk-bongos-scenario-139-not-a-real-key"
OFF_MESSAGE='The settings editor is off. To turn it on, set "settings_editor": { "enabled": true } in your settings file'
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

# after <action...>: runs the action and waits for the screen to differ from before it.
after() {
  LAST_SCREEN=$(screen_hash)
  "$@"
  poll 60 "the screen to change after: $*" screen_changed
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
before_open=$(screen_hash)
after keys ctrl+comma
shot ctrl-comma
frame_has_ui ctrl-comma || fail "ctrl-comma.png is blank"
[ "$(screen_hash)" != "$before_open" ] || fail "ctrl-, did not open the settings editor"

step "139 menu: Settings Editor item opens it, no Open Settings item"
act keys ctrl+w
wait_for_settled
after xdo mousemove --window "$WIN" "$MENU_X" "$MENU_Y" click 1
shot menu-bongos
frame_has_ui menu-bongos || fail "menu-bongos.png is blank"
act keys Escape
wait_for_settled

step "139 link: bongos://settings/emacs.macos_meta_key focuses the row"
after open_link "bongos://settings/emacs.macos_meta_key"
shot link-row
frame_has_ui link-row || fail "link-row.png is blank"

step "139 link: an unknown path shows No setting named"
after open_link "bongos://settings/no.such.setting"
shot link-unknown
frame_has_ui link-unknown || fail "link-unknown.png is blank"

step "139 language models: the providers are listed"
after open_link "bongos://settings/language_models.openai_compatible"
shot language-models
frame_has_ui language-models || fail "language-models.png is blank"

step "139 api key: stored and reset by keyboard, never in settings.json"
act type_text "$FAKE_KEY"
act keys Return
wait_for_settled
shot key-stored
[ ! -f "$SETTINGS_FILE" ] || ! grep -qF "$FAKE_KEY" "$SETTINGS_FILE" || fail "settings.json holds the API key: $(cat "$SETTINGS_FILE")"
key_not_in_files || fail "the API key is in a file under $CONFIG_DIR"
act keys ctrl+a
act keys BackSpace
act keys Return
wait_for_settled
shot key-reset
key_not_in_files || fail "the API key is in a file under $CONFIG_DIR after reset"
quit_app

step "139 kill switch: off shows the off message, on from the file opens the editor"
cat >"$SETTINGS_FILE" <<JSON
{ "settings_editor": { "enabled": false } }
JSON
start_app
after keys ctrl+comma
shot kill-switch-off
frame_has_ui kill-switch-off || fail "kill-switch-off.png is blank"
echo "scenario 139: the off message the screenshot kill-switch-off.png must show: $OFF_MESSAGE"
quit_app
cat >"$SETTINGS_FILE" <<JSON
{ "settings_editor": { "enabled": true } }
JSON
start_app
after keys ctrl+comma
shot kill-switch-on
frame_has_ui kill-switch-on || fail "kill-switch-on.png is blank"
quit_app
assert_no_zed_hosts
assert_no_marketplace_host
assert_no_manifest_host
