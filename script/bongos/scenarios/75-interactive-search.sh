# Scenario for feature 75-interactive-search. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY,
# the proxy and the helpers of lib.sh.
#
# Emacs is the default base keymap, so the scenario drops the base flow's VSCode pin from
# global_settings.json, as 10 does. Main.kt is rewritten to four lines before launch. Every check but
# the pictures reads the saved file: a `#` typed at the cursor shows where a search left it. The search
# bar is in the toolbar rows at the top of the pane, the bare Emacs search is in the strip at the
# bottom, so each shows as a change of its rows of the window.
#   a. The default style is interactive. C-s opens the search bar (search-bar.png); `fun` then Enter
#      steps to the second match; Escape closes the bar and the cursor sits at that match. C-M-s over
#      the open bar keeps one bar and turns regexp mode on (`f.n` finds `fun`). M-% with `fun`
#      selected opens the replace row; `fn` and C-Enter replace both, and one C-/ restores both.
#   b. The closed toolbar has no search button: it reads the same before any search and after the bar
#      is closed again, and differs while the bar is open.
#   c. With "search.style": "emacs" written to the settings file, C-s opens the strip at the bottom
#      (search-strip.png), `fun` RET leaves the cursor after the first match, and C-s `fun` C-g puts
#      the cursor back where it was.
# The scenario leaves the app quit and restores Main.kt and global_settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 75-interactive-search skipped under BONGOS_STOCK=1: the stock run has no search bar"
  return 0
fi

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
GLOBAL_FILE="$CONFIG_DIR/global_settings.json"
MAIN="$RUN/project/Main.kt"
STRIP_ROWS=40
# The rows of the window that hold the pane's toolbar (breadcrumbs) and the search bar under it,
# counted from the top.
TOP_FROM=${TOP_FROM:-62}
TOP_ROWS=${TOP_ROWS:-72}
ORIGINAL='fun main() {\n    println("hello")\n}\nfun other() {}'

command -v import >/dev/null || { echo "bongos: ImageMagick is not installed; the scenario needs it" >&2; exit 1; }

fail() {
  echo "bongos: $*" >&2
  exit 1
}

# crop_hash <from row> <rows>: the md5 of the rows of the app window, counted from its top.
crop_hash() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  DISPLAY="$BONGOS_DISPLAY" import -window root -crop "${WIDTH}x$2+${X}+$((Y + $1))" rgb:- | md5sum
}

top_hash() { crop_hash "$TOP_FROM" "$TOP_ROWS"; }

# The bottom STRIP_ROWS rows of the window, where the strip and the status bar are.
bottom_hash() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  DISPLAY="$BONGOS_DISPLAY" import -window root \
    -crop "${WIDTH}x${STRIP_ROWS}+${X}+$((Y + HEIGHT - STRIP_ROWS))" rgb:- | md5sum
}

# crop_png <name>: the toolbar rows as a picture, for the reader of the run.
crop_png() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  DISPLAY="$BONGOS_DISPLAY" import -window root -crop "${WIDTH}x${TOP_ROWS}+${X}+$((Y + TOP_FROM))" "$RUN/$1.png"
}

file_is() { [ "$(cat "$MAIN")" = "$(printf "$1")" ]; }

# save_expects <expected text>: save and expect the file.
save_expects() {
  keys ctrl+x ctrl+s
  poll 30 "Main.kt to read $1" file_is "$1" || fail "Main.kt is $(od -c "$MAIN" | head -n8)"
}

# mark_and_save <expected text>: type a `#` at the cursor, save, and expect the file.
mark_and_save() {
  type_text '#'
  save_expects "$1"
}

# restore: one undo puts the typed `#` back, and the file reads as it did.
restore() {
  keys ctrl+slash
  save_expects "$ORIGINAL"
}

top_is() { [ "$(top_hash)" = "$1" ]; }
top_differs() { [ "$(top_hash)" != "$1" ]; }
bottom_differs() { [ "$(bottom_hash)" != "$1" ]; }

# ---------------------------------------------------------------------------------------------
step "Interactive search: the search bar, the Emacs strip behind a setting"
mkdir -p "$RUN/config-backup"
cp "$GLOBAL_FILE" "$RUN/config-backup/global-75.json"
cp "$MAIN" "$RUN/config-backup/Main-75.kt"
grep -v '"base_keymap"' "$RUN/config-backup/global-75.json" >"$GLOBAL_FILE"
# The default minibuffer style is modal; the Emacs strip is tested in the strip, so pin that style.
# The search style stays at its default for stages a and b.
sed -i '1s/^{$/{\n  "minibuffer": { "style": "minibuffer" },/' "$GLOBAL_FILE"
grep -q '"style": "minibuffer"' "$GLOBAL_FILE" || {
  echo "smoke: the strip style pin is missing from $GLOBAL_FILE (its first line is not a bare {)" >&2
  exit 1
}
printf "$ORIGINAL\n" >"$MAIN"

