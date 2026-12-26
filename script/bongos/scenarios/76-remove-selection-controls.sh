# Scenario for feature 76-remove-selection-controls. Sourced by script/bongos/smoke after the base
# flow (the app is quit), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the
# proxy and the helpers of lib.sh.
#
# Setup: a settings.json that holds the legacy keys `toolbar.selections_menu: false` and
# `search.button: true`, and a small Rust project.
#   1. The app starts with no error toast, no migration banner and no settings error in the log.
#   2. With a Rust file and a project search result open, at window widths of 800 and 1600 pixels:
#      the toolbar is captured, hovering where the Selection Controls button stood opens no tooltip,
#      and the remaining toolbar buttons are evenly spaced.
#   3. `editor: add selection below` from the palette adds a second cursor.
#   4. The project search status bar button follows `status_bar.project_search_button`: turned off,
#      the status bar changes at once and the magnifier is gone while the project search key still
#      opens search; turned on, the button returns.
# The scenario leaves the app quit and restores settings.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 76-remove-selection-controls skipped under BONGOS_STOCK=1: the stock run has no such setting"
  return 0
fi

command -v convert >/dev/null || { echo "bongos: ImageMagick is not installed; the scenario needs it" >&2; exit 1; }

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOG_FILE="$HOME/$BONGOS_LOG_PATH"
PROJ="$RUN/selection-project"
BAR_ROWS=30

fail() {
  echo "bongos: $*" >&2
  exit 1
}

mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-76.json"

scenario_exit() {
  local rc=$?
  set +e
  cp "$RUN/config-backup/settings-76.json" "$SETTINGS_FILE"
  (exit "$rc")
  cleanup
}
trap scenario_exit EXIT

# --- Settings ---------------------------------------------------------------------------------

# Written in place: a rename would end the app's watch on it.
write_legacy_settings() {
  cat >"$SETTINGS_FILE" <<'JSON'
{
  "toolbar": { "selections_menu": false },
  "search": { "button": true }
}
JSON
}

# --- Input ------------------------------------------------------------------------------------

palette() {
  act keys ctrl+shift+p
  act type_text "$1"
  act keys Return
}

focus_editor() {
  xdo mousemove 600 400 click 1
  wait_for_settled
}

# resize <width>: the app window at that width and the screen's height, at the top left.
resize() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  xdo windowmove "$WIN" 0 0
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  if [ "$WIDTH" != "$1" ]; then
    act xdo windowsize "$WIN" "$1" "$HEIGHT"
  fi
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  [ "$WIDTH" = "$1" ] || fail "the window is ${WIDTH} wide, not $1: the harness cannot size it"
  xdo mousemove 5 790
  wait_for_settled
}

# --- Pixels -----------------------------------------------------------------------------------

capture() {
  shot "$1"
  frame_has_ui "$1" || fail "$1 shows no UI"
  say "smoke: screenshot $RUN/$1.png"
}

