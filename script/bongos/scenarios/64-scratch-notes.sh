# Scenario for feature 64-scratch-notes. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Works on release and debug builds: it needs no dump
# command; it reads the notes from disk (<data dir>/scratch: one <id>.md per note and index.json)
# and the tab and the list from screenshots.
#
# Setup: `"base_keymap": "Emacs"` (the C-c s keys exist only there); scratch notes are on by default.
#   1. `C-c s n` opens a note; `Rebase cheat sheet`, Return and a second line are typed. The note
#      saves itself: a file in the scratch directory holds both lines (polled, never slept on).
#      Screenshot scratch-note: the tab title is the first line.
#   2. The app is killed with `kill -9` once the file holds the text, and started again. `C-c s l`
#      lists the note and Return opens it with its text (screenshot scratch-reopened).
#   3. A second note is made. In the list, `s` and `last opened` re-sort it (screenshot
#      scratch-list; the choice is saved in index.json); `d` and `no` keeps the file; `d` and `yes`
#      removes it, and one note remains.
#   4. The app is quit, index.json is deleted and the app started again: `C-c s l` lists the
#      remaining note, and index.json is rebuilt from the files (screenshot scratch-rebuilt).
# The scenario leaves the app quit, restores settings.json and never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 64-scratch-notes skipped under BONGOS_STOCK=1: the stock run has no scratch notes"
  return 0
fi

for tool in python3 find awk; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  exit 1
}

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
SCRATCH_DIR="$DATA_DIR/scratch"
INDEX_FILE="$SCRATCH_DIR/index.json"

# --- Input -----------------------------------------------------------------------------------

focus_center() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH * 3 / 4)) $((HEIGHT / 3)) click 1
  wait_for_settled
}

launch_drawn() {
  launch
  wait_for_window
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

# Starts a note and types its lines; every argument is one line.
new_note() {
  local first=1 line
  act keys ctrl+c s n
  for line in "$@"; do
    [ "$first" = 1 ] || act keys Return
    first=""
    act type_text "$line"
  done
}

# Answers the prompt that is open: the text, then Return.
answer() {
  act type_text "$1"
  act keys Return
}

# --- The notes on disk -----------------------------------------------------------------------

note_files() { find "$SCRATCH_DIR" -maxdepth 1 -name '*.md' 2>/dev/null | sort; }
note_count() { note_files | wc -l; }

# Prints the file of the note whose text holds the fixed string $1.
note_with() {
  local file
  for file in $(note_files); do
    if grep -qF -- "$1" "$file"; then
      printf '%s\n' "$file"
      return 0
    fi
  done
  return 1
}
has_note_with() { note_with "$1" >/dev/null; }

count_is() { [ "$(note_count)" = "$1" ]; }

# The sort the index records, as "<by> <reversed>".
index_sort() {
  python3 -I - "$INDEX_FILE" <<'PY'
import json, sys
sort = json.load(open(sys.argv[1])).get("sort", {})
print(sort.get("by", ""), str(sort.get("reversed", False)).lower())
PY
}
sort_is() { [ "$(index_sort 2>/dev/null)" = "$1" ]; }

# 0 when index.json lists the note file $1 (by its id, the file name without .md).
index_lists() {
  python3 -I - "$INDEX_FILE" "$(basename "$1" .md)" <<'PY'
import json, sys
sys.exit(0 if sys.argv[2] in json.load(open(sys.argv[1])).get("notes", {}) else 1)
PY
}

# ---------------------------------------------------------------------------------------------
step "setup: Emacs keymap, a fresh window"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-64.json"
cat >"$SETTINGS_FILE" <<'JSON'
{
  "base_keymap": "Emacs"
}
JSON
[ "$(note_count)" = 0 ] || fail "there are notes before any note is made: $(note_files)"
launch_drawn
focus_center

# ---------------------------------------------------------------------------------------------
step "Scratch notes 1: C-c s n, two typed lines, saved by itself"
new_note "Rebase cheat sheet" "git rebase -i HEAD~3"
poll 30 "a note file with both lines" has_note_with "git rebase -i HEAD~3" ||
  fail "no note file holds the text: $(ls -la "$SCRATCH_DIR" 2>&1)"
NOTE1=$(note_with "Rebase cheat sheet") || fail "no note file holds the first line"
NOTE1_TEXT=$(cat "$NOTE1")
printf '%s\n' "$NOTE1_TEXT" | grep -qx 'Rebase cheat sheet' || fail "the first line is not on its own line: $NOTE1_TEXT"
printf '%s\n' "$NOTE1_TEXT" | grep -qx 'git rebase -i HEAD~3' || fail "the second line is not in the file: $NOTE1_TEXT"
shot scratch-note
say "smoke: the note is saved as $(basename "$NOTE1")"

# ---------------------------------------------------------------------------------------------
step "Scratch notes 2: kill -9, start again, C-c s l, Return opens the note"
poll 30 "index.json to list the note" index_lists "$NOTE1" || fail "index.json does not list $NOTE1"
kill -9 "$APP_PID"
wait "$APP_PID" 2>/dev/null || true
APP_PID=
[ "$(cat "$NOTE1")" = "$NOTE1_TEXT" ] || fail "the note changed after the kill: $(cat "$NOTE1")"
launch_drawn
focus_center
act keys ctrl+c s l
shot scratch-list-after-kill
act keys Return
shot scratch-reopened
focus_center
say "smoke: the note was opened from the list after a kill -9 and a restart"

# ---------------------------------------------------------------------------------------------
step "Scratch notes 3: a second note, the list sorts by last opened, delete asks, no keeps, yes removes"
new_note "Second note for the list"
poll 30 "the second note file" has_note_with "Second note for the list" || fail "no file holds the second note"
NOTE2=$(note_with "Second note for the list")
poll 10 "two note files" count_is 2 || fail "expected two notes, found: $(note_files)"
act keys ctrl+c s l
act keys s
answer "last opened"
poll 30 "index.json to record the sort by opened" sort_is "opened false" ||
  fail "index.json sort is '$(index_sort 2>&1)', not 'opened false'"
shot scratch-list
act keys d
answer "no"
wait_for_settled
count_is 2 || fail "a note was deleted after the answer no: $(note_files)"
shot scratch-delete-no
act keys d
answer "yes"
poll 30 "one note file left" count_is 1 || fail "the answer yes did not delete a note: $(note_files)"
REMAINING=$(note_files)
poll 30 "index.json to drop the deleted note" index_lists "$REMAINING" || fail "index.json does not list $REMAINING"
shot scratch-delete-yes
say "smoke: no kept both files, yes removed one; remaining $(basename "$REMAINING"): $(head -n1 "$REMAINING")"

# ---------------------------------------------------------------------------------------------
step "Scratch notes 4: without index.json the list is rebuilt from the files"
quit_app
rm -f "$INDEX_FILE"
launch_drawn
focus_center
act keys ctrl+c s l
poll 30 "index.json to be rebuilt" index_lists "$REMAINING" || fail "index.json was not rebuilt with $REMAINING"
shot scratch-rebuilt
[ "$(note_files)" = "$REMAINING" ] || fail "the note files changed: $(note_files)"
say "smoke: index.json rebuilt from the file; the list shows '$(head -n1 "$REMAINING")'"

quit_app
cp "$RUN/config-backup/settings-64.json" "$CONFIG_DIR/settings.json"
