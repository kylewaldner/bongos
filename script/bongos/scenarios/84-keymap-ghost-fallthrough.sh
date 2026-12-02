# Scenario for feature 84-keymap-ghost-fallthrough. Sourced by script/bongos/smoke after the base flow
# (the app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh.
#
# Emacs is the default base keymap, so the scenario drops the base flow's VSCode pin from
# global_settings.json, as 06 and 07 do. No Zed key may run behind an Emacs key:
#   1. In Main.kt, C-n moves down a line and opens no new file: after typing and C-x C-s the file
#      ends with the typed text and the window title still names Main.kt.
#   2. C-x waits for its next key. After a two second wait (a real wait, past gpui's pending-key
#      timeout) nothing was cut: C-g ends the chord and the first line of Main.kt is still there.
#   3. In the terminal, C-n goes to the shell: the window title is the same and no file opened.
#   4. In the project panel, C-x waits too: after the wait and C-g, the project holds the same
#      files, and Main.kt is still there.
# The scenario leaves the app quit and restores Main.kt and global_settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 84-keymap-ghost-fallthrough skipped under BONGOS_STOCK=1: the stock run has no Emacs default"
  return 0
fi

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
GLOBAL_FILE="$CONFIG_DIR/global_settings.json"
PROJECT="$RUN/project"
MAIN="$PROJECT/Main.kt"

fail() {
  echo "bongos: $*" >&2
  exit 1
}

window_title() { xdo getwindowname "$WIN" 2>/dev/null; }

# The project's files, without the repository's own bookkeeping.
project_listing() { (cd "$PROJECT" && find . -path ./.git -prune -o -print | LC_ALL=C sort); }

main_ends_with_zz() { [ -f "$MAIN" ] && tail -c 3 "$MAIN" | tr -d '\n' | grep -q 'zz$'; }

# ---------------------------------------------------------------------------------------------
step "Keymap ghosts: C-n and C-x run no Zed command"
mkdir -p "$RUN/config-backup"
cp "$GLOBAL_FILE" "$RUN/config-backup/global-84.json"
cp "$MAIN" "$RUN/config-backup/Main-84.kt"
grep -v '"base_keymap"' "$RUN/config-backup/global-84.json" >"$GLOBAL_FILE"

launch
wait_for_window
wait_for_title 'Main\.kt'
poll 60 "a rendered frame" ui_rendered
wait_for_settled
first_line=$(head -n1 "$MAIN")
[ -n "$first_line" ] || fail "Main.kt has no first line"
listing_before=$(project_listing)

# 1. C-n in the editor moves down; it does not open a new file.
keys ctrl+End
keys ctrl+n
type_text "zz"
keys ctrl+x ctrl+s
poll 30 "Main.kt to end with zz" main_ends_with_zz || fail "Main.kt does not end with zz: $(tail -c 40 "$MAIN" | od -c | head -n3)"
title_matches 'Main\.kt' || fail "the title no longer names Main.kt after C-n: $(window_title)"
[ "$(project_listing)" = "$listing_before" ] || fail "the project files changed after C-n: $(project_listing)"
shot ghost-editor

# 2. C-x waits for the next key, so nothing is cut after the pause.
keys ctrl+Home
sleep 1
keys ctrl+x
sleep 2
keys ctrl+g
keys ctrl+x ctrl+s
sleep 1
grep -qF -- "$first_line" "$MAIN" || fail "the first line of Main.kt is gone after C-x and a pause"
title_matches 'Main\.kt' || fail "the title no longer names Main.kt after C-x: $(window_title)"

# 3. C-n in the terminal goes to the shell.
act keys ctrl+grave
wait_for_terminal
wait_for_settled
title_terminal=$(window_title)
keys ctrl+n
sleep 1
[ "$(window_title)" = "$title_terminal" ] || fail "C-n in the terminal changed the title from '$title_terminal' to '$(window_title)'"
[ "$(project_listing)" = "$listing_before" ] || fail "the project files changed after C-n in the terminal"
shot ghost-terminal

# 4. C-x in the project panel waits for the next key: nothing is cut.
act keys ctrl+shift+e
keys ctrl+x
sleep 2
keys ctrl+g
sleep 1
[ -f "$MAIN" ] || fail "Main.kt is gone after C-x in the project panel"
[ "$(project_listing)" = "$listing_before" ] || fail "the project files changed after C-x in the project panel: $(project_listing)"
shot ghost-project-panel

quit_app
cp "$RUN/config-backup/Main-84.kt" "$MAIN"
cp "$RUN/config-backup/global-84.json" "$GLOBAL_FILE"
