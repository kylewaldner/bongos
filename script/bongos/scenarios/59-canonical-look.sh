# Scenario for feature 59-canonical-look. Sourced by script/bongos/smoke after the base flow (the app is
# quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the
# proxy and the helpers of lib.sh.
#
# settings.json holds the Emacs base keymap and both theme names, with the mode dark and then light.
# For each mode the scenario captures the calm window (the Work panel open, the editor focused) and the
# command palette typed with "task f", as full 1280x800 frames, and checks the surface colors:
#   dark calm: the most frequent color is #000000.
#   dark picker: at least 20000 pixels of #141414.
#   light calm: the most frequent color is #ffffff and at least 20000 pixels of #f7f8fa.
#   light picker: fewer than 100 pixels of #141414 (icon antialiasing yields a few), and the border color #dfe1e5 covers at least 500 more pixels inside the picker's box
#     (580x470 at +352+78) than the same box in the calm light frame (the picker dims the window behind it).
# A last capture with the theme key removed shows the defaults; it is informational and asserts nothing.
# The scenario leaves the app quit and restores settings.json; it never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 59-canonical-look skipped under BONGOS_STOCK=1: the stock run has no canonical look"
  return 0
fi

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
PROJ="$RUN/look"

command -v convert >/dev/null || { echo "bongos: ImageMagick is not installed; the scenario needs it" >&2; exit 1; }

fail() {
  echo "bongos: $*" >&2
  exit 1
}

# <$1> is the mode, "dark" or "light". Both theme names are always explicit.
write_settings() {
  cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "theme": {"mode": "$1", "light": "The Inner Light", "dark": "True Dark"}
}
JSON
}

write_default_settings() {
  cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs"
}
JSON
}

# <$1> is the shot name. Capture a full frame and require it to show a UI.
capture() {
  shot "$1"
  frame_has_ui "$1" || fail "$1 shows no UI"
  say "smoke: screenshot $RUN/$1.png"
}

# The number of pixels of <$2> (like "#141414") in frame <$1>, or only inside the crop geometry <$3> (like "580x470+352+78").
count_color() {
  local hex
  hex=$(printf '%s' "${2#\#}" | tr 'A-F' 'a-f')
  convert "$RUN/$1.png" ${3:+-crop "$3" +repage} -format %c histogram:info: |
    awk -v want="#${hex}" '
      { n = $1; sub(/:/, "", n); if (match($0, /#[0-9A-Fa-f]+/)) {
          c = tolower(substr($0, RSTART, 7)); if (c == want) total += n } }
      END { print total + 0 }'
}

# The most frequent color of frame <$1>, like "#000000".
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

# The calm window, then the palette with "task f" typed. <$1> is "dark" or "light".
round() {
  local tone="$1"
  capture "design-look-calm-$tone"
  act keys alt+x
  act type_text "task f"
  capture "design-look-picker-$tone"
  act keys ctrl+g
}

# ---------------------------------------------------------------------------------------------
step "Canonical look: calm window and command palette, dark and light"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-59.json"
cp -r "$BONGOS_ROOT/script/bongos/fixtures/hello" "$PROJ"

write_settings dark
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

round dark
act write_settings light
round light

# Informational: the theme key removed shows the defaults of default.json. No assertion.
write_default_settings
wait_for_settled
capture design-look-default-dark

quit_app
cp "$RUN/config-backup/settings-59.json" "$SETTINGS_FILE"

top=$(top_color design-look-calm-dark)
[ "$top" = "#000000" ] || fail "dark calm: the most frequent color is $top, not #000000 (top: $(top_colors design-look-calm-dark))"
n=$(count_color design-look-picker-dark "#141414")
[ "$n" -ge 20000 ] || fail "dark picker: only $n pixels of #141414 (top: $(top_colors design-look-picker-dark))"

top=$(top_color design-look-calm-light)
[ "$top" = "#ffffff" ] || fail "light calm: the most frequent color is $top, not #ffffff (top: $(top_colors design-look-calm-light))"
n=$(count_color design-look-calm-light "#f7f8fa")
[ "$n" -ge 20000 ] || fail "light calm: only $n pixels of #f7f8fa (top: $(top_colors design-look-calm-light))"

n=$(count_color design-look-picker-light "#141414")
[ "$n" -lt 100 ] || fail "light picker: $n pixels of #141414 (want fewer than 100)"
calm=$(count_color design-look-calm-light "#dfe1e5" 580x470+352+78)
picker=$(count_color design-look-picker-light "#dfe1e5" 580x470+352+78)
[ $((picker - calm)) -ge 500 ] || fail "light picker: inside the picker's box #dfe1e5 covers $picker pixels, the calm frame $calm: the picker border is missing (top: $(top_colors design-look-picker-light))"
say "smoke: canonical look: calm light #dfe1e5=$calm, picker light #dfe1e5=$picker (inside the picker box)"
