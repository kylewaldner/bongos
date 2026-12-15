# Scenario for feature 74-settings-editor. Sourced by script/bongos/smoke after the base flow (the app
# is quit), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the proxy and the
# helpers of lib.sh.
#
#   1. The editor opens from the command palette (`settings: open editor`).
#   2. A dropdown (Minibuffer style), a switch (Debugger button) and a number (Diagnostics debounce)
#      are changed and applied with `settings: apply`, run from the editor's own page: settings.json
#      has all three, the header says "Applied", the status bar loses the debug button and
#      ctrl-shift-p opens the strip.
#   3. One change (the switch back on) is saved: the header says "Saved, not yet applied" and the app
#      is unchanged; applying it changes the app.
#   4. A reset key is saved: it is gone from settings.json and the file's comments remain.
#   5. A path typed into a path field is saved; Browse goes away with its note after it finds no portal.
#   6. With a staged change after that Save, the file is rewritten from outside: the header shows the
#      outside notice.
#   7. The header's Apply button applies; the proxy log and the app log show no request of the editor.
# The header's text is read from the app log (`settings editor: header: ...`), which the editor writes
# after every save, apply and outside change. Screenshots are taken only while no text field has focus.
# Every command runs from the editor's page, which keeps the keys of the workspace. The scenario
# leaves the app quit.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 74-settings-editor skipped under BONGOS_STOCK=1: the stock run has no settings editor"
  return 0
fi

command -v import >/dev/null || { echo "bongos: ImageMagick is not installed; the scenario needs it" >&2; exit 1; }

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOG_FILE="$HOME/$BONGOS_LOG_PATH"
STRIP_ROWS=40
# After `settings: open general` (the General section at the top of the page): the Minibuffer style
# dropdown and its two choices, and the first Repositories row's Add button.
STYLE_DROPDOWN_X=47
STYLE_DROPDOWN_Y=349
STYLE_MODAL_X=98
STYLE_MODAL_Y=377
STYLE_CHOICE_X=110
STYLE_CHOICE_Y=405
ADD_X=29
ADD_Y=467
# The first repository's Path field and Browse button after Add.
PATH_X=100
PATH_Y=538
BROWSE_X=45
BROWSE_Y=560
# The same page scrolled down by SCROLL_BATCHES batches of 15 wheel clicks: the Debugger button
# switch, its reset button once the file holds a value for it, and the Diagnostics debounce field.
SCROLL_BATCHES=2
BUTTON_X=33
BUTTON_Y=302
RESET_X=99
RESET_Y=302
DEBOUNCE_X=60
DEBOUNCE_Y=578
# The header's Apply button with the page at its top, in the fourth start, whose UI font is 16
# after the third start's outside edit.
APPLY_X=98
APPLY_Y=151

fail() {
  echo "bongos: $*" >&2
  exit 1
}

proxy_lines() { wc -l <"$RUN/proxy.log"; }
blocked_lines() { { grep -c 'bongos_net: blocked' "$LOG_FILE" 2>/dev/null || true; } | head -n1; }

click_window() { xdo mousemove --window "$WIN" "$1" "$2" click 1; }

# The requests and blocked requests of a phase, counted from where its start-up settled.
phase_quiet_start() {
  PROXY_PREV=-1
  poll 60 "the proxy log to stop growing" proxy_quiet
  proxy_mark=$(proxy_lines)
  blocked_mark=$(blocked_lines)
}
phase_quiet_end() {
  [ "$(proxy_lines)" = "$proxy_mark" ] || fail "the editor made a request: $(tail -n +$((proxy_mark + 1)) "$RUN/proxy.log")"
  [ "$(blocked_lines)" = "$blocked_mark" ] || fail "the editor made a blocked request: $(grep 'bongos_net: blocked' "$LOG_FILE")"
}

