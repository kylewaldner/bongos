# Scenario for feature 72-bongos-terminal. Sourced by script/bongos/smoke after the base flow (the app
# is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the
# proxy and the helpers of lib.sh. Emacs keymap (settings.json), the terminal settings at their
# defaults (shell integration on) except `terminal.default_position`, which each step sets.
#
#   1. C-c t t (from the editor) and then M-x "terminal: open" (a terminal pane sends C-c to the shell, so the
#      chord cannot be pressed from one) open a terminal in each of the six positions (bottom, right and left
#      column, right and left full, full screen); each is read in terminal-position-<name>.png.
#   2. In a bash terminal, a command prints one line to standard output and one to standard error
#      and then writes a marker file; from a scratch buffer, C-c t b pushes both streams onto the kill ring
#      (commands act on the most recently focused terminal) and a yank, saved to a file, holds both output
#      lines (matched as whole lines, so the command text does not count).
#   3. From a scratch buffer, C-c t h lists the commands; two are picked (marks), the stream and a new scratch
#      buffer are chosen, and the saved scratch holds both commands' output lines in run order.
#   4. In a terminal, `C-x 0` closes its window and the shell keeps running, `C-x b` still selects its
#      buffer, and `C-x k` kills it, which ends its shell.
# Every wait is on a marker file or on the number of shells under the app. The scenario leaves the
# app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 72-bongos-terminal skipped under BONGOS_STOCK=1: the stock run has no terminal buffers"
  return 0
fi

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
OUT_LINE="to-stdout-72"
ERR_LINE="to-stderr-72"
SECOND_LINE="second-command-72"

fail() {
  echo "bongos: $*" >&2
  exit 1
}

# palette <command>: M-x, the command's name, RET.
palette() {
  act keys alt+x
  act type_text "$1"
  act keys Return
}

window_title() { xdo getwindowname "$WIN" 2>/dev/null || true; }

# shell_count: the shells that are children of the app, one per terminal.
shell_count() { ps --ppid "$APP_PID" -o tty= | grep -c pts || true; }
shells_at_least() { [ "$(shell_count)" -ge "$1" ]; }
shells_at_most() { [ "$(shell_count)" -le "$1" ]; }

# set_position <name>: writes the default position the next terminal opens in.
set_position() {
  printf '{ "base_keymap": "Emacs", "terminal": { "default_position": "%s" } }\n' "$1" >"$SETTINGS_FILE"
  wait_for_settled
}

# run_in_terminal <command>: types a command line into the focused terminal and runs it.
run_in_terminal() {
  type_text "$1"
  keys Return
}

# save_scratch <path>: C-x C-s in the focused scratch buffer asks where to save (a list of rows), so
# the "Save as a file" row is chosen, and then the file name is typed.
save_scratch() {
  rm -f "$1"
  act keys ctrl+x ctrl+s
  act type_text "Save as a file"
  act keys Return
  act type_text "$1"
  act keys Return
  assert_file "$1"
}

# ---------------------------------------------------------------------------------------------
step "terminal: setup, Emacs keymap"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-72.json"
set_position right_side_column

launch
wait_for_window
wait_for_title 'Main\.kt' || fail "the project did not restore: title '$(window_title)'"
poll 60 "a rendered frame" ui_rendered
wait_for_settled
say "smoke: title of the restored window: $(window_title)"

# ---------------------------------------------------------------------------------------------
step "terminal: C-c t t and M-x open a shell in each position"
opened=0
for position in bottom right_side_column left_side_column right_side_full left_side_full full_screen; do
  set_position "$position"
  if [ "$opened" -eq 0 ]; then
    act keys ctrl+c t t
  else
    palette "terminal: open"
  fi
  opened=$((opened + 1))
  poll 60 "shell number $opened ($position)" shells_at_least "$opened"
  wait_for_settled
  shot "terminal-position-$position"
  frame_has_ui "terminal-position-$position"
  say "smoke: terminal $opened opened with default_position $position"
done

