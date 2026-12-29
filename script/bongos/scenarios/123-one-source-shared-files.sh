# Scenario for feature 123-one-source-shared-files. Sourced by script/bongos/smoke after the base flow
# (the app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY and the helpers of lib.sh.
#
# Two generated files have one source each: assets/settings/default.json (assemble-settings, from
# assets/sources/settings/) and assets/keymaps/macos/emacs.json (emacs-macos-keymap, from the Linux
# keymap and assets/sources/keymaps/).
#   1. Both generators' --check pass on this tree.
#   2. For each generated file, a copy of the tree's inputs with the output edited by hand, placed in a
#      scratch --root, makes that generator's --check exit 1 and print a diff.
#   3. The app started with a user settings file holding "notes": {"enabled": false} logs no
#      "Failed to load user settings" error and shows a frame. Skipped under BONGOS_STOCK=1.
# The scenario quits the app it started and restores settings.json.

fail() {
  echo "bongos: $*" >&2
  exit 1
}

SHARED_ROOT="$RUN/shared-files-root"
SHARED_SCRATCH="$RUN/shared-files"
rm -rf "$SHARED_ROOT" "$SHARED_SCRATCH"
mkdir -p "$SHARED_SCRATCH"

# ---------------------------------------------------------------------------------------------
step "Shared files 1: both generators agree with the tree"
python3 -I "$BONGOS_ROOT/script/bongos/assemble-settings" --check --root "$BONGOS_ROOT" >"$SHARED_SCRATCH/assemble.out" 2>&1 ||
  fail "assemble-settings --check failed: $(head -n 20 "$SHARED_SCRATCH/assemble.out")"
python3 -I "$BONGOS_ROOT/script/bongos/emacs-macos-keymap" --check --root "$BONGOS_ROOT" >"$SHARED_SCRATCH/keymap.out" 2>&1 ||
  fail "emacs-macos-keymap --check failed: $(head -n 20 "$SHARED_SCRATCH/keymap.out")"
say "smoke: assemble-settings --check and emacs-macos-keymap --check pass on the tree"

# ---------------------------------------------------------------------------------------------
step "Shared files 2: a hand-edited generated file fails its generator's check"
mkdir -p "$SHARED_ROOT/assets/settings" "$SHARED_ROOT/assets/keymaps/linux" "$SHARED_ROOT/assets/keymaps/macos" "$SHARED_ROOT/assets/sources"
cp -r "$BONGOS_ROOT/assets/sources/." "$SHARED_ROOT/assets/sources/"
cp "$BONGOS_ROOT/assets/settings/default.json" "$SHARED_ROOT/assets/settings/default.json"
cp "$BONGOS_ROOT/assets/keymaps/linux/emacs.json" "$SHARED_ROOT/assets/keymaps/linux/emacs.json"
cp "$BONGOS_ROOT/assets/keymaps/macos/emacs.json" "$SHARED_ROOT/assets/keymaps/macos/emacs.json"

# The scratch copy is clean first, so a later failure is the edit's.
python3 -I "$BONGOS_ROOT/script/bongos/assemble-settings" --check --root "$SHARED_ROOT" >/dev/null 2>&1 || fail "the scratch copy fails assemble-settings --check before any edit"
python3 -I "$BONGOS_ROOT/script/bongos/emacs-macos-keymap" --check --root "$SHARED_ROOT" >/dev/null 2>&1 || fail "the scratch copy fails emacs-macos-keymap --check before any edit"

# A comment line added by hand: inside the sourced "notes" section of default.json (an edit of an
# inherited section is not checked), and at the top of the macOS keymap.
sed -i '/^  "notes": {$/a\    // edited by hand' "$SHARED_ROOT/assets/settings/default.json"
grep -qF 'edited by hand' "$SHARED_ROOT/assets/settings/default.json" || fail "the notes section was not found in default.json"
sed -i '2i\  // edited by hand' "$SHARED_ROOT/assets/keymaps/macos/emacs.json"
set +e
python3 -I "$BONGOS_ROOT/script/bongos/assemble-settings" --check --root "$SHARED_ROOT" >"$SHARED_SCRATCH/assemble-edited.out" 2>&1
ASSEMBLE_EXIT=$?
python3 -I "$BONGOS_ROOT/script/bongos/emacs-macos-keymap" --check --root "$SHARED_ROOT" >"$SHARED_SCRATCH/keymap-edited.out" 2>&1
KEYMAP_EXIT=$?
set -e
[ "$ASSEMBLE_EXIT" = 1 ] || fail "assemble-settings --check exited $ASSEMBLE_EXIT on an edited default.json: $(head -n 10 "$SHARED_SCRATCH/assemble-edited.out")"
[ "$KEYMAP_EXIT" = 1 ] || fail "emacs-macos-keymap --check exited $KEYMAP_EXIT on an edited macOS keymap: $(head -n 10 "$SHARED_SCRATCH/keymap-edited.out")"
grep -qF 'edited by hand' "$SHARED_SCRATCH/assemble-edited.out" || fail "the assemble-settings failure shows no diff: $(head -n 10 "$SHARED_SCRATCH/assemble-edited.out")"
grep -qF 'edited by hand' "$SHARED_SCRATCH/keymap-edited.out" || fail "the emacs-macos-keymap failure shows no diff: $(head -n 10 "$SHARED_SCRATCH/keymap-edited.out")"
say "smoke: a hand edit of default.json fails assemble-settings --check and one of the macOS keymap fails emacs-macos-keymap --check, both exit 1 with a diff"
rm -rf "$SHARED_ROOT"

# ---------------------------------------------------------------------------------------------
if [ -n "${stock:-}" ]; then
  say "smoke: scenario 123-one-source-shared-files stage 3 skipped under BONGOS_STOCK=1: the stock run has no notes setting"
  return 0
fi

step "Shared files 3: the app starts on a user settings file with notes off and reports no settings error"
CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
APP_LOG="$HOME/$BONGOS_LOG_PATH"
SHARED_PROJECT="$RUN/shared-files-project"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-123.json"
rm -rf "$SHARED_PROJECT"
cp -r "$BONGOS_ROOT/script/bongos/fixtures/hello" "$SHARED_PROJECT"
cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "notes": {"enabled": false}
}
JSON
# The log is appended to across starts: only what this start writes counts.
LOG_LINES_BEFORE=$(wc -l <"$APP_LOG" 2>/dev/null || echo 0)
launch "$SHARED_PROJECT" "$SHARED_PROJECT/Main.kt"
wait_for_window
wait_for_title 'Main\.kt'
poll 60 "a rendered frame" ui_rendered
wait_for_settled
shot shared-files-notes-off
frame_has_ui shared-files-notes-off || fail "shared-files-notes-off shows no UI"
tail -n "+$((LOG_LINES_BEFORE + 1))" "$APP_LOG" >"$SHARED_SCRATCH/start.log"
if grep -qE 'Failed to load (user|global) settings' "$SHARED_SCRATCH/start.log"; then
  fail "the app reported a settings error with notes.enabled false: $(grep -E 'Failed to load (user|global) settings' "$SHARED_SCRATCH/start.log" | head -n 3)"
fi
[ -s "$SHARED_SCRATCH/start.log" ] || fail "this start wrote nothing to $APP_LOG"
quit_app
cp "$RUN/config-backup/settings-123.json" "$SETTINGS_FILE"
say "smoke: the app started on a settings file with notes.enabled false and logged no settings error ($(wc -l <"$SHARED_SCRATCH/start.log") log lines of the start)"
