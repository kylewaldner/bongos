# Scenario for feature 87-scratch-save-flow. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY,
# the proxy and the helpers of lib.sh. Emacs keymap (settings.json); `scratch_buffers.save_flow`,
# `scratch_buffers.enabled` and `work.enabled` are left at their defaults.
#
#   1. `workspace: new file` opens a scratch buffer; text is typed; C-x C-s opens the save modal;
#      `fi` and RET pick `Save as a file`; a path is typed and RET writes the file.
#   2. In `*scratch*`, C-x C-s, `Make` and RET pick `Make a new project`; the project name session
#      shows its hint (scratch-save-hint.png); a name and a note name are typed. The note is written
#      and takes the tab.
#   3. `notes: copy to other project` copies that note to a second quick project; the tab stays.
#   4. `notes: move to other project` moves it to a third quick project; the old file is gone and
#      the tab shows the note at its new path (scratch-save-moved.png).
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 87-scratch-save-flow skipped under BONGOS_STOCK=1: the stock run has no save flow"
  return 0
fi

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
SAVED_FILE="$RUN/project/save-flow-file.txt"
FILE_TEXT="text saved as a file"
NOTE_TEXT="text saved as a note"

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

in_title() {
  wait_for_title "$1" || fail "$2: the window title is '$(window_title)'"
}

# answer <text>: types the text into the open prompt, then RET.
answer() {
  act type_text "$1"
  act keys Return
}

# note_path <name>: prints one path of a note file with that name, when there is one.
note_path() {
  local found
  found=$(find "$HOME" "$RUN" -type f -name "$1" -path '*/notes/*' -print -quit 2>/dev/null) || true
  [ -n "$found" ] || return 1
  printf '%s\n' "$found"
}
has_note() { note_path "$1" >/dev/null; }
no_note() { ! has_note "$1"; }

# ---------------------------------------------------------------------------------------------
step "save flow: setup, Emacs keymap"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-87.json"
printf '%s\n' '{ "base_keymap": "Emacs" }' >"$SETTINGS_FILE"
rm -f "$SAVED_FILE"

launch
wait_for_window
in_title 'Main\.kt' "the project did not restore"
poll 60 "a rendered frame" ui_rendered
wait_for_settled

# ---------------------------------------------------------------------------------------------
step "save flow: a new file, C-x C-s, Save as a file"
palette "workspace: new file"
act type_text "$FILE_TEXT"
act keys ctrl+x ctrl+s
shot scratch-save-modal
frame_has_ui scratch-save-modal
act type_text "fi"
act keys Return
shot scratch-save-file-prompt
answer "$SAVED_FILE"
assert_file "$SAVED_FILE" "^$FILE_TEXT"
in_title 'save-flow-file\.txt' "after saving the new file to a path"
say "smoke: saved as a file: $(cat "$SAVED_FILE"); title: $(window_title)"

# ---------------------------------------------------------------------------------------------
step "save flow: *scratch* to a quick project, with the name hint shown"
palette "buffer: scratch"
act type_text "$NOTE_TEXT"
act keys ctrl+x ctrl+s
act type_text "Make"
act keys Return
shot scratch-save-hint
frame_has_ui scratch-save-hint
answer "flow-a"
answer "save-flow-note"
poll 30 "the note save-flow-note.md" has_note save-flow-note.md ||
  fail "no save-flow-note.md in a notes folder"
NOTE_FILE=$(note_path save-flow-note.md)
grep -qF -- "$NOTE_TEXT" "$NOTE_FILE" || fail "the note does not hold the text: $(cat "$NOTE_FILE")"
in_title 'save-flow-note\.md' "the note did not take the tab"
shot scratch-save-note
say "smoke: saved as a note in a quick project: $NOTE_FILE"

# ---------------------------------------------------------------------------------------------
step "save flow: notes: copy to other project"
palette "notes: copy to other project"
act type_text "Make"
act keys Return
answer "flow-b"
answer "copied-note"
poll 30 "the copied note" has_note copied-note.md || fail "no copied-note.md in a notes folder"
[ -f "$NOTE_FILE" ] || fail "the copy removed the source $NOTE_FILE"
in_title 'save-flow-note\.md' "the tab did not stay on the source after the copy"
say "smoke: copied to $(note_path copied-note.md)"

# ---------------------------------------------------------------------------------------------
step "save flow: notes: move to other project, the tab follows"
palette "notes: move to other project"
act type_text "Make"
act keys Return
answer "flow-c"
answer "moved-note"
poll 30 "the moved note" has_note moved-note.md || fail "no moved-note.md in a notes folder"
poll 30 "the source note to be gone" no_note save-flow-note.md || fail "the move left $NOTE_FILE"
in_title 'moved-note\.md' "the tab did not follow the moved note"
shot scratch-save-moved
frame_has_ui scratch-save-moved
say "smoke: moved to $(note_path moved-note.md); title: $(window_title)"

quit_app || fail "the app did not quit: a dialog may be open"
say "smoke: scenario 87-scratch-save-flow passed"
cp "$RUN/config-backup/settings-87.json" "$SETTINGS_FILE"
