# Scenario for feature 79-hide-split-button. Sourced by script/bongos/smoke after the base flow (the
# app is quit), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the proxy and
# the helpers of lib.sh.
#
#   1. With the default settings the tab bar's buttons, split button included, are drawn.
#   2. Writing `"tab_bar": {"show_split_button": false}` to the user settings file removes the split
#      button with no restart.
#   3. With `show_tab_bar_buttons` false and `show_split_button` true the buttons stay hidden.
#   4. Restoring the settings brings the split button back.
#   5. With the button hidden again, the split key binding (ctrl-\) still makes two panes.
# The button is detected by the md5 of the top right corner of the window, where the tab bar's buttons
# are (the right pane's, once split); the panes are counted from the app log's `workspace: panes: N`
# lines. Every settings reload is waited for by polling the corner's hash, never by a fixed sleep.
# The scenario leaves the app quit.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 79-hide-split-button skipped under BONGOS_STOCK=1: the stock run has no such setting"
  return 0
fi

command -v import >/dev/null || { echo "bongos: ImageMagick is not installed; the scenario needs it" >&2; exit 1; }

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOG_FILE="$HOME/$BONGOS_LOG_PATH"

fail() {
  echo "bongos: $*" >&2
  exit 1
}

# The md5 of the top right corner of the app window: the tab bar and its buttons.
corner_hash() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  DISPLAY="$BONGOS_DISPLAY" import -window root -crop "150x80+$((X + WIDTH - 150))+${Y}" rgb:- | md5sum
}
corner_is() { [ "$(corner_hash)" = "$1" ]; }
corner_not() { [ "$(corner_hash)" != "$1" ]; }

# The pane count of the app's last `workspace: panes: N` log line; the first pane is made without one.
pane_count() {
  local n
  n=$({ grep -o 'workspace: panes: [0-9]*' "$LOG_FILE" || true; } | tail -n1 | grep -o '[0-9]*$' || true)
  echo "${n:-1}"
}
panes_are() { [ "$(pane_count)" = "$1" ]; }

# write_tab_bar <json object body>: the user settings file, replaced atomically.
write_tab_bar() {
  printf '{\n  "tab_bar": { %s }\n}\n' "$1" >"$SETTINGS_FILE.new"
  mv "$SETTINGS_FILE.new" "$SETTINGS_FILE"
}

step "79 start: default settings, the split button is drawn"
[ -z "${APP_PID:-}" ] || ! kill -0 "$APP_PID" 2>/dev/null || fail "the app is still running before the scenario"
fresh_home
seed_settings
launch "$RUN/project"
wait_for_window
poll 60 "a rendered frame" ui_rendered
# The first start asks "Start bongos at login?"; answer no.
poll 60 "the start at login question" file_has "$LOG_FILE" 'start at login: asked'
wait_for_settled
act keys n
act keys ctrl+p
act type_text Main.kt
keys Return
wait_for_title 'Main\.kt'
# Park the pointer over the editor, away from the tab bar, so no hover state is in the corner.
xdo mousemove --window "$WIN" 640 400
wait_for_settled
panes_are 1 || fail "expected one pane at start, the log says: $(pane_count)"
hash_shown=$(corner_hash)
shot split-shown
frame_has_ui split-shown || fail "split-shown.png is blank"

step "79 hidden: show_split_button false, no restart"
write_tab_bar '"show_split_button": false'
poll 30 "the split button to go" corner_not "$hash_shown"
wait_for_settled
hash_hidden=$(corner_hash)
shot split-hidden
frame_has_ui split-hidden || fail "split-hidden.png is blank"

step "79 buttons off: show_tab_bar_buttons false keeps the split button hidden"
write_tab_bar '"show_tab_bar_buttons": false, "show_split_button": true'
poll 30 "the buttons to go" corner_not "$hash_hidden"
wait_for_settled
hash_off=$(corner_hash)
[ "$hash_off" != "$hash_shown" ] || fail "the split button is drawn with show_tab_bar_buttons false"
shot buttons-off

step "79 restored: the split button comes back"
write_tab_bar ''
poll 30 "the split button to come back" corner_is "$hash_shown"

step "79 split key: two panes with the button hidden"
write_tab_bar '"show_split_button": false'
poll 30 "the split button to go again" corner_is "$hash_hidden"
act keys ctrl+backslash
poll 30 "two panes" panes_are 2
wait_for_settled
shot split-key
frame_has_ui split-key || fail "split-key.png is blank"
# The right pane's tab bar ends at the window's right edge: its buttons are gone as well.
corner_is "$hash_hidden" || fail "the split button is drawn in the right pane"
write_tab_bar ''
poll 30 "the split button to come back in the right pane" corner_is "$hash_shown"
quit_app
