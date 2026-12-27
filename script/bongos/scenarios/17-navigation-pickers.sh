# Scenario for feature 17-navigation-pickers. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh.
#
# Emacs is the default base keymap, so the scenario drops the base flow's VSCode pin from
# global_settings.json, as 06 does. The pickers open in the strip, so opening and closing show as
# changes of the bottom rows of the window; what they do shows in the window title and in the saved
# Main.kt.
#   1. C-x C-f README.md RET opens README.md (title). C-x b opens the switcher (bottom rows change,
#      switcher.png); RET toggles to the previous buffer Main.kt (title), and C-x b RET again back
#      to README.md, and once more to Main.kt. C-x b then C-g leaves the strip as it was and the
#      title unchanged.
#   2. C-x C-f opens go to file (go-to-file.png, bottom rows change); C-g closes it, the bottom rows
#      are as they were and the title is unchanged: no file was opened.
#   3. M-? opens project search; the query `hello from` matches Main.kt only (project-search.png);
#      C-c C-b closes the strip and opens the results buffer (project-search-export.png); the window
#      title stays on Main.kt, so the multibuffer is read from the screenshot only.
#   4. C-x C-f Main.kt RET returns to Main.kt; M-s / opens search buffer lines (search-lines.png),
#      typed over the seed `fun` at the cursor, `println` RET jumps to its line, which a typed `#`
#      shows in the saved file: on line 2 only.
# The scenario leaves the app quit and restores Main.kt and global_settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 17-navigation-pickers skipped under BONGOS_STOCK=1: the stock run has no Emacs default"
  return 0
fi

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
GLOBAL_FILE="$CONFIG_DIR/global_settings.json"
MAIN="$RUN/project/Main.kt"
STRIP_ROWS=40

command -v import >/dev/null || { echo "bongos: ImageMagick is not installed; the scenario needs it" >&2; exit 1; }

fail() {
  echo "bongos: $*" >&2
  exit 1
}

# The md5 of the bottom STRIP_ROWS rows of the app window, where the strip and the status bar are.
bottom_hash() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  DISPLAY="$BONGOS_DISPLAY" import -window root \
    -crop "${WIDTH}x${STRIP_ROWS}+${X}+$((Y + HEIGHT - STRIP_ROWS))" rgb:- | md5sum
}

# The text of line 2 of Main.kt carries the typed marker, and no other line does.
marker_on_line_2() {
  [ "$(sed -n 2p "$MAIN" | grep -c '#')" = 1 ] && [ "$(grep -c '#' "$MAIN")" = 1 ]
}

title_is() { title_matches "$1"; }

# ---------------------------------------------------------------------------------------------
step "Navigation pickers: switch buffer, go to file, project search, search buffer lines"
mkdir -p "$RUN/config-backup"
cp "$GLOBAL_FILE" "$RUN/config-backup/global-17.json"
cp "$MAIN" "$RUN/config-backup/Main-17.kt"
grep -v '"base_keymap"' "$RUN/config-backup/global-17.json" >"$GLOBAL_FILE"
# The default style is modal; these prompts are tested in the strip, so pin the strip style, and
# quick project search (M-?) has its own style setting, so pin that one too.
sed -i '1s/^{$/{\n  "minibuffer": { "style": "minibuffer" },\n  "project_search": { "quick_style": "minibuffer" },/' "$GLOBAL_FILE"
grep -q '"quick_style": "minibuffer"' "$GLOBAL_FILE" && grep -q '"style": "minibuffer"' "$GLOBAL_FILE" || {
  echo "smoke: the strip style pin is missing from $GLOBAL_FILE (its first line is not a bare {)" >&2
  exit 1
}

launch
wait_for_window
wait_for_title 'Main\.kt'
poll 60 "a rendered frame" ui_rendered
wait_for_settled

closed=$(bottom_hash)

