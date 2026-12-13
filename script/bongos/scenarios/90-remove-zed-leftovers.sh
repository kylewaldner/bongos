# Scenario for feature 90-remove-zed-leftovers. Sourced by script/bongos/smoke after the base flow (the app
# is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the
# proxy and the helpers of lib.sh.
#
# settings.json is an old Zed-era file: the "One Dark" theme, the "Zed (Default)" icon theme, a .ZedMono
# font family and every removed key (calls, the title bar sign-in keys, telemetry, auto_update,
# server_url, collaboration_panel, jupyter, repl, the remote connection keys and read_ssh_config).
# The scenario checks that:
#   - the app starts and the log shows no settings error;
#   - the theme selector opens (captured as theme-picker.png for the reader);
#   - the command palette filtered by "zed: sign in to your zed account", "remote: open a remote ssh project",
#     "repl: run all cells in the notebook session" and "import zed settings and keymap" lists no row: a filter with
#     no match shows the counter "0/0" like a nonsense filter, while a filter with matches ("task f")
#     shows another counter. Only a crop of the counter is compared, with ImageMagick.
# The harness has no way to read text off the screen (no OCR, no accessibility dump), so the names of the
# bundled themes and the entries of the Help menu are not asserted here; the theme picker and the
# palette frames are captured for a reader.
# The scenario leaves the app quit and restores settings.json; it never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 90-remove-zed-leftovers skipped under BONGOS_STOCK=1: the stock run keeps these settings"
  return 0
fi

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
PROJ="$RUN/remove-zed"

command -v compare >/dev/null || { echo "bongos: ImageMagick is not installed; the scenario needs it" >&2; exit 1; }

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

# palette_frame <name> <text>: open the command palette, type <text>, capture frame <name>, close it.
palette_frame() {
  act keys alt+x
  act type_text "$2"
  capture "$1"
  act keys ctrl+g
}

# The number of pixels that differ between the match counter crops of frames <$1> and <$2>. The
# counter ("0/0", "1/74") sits at the right of the palette input line; the crop covers it and nothing
# the typed text changes.
counter_diff() {
  local out
  out=$(compare -metric AE -extract 60x24+860+94 "$RUN/$1.png" "$RUN/$2.png" null: 2>&1 || true)
  printf '%s' "$out" | awk '{ print int($1) }'
}

# ---------------------------------------------------------------------------------------------
step "Remove Zed leftovers: an old settings file still opens"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-90.json"
cp -r "$BONGOS_ROOT/script/bongos/fixtures/hello" "$PROJ"

cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "theme": "One Dark",
  "icon_theme": "Zed (Default)",
  "buffer_font_family": ".ZedMono",
  "ui_font_family": ".ZedMono",
  "calls": { "mute_on_join": true, "share_on_join": true },
  "title_bar": {
    "show_onboarding_banner": false,
    "show_user_picture": false,
    "show_user_menu": false,
    "show_sign_in": false
  },
  "audio": { "experimental.input_audio_device": null },
  "telemetry": { "diagnostics": false, "metrics": false, "anthropic_retention": true },
  "auto_update": false,
  "server_url": "https://example.invalid",
  "collaboration_panel": { "dock": "left" },
  "jupyter": { "enabled": false, "kernel_selections": { "python": "conda-base" } },
  "repl": { "max_columns": 64, "max_lines": 16, "output_max_height_lines": 4, "output_max_width_columns": 4 },
  "ssh_connections": [{ "host": "example.invalid", "projects": [] }],
  "wsl_connections": [{ "distro_name": "Ubuntu", "projects": [] }],
  "dev_container_connections": [],
  "read_ssh_config": true
}
JSON

LOG_FILE="$HOME/$BONGOS_LOG_PATH"
log_before=$(wc -l <"$LOG_FILE" 2>/dev/null || echo 0)

# Settings errors the app logged since this scenario launched it.
settings_errors() {
  tail -n +$((log_before + 1)) "$LOG_FILE" | grep -iE 'settings.*(error|failed|invalid)|(error|failed|invalid).*settings' | head -n3 | cut -c1-200 || true
}

launch "$PROJ" "$PROJ/Main.kt"
wait_for_window
wait_for_title 'Main\.kt'
poll 60 "a rendered frame" ui_rendered
wait_for_settled

capture remove-zed-start
errs=$(settings_errors)
[ -z "$errs" ] || fail "the log reports a settings error: $errs"

# ---------------------------------------------------------------------------------------------
step "Remove Zed leftovers: theme picker and palette filters"
palette_frame remove-zed-nonsense "qqzzxxqq"
palette_frame remove-zed-control "task f"
control=$(counter_diff remove-zed-control remove-zed-nonsense)
[ "$control" -gt 0 ] || fail "palette control: the counter of \"task f\" looks like the counter of a nonsense filter; the comparison cannot tell rows from none"

# Each filter names a removed command, long enough that no other row fuzzy-matches it.
for word in "zed: sign in to your zed account" "remote: open a remote ssh project" "repl: run all cells in the notebook session" "import zed settings and keymap"; do
  name=remove-zed-palette-${word//[^a-z]/-}
  palette_frame "$name" "$word"
  diff=$(counter_diff "$name" remove-zed-nonsense)
  say "smoke: palette filter \"$word\": $diff counter pixels differ from a nonsense filter (control $control)"
  [ "$diff" -eq 0 ] || fail "palette filter \"$word\" lists rows: its counter differs from a nonsense filter by $diff pixels (control $control)"
done

act keys alt+x
act type_text "theme selector"
act keys Return
capture theme-picker
act keys ctrl+g

quit_app
cp "$RUN/config-backup/settings-90.json" "$SETTINGS_FILE"

errs=$(settings_errors)
[ -z "$errs" ] || fail "the log reports a settings error by the end of the run: $errs"
say "smoke: remove zed leftovers: an old settings file opens, no palette row for zed, repl, remote or import"