# The md5 of the bottom STRIP_ROWS rows of the app window, where the minibuffer strip opens, and of
# the bottom left corner of the window, where the status bar and its debug button are (the bar sits
# higher once the minibuffer style reserves its strip).
bottom_hash() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  DISPLAY="$BONGOS_DISPLAY" import -window root \
    -crop "${WIDTH}x${STRIP_ROWS}+${X}+$((Y + HEIGHT - STRIP_ROWS))" rgb:- | md5sum
}
debug_button_hash() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  DISPLAY="$BONGOS_DISPLAY" import -window root -crop "120x60+$((X + 70))+$((Y + HEIGHT - 62))" rgb:- | md5sum
}
debug_button_changed() { [ "$(debug_button_hash)" != "$button_gone" ]; }
button_key_gone() { ! grep -qF '"button"' "$SETTINGS_FILE"; }

# The lines of the app log after LOG_MARK, which an action sets before it runs.
LOG_MARK=0
mark_log() { LOG_MARK=$(wc -l <"$LOG_FILE"); }
header_line_new() { tail -n +$((LOG_MARK + 1)) "$LOG_FILE" | grep -qE "settings editor: header: .*$1"; }
header_says() { poll 30 "the header log line to match $1" header_line_new "$1"; }

PROXY_PREV=-1
proxy_quiet() {
  local now
  now=$(proxy_lines)
  if [ "$now" = "$PROXY_PREV" ]; then
    return 0
  fi
  PROXY_PREV=$now
  sleep 1
  return 1
}

# run_command <text>: a palette command, run from the page that has the focus. The palette is a modal
# until the minibuffer style is applied, then the strip; both take typed text and Return.
run_command() {
  mark_log
  act keys ctrl+shift+p
  act type_text "$1"
  # The palette or the strip closing changes the screen; waiting for that keeps a check below from
  # reading the screen before the key was handled.
  act keys Return
}

# open_page <command>: `settings: open editor` (the page at its top) or `settings: open general`
# (the General section at the top), from the palette; the clicks below depend on where it puts them.
open_page() {
  act keys ctrl+shift+p
  act type_text "$1"
  LAST_SCREEN=$(screen_hash)
  keys Return
  poll 60 "the settings editor's page" screen_changed
  wait_for_settled
}

# scroll_down: from the General section to the Debugger and Diagnostics rows. The page measures a
# row only when it comes near the view, and a scroll step that jumps past rows not yet measured
# lands elsewhere, so the clicks are spaced out to let each one draw (in batches: xdo stops a
# command after 15 s).
scroll_down() {
  local i
  for i in $(seq "$SCROLL_BATCHES"); do
    xdo mousemove --window "$WIN" 700 400 click --repeat 15 --delay 200 5
  done
  wait_for_settled
}

# type_number <text>: the Diagnostics debounce field, then a click on the empty part of the page so
# the field gives up the focus.
type_number() {
  act click_window "$DEBOUNCE_X" "$DEBOUNCE_Y"
  act type_text "$1"
  act click_window 900 300
}

