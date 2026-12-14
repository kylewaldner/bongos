# Scenario for feature 74-settings-editor. Sourced by script/bongos/smoke after the base flow (the app
# is quit), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the proxy and the
# helpers of lib.sh.
#
#   1. The editor opens from the command palette (`settings: open editor`).
#   2. A dropdown (Minibuffer style), a switch (Debugger button) and a number (Diagnostics debounce)
#      are changed and applied with the Apply button: settings.json has all three, the header says
#      "Applied", the status bar loses the debug button and ctrl-shift-p opens the strip.
#   3. One change (the switch back on) is saved: the header says "Saved, not yet applied" and the app
#      is unchanged; applying it changes the app.
#   4. A reset key is saved: it is gone from settings.json and the file's comments remain.
#   5. A path typed into a path field is saved; Browse goes away with its note after it finds no portal.
#   6. With a staged change, the file is rewritten from outside: the header shows the outside notice.
#   7. The proxy log and the app log show no request of the editor.
# The header's text is read from the app log (`settings editor: header: ...`), which the editor writes
# after every save, apply and outside change. Screenshots are taken only while no text field has focus.
# The scenario leaves the app quit.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 74-settings-editor skipped under BONGOS_STOCK=1: the stock run has no settings editor"
  return 0
fi

command -v import >/dev/null || { echo "bongos: ImageMagick is not installed; the scenario needs it" >&2; exit 1; }

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOG_FILE="$HOME/$BONGOS_LOG_PATH"
STRIP_ROWS=40
# The tabs of the pane: the scratch buffer's, then the editor's.
OTHER_TAB_X=105
OTHER_TAB_Y=48
SETTINGS_TAB_X=204
SETTINGS_TAB_Y=48
# After `settings: open general`: the Minibuffer style dropdown and its second choice; the first
# Repositories row's Add button.
STYLE_DROPDOWN_X=47
STYLE_DROPDOWN_Y=265
STYLE_CHOICE_X=110
STYLE_CHOICE_Y=321
ADD_X=29
ADD_Y=384
# The same view scrolled down by SCROLL_CLICKS wheel clicks: the Debugger button switch and the
# Diagnostics debounce number field.
SCROLL_CLICKS=60
BUTTON_X=33
BUTTON_Y=461
DEBOUNCE_X=60
DEBOUNCE_Y=730
# The first repository's Path field and Browse button after Add, and the Modal choice of the style menu.
PATH_X=100
PATH_Y=454
BROWSE_X=46
BROWSE_Y=476
STYLE_MODAL_X=97
STYLE_MODAL_Y=293
TAB_CLOSE_X=238
# The reset button of the Debugger button row, once the file holds a value for it.
RESET_X=99
RESET_Y=461
# The header buttons with the page scrolled to the top.
APPLY_X=81
APPLY_Y=137

fail() {
  echo "bongos: $*" >&2
  exit 1
}

proxy_lines() { wc -l <"$RUN/proxy.log"; }
blocked_lines() { { grep -c 'bongos_net: blocked' "$LOG_FILE" 2>/dev/null || true; } | head -n1; }

click_window() { xdo mousemove --window "$WIN" "$1" "$2" click 1; }

# slow_act <command...>: act for the settings editor page. Drawing all its rows takes several
# seconds a frame in a debug build, and the first frame after it opens takes about a minute, so an
# input shows on the screen late; the screen looks settled while that frame is still being drawn.
slow_act() {
  LAST_SCREEN=$(screen_hash)
  "$@"
  poll 200 "the screen to change after: $*" screen_changed
  wait_for_settled
}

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

# After an input that may not change the screen at once: give the page time to draw it.
slow_wait() {
  sleep "${1:-30}"
  wait_for_settled
}

# wheel <button 4|5> <clicks>: scroll the page (5 is down).
wheel() { xdo mousemove --window "$WIN" 700 400 click --repeat "$2" --delay 60 "$1"; }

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

# run_command <text>: run a command of the palette from the scratch tab, which draws fast. The
# palette is a modal until the style is changed, then the strip; both take typed text and Return.
run_command() {
  mark_log
  click_window "$OTHER_TAB_X" "$OTHER_TAB_Y"
  slow_wait 25
  act keys ctrl+shift+p
  act type_text "$1"
  keys Return
  sleep 2
  wait_for_settled
}

