# Scenario for feature 76-remove-selection-controls. Sourced by script/bongos/smoke after the base
# flow (the app is quit), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the
# proxy and the helpers of lib.sh.
#
# Setup: a settings.json (written in place, cursor blink off) that holds the legacy keys
# `toolbar.selections_menu: false` and `search.button: true`, and a small Rust project.
#   1. The app starts with no error toast and no settings error in the log.
#   2. With a Rust file open at window widths of 800 and 1600: the toolbar has exactly two buttons,
#      evenly spaced, hovering a remaining button changes the screen and hovering the slot between
#      them, where the Selection Controls button stood, does not. The project search tab's toolbar is capture-only.
#   3. `editor: add selection below` from the palette adds a second cursor.
#   4. With the default `status_bar.project_search_button` (shown) the magnifier is in the status bar
#      and the project search key opens a search tab. With `status_bar.project_search_button: false`
#      (the legacy `search.button: true` still present) the magnifier is gone and the key still opens
#      search; with it true again the magnifier returns. The settings editor is not driven.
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
  "cursor_blink": false,
  "toolbar": { "selections_menu": false },
  "search": { "button": true }
}
JSON
}

# write_bar_settings <true|false>: the legacy keys plus the new key, which must win over search.button.
write_bar_settings() {
  cat >"$SETTINGS_FILE" <<JSON
{
  "cursor_blink": false,
  "toolbar": { "selections_menu": false },
  "search": { "button": true },
  "status_bar": { "project_search_button": $1 }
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
# The hover checks watch the toolbar and the editor below it (where a tooltip is drawn), not the
# status bar, which repaints on its own.
hover_hash() {
  DISPLAY="$BONGOS_DISPLAY" import -window root -crop 300x180+$((HOVER_W - 300))+30 +repage rgb:- | md5sum
}
hover_changed() { [ "$(hover_hash)" != "$HOVER_BEFORE" ]; }

toolbar_check() {
  local label=$1 width=$2 centers count first last pitch i prev cur
  HOVER_W=$width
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
  # main.rs has no code actions, so the row holds exactly two buttons: search and the editor settings
  # dropdown. The Selection Controls dropdown sat between them: hover the midpoint.
  [ "$count" -eq 2 ] || fail "toolbar $label at $width: $count buttons found, expected 2 (search and editor settings)"
  first=$(echo "$centers" | head -n1)
  last=$(echo "$centers" | tail -n1)
  local hx hy=$(((TOOLBAR_Y1 + TOOLBAR_Y2) / 2)) t0 waited
  hx=$(awk -v a="$first" -v b="$last" 'BEGIN { printf "%d", (a + b) / 2 }')
  # A positive control: hovering a remaining button changes the screen (its hover highlight or
  # tooltip), so the check below could see a change. It also tells how long a change takes.
  xdo mousemove 5 790
  wait_for_settled
  HOVER_BEFORE=$(hover_hash)
  t0=$SECONDS
  xdo mousemove "${last%.*}" "$hy"
  poll 20 "a hover change over the last button" hover_changed ||
    fail "toolbar $label at $width: hovering the last button changed nothing"
  waited=$((SECONDS - t0))
  xdo mousemove 5 790
  wait_for_settled
  HOVER_BEFORE=$(hover_hash)
  xdo mousemove "$hx" "$hy"
  # Twice the positive control's time plus a margin: a change in that window is a hover effect.
  if poll $((2 * waited + 4)) "no change at the removed button's slot" hover_changed 2>/dev/null; then
    capture "toolbar-hover-$label-$width"
    fail "toolbar $label at $width: hovering $hx,$hy, where the Selection Controls button stood, changed the screen"
  fi
  kill -0 "$APP_PID" 2>/dev/null || fail "toolbar $label at $width: the app exited during the hover check"
  say "smoke: hovered $hx,$hy, where the Selection Controls button stood: the screen stayed the same for $((2 * waited + 4)) seconds"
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
step "Selection controls: the project search status bar button, shown by default and hidden by its key"
BAR_Y1=877
tabs_hash() {
  DISPLAY="$BONGOS_DISPLAY" import -window root -crop 680x28+50+35 +repage rgb:- | md5sum
}
tabs_changed() { [ "$(tabs_hash)" != "$TABS_BASE" ]; }
tabs_base() { [ "$(tabs_hash)" = "$TABS_BASE" ]; }
glyph_score() {
  convert "$RUN/$1.png" -crop "800x30+0+870" +repage "$RUN/bar-$1.png"
  { compare -metric RMSE -subimage-search "$RUN/bar-$1.png" "$RUN/magnifier.png" null: 2>&1 || true; } | sed -n 's/.*(\([0-9.e-]*\)).*/\1/p' | head -n1
}
glyph_present() { awk -v s="$1" 'BEGIN { exit !(s < 0.01) }'; }
bar_glyph_live() {
  shot bar-live
  glyph_present "$(glyph_score bar-live)"
}
bar_glyph_gone() {
  shot bar-live
  ! glyph_present "$(glyph_score bar-live)"
}
# open_search_and_close: the project search key opens a search tab (the tab bar changes), which is then closed.
open_search_and_close() {
  act keys ctrl+shift+f
  act type_text first
  act keys Return
  poll 30 "the project search key to open a search tab" tabs_changed
  wait_for_settled
  capture "$1"
  palette "pane: close active item"
  poll 30 "the search tab to close" tabs_base
  wait_for_settled
}
# Close the earlier search tab, leaving the Rust tab: a new tab must come from the key.
palette "pane: close other items"
wait_for_settled
xdo mousemove 5 790
wait_for_settled
TABS_BASE=$(tabs_hash)
capture bar-button-on
# The magnifier, cut out of this frame; the checks below look for it in other frames. The crop is a
# fixed place (x 517 to 531, y 877 to 893 at the 800 wide window after add selection below): it is
# brittle if the status bar's items change, but the non-empty check below fails loudly then.
convert "$RUN/bar-button-on.png" -crop "14x16+517+877" +repage "$RUN/magnifier.png"
[ "$(convert "$RUN/magnifier.png" -format %k info:)" -ge 3 ] || fail "no magnifier glyph in the status bar with the button shown"
open_search_and_close search-key
# The new key hides the button although search.button is still true.
write_bar_settings false
poll 60 "the magnifier to leave the status bar" bar_glyph_gone
wait_for_settled
capture bar-button-off
off_score=$(glyph_score bar-button-off)
say "smoke: magnifier match with the button hidden: $off_score"
! glyph_present "$off_score" || fail "the magnifier is still in the status bar with status_bar.project_search_button false (match $off_score)"
[ "$(convert "$RUN/bar-button-on.png" -crop 14x16+517+877 +repage rgb:- | md5sum)" != "$(convert "$RUN/bar-button-off.png" -crop 14x16+517+877 +repage rgb:- | md5sum)" ] ||
  fail "the magnifier's place is the same with the button shown and hidden"
open_search_and_close search-key-hidden
write_bar_settings true
poll 30 "the magnifier to return with the button shown" bar_glyph_live
say "smoke: magnifier match after the button is shown again: $(glyph_score bar-live)"
quit_app
trap - EXIT
cp "$RUN/config-backup/settings-76.json" "$SETTINGS_FILE"
trap cleanup EXIT