launch
wait_for_window
wait_for_title 'Main\.kt'
poll 60 "a rendered frame" ui_rendered
wait_for_settled

keys ctrl+Home
wait_for_settled
CLOSED=$(top_hash)
crop_png search-closed

# a1. C-s opens the search bar at the top; `fun` and Enter step to the second match.
act keys ctrl+s
poll 30 "the search bar to show in the toolbar rows" top_differs "$CLOSED"
OPEN=$(top_hash)
type_text fun
wait_for_settled
shot search-bar
say "smoke: screenshot $RUN/search-bar.png"
crop_png search-bar-rows
keys Return
wait_for_settled
BAR_NOW=$(top_hash)
keys Escape
poll 30 "the search bar to close" top_differs "$BAR_NOW"
mark_and_save 'fun main() {\n    println("hello")\n}\nfun# other() {}'
restore

# a2. C-M-s over the open bar keeps one bar and turns regexp mode on.
keys ctrl+Home
wait_for_settled
act keys ctrl+s
poll 30 "the search bar to open again" top_differs "$CLOSED"
PLAIN=$(top_hash)
act keys ctrl+alt+s
poll 30 "regexp mode to show in the bar" top_differs "$PLAIN"
REGEXP_BAR=$(top_hash)
# A second C-M-s finds the bar open in regexp mode and changes nothing: no second bar.
keys ctrl+alt+s
wait_for_settled
top_is "$REGEXP_BAR" || fail "a second C-M-s changed the bar"
crop_png search-regexp-rows
type_text 'f.n'
wait_for_settled
keys Return
wait_for_settled
BAR_NOW=$(top_hash)
keys Escape
poll 30 "the search bar to close" top_differs "$BAR_NOW"
mark_and_save 'fun main() {\n    println("hello")\n}\nfun# other() {}'
restore

# a3. M-% with `fun` selected opens the replace row; `fn` and C-Enter replace every match.
keys ctrl+Home
wait_for_settled
keys shift+Right shift+Right shift+Right
wait_for_settled
act keys alt+percent
poll 30 "the replace row to show" top_differs "$PLAIN"
shot search-replace
say "smoke: screenshot $RUN/search-replace.png"
type_text fn
wait_for_settled
keys ctrl+Return
wait_for_settled
keys Escape
save_expects 'fn main() {\n    println("hello")\n}\nfn other() {}'
keys ctrl+slash
save_expects "$ORIGINAL"

# b. The closed toolbar has no search button: it reads as it did before the bar opened.
keys ctrl+Home
wait_for_settled
top_is "$CLOSED" || fail "the toolbar rows differ after the bar closed: a search button was left"
[ "$OPEN" != "$CLOSED" ] || fail "the toolbar rows did not change while the bar was open"
say "smoke: the closed toolbar rows match the capture from before any search"

# c. "search.style": "emacs" gives the bare search in the strip.
sed -i '1s/^{$/{\n  "search": { "style": "emacs" },/' "$GLOBAL_FILE"
grep -q '"search": { "style": "emacs" }' "$GLOBAL_FILE" || fail "the emacs pin is missing from $GLOBAL_FILE"
keys ctrl+Home
wait_for_settled
CLOSED_BOTTOM=$(bottom_hash)
# The settings file is read by the running app: the first C-s that opens the strip shows the new
# style. A C-s that still opened the bar is closed again and retried.
open_strip() {
  keys ctrl+s
  if poll 5 "the strip to open" bottom_differs "$CLOSED_BOTTOM"; then
    return 0
  fi
  keys Escape
  return 1
}
poll 40 "C-s to open the strip" open_strip
type_text fun
wait_for_settled
STRIP_OPEN=$(bottom_hash)
shot search-strip
say "smoke: screenshot $RUN/search-strip.png"
keys Return
poll 30 "the strip to close" bottom_differs "$STRIP_OPEN"
mark_and_save 'fun# main() {\n    println("hello")\n}\nfun other() {}'
restore

keys ctrl+Home
wait_for_settled
poll 40 "C-s to open the strip" open_strip
type_text fun
wait_for_settled
STRIP_OPEN=$(bottom_hash)
keys ctrl+g
poll 30 "the strip to close" bottom_differs "$STRIP_OPEN"
mark_and_save '#fun main() {\n    println("hello")\n}\nfun other() {}'

quit_app
cp "$RUN/config-backup/global-75.json" "$GLOBAL_FILE"
cp "$RUN/config-backup/Main-75.kt" "$MAIN"
