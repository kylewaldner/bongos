# Scenario for feature 83-buffer-list. Sourced by script/bongos/smoke after the base flow (the app is
# quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the
# proxy and the helpers of lib.sh. Debug builds only (the list is read through `buffer list: dump`).
# Emacs keymap (settings.json).
#
#   1. Two files, the terminal of the restored layout and a scratch buffer are open; C-x C-b opens the
#      list (buffer-list.png) and the dump shows every buffer, the terminal and scratch rows with a
#      file column.
#   2. `/`, `serv` and RET visit the matching buffer (buffer-list-narrowed.png).
#   3. C-x b, `conf` and C-c C-b open the list filtered to the matching buffers.
#   4. `d` on a terminal row and on a clean file row, `x`, one confirmation question: the rows are gone
#      from the dump; `q` returns to the buffer the list came from.
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 83-buffer-list skipped under BONGOS_STOCK=1: the stock run has no buffer list"
  return 0
fi

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME/${BONGOS_LOG_PATH%/*}"
DUMP="$LOGS_DIR/buffer-list.txt"

fail() {
  echo "bongos: $*" >&2
  exit 1
}

window_title() { xdo getwindowname "$WIN" 2>/dev/null || true; }

in_title() {
  wait_for_title "$1" || fail "$2: the window title is '$(window_title)'"
}

# palette <command>: M-x, the command's name, RET.
palette() {
  act keys alt+x
  act type_text "$1"
  act keys Return
}

focus_editor() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH / 5)) $((HEIGHT / 3)) click 1
  wait_for_settled
}

# focus_list: a click on the empty part of the left pane, below the rows.
focus_list() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH / 5)) $((HEIGHT * 3 / 4)) click 1
  wait_for_settled
}

# dump: writes the list's lines to the logs directory and waits for them.
dump() {
  rm -f "$DUMP"
  palette "buffer list: dump"
  poll 30 "the buffer list dump" test -s "$DUMP"
}

dump_has() { dump && grep -qE -- "$1" "$DUMP"; }
dump_lacks() { dump && ! grep -qE -- "$1" "$DUMP"; }

# file_column <row pattern>: prints the file column of the dump row matching the pattern, and fails
# when there is no such row or its file column is empty ("-" is the empty column).
file_column() {
  python3 -I - "$DUMP" "$1" <<'PY'
import re, sys
for line in open(sys.argv[1]).read().splitlines():
    if re.search(sys.argv[2], line):
        fields = re.split(r"\s{2,}", line.strip())
        column = fields[4] if len(fields) > 4 else ""
        if column in ("", "-"):
            sys.exit(1)
        print(column)
        sys.exit(0)
sys.exit(1)
PY
}

# ---------------------------------------------------------------------------------------------
step "buffer list: setup, Emacs keymap, two files, a scratch buffer"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-83.json"
printf '%s\n' '{ "base_keymap": "Emacs" }' >"$SETTINGS_FILE"
printf 'server notes\n' >"$RUN/project/server-notes.txt"
printf 'config notes\n' >"$RUN/project/config-notes.txt"

launch
wait_for_window
wait_for_terminal
in_title 'Main\.kt' "the project did not restore"
poll 60 "a rendered frame" ui_rendered
wait_for_settled
focus_editor

for name in server-notes config-notes; do
  act keys ctrl+x ctrl+f
  act type_text "$name"
  act keys Return
  in_title "$name\\.txt" "opening $name.txt"
done
palette "buffer: scratch"
wait_for_settled

# ---------------------------------------------------------------------------------------------
step "buffer list: C-x C-b lists every buffer"
act keys ctrl+x ctrl+b
wait_for_settled
shot buffer-list
frame_has_ui buffer-list || fail "buffer-list.png shows no UI"
dump
for name in 'Main\.kt' 'server-notes\.txt' 'config-notes\.txt' '\*scratch\*' 'terminal-mode'; do
  grep -qE -- "$name" "$DUMP" || fail "the list has no row for $name: $(cat "$DUMP")"
done
file_column 'terminal-mode' >/dev/null || fail "the terminal row has an empty file column: $(cat "$DUMP")"
file_column '\*scratch\*' >/dev/null || fail "the scratch row has an empty file column: $(cat "$DUMP")"
say "smoke: the list shows every buffer; terminal file column: $(file_column 'terminal-mode')"

# ---------------------------------------------------------------------------------------------
step "buffer list: / narrows by name, RET on the row visits it"
act keys slash
act type_text "serv"
act keys Return
wait_for_settled
shot buffer-list-narrowed
frame_has_ui buffer-list-narrowed || fail "buffer-list-narrowed.png shows no UI"
dump
grep -qE 'server-notes\.txt' "$DUMP" || fail "narrowing dropped the matching row: $(cat "$DUMP")"
grep -qE 'config-notes\.txt|Main\.kt' "$DUMP" && fail "narrowing kept a row that does not match: $(cat "$DUMP")"
keys n n n
wait_for_settled
act keys Return
in_title 'server-notes\.txt' "RET on the narrowed row did not visit it"

# ---------------------------------------------------------------------------------------------
step "buffer list: C-x b conf, C-c C-b opens the list filtered"
act keys ctrl+x b
act type_text "conf"
act keys ctrl+c ctrl+b
wait_for_settled
shot buffer-list-from-switcher
frame_has_ui buffer-list-from-switcher || fail "buffer-list-from-switcher.png shows no UI"
dump
grep -qE 'config-notes\.txt' "$DUMP" || fail "the filtered list has no config-notes.txt: $(cat "$DUMP")"
grep -qE 'server-notes\.txt|Main\.kt' "$DUMP" && fail "the filtered list kept a row that does not match: $(cat "$DUMP")"

# ---------------------------------------------------------------------------------------------
step "buffer list: d on a terminal row and a clean file row, x asks once, the rows are gone"
mark_row() {
  # mark_row <narrow text>: narrows to the text, moves to its row and marks it for killing.
  act keys slash
  act keys ctrl+a ctrl+k
  act type_text "$1"
  act keys Return
  wait_for_settled
  keys n n n
  wait_for_settled
  act keys d
  wait_for_settled
}
mark_row "bash"
mark_row "config"
act keys F
wait_for_settled
act keys x
wait_for_settled
shot buffer-list-confirm
frame_has_ui buffer-list-confirm || fail "buffer-list-confirm.png shows no UI"
act keys y
wait_for_settled
# Killing the terminal moved the focus to the pane it was in.
focus_list
poll 30 "the marked rows to be gone" dump_lacks 'terminal-mode|config-notes\.txt'
grep -qE 'Main\.kt' "$DUMP" || fail "the kill took Main.kt too: $(cat "$DUMP")"
grep -qE 'server-notes\.txt' "$DUMP" || fail "the kill took server-notes.txt too: $(cat "$DUMP")"
shot buffer-list-killed
frame_has_ui buffer-list-killed || fail "buffer-list-killed.png shows no UI"

# ---------------------------------------------------------------------------------------------
step "buffer list: q returns to the buffer the list came from"
act keys q
wait_for_settled
in_title 'server-notes\.txt|Main\.kt|scratch' "q left the list showing"
say "smoke: q returned to: $(window_title)"

quit_app || fail "the app did not quit: a dialog may be open"
say "smoke: scenario 83-buffer-list passed"
cp "$RUN/config-backup/settings-83.json" "$SETTINGS_FILE"
