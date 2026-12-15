# Scenario for feature 93-import-bongos-settings. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY,
# the proxy and the helpers of lib.sh.
#
# A source folder holds settings.json (another theme, the Emacs keymap and the in-app path prompt),
# keymap.json, themes/imported.json and a credentials.json. Through M-x "import bongos settings", the
# scenario types the folder in the path prompt and accepts the confirmation:
#   1. The config folder's settings.json, keymap.json and themes/imported.json equal the source files,
#      each replaced file has a backup beside it, credentials.json was not copied, and the frame shows
#      the imported theme (its editor color) without a restart.
#   2. A second run makes a second backup of each file.
#   3. A source whose settings.json misses a comma changes nothing: the sha256 sums of every file in
#      the config folder are the same before and after.
# The scenario leaves the app quit and restores the config folder; it never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 93-import-bongos-settings skipped under BONGOS_STOCK=1: the stock run has no settings import"
  return 0
fi

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
PROJ="$RUN/import-project"
SRC="$RUN/import-source"
BAD="$RUN/import-bad-source"
SNAPSHOT="$RUN/config-backup/config-93"

command -v convert >/dev/null || { echo "bongos: ImageMagick is not installed; the scenario needs it" >&2; exit 1; }

fail() {
  echo "bongos: $*" >&2
  exit 1
}

# The most frequent color of frame <$1>, like "#1e1f22".
top_color() {
  convert "$RUN/$1.png" -format %c histogram:info: |
    awk '{ n = $1; sub(/:/, "", n); if (match($0, /#[0-9A-Fa-f]+/)) print n, tolower(substr($0, RSTART, 7)) }' |
    sort -rn | awk 'NR == 1 { print $2 }'
}

# The sha256 sums of every file under the config folder, with relative names.
config_sums() { (cd "$CONFIG_DIR" && find . -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum); }

# The number of backups of <$1> (a path relative to the config folder).
backup_count() { find "$CONFIG_DIR" -path "$CONFIG_DIR/$1.*.bak" -type f | wc -l; }

backups_at_least() { [ "$(backup_count "$1")" -ge "$2" ]; }

# import_from <folder> [confirm]: M-x import, type the folder in the path prompt, accept.
import_from() {
  act keys alt+x
  type_text "import bongos settings"
  act keys Return
  # The prompt opens with a starting folder in it: clear that first.
  keys ctrl+a ctrl+k
  type_text "$1"
  act keys Return
  # A good source asks for a confirmation, whose Import button is the default; a refused one only toasts.
  if [ "${2:-}" = confirm ]; then
    act keys Return
  fi
}

# ---------------------------------------------------------------------------------------------
step "Import bongos settings: replace, back up, skip credentials, apply the theme"
mkdir -p "$RUN/config-backup"
rm -rf "$SNAPSHOT"
cp -a "$CONFIG_DIR" "$SNAPSHOT"
cp -r "$BONGOS_ROOT/script/bongos/fixtures/hello" "$PROJ"

mkdir -p "$SRC/themes" "$BAD"
sed -e 's/Worker Bee Dark/Imported Check/g' -e 's/#1e1f22ff/#123456ff/g' \
  "$BONGOS_ROOT/assets/themes/worker-bee/worker-bee.json" >"$SRC/themes/imported.json"
grep -q '#123456ff' "$SRC/themes/imported.json" || fail "the imported theme has no editor color to check"
cat >"$SRC/settings.json" <<JSON
{
  "base_keymap": "Emacs",
  "use_system_path_prompts": false,
  "theme": {"mode": "dark", "light": "The Inner Light", "dark": "Imported Check"}
}
JSON
cat >"$SRC/keymap.json" <<JSON
[
  { "context": "Workspace", "bindings": { "ctrl-alt-shift-q": "menu::Cancel" } }
]
JSON
echo '{"token": "never copy me"}' >"$SRC/credentials.json"
cat >"$BAD/settings.json" <<JSON
{
  "base_keymap": "Emacs"
  "ui_font_size": 16
}
JSON