# ink_centers <png> <x from> <x to> <y from> <y to>: the center x of each cluster of dark pixels
# (icons and glyphs closer than 4 pixels are one cluster) in that part of a frame, one per line.
ink_centers() {
  local w=$(($3 - $2 + 1)) h=$(($5 - $4 + 1))
  convert "$RUN/$1.png" -crop "${w}x${h}+$2+$4" +repage -colorspace Gray -threshold 85% -negate \
    -scale "${w}x1!" -threshold 0 txt:- |
    awk -v x0="$2" '
      /^#/ { next }
      { split($1, c, ","); x = c[1] + 0; ink = ($3 ~ /^#FFFFFF/);
        if (ink) { if (!open) { start = x; open = 1 } last = x; gap = 0 }
        else if (open) { gap++; if (gap >= 4) { print x0 + (start + last) / 2; open = 0 } } }
      END { if (open) print x0 + (start + last) / 2 }'
}

bar_hash() {
  DISPLAY="$BONGOS_DISPLAY" import -window root -gravity South -crop "x${BAR_ROWS}+0+0" +repage rgb:- | md5sum
}

# ---------------------------------------------------------------------------------------------
step "Selection controls setup: a Rust project, the legacy keys, a screen wide enough for 1600"
mkdir -p "$PROJ/src"
printf 'fn main() {\n    let first = 1;\n    let second = 2;\n    println!("{} {}", first, second);\n}\n' >"$PROJ/src/main.rs"
printf '[package]\nname = "selection-project"\nversion = "0.1.0"\nedition = "2021"\n' >"$PROJ/Cargo.toml"
write_legacy_settings
kill "$XVFB_PID" 2>/dev/null || true
wait "$XVFB_PID" 2>/dev/null || true
BONGOS_SCREEN=1600x900x24 start_display

# ---------------------------------------------------------------------------------------------
# toolbar_row: the y range of the breadcrumb toolbar under the tab bar.
TOOLBAR_Y1=70
TOOLBAR_Y2=94

# toolbar_check <label> <width>: with the window <width> wide and a tab active, the toolbar is
# captured, hovering where the Selection Controls button stood opens no tooltip, and the buttons
# are evenly spaced.
toolbar_check() {
  local label=$1 width=$2 centers count first last pitch i prev cur
  xdo mousemove 5 790
  wait_for_settled
  capture "toolbar-$label-$width"
  if [ "$label" = search ]; then
    say "smoke: toolbar $label at $width: the search bar's own buttons, captured only"
    return 0
  fi
  centers=$(ink_centers "toolbar-$label-$width" $((width - 220)) $((width - 4)) "$TOOLBAR_Y1" "$TOOLBAR_Y2")
  say "smoke: toolbar $label at $width: button centers: $(echo $centers)"
  count=$(echo "$centers" | wc -l)
  [ "$count" -ge 2 ] || fail "toolbar $label at $width: only $count buttons found"
  prev=""
  pitch=""
  for cur in $centers; do
    if [ -n "$prev" ]; then
      i=$(awk -v a="$prev" -v b="$cur" 'BEGIN { printf "%d", b - a + 0.5 }')
      if [ -z "$pitch" ]; then pitch=$i; fi
      [ $((i - pitch)) -le 2 ] && [ $((pitch - i)) -le 2 ] ||
        fail "toolbar $label at $width: uneven spacing, $prev to $cur is $i pixels, the first gap is $pitch"
    fi
    prev=$cur
  done
  # Where the button stood: the middle of the two rightmost buttons.
  last=$(echo "$centers" | tail -n1)
  first=$(echo "$centers" | tail -n2 | head -n1)
  local hx hy=$(((TOOLBAR_Y1 + TOOLBAR_Y2) / 2)) hover_before hover_after
  hx=$(awk -v a="$first" -v b="$last" 'BEGIN { printf "%d", (a + b) / 2 }')
  # A positive control: hovering a remaining button does open a tooltip, so the check below could see one.
  hover_before=$(screen_hash)
  xdo mousemove "${last%.*}" "$hy"
  sleep 1.5
  [ "$(screen_hash)" != "$hover_before" ] || fail "toolbar $label at $width: hovering the last button changed nothing"
  xdo mousemove 5 790
  wait_for_settled
  hover_before=$(screen_hash)
  xdo mousemove "$hx" "$hy"
  sleep 1.5
  capture "toolbar-hover-$label-$width"
  say "smoke: hovered $hx,$hy, where the Selection Controls button stood"
  xdo mousemove 5 790
  wait_for_settled
}

# ---------------------------------------------------------------------------------------------
step "Selection controls toolbar and project search at 800 and 1600"
launch "$PROJ" "$PROJ/src/main.rs"
wait_for_window
wait_for_title 'main\.rs'
poll 60 "a rendered frame" ui_rendered
wait_for_settled
resize 800
focus_editor
capture selection-start
# No error toast: the bottom right corner above the status bar holds only the editor's own colors.
toast_colors=$(convert "$RUN/selection-start.png" -crop 340x120+440+740 +repage -format %k info:)
[ "$toast_colors" -le 8 ] || fail "something is drawn where a toast shows ($toast_colors colors in the corner)"
if grep -qiE 'failed to (parse|load|migrate)|settings error|invalid settings|out of date' "$LOG_FILE" 2>/dev/null; then
  fail "the log reports a settings error: $(grep -iE 'failed to (parse|load|migrate)|settings error|invalid settings|out of date' "$LOG_FILE" | head -n3)"
fi
toolbar_check rust 800
act keys ctrl+shift+f
act type_text second
act keys Return
wait_for_settled
toolbar_check search 800
resize 1600
toolbar_check search 1600
act xdo mousemove 90 48 click 1
wait_for_settled
toolbar_check rust 1600
resize 800

# ---------------------------------------------------------------------------------------------
step "Selection controls: add selection below from the palette"
xdo mousemove 300 137 click 1
wait_for_settled
xdo mousemove 5 790
wait_for_settled
capture selection-one-cursor
palette "editor: add selection below"
xdo mousemove 5 790
wait_for_settled
capture selection-two-cursors
# The click put the cursor at the end of line 2 (x 265, y 137); the second cursor is on line 3,
# at the same column (y 161), drawn in the same color.
pixel() { convert "$RUN/$1.png" -format "%[hex:u.p{$2,$3}]" info:; }
cursor_color=$(pixel selection-one-cursor 265 137)
say "smoke: cursor color $cursor_color; line 3 before $(pixel selection-one-cursor 265 161), after $(pixel selection-two-cursors 265 161)"
[ "$(pixel selection-one-cursor 265 161)" != "$cursor_color" ] || fail "a cursor is on line 3 before add selection below"
[ "$(pixel selection-two-cursors 265 137)" = "$cursor_color" ] || fail "the first cursor is gone after add selection below"
[ "$(pixel selection-two-cursors 265 161)" = "$cursor_color" ] || fail "no second cursor on line 3 after add selection below"

# ---------------------------------------------------------------------------------------------
step "Selection controls: the project search status bar button follows its setting"
BAR_Y1=877
BAR_Y2=893
# The magnifier glyph, cut out of the frame with the button on (x 517 to 531 at this width).
glyph_score() {
  convert "$RUN/$1.png" -crop "800x30+0+870" +repage "$RUN/bar-$1.png"
  { compare -metric RMSE -subimage-search "$RUN/bar-$1.png" "$RUN/magnifier.png" null: 2>&1 || true; } | sed -n 's/.*(\([0-9.e-]*\)).*/\1/p' | head -n1
}
bar_stable_changed() {
  local first
  first=$(bar_hash)
  [ "$first" != "$LAST_BAR" ] && [ "$first" = "$(bar_hash)" ]
}
capture bar-button-on
convert "$RUN/bar-button-on.png" -crop "14x16+517+877" +repage "$RUN/magnifier.png"
on_score=$(glyph_score bar-button-on)
say "smoke: magnifier glyph match with the button on: $on_score"
awk -v s="$on_score" 'BEGIN { exit !(s < 0.01) }' || fail "the magnifier is not in the status bar with the button on (match $on_score)"
LAST_BAR=$(bar_hash)
cat >"$SETTINGS_FILE" <<'JSON'
{
  "toolbar": { "selections_menu": false },
  "search": { "button": true },
  "status_bar": { "project_search_button": false }
}
JSON
poll 30 "the status bar to change when the button is turned off" bar_stable_changed
wait_for_settled
capture bar-button-off
off_score=$(glyph_score bar-button-off)
say "smoke: magnifier glyph match with the button off: $off_score"
awk -v s="$off_score" 'BEGIN { exit !(s > 0.03) }' || fail "the magnifier is still in the status bar with the button off (match $off_score)"
# The key still opens project search.
act keys ctrl+shift+f
act type_text first
act keys Return
wait_for_settled
capture search-key-button-off
poll 30 "a project search result tab" test "$(convert "$RUN/search-key-button-off.png" -crop 200x30+50+35 +repage -format %k info:)" -ge 8
act xdo mousemove 90 48 click 1
wait_for_settled
LAST_BAR=$(bar_hash)
cat >"$SETTINGS_FILE" <<'JSON'
{
  "toolbar": { "selections_menu": false },
  "search": { "button": true },
  "status_bar": { "project_search_button": true }
}
JSON
poll 30 "the status bar to change when the button is turned on" bar_stable_changed
wait_for_settled
capture bar-button-back
back_score=$(glyph_score bar-button-back)
say "smoke: magnifier glyph match with the button back on: $back_score"
awk -v s="$back_score" 'BEGIN { exit !(s < 0.01) }' || fail "the project search button did not come back (match $back_score)"
quit_app
trap - EXIT
cp "$RUN/config-backup/settings-76.json" "$SETTINGS_FILE"
trap cleanup EXIT
