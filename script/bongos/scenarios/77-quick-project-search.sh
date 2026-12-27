# Scenario for feature 77-quick-project-search. Sourced by script/bongos/smoke after the base flow
# (the app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh.
#
# Emacs is the default base keymap, so the scenario drops the base flow's VSCode pin from
# global_settings.json. A fixture directory qps/ in the project holds three files that carry the
# word `quickneedle`: alpha.kt, beta.md and notes/gamma.kt.
#   1. M-? opens quick project search in the default modal style; the query matches the three
#      files (quick-modal.png); C-g closes it.
#   2. With project_search.quick_style set to minibuffer, M-? opens it in the strip (the bottom rows
#      change, quick-minibuffer.png).
#   3. C-c C-b hands the session over to a project search buffer: the strip closes and the results
#      show in a buffer (quick-to-buffer.png).
#   4. M-i asks for an include pattern and M-e for an exclude pattern, each in the open session;
#      `*.kt` then `**/notes/**` leave one match (quick-filters.png).
# The scenario leaves the app quit and restores global_settings.json and removes qps/.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 77-quick-project-search skipped under BONGOS_STOCK=1: the stock run has no Emacs default"
  return 0
fi

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
GLOBAL_FILE="$CONFIG_DIR/global_settings.json"
FIXTURE="$RUN/project/qps"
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

# The md5 of the whole app window.
window_hash() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  DISPLAY="$BONGOS_DISPLAY" import -window root -crop "${WIDTH}x${HEIGHT}+${X}+${Y}" rgb:- | md5sum
}

# ---------------------------------------------------------------------------------------------
step "Quick project search: modal, minibuffer, to buffer, include and exclude"
mkdir -p "$RUN/config-backup" "$FIXTURE/notes"
cp "$GLOBAL_FILE" "$RUN/config-backup/global-77.json"
printf 'val alpha = "quickneedle"\n' >"$FIXTURE/alpha.kt"
printf 'quickneedle in beta\n' >"$FIXTURE/beta.md"
printf 'val gamma = "quickneedle"\n' >"$FIXTURE/notes/gamma.kt"
grep -v '"base_keymap"' "$RUN/config-backup/global-77.json" >"$GLOBAL_FILE"

launch
wait_for_window
wait_for_title 'Main\.kt'
poll 60 "a rendered frame" ui_rendered
wait_for_settled

# 1. Modal style, the default.
closed=$(window_hash)
act keys alt+question
[ "$(window_hash)" != "$closed" ] || fail "M-? changed nothing in the window"
act type_text quickneedle
wait_for_settled
shot quick-modal
say "smoke: screenshot $RUN/quick-modal.png"
act keys ctrl+g
wait_for_settled

# 2. Minibuffer style: the setting is read live.
sed -i '1s/^{$/{\n  "minibuffer": { "style": "minibuffer" },\n  "project_search": { "quick_style": "minibuffer" },/' "$GLOBAL_FILE"
grep -q '"quick_style": "minibuffer"' "$GLOBAL_FILE" || fail "the quick_style pin is missing from $GLOBAL_FILE (its first line is not a bare {)"
wait_for_settled
closed=$(bottom_hash)
act keys alt+question
[ "$(bottom_hash)" != "$closed" ] || fail "M-? in minibuffer style changed nothing at the bottom of the window"
act type_text quickneedle
wait_for_settled
shot quick-minibuffer
say "smoke: screenshot $RUN/quick-minibuffer.png"

# 3. C-c C-b hands the results over to a project search buffer and closes the strip.
strip_open=$(bottom_hash)
act keys ctrl+c ctrl+b
wait_for_settled
[ "$(bottom_hash)" != "$strip_open" ] || fail "C-c C-b left the quick search strip as it was"
shot quick-to-buffer
say "smoke: screenshot $RUN/quick-to-buffer.png"

# 4. Include and exclude patterns on a fresh session.
act keys alt+question
act type_text quickneedle
wait_for_settled
before_filters=$(window_hash)
act keys alt+i
act type_text '*.kt'
keys Return
wait_for_settled
act keys alt+e
act type_text '**/notes/**'
keys Return
wait_for_settled
[ "$(window_hash)" != "$before_filters" ] || fail "the include and exclude patterns changed nothing in the window"
shot quick-filters
say "smoke: screenshot $RUN/quick-filters.png"
act keys ctrl+g

quit_app
cp "$RUN/config-backup/global-77.json" "$GLOBAL_FILE"
rm -rf "$FIXTURE"