# The tab bar where the editor's tab opens: blank until the editor's page is open. The page's first
# frame takes minutes and the screen shows nothing new until it is drawn, so this is what is waited on.
tab_hash() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  DISPLAY="$BONGOS_DISPLAY" import -window root -crop "80x24+$((X + 170))+$((Y + 38))" rgb:- | md5sum
}
tab_is_blank() { [ "$(tab_hash)" = "$TAB_BLANK" ]; }
# While the palette is up the whole window is dimmed, so the region differs from both blank and open.
tab_is_open() {
  local now
  now=$(tab_hash)
  [ "$now" != "$TAB_BLANK" ] && [ "$now" != "$TAB_DIM" ]
}
wait_tab_open() { poll 400 "the settings editor's tab and page" tab_is_open; slow_wait 20; }

# command_until <text> <check...>: run_command, retrying twice, until the check succeeds. A key typed
# while the page is still drawing can be lost, and the commands are safe to run again.
command_until() {
  local text=$1 attempt
  shift
  for attempt in 1 2 3; do
    run_command "$text"
    if poll 90 "the effect of $text" "$@"; then
      return 0
    fi
  done
  fail "$text had no effect after three tries"
}

# The debug button differs from what button_gone holds.
debug_button_changed() { [ "$(debug_button_hash)" != "$button_gone" ]; }

button_key_gone() { ! grep -qF '"button"' "$SETTINGS_FILE"; }

# header_says <pattern>: waits for a header line in the app log that matches.
header_says() {
  poll 120 "the header log line to match $1" header_line_new "$1"
}
# The lines of the app log after LOG_MARK, which an action sets before it runs.
LOG_MARK=0
mark_log() { LOG_MARK=$(wc -l <"$LOG_FILE"); }
header_line_new() { tail -n +$((LOG_MARK + 1)) "$LOG_FILE" | grep -qE "settings editor: header: .*$1"; }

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

# ---------------------------------------------------------------------------------------------
# open_general: the editor on its General section, straight from the palette (the first draw puts
# the section at a fixed place; the clicks below depend on it).
open_general() {
  act keys ctrl+shift+p
  act type_text "settings: open general"
  TAB_DIM=$(tab_hash)
  keys Return
  wait_tab_open
  slow_wait 30
}

# scroll_down: from the General section to the Debugger and Diagnostics rows, a screen at a time.
scroll_down() {
  local i
  for i in 1 2 3 4; do
    slow_act wheel 5 15
    slow_wait 20
  done
}

# click_button: the Debugger button switch. It starts off in the editor while the file does not set
# it, so the first click stages true; two clicks stage false.
click_button() {
  slow_act click_window "$BUTTON_X" "$BUTTON_Y"
  slow_wait 20
}

# type_number <text>: the Diagnostics debounce field. The click focuses it a frame later, so the
# typing waits for the cursor to show.
type_number() {
  slow_act click_window "$DEBOUNCE_X" "$DEBOUNCE_Y"
  slow_wait 10
  slow_act type_text "$1"
  slow_wait 20
  # Leave the field: a click on the empty part of the page.
  slow_act click_window 900 300
  slow_wait 10
}