# The base keymap and the path prompt are pinned in the app's own settings, as a user would have them.
cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "use_system_path_prompts": false,
  "theme": {"mode": "dark", "light": "The Inner Light", "dark": "Worker Bee Dark"}
}
JSON

cp "$SETTINGS_FILE" "$RUN/config-backup/settings-93-before.json"

launch "$PROJ" "$PROJ/Main.kt"
wait_for_window
wait_for_title 'Main\.kt'
poll 60 "a rendered frame" ui_rendered
wait_for_settled
shot import-before
frame_has_ui import-before || fail "import-before shows no UI"
before=$(top_color import-before)
[ "$before" != "#123456" ] || fail "the editor already shows the imported color before the import"

import_from "$SRC" confirm
poll 30 "the settings backup" backups_at_least settings.json 1
poll 30 "the imported settings" cmp -s "$SRC/settings.json" "$SETTINGS_FILE"
cmp -s "$SRC/keymap.json" "$CONFIG_DIR/keymap.json" || fail "keymap.json differs from the source"
cmp -s "$SRC/themes/imported.json" "$CONFIG_DIR/themes/imported.json" || fail "themes/imported.json differs from the source"
[ ! -e "$CONFIG_DIR/credentials.json" ] || fail "credentials.json was copied into the config folder"
[ "$(backup_count settings.json)" -eq 1 ] || fail "settings.json has $(backup_count settings.json) backups, not 1"
cmp -s "$RUN/config-backup/settings-93-before.json" "$(find "$CONFIG_DIR" -maxdepth 1 -name 'settings.json.*.bak' | head -n1)" || fail "the settings.json backup is not the earlier settings"
# The theme file and the settings land together, and the frame follows them a moment later.
shows_imported_theme() { shot import-after && [ "$(top_color import-after)" = "#123456" ]; }
poll 30 "the frame to show the imported theme" shows_imported_theme || true
frame_has_ui import-after || fail "import-after shows no UI"
after=$(top_color import-after)
[ "$after" = "#123456" ] || fail "the frame shows $after, not the imported theme's #123456, without a restart"
say "smoke: import: editor color $before -> $after"

# 2. A second run makes a second backup.
import_from "$SRC" confirm
poll 30 "the second settings backup" backups_at_least settings.json 2
[ "$(backup_count settings.json)" -eq 2 ] || fail "settings.json has $(backup_count settings.json) backups after the second run, not 2"
[ "$(backup_count keymap.json)" -eq 2 ] || fail "keymap.json has $(backup_count keymap.json) backups after the second run, not 2"
cmp -s "$SRC/settings.json" "$SETTINGS_FILE" || fail "settings.json differs from the source after the second run"

# 3. A source that misses a comma changes nothing.
sums_before=$(config_sums)
# The refusal is a toast at the bottom right, which a script cannot read; it shows as a change there.
corner() { convert "$RUN/$1.png" -gravity SouthEast -crop 40%x30%+0+0 +repage "$RUN/$2.png"; }
shot import-refused-pre
corner import-refused-pre import-refused-pre-corner
import_from "$BAD"
shows_refusal_toast() {
  shot import-refused && corner import-refused import-refused-corner || return 1
  [ "$(compare -metric AE "$RUN/import-refused-pre-corner.png" "$RUN/import-refused-corner.png" null: 2>&1 || true)" != 0 ]
}
poll 30 "the refusal toast" shows_refusal_toast
frame_has_ui import-refused || fail "import-refused shows no UI"
sums_after=$(config_sums)
[ "$sums_before" = "$sums_after" ] || fail "a refused import changed the config folder: $(diff <(echo "$sums_before") <(echo "$sums_after"))"

quit_app
sums_final=$(config_sums)
[ "$sums_before" = "$sums_final" ] || fail "a refused import changed the config folder by the time the app quit: $(diff <(echo "$sums_before") <(echo "$sums_final"))"
find "$CONFIG_DIR" -mindepth 1 -delete
cp -a "$SNAPSHOT/." "$CONFIG_DIR/"
