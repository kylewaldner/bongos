# Scenario for feature 88-worker-bee-dark. Sourced by script/bongos/smoke after the base flow (the app is
# quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the
# proxy and the helpers of lib.sh.
#
# settings.json holds the Emacs base keymap and the dark mode with Worker Bee Dark as the dark theme.
# The scenario captures the calm window (the Work panel open, the editor focused) and the command
# palette typed with "task f", as full 1280x800 frames, and checks the surface colors:
#   calm: the most frequent color is #1e1f22 (editor), at least 20000 pixels of #2b2d30 (chrome),
#     fewer than 100 pixels of #000000.
#   picker: at least 20000 pixels of #2b2d30, at least 3000 more pixels of #2e436e (selected row) than
#     the calm frame, fewer than 100 pixels of #141414.
# The scenario leaves the app quit and restores settings.json; it never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 88-worker-bee-dark skipped under BONGOS_STOCK=1: the stock run has no Worker Bee Dark"
  return 0
fi

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
PROJ="$RUN/worker-bee"

command -v convert >/dev/null || { echo "bongos: ImageMagick is not installed; the scenario needs it" >&2; exit 1; }

fail() {
  echo "bongos: $*" >&2
  exit 1
}

# <$1> is the shot name. Capture a full frame and require it to show a UI.
capture() {
  shot "$1"
  frame_has_ui "$1" || fail "$1 shows no UI"
  say "smoke: screenshot $RUN/$1.png"
}

# The number of pixels of <$2> (like "#2b2d30") in frame <$1>. The two leftmost columns are
# left out: the X server paints them black in every frame, whatever the app draws.
count_color() {
  local hex
  hex=$(printf '%s' "${2#\#}" | tr 'A-F' 'a-f')
  convert "$RUN/$1.png" -chop 2x0 -format %c histogram:info: |
    awk -v want="#${hex}" '
      { n = $1; sub(/:/, "", n); if (match($0, /#[0-9A-Fa-f]+/)) {
          c = tolower(substr($0, RSTART, 7)); if (c == want) total += n } }
      END { print total + 0 }'
}

# The most frequent color of frame <$1>, like "#1e1f22".
top_color() {
  convert "$RUN/$1.png" -format %c histogram:info: |
    awk '{ n = $1; sub(/:/, "", n); if (match($0, /#[0-9A-Fa-f]+/)) print n, tolower(substr($0, RSTART, 7)) }' |
    sort -rn | awk 'NR == 1 { print $2 }'
}

# The five most frequent colors of frame <$1>, for failure messages.
top_colors() {
  convert "$RUN/$1.png" -format %c histogram:info: |
    awk '{ n = $1; sub(/:/, "", n); if (match($0, /#[0-9A-Fa-f]+/)) print n, tolower(substr($0, RSTART, 7)) }' |
    sort -rn | awk 'NR<=5' | tr '\n' ';'
}

# ---------------------------------------------------------------------------------------------
step "Worker Bee Dark: calm window and command palette"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-88.json"
cp -r "$BONGOS_ROOT/script/bongos/fixtures/hello" "$PROJ"

cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "theme": {"mode": "dark", "light": "The Inner Light", "dark": "Worker Bee Dark"}
}
JSON

launch "$PROJ" "$PROJ/Main.kt"
wait_for_window
wait_for_title 'Main\.kt'
poll 60 "a rendered frame" ui_rendered
wait_for_settled

act keys ctrl+c w w
# Close the right dock (the project panel) so only the Work panel is docked, as in the design.
act keys ctrl+alt+b
wait_for_settled
xdo mousemove 700 500 click 1
wait_for_settled

capture design-worker-bee-calm-dark
act keys alt+x
act type_text "task f"
capture design-worker-bee-picker-dark
act keys ctrl+g

quit_app
cp "$RUN/config-backup/settings-88.json" "$SETTINGS_FILE"

top=$(top_color design-worker-bee-calm-dark)
[ "$top" = "#1e1f22" ] || fail "calm: the most frequent color is $top, not #1e1f22 (top: $(top_colors design-worker-bee-calm-dark))"
chrome_calm=$(count_color design-worker-bee-calm-dark "#2b2d30")
[ "$chrome_calm" -ge 20000 ] || fail "calm: only $chrome_calm pixels of #2b2d30 (top: $(top_colors design-worker-bee-calm-dark))"
n=$(count_color design-worker-bee-calm-dark "#000000")
[ "$n" -lt 100 ] || fail "calm: $n pixels of #000000 (want fewer than 100)"

n=$(count_color design-worker-bee-picker-dark "#2b2d30")
[ "$n" -ge 20000 ] || fail "picker: only $n pixels of #2b2d30 (top: $(top_colors design-worker-bee-picker-dark))"
calm=$(count_color design-worker-bee-calm-dark "#2e436e")
picker=$(count_color design-worker-bee-picker-dark "#2e436e")
[ $((picker - calm)) -ge 3000 ] || fail "picker: #2e436e covers $picker pixels, the calm frame $calm: the selected row is missing (top: $(top_colors design-worker-bee-picker-dark))"
n=$(count_color design-worker-bee-picker-dark "#141414")
[ "$n" -lt 100 ] || fail "picker: $n pixels of #141414 (want fewer than 100)"
say "smoke: worker bee dark: #2e436e calm=$calm, picker=$picker"