# start_app: launch and wait for a drawn window and a quiet proxy.
start_app() {
  launch
  wait_for_window
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

step "First start: dropdown, switch and number staged, the editor reopened from the palette, Apply"
[ -z "${APP_PID:-}" ] || ! kill -0 "$APP_PID" 2>/dev/null || fail "the app is still running before the scenario"
fresh_home
seed_settings
start_app
# The first start asks "Start bongos at login?"; answer no.
poll 60 "the start at login question" file_has "$LOG_FILE" 'start at login: asked'
wait_for_settled
act keys n
wait_for_settled
TAB_BLANK=$(tab_hash)
phase_quiet_start
open_general
shot general
frame_has_ui general || fail "general.png is blank"
button_before=$(debug_button_hash)
slow_act click_window "$STYLE_DROPDOWN_X" "$STYLE_DROPDOWN_Y"
slow_wait 20
slow_act click_window "$STYLE_CHOICE_X" "$STYLE_CHOICE_Y"
slow_wait 20
scroll_down
click_button
click_button
type_number 75
shot staged
frame_has_ui staged || fail "staged.png is blank"
grep -qE 'debounce|"button"|"style"' "$SETTINGS_FILE" && fail "a change was written before Save or Apply: $(cat "$SETTINGS_FILE")"
# Apply with its command, which the header's Apply button runs (the button itself is clicked in the
# last phase: the page's scroll position cannot be steered back to the header from here).
command_until "settings: apply" file_has "$SETTINGS_FILE" '"debounce_ms": 75'
for want in '"style": "minibuffer"' '"button": false' '"debounce_ms": 75'; do
  grep -qF "$want" "$SETTINGS_FILE" || fail "settings.json lacks $want after Apply: $(cat "$SETTINGS_FILE")"
done
header_says 'Applied'
slow_wait 30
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
open_general
scroll_down
button_gone=$(debug_button_hash)
click_button
command_until "settings: save" header_line_new 'Saved, not yet applied'
grep -qF '"button": true' "$SETTINGS_FILE" || fail "settings.json lacks the saved button after Save: $(cat "$SETTINGS_FILE")"
[ "$(debug_button_hash)" = "$button_gone" ] || fail "the app changed on Save, before Apply"
command_until "settings: apply" header_line_new 'Applied'
poll 120 "the debug button to come back" debug_button_changed
slow_act click_window "$SETTINGS_TAB_X" "$SETTINGS_TAB_Y"
slow_wait 30
shot saved-applied
frame_has_ui saved-applied || fail "saved-applied.png is blank"
# A reset: the debugger button goes back to its default, Save writes it, and the file keeps its comments.
slow_act click_window "$RESET_X" "$RESET_Y"
slow_wait 20
command_until "settings: save" button_key_gone
grep -qF '// bongos settings' "$SETTINGS_FILE" || fail "the comments of settings.json are gone after Save: $(cat "$SETTINGS_FILE")"
grep -qF '"debounce_ms": 75' "$SETTINGS_FILE" || fail "settings.json lost the debounce key: $(cat "$SETTINGS_FILE")"
phase_quiet_end
quit_app

# ---------------------------------------------------------------------------------------------
step "Third start: a typed path, and the file rewritten from outside"
start_app
phase_quiet_start
open_general
slow_act click_window "$ADD_X" "$ADD_Y"
slow_wait 20
slow_act click_window "$PATH_X" "$PATH_Y"
slow_wait 10
slow_act type_text "$RUN/typed-repo"
slow_wait 20
slow_act click_window 900 300
slow_wait 10
shot path-typed
frame_has_ui path-typed || fail "path-typed.png is blank"
slow_act click_window "$BROWSE_X" "$BROWSE_Y"
slow_wait 30
poll 60 "the Browse button to go" file_has "$LOG_FILE" 'path row: Browse absent'
shot path-no-browse
frame_has_ui path-no-browse || fail "path-no-browse.png is blank"
command_until "settings: save" file_has "$SETTINGS_FILE" "$RUN/typed-repo"
# A staged change, then the file rewritten from outside.
slow_act click_window "$SETTINGS_TAB_X" "$SETTINGS_TAB_Y"
slow_wait 30
slow_act click_window "$STYLE_DROPDOWN_X" "$STYLE_DROPDOWN_Y"
slow_wait 20
slow_act click_window "$STYLE_MODAL_X" "$STYLE_MODAL_Y"
slow_wait 20
mark_log
sed -i 's/"ui_font_size": 14/"ui_font_size": 16/' "$SETTINGS_FILE"
header_says 'The settings file changed outside the editor'
phase_quiet_end
slow_act click_window "$OTHER_TAB_X" "$OTHER_TAB_Y"
quit_app

# ---------------------------------------------------------------------------------------------
step "Fourth start: the editor from the palette, its Apply button"
start_app
TAB_BLANK=$(tab_hash)
phase_quiet_start
act keys ctrl+shift+p
act type_text "settings: open editor"
TAB_DIM=$(tab_hash)
keys Return
wait_tab_open
shot editor-open
frame_has_ui editor-open || fail "editor-open.png is blank"
mark_log
slow_act click_window "$APPLY_X" "$APPLY_Y"
header_says 'Applied'
phase_quiet_end
slow_act click_window "$OTHER_TAB_X" "$OTHER_TAB_Y"
quit_app
assert_no_zed_hosts
assert_no_marketplace_host
assert_no_manifest_host