# ---------------------------------------------------------------------------------------------
step "terminal: bash prints to both streams, C-c t b from a scratch buffer, yank"
set_position right_side_column
palette "terminal: open"
opened=$((opened + 1))
poll 60 "the bash terminal" shells_at_least "$opened"
wait_for_settled
run_in_terminal "printf '%s\\n' $OUT_LINE; printf '%s\\n' $ERR_LINE >&2; touch '$RUN/project/first-done-72'"
assert_file "$RUN/project/first-done-72"
palette "buffer: scratch"
act keys ctrl+c t b
act keys ctrl+y
shot terminal-yank
frame_has_ui terminal-yank
save_scratch "$RUN/project/yank-72.txt"
assert_file "$RUN/project/yank-72.txt" "^${OUT_LINE}[[:space:]]*\$"
assert_file "$RUN/project/yank-72.txt" "^${ERR_LINE}[[:space:]]*\$"
say "smoke: the yank holds both streams: $(tr '\n' ' ' <"$RUN/project/yank-72.txt")"

# ---------------------------------------------------------------------------------------------
step "terminal: C-c t h from a scratch buffer picks two commands and sends them to a scratch buffer"
act keys ctrl+x b
shot terminal-switcher-before
act keys ctrl+g
# Back in the terminal (C-x b RET returns to the previous buffer, the terminal the scratch buffer was
# opened from; a wrong one would leave the first command out of the history and fail the assertions
# below), a second command, with its own marker.
act keys ctrl+x b
act keys Return
run_in_terminal "printf '%s\\n' $SECOND_LINE; touch '$RUN/project/second-done-72'"
assert_file "$RUN/project/second-done-72"
palette "buffer: scratch"
act keys ctrl+c t h
shot terminal-history
frame_has_ui terminal-history
act keys alt+m
act keys Down
act keys alt+m
act keys Return
# The stream (both is the first row) and then the destination (a new scratch buffer is the first row).
shot terminal-history-stream
act keys Return
shot terminal-history-destination
act keys Return
shot terminal-history-result
frame_has_ui terminal-history-result
save_scratch "$RUN/project/history-72.txt"
# Whole output lines only: the command text in the headers also contains these words.
assert_file "$RUN/project/history-72.txt" "^${OUT_LINE}[[:space:]]*\$"
assert_file "$RUN/project/history-72.txt" "^${ERR_LINE}[[:space:]]*\$"
assert_file "$RUN/project/history-72.txt" "^${SECOND_LINE}[[:space:]]*\$"
# Run order: the first command's output precedes the second command's.
[ "$(grep -n "^${OUT_LINE}[[:space:]]*\$" "$RUN/project/history-72.txt" | head -1 | cut -d: -f1)" -lt "$(grep -n "^${SECOND_LINE}[[:space:]]*\$" "$RUN/project/history-72.txt" | head -1 | cut -d: -f1)" ] ||
  fail "the history output is not in run order: $(tr '\n' ' ' <"$RUN/project/history-72.txt")"
say "smoke: the history output holds the picked commands: $(tr '\n' ' ' <"$RUN/project/history-72.txt")"

# ---------------------------------------------------------------------------------------------
step "terminal: C-x 0 keeps the shell, C-x b selects the buffer, C-x k kills it"
# Focus is on a scratch buffer: select a terminal first (every terminal buffer is named alike, "project
# - bash --rcfile ...", and any of them will do), so that C-x 0 closes a terminal's window.
act keys ctrl+x b
act type_text "bash --rcfile"
act keys Return
wait_for_settled
before=$(shell_count)
act keys ctrl+x 0
wait_for_settled
shot terminal-window-closed
[ "$(shell_count)" -eq "$before" ] || fail "C-x 0 ended a shell: $before before, $(shell_count) after"
act keys ctrl+x b
shot terminal-switcher
frame_has_ui terminal-switcher
act type_text "bash --rcfile"
act keys Return
wait_for_settled
say "smoke: after C-x 0 the shell still runs and C-x b selects its buffer (terminal-switcher.png)"
act keys ctrl+x k
# The shell is a running process, so the kill asks "kill buffer anyway? (y or n)".
act keys y
poll 30 "the killed terminal's shell to end" shells_at_most "$((before - 1))"
shot terminal-killed
frame_has_ui terminal-killed
say "smoke: C-x k ended a terminal's shell ($before shells before)"

quit_app || fail "the app did not quit"
say "smoke: scenario 72-bongos-terminal passed"
cp "$RUN/config-backup/settings-72.json" "$SETTINGS_FILE"