# start_app: launch and wait for a drawn window and a quiet proxy.
start_app() {
  launch
  wait_for_window
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

step "First start: dropdown, switch and number staged and applied from the page"
[ -z "${APP_PID:-}" ] || ! kill -0 "$APP_PID" 2>/dev/null || fail "the app is still running before the scenario"
fresh_home
seed_settings
start_app
# The first start asks "Start bongos at login?"; answer no.
poll 60 "the start at login question" file_has "$LOG_FILE" 'start at login: asked'
wait_for_settled
act keys n
phase_quiet_start
open_page "settings: open general"
shot general
frame_has_ui general || fail "general.png is blank"
button_before=$(debug_button_hash)
act click_window "$STYLE_DROPDOWN_X" "$STYLE_DROPDOWN_Y"
act click_window "$STYLE_CHOICE_X" "$STYLE_CHOICE_Y"
scroll_down
shot scrolled
# The switch starts off while the file does not set it, so the first click stages true and the
# second false.
act click_window "$BUTTON_X" "$BUTTON_Y"
act click_window "$BUTTON_X" "$BUTTON_Y"
type_number 75
shot staged
frame_has_ui staged || fail "staged.png is blank"
grep -qE 'debounce|"button"|"style"' "$SETTINGS_FILE" && fail "a change was written before Save or Apply: $(cat "$SETTINGS_FILE")"
run_command "settings: apply"
poll 30 "settings.json to have the debounce" file_has "$SETTINGS_FILE" '"debounce_ms": 75'
for want in '"style": "minibuffer"' '"button": false' '"debounce_ms": 75'; do
  grep -qF "$want" "$SETTINGS_FILE" || fail "settings.json lacks $want after Apply: $(cat "$SETTINGS_FILE")"
done
header_says 'Applied'
wait_for_settled
[ "$(debug_button_hash)" != "$button_before" ] || fail "the debug button is still in the status bar after Apply"
strip_before=$(bottom_hash)
act keys ctrl+shift+p
[ "$(bottom_hash)" != "$strip_before" ] || fail "ctrl-shift-p did not open the minibuffer strip after Apply"
shot strip-open
keys Escape
wait_for_settled
phase_quiet_end
quit_app

# ---------------------------------------------------------------------------------------------
step "Second start: Save holds a change, Apply loads it; a reset key"
start_app
phase_quiet_start
open_page "settings: open general"
scroll_down
button_gone=$(debug_button_hash)
act click_window "$BUTTON_X" "$BUTTON_Y"
run_command "settings: save"
header_says 'Saved, not yet applied'
grep -qF '"button": true' "$SETTINGS_FILE" || fail "settings.json lacks the saved button after Save: $(cat "$SETTINGS_FILE")"
[ "$(debug_button_hash)" = "$button_gone" ] || fail "the app changed on Save, before Apply"
run_command "settings: apply"
header_says 'Applied'
poll 30 "the debug button to come back" debug_button_changed
shot saved-applied
frame_has_ui saved-applied || fail "saved-applied.png is blank"
# A reset: the debugger button goes back to its default, Save writes it, and the file keeps its comments.
act click_window "$RESET_X" "$RESET_Y"
run_command "settings: save"
poll 30 "the button key to leave settings.json" button_key_gone
grep -qF '// bongos settings' "$SETTINGS_FILE" || fail "the comments of settings.json are gone after Save: $(cat "$SETTINGS_FILE")"
grep -qF '"debounce_ms": 75' "$SETTINGS_FILE" || fail "settings.json lost the debounce key: $(cat "$SETTINGS_FILE")"
phase_quiet_end
quit_app

# ---------------------------------------------------------------------------------------------
step "Third start: a typed path, and the file rewritten from outside"
start_app
phase_quiet_start
open_page "settings: open general"
act click_window "$ADD_X" "$ADD_Y"
act click_window "$PATH_X" "$PATH_Y"
act type_text "$RUN/typed-repo"
act click_window 900 300
shot path-typed
frame_has_ui path-typed || fail "path-typed.png is blank"
act click_window "$BROWSE_X" "$BROWSE_Y"
poll 30 "the Browse button to go" file_has "$LOG_FILE" 'path row: Browse absent'
wait_for_settled
shot path-no-browse
frame_has_ui path-no-browse || fail "path-no-browse.png is blank"
grep -qF "$RUN/typed-repo" "$SETTINGS_FILE" && fail "the typed path was written before Save: $(cat "$SETTINGS_FILE")"
run_command "settings: save"
poll 30 "settings.json to have the typed path" file_has "$SETTINGS_FILE" "$RUN/typed-repo"
# A staged change after the Save, then the file rewritten from outside: the editor's own atomic
# write must not have cost the settings file its watch.
act click_window "$STYLE_DROPDOWN_X" "$STYLE_DROPDOWN_Y"
act click_window "$STYLE_MODAL_X" "$STYLE_MODAL_Y"
mark_log
sed -i 's/"ui_font_size": 14/"ui_font_size": 16/' "$SETTINGS_FILE"
grep -qF '"ui_font_size": 16' "$SETTINGS_FILE" || fail "could not rewrite $SETTINGS_FILE"
header_says 'The settings file changed outside the editor'
shot outside-notice
phase_quiet_end
quit_app

# ---------------------------------------------------------------------------------------------
step "Fourth start: the editor from the palette, its Apply button"
start_app
phase_quiet_start
open_page "settings: open editor"
shot editor-open
frame_has_ui editor-open || fail "editor-open.png is blank"
mark_log
# With nothing staged the page may look the same after Apply; the header's log line says it ran.
click_window "$APPLY_X" "$APPLY_Y"
header_says 'Applied'
phase_quiet_end
quit_app
assert_no_zed_hosts
assert_no_marketplace_host
assert_no_manifest_host
