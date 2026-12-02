# Scenario for feature 70-macos-meta-key. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh.
#
# Linux never changes Meta: Alt is Meta whatever `emacs.macos_meta_key` says. The scenario:
#   1. writes `"emacs": { "macos_meta_key": "command" }` to settings.json and launches;
#   2. Alt-x still opens the M-x prompt (the bottom rows change) and C-g closes it;
#   3. quits and checks that settings.json is byte for byte what the scenario wrote.
# The scenario leaves the app quit and restores settings.json and global_settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 70-macos-meta-key skipped under BONGOS_STOCK=1: the stock run has no Emacs keymap"
  return 0
fi

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
GLOBAL_FILE="$CONFIG_DIR/global_settings.json"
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

# ---------------------------------------------------------------------------------------------
step "Meta key: Command chosen, Alt is still Meta on Linux"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-70.json"
cp "$GLOBAL_FILE" "$RUN/config-backup/global-70.json"
grep -v '"base_keymap"' "$RUN/config-backup/global-70.json" >"$GLOBAL_FILE"
WRITTEN='{ "emacs": { "macos_meta_key": "command" } }'
# Write in place: a rename over the file would end the app's watch on it.
printf '%s\n' "$WRITTEN" >"$SETTINGS_FILE"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-70-written.json"

launch
wait_for_window
wait_for_title 'Main\.kt'
poll 60 "a rendered frame" ui_rendered
wait_for_settled

closed=$(bottom_hash)
act keys alt+x
act type_text "toggle"
open=$(bottom_hash)
[ "$open" != "$closed" ] || fail "Alt-x changed nothing at the bottom of the window with macos_meta_key set to command"
act keys ctrl+g
[ "$(bottom_hash)" != "$open" ] || fail "C-g did not close the prompt"

quit_app
cmp -s "$SETTINGS_FILE" "$RUN/config-backup/settings-70-written.json" \
  || fail "settings.json changed during the run: $(cat "$SETTINGS_FILE")"
say "smoke: scenario 70-macos-meta-key passed"

cp "$RUN/config-backup/settings-70.json" "$SETTINGS_FILE"
cp "$RUN/config-backup/global-70.json" "$GLOBAL_FILE"
