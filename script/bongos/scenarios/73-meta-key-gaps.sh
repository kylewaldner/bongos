# Scenario for feature 73-meta-key-gaps. Sourced by script/bongos/smoke after the base flow (the app
# is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY,
# the proxy and the helpers of lib.sh.
#
# Alt is Meta on Linux. Main.kt holds one line and is rewritten before launch; the scenario saves
# with C-x C-s and reads the file on disk.
#   1. The comment `// One two. Three four.` on a fresh line: M-a (backward-sentence) then M-k
#      (kill-sentence) removes the second sentence.
#   2. `fooBar foo` on another line: M-/ (dabbrev-expand) turns the second word into `fooBar`.
#   3. M-g g (goto-line) opens a prompt (the bottom rows change) and Enter closes it.
# The scenario leaves the app quit and restores Main.kt and global_settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 73-meta-key-gaps skipped under BONGOS_STOCK=1: the stock run has no Emacs keymap"
  return 0
fi

GLOBAL_FILE="$HOME/$BONGOS_CONFIG_PATH/global_settings.json"
MAIN="$RUN/project/Main.kt"
STRIP_ROWS=40

command -v import >/dev/null || { echo "bongos: ImageMagick is not installed; the scenario needs it" >&2; exit 1; }

fail() {
  echo "bongos: $*" >&2
  exit 1
}

# The md5 of the bottom STRIP_ROWS rows of the app window, where the prompt and the status bar are.
bottom_hash() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  DISPLAY="$BONGOS_DISPLAY" import -window root \
    -crop "${WIDTH}x${STRIP_ROWS}+${X}+$((Y + HEIGHT - STRIP_ROWS))" rgb:- | md5sum
}

main_is() { [ "$(cat "$MAIN")" = "$(printf "$1")" ]; }

# save_and_expect <expected text>: saves with C-x C-s and waits for Main.kt to read the text.
save_and_expect() {
  keys ctrl+x ctrl+s
  poll 30 "Main.kt to read $1" main_is "$1" || fail "Main.kt is $(od -c "$MAIN" | head -n5)"
}

# ---------------------------------------------------------------------------------------------
step "Meta keys: sentences, dabbrev and goto-line on Alt"
mkdir -p "$RUN/config-backup"
cp "$GLOBAL_FILE" "$RUN/config-backup/global-73.json"
cp "$MAIN" "$RUN/config-backup/Main-73.kt"
grep -v '"base_keymap"' "$RUN/config-backup/global-73.json" >"$GLOBAL_FILE"
printf 'base\n' >"$MAIN"

launch
wait_for_window
wait_for_title 'Main\.kt'
poll 60 "a rendered frame" ui_rendered
wait_for_settled

# 1. M-a then M-k keeps the first sentence of the comment.
keys ctrl+Home ctrl+e Return
type_text '// One two. Three four.'
keys alt+a
keys alt+k
save_and_expect 'base\n// One two.\n'

# 2. M-/ completes `foo` from `fooBar` (Enter inside the comment continues it with `// `).
keys ctrl+e Return
type_text 'fooBar foo'
keys alt+slash
save_and_expect 'base\n// One two.\n// fooBar fooBar\n'

# 3. M-g g opens the goto-line prompt; a line number and Enter close it.
closed=$(bottom_hash)
act keys alt+g g
type_text 1
wait_for_settled
open=$(bottom_hash)
[ "$open" != "$closed" ] || fail "M-g g changed nothing at the bottom of the window"
act keys Return
wait_for_settled
[ "$(bottom_hash)" != "$open" ] || fail "Enter did not close the goto-line prompt"
# The prompt is closed and the cursor moved to line 1: a typed character lands at the start of it.
type_text x
save_and_expect 'xbase\n// One two.\n// fooBar fooBar\n'

quit_app

cp "$RUN/config-backup/global-73.json" "$GLOBAL_FILE"
cp "$RUN/config-backup/Main-73.kt" "$MAIN"
say "smoke: scenario 73-meta-key-gaps passed"
