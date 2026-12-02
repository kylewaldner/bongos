# Scenario for feature 71-scratch-buffers. Sourced by script/bongos/smoke after the base flow (the app
# is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the
# proxy and the helpers of lib.sh. Emacs keymap (settings.json), the scratch settings at their defaults.
#
#   1. `buffer: scratch` opens `*scratch*`; text is typed; closing the tab asks nothing; `buffer: scratch`
#      shows the same text again.
#   2. `buffer: new scratch` with RET takes the default name `*scratch-2*`; C-x b lists both buffers
#      marked `scratch` (read in scratch-switcher.png).
#   3. In a .kt file, `buffer: fundamental mode` turns it on and C-x C-s still saves the file.
#   4. In `*scratch-2*`, C-x C-s asks for a path; the file holds the text and the tab shows its name.
#   5. C-x k in `*scratch*` kills it without a dialog.
#   6. A scratch buffer with more than `scratch_buffers.quit_notice_chars` characters is left open;
#      quitting shows no dialog and the log holds the quit notice.
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 71-scratch-buffers skipped under BONGOS_STOCK=1: the stock run has no scratch buffers"
  return 0
fi

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOG_FILE="$HOME/$BONGOS_LOG_PATH"
SCRATCH_TEXT="hello from the scratch buffer"
SAVED_FILE="$RUN/project/scratch-saved.txt"
STRIP_ROWS=40

command -v import >/dev/null || { echo "bongos: ImageMagick is not installed; the scenario needs it" >&2; exit 1; }

fail() {
  echo "bongos: $*" >&2
  exit 1
}

# The md5 of the bottom STRIP_ROWS rows of the app window, where the echo area and the status bar are.
bottom_hash() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  DISPLAY="$BONGOS_DISPLAY" import -window root \
    -crop "${WIDTH}x${STRIP_ROWS}+${X}+$((Y + HEIGHT - STRIP_ROWS))" rgb:- | md5sum
}

# palette <command>: M-x, the command's name, RET.
palette() {
  act keys alt+x
  act type_text "$1"
  act keys Return
}

window_title() { xdo getwindowname "$WIN" 2>/dev/null || true; }

# in_title <pattern> <what>: waits for the title, and fails with the title it has.
in_title() {
  wait_for_title "$1" || fail "$2: the window title is '$(window_title)'"
}

# The title names the active file; a scratch buffer has none, so the title is the project and the app
# (the scratch names are read in the screenshots).
SCRATCH_TITLE='^project .{1,3} bongos$'
scratch_active() { in_title "$SCRATCH_TITLE" "$1"; }

# ---------------------------------------------------------------------------------------------
step "scratch: setup, Emacs keymap"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-71.json"
printf '%s\n' '{ "base_keymap": "Emacs" }' >"$SETTINGS_FILE"

launch
wait_for_window
in_title 'Main\.kt' "the project did not restore"
poll 60 "a rendered frame" ui_rendered
wait_for_settled
say "smoke: title of the restored window: $(window_title)"

# ---------------------------------------------------------------------------------------------
step "scratch: buffer: scratch, text, close the tab with no dialog, the text comes back"
palette "buffer: scratch"
scratch_active "buffer: scratch did not show a scratch buffer"
say "smoke: title with *scratch* active: $(window_title)"
act type_text "$SCRATCH_TEXT"
palette "pane: close active item"
# A dialog would leave the title as it is: the scratch tab closes with nothing asked.
in_title 'Main\.kt' "closing *scratch* did not close its tab (a dialog?)"
palette "buffer: scratch"
scratch_active "buffer: scratch did not show *scratch* again"
wait_for_settled
shot scratch-buffer
frame_has_ui scratch-buffer
# The text is read back through the clipboard: it goes into *scratch-2*, which is saved below.
palette "editor: select all"
palette "editor: copy"
say "smoke: *scratch* closed with no dialog and shown again"

# ---------------------------------------------------------------------------------------------
step "scratch: buffer: new scratch takes *scratch-2*; C-x b lists both marked scratch"
act keys alt+x
act type_text "buffer: new scratch"
act keys Return
# The name prompt is filled in with the next free name.
act keys Return
scratch_active "buffer: new scratch RET did not show a scratch buffer"
shot scratch-new
frame_has_ui scratch-new
say "smoke: title with *scratch-2* active: $(window_title)"
palette "editor: paste"
act keys ctrl+x b
shot scratch-switcher
frame_has_ui scratch-switcher
act keys ctrl+g
say "smoke: the buffer switcher is in scratch-switcher.png (both scratch rows marked scratch)"

# ---------------------------------------------------------------------------------------------
step "scratch: C-x C-s in *scratch-2* asks for a path and writes the file"
rm -f "$SAVED_FILE"
act keys ctrl+x ctrl+s
shot scratch-save-prompt
frame_has_ui scratch-save-prompt
act type_text "$SAVED_FILE"
act keys Return
assert_file "$SAVED_FILE" "^$SCRATCH_TEXT"
in_title 'scratch-saved\.txt' "after saving *scratch-2* to a file"
say "smoke: *scratch-2* saved to $SAVED_FILE: $(cat "$SAVED_FILE"); title: $(window_title)"

# ---------------------------------------------------------------------------------------------
step "scratch: buffer: fundamental mode on a .kt file, C-x C-s saves it"
act keys ctrl+x b
act type_text "Main.kt"
act keys Return
in_title 'Main\.kt' "switching back to Main.kt"
before=$(bottom_hash)
palette "buffer: fundamental mode"
[ "$(bottom_hash)" != "$before" ] || fail "buffer: fundamental mode changed nothing at the bottom of the window (no echo)"
act keys ctrl+End
act type_text "// fundamental"
act keys ctrl+x ctrl+s
assert_file "$RUN/project/Main.kt" '// fundamental'
say "smoke: Main.kt in fundamental mode saved with the typed text"

# ---------------------------------------------------------------------------------------------
step "scratch: C-x k kills *scratch* with no dialog"
palette "buffer: scratch"
scratch_active "buffer: scratch before C-x k"
act keys ctrl+x k
in_title 'Main\.kt' "C-x k did not close *scratch* (a dialog?)"
say "smoke: C-x k killed *scratch*; title: $(window_title)"

# ---------------------------------------------------------------------------------------------
step "scratch: quit with a long scratch buffer open shows no dialog and logs the notice"
act keys alt+x
act type_text "buffer: new scratch"
act keys Return
act keys Return
scratch_active "buffer: new scratch RET before the quit"
shot scratch-quit
frame_has_ui scratch-quit
long_text=""
for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18; do
  long_text="${long_text}scratch words "
done
act type_text "$long_text"
[ "${#long_text}" -gt 200 ] || fail "the typed text has ${#long_text} characters, not more than quit_notice_chars (200)"
quit_app || fail "the app did not quit: a dialog may be open"
assert_file "$LOG_FILE" 'Scratch buffers with text will be discarded: \*scratch-2\*'
say "smoke: quit showed no dialog; log: $(grep -h 'Scratch buffers with text will be discarded' "$LOG_FILE" | tail -n1 | cut -c1-200)"

say "smoke: scenario 71-scratch-buffers passed"
cp "$RUN/config-backup/settings-71.json" "$SETTINGS_FILE"