# 1. Switch buffer. The app restores with the terminal focused, so it would be the previous item
# of the switcher: visit Main.kt first, then go to README.md, so that Main.kt is the previous one.
act keys ctrl+x ctrl+f
act type_text Main.kt
keys Return
wait_for_settled
act keys ctrl+x ctrl+f
act type_text README.md
keys Return
wait_for_title 'README\.md'
wait_for_settled
# The status bar names the buffer, so each buffer has its own closed state.
closed=$(bottom_hash)

act keys ctrl+x b
[ "$(bottom_hash)" != "$closed" ] || fail "C-x b changed nothing at the bottom of the window"
shot switcher
say "smoke: screenshot $RUN/switcher.png"
# C-x b RET toggles to the previous buffer, which is the first row of the switcher.
act keys Return
poll 30 "C-x b RET to bring back Main.kt" title_matches 'Main\.kt'
wait_for_settled
act keys ctrl+x b
act keys Return
poll 30 "the second C-x b RET to bring back README.md" title_matches 'README\.md'
wait_for_settled
act keys ctrl+x b
act keys Return
poll 30 "the third C-x b RET to bring back Main.kt" title_matches 'Main\.kt'
wait_for_settled
closed=$(bottom_hash)

act keys ctrl+x b
[ "$(bottom_hash)" != "$closed" ] || fail "C-x b did not open the switcher the second time"
act keys ctrl+g
[ "$(bottom_hash)" = "$closed" ] || fail "C-g did not leave the strip as it was"
title_is 'Main\.kt' || fail "C-g in the switcher changed the buffer: $(xdo getwindowname "$WIN")"

# 2. Go to file opens and C-g opens no file.
closed=$(bottom_hash)
act keys ctrl+x ctrl+f
[ "$(bottom_hash)" != "$closed" ] || fail "C-x C-f changed nothing at the bottom of the window"
shot go-to-file
say "smoke: screenshot $RUN/go-to-file.png"
act keys ctrl+g
[ "$(bottom_hash)" = "$closed" ] || fail "C-g did not close go to file"
title_is 'Main\.kt' || fail "C-g in go to file changed the title: $(xdo getwindowname "$WIN")"

# 3. Project search: the query matches Main.kt only; C-c C-b opens it in a buffer.
closed=$(bottom_hash)
act keys alt+question
[ "$(bottom_hash)" != "$closed" ] || fail "M-? changed nothing at the bottom of the window"
act type_text 'hello from'
shot project-search
say "smoke: screenshot $RUN/project-search.png"
strip_open=$(bottom_hash)
act keys ctrl+c ctrl+b
# The window title stays on Main.kt, so the multibuffer shows only in project-search-export.png; what the
# scenario can assert is that the strip closed (its rows are gone from the bottom).
[ "$(bottom_hash)" != "$strip_open" ] || fail "C-c C-b left the project search strip as it was"
shot project-search-export
say "smoke: screenshot $RUN/project-search-export.png"

# 4. Search buffer lines in Main.kt: RET jumps to the line.
act keys ctrl+x ctrl+f
act type_text Main.kt
keys Return
wait_for_title 'Main\.kt'
wait_for_settled
# The picker prefills its query with the word at the cursor and typing replaces it, so start on
# `fun` at the top of the file.
keys ctrl+Home
wait_for_settled
closed=$(bottom_hash)
act keys alt+s slash
[ "$(bottom_hash)" != "$closed" ] || fail "M-s / changed nothing at the bottom of the window"
act type_text println
shot search-lines
say "smoke: screenshot $RUN/search-lines.png"
keys Return
wait_for_settled
type_text '#'
keys ctrl+x ctrl+s
poll 30 "the typed marker on line 2 of Main.kt" marker_on_line_2 || fail "Main.kt is $(od -c "$MAIN" | head -n8)"

quit_app
cp "$RUN/config-backup/global-17.json" "$GLOBAL_FILE"
cp "$RUN/config-backup/Main-17.kt" "$MAIN"
