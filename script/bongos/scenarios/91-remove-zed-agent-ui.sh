# Scenario for feature 91-remove-zed-agent-ui. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY,
# the proxy and the helpers of lib.sh.
#
# The profile is the old-profile fixtures of the unit tests (crates/bongos/test_data/old_profile): a
# settings.json with the whole removed `agent` block, agent_servers, context_servers and the agent font
# sizes, and a keymap.json with rows for agent::ToggleFocus, assistant::InlineAssist and the agents
# sidebar. The third fixture, the window state with an open agent panel and sidebar, is a row of the
# window database; a shell scenario cannot seed that database (its schema is private to the app), so
# the restore of that state is covered by the unit tests, and this scenario covers the settings file and
# the keymap file.
# The scenario checks that:
#   - the app starts on the old profile and the log shows no settings error;
#   - at window widths of 800 and 1600 the old profile draws the same window as a clean profile with the
#     same other settings: the title bar, the editor area and the status bar match pixel for pixel, so
#     no agent panel, no agent button and no sidebar is drawn (the bottom right corner, where a
#     notice about the keymap rows shows, is left out of the comparison; the frames of both are saved);
#   - the keymap still binds beside the agent rows: a row added to the fixture's rows (f9, editor::Copy
#     in the Editor context) copies a line, a yank duplicates it, and the saved file has it twice. The
#     fixture's own live row (Workspace context) does not fire from a key press, so it is not asserted;
#     the unit test checks that it loads;
#   - the keymap notice is captured: it names the four agent rows (checked by the unit test; the
#     harness cannot read text off the screen);
#   - M-x with the old command names ("agent: new thread", ...) lists no row (the bare words "agent" and
#     "assistant" fuzzy-match unrelated rows, so they cannot be used): a filter with no match shows
#     the counter "0/0" like a nonsense filter (the crop of the counter is compared with ImageMagick);
#   - a plan chat starts on a task with C-c c n (a fake Codex records its start, the chat record is written);
#   - the settings editor opens on the old profile (captured for a reader).
# The harness has no way to read text off the screen: the text of the keymap notice, and the rows of the
# settings editor (LLM providers and edit prediction present, no agent row) are captured as frames for a
# reader and not asserted.
# Left out, because the app has no hook that fakes a provider: a staged file's commit message generation
# and an edit prediction shown from a provider. Both need a model endpoint; the harness only blocks the
# network.
# The scenario leaves the app quit, restores settings.json and keymap.json, and never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 91-remove-zed-agent-ui skipped under BONGOS_STOCK=1: the stock run has the agent"
  return 0
fi

command -v compare >/dev/null || { echo "bongos: ImageMagick is not installed; the scenario needs it" >&2; exit 1; }

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
KEYMAP_FILE="$CONFIG_DIR/keymap.json"
LOG_FILE="$HOME/$BONGOS_LOG_PATH"
OLD_PROFILE="$BONGOS_ROOT/crates/bongos/test_data/old_profile"
PROJ="$RUN/remove-agent"
REPO=/tmp/agent-src/billing
WORK_ROOT="$HOME/.bongos"
PROJECT_DIR="$WORK_ROOT/projects/billing"
FIXTURES="$BONGOS_ROOT/crates/bongos_chat/test-fixtures"
CHAT_BIN="$RUN/agent-chat-bin"
export FAKE_CLI_LOG="$RUN/agent-fake-cli.log"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)

for tool in git python3; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  exit 1
}

mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-91.json"
if [ -f "$KEYMAP_FILE" ]; then
  cp "$KEYMAP_FILE" "$RUN/config-backup/keymap-91.json"
else
  : >"$RUN/config-backup/no-keymap-91"
fi

scenario_exit() {
  local rc=$?
  set +e
  cp "$RUN/config-backup/settings-91.json" "$SETTINGS_FILE"
  if [ -f "$RUN/config-backup/keymap-91.json" ]; then
    cp "$RUN/config-backup/keymap-91.json" "$KEYMAP_FILE"
  else
    rm -f "$KEYMAP_FILE"
  fi
  (exit "$rc")
  cleanup
}
trap scenario_exit EXIT

# --- Profiles ---------------------------------------------------------------------------------

# write_old_settings [extra]: the old settings fixture with `"base_keymap": "Emacs"`, no cursor blink and
# the optional extra top level keys (a string ending in a comma) inserted after the opening brace.
write_old_settings() {
  local extra="${1:-}"
  sed "0,/^{\$/s||{\n  \"base_keymap\": \"Emacs\",\n  \"cursor_blink\": false,\n  $extra|" "$OLD_PROFILE/settings.json" >"$SETTINGS_FILE"
}

# The same other settings, with none of the removed keys.
write_clean_settings() {
  cat >"$SETTINGS_FILE" <<'JSON'
{
  "base_keymap": "Emacs",
  "cursor_blink": false,
  "ui_font_size": 17
}
JSON
}

first_line_twice() { [ "$(grep -c '^fun main() {$' "$PROJ/Main.kt" 2>/dev/null || echo 0)" -eq 2 ]; }

# --- Input and pixels -------------------------------------------------------------------------

capture() {
  shot "$1"
  frame_has_ui "$1" || fail "$1 shows no UI"
  say "smoke: screenshot $RUN/$1.png"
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

palette_frame() {
  act keys alt+x
  act type_text "$2"
  capture "$1"
  act keys ctrl+g
}

counter_diff() {
  local out
  out=$(compare -metric AE -extract 60x24+860+94 "$RUN/$1.png" "$RUN/$2.png" null: 2>&1 || true)
  printf '%s' "$out" | awk '{ print int($1) }'
}

# crop_diff <frame a> <frame b> <width> <height>: the pixels that differ outside the bottom right corner
# above the status bar (where the keymap notice shows): the part above that corner, the part left of it
# and the status bar.
crop_diff() {
  local a=$1 b=$2 w=$3 h=$4 total=0 n geometry
  for geometry in "${w}x$((h - 470))+0+0" "$((w - 520))x440+0+$((h - 470))" "${w}x30+0+$((h - 30))"; do
    n=$(compare -metric AE -extract "$geometry" "$RUN/$a.png" "$RUN/$b.png" null: 2>&1 || true)
    total=$((total + $(printf '%s' "$n" | awk '{ print int($1) }')))
  done
  echo "$total"
}

launch_project() {
  launch "$PROJ" "$PROJ/Main.kt"
  wait_for_window
  wait_for_title 'Main\.kt'
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

# profile_frames <label>: the frames at 800 and at 1600 of the app just launched.
profile_frames() {
  resize 800
  xdo mousemove 300 300 click 1
  wait_for_settled
  xdo mousemove 5 790
  wait_for_settled
  capture "agent-$1-800"
  resize 1600
  capture "agent-$1-1600"
}

# --- Setup ------------------------------------------------------------------------------------
step "Remove the agent UI: setup, a screen wide enough for 1600"
cp -r "$BONGOS_ROOT/script/bongos/fixtures/hello" "$PROJ"
kill "$XVFB_PID" 2>/dev/null || true
wait "$XVFB_PID" 2>/dev/null || true
BONGOS_SCREEN=1600x900x24 start_display

# ---------------------------------------------------------------------------------------------
step "Remove the agent UI: the old profile starts with no settings error"
write_old_settings
# The fixture's rows plus one live row of ours on f9 in the Editor context: the fixture's own live row
# is in the Workspace context, where editor::Copy does not fire from a key press.
python3 -I -c 'import json, sys
rows = json.load(open(sys.argv[1]))
rows.append({"context": "Editor", "bindings": {"f9": "editor::Copy"}})
json.dump(rows, open(sys.argv[2], "w"), indent=2)' "$OLD_PROFILE/keymap.json" "$KEYMAP_FILE"
log_before=$(wc -l <"$LOG_FILE" 2>/dev/null || echo 0)
settings_errors() {
  tail -n +$((log_before + 1)) "$LOG_FILE" | grep -iE 'settings.*(error|failed|invalid)|(error|failed|invalid).*settings' | head -n3 | cut -c1-200 || true
}
launch_project
errs=$(settings_errors)
[ -z "$errs" ] || fail "the log reports a settings error: $errs"
say "smoke: the old settings file and keymap start with no settings error in the log"

# ---------------------------------------------------------------------------------------------
step "Remove the agent UI: no panel, button or sidebar at 800 and 1600"
profile_frames old
OLD_H=$(eval "$(xdo getwindowgeometry --shell "$WIN")"; echo "$HEIGHT")

# ---------------------------------------------------------------------------------------------
step "Remove the agent UI: the live keymap row binds"
resize 1280
xdo mousemove 160 127 click --repeat 3 --delay 100 1
wait_for_settled
keys F9
wait_for_settled
xdo mousemove 400 199 click 1
wait_for_settled
act keys ctrl+y
keys ctrl+x ctrl+s
wait_for_settled
poll 30 "Main.kt with the first line twice" first_line_twice
say "smoke: ctrl-alt-shift-c (editor::Copy) and a yank duplicated the line: the row after the agent rows binds"

# ---------------------------------------------------------------------------------------------
step "Remove the agent UI: M-x lists no agent command"
palette_frame agent-palette-nonsense "qqzzxxqq"
palette_frame agent-palette-control "task f"
control=$(counter_diff agent-palette-control agent-palette-nonsense)
[ "$control" -gt 0 ] || fail "palette control: the counter of \"task f\" looks like the counter of a nonsense filter; the comparison cannot tell rows from none"
for word in "agent: new thread" "agent: toggle focus" "assistant: inline assist" "agent: open settings"; do
  name=agent-palette-${word//[^a-z]/-}
  palette_frame "$name" "$word"
  diff=$(counter_diff "$name" agent-palette-nonsense)
  say "smoke: palette filter \"$word\": $diff counter pixels differ from a nonsense filter (control $control)"
  [ "$diff" -eq 0 ] || fail "palette filter \"$word\" lists rows: its counter differs from a nonsense filter by $diff pixels (control $control)"
done

# ---------------------------------------------------------------------------------------------
step "Remove the agent UI: the settings editor opens on the old profile"
act keys alt+x
act type_text "settings: open editor"
act keys Return
wait_for_settled
capture agent-settings-editor
act keys ctrl+x k
errs=$(settings_errors)
[ -z "$errs" ] || fail "the log reports a settings error after opening the settings editor: $errs"
quit_app

# ---------------------------------------------------------------------------------------------
step "Remove the agent UI: a clean profile draws the same window"
cp "$RUN/config-backup/settings-91.json" "$SETTINGS_FILE"
write_clean_settings
rm -f "$KEYMAP_FILE"
# The file was saved with its first line twice; the clean frames must show the same text.
cp "$BONGOS_ROOT/script/bongos/fixtures/hello/Main.kt" "$PROJ/Main.kt"
launch_project
profile_frames clean
quit_app
cp "$BONGOS_ROOT/script/bongos/fixtures/hello/Main.kt" "$PROJ/Main.kt"
for width in 800 1600; do
  d=$(crop_diff "agent-old-$width" "agent-clean-$width" "$width" "$OLD_H")
  say "smoke: window $width wide: $d pixels differ between the old profile and a clean profile"
  [ "$d" -eq 0 ] || fail "at $width wide the old profile draws differently from a clean profile ($d pixels): an agent panel, button or sidebar is drawn"
done

# ---------------------------------------------------------------------------------------------
step "Remove the agent UI: a chat starts from the Chats panel"
mkdir -p "$CHAT_BIN" /tmp/agent-src
: >"$FAKE_CLI_LOG"
cat >"$CHAT_BIN/codex" <<SH
#!/bin/sh
FAKE_CLI_LOG='$FAKE_CLI_LOG'
FAKE_CLI_HOME='$HOME'
export FAKE_CLI_LOG FAKE_CLI_HOME
exec '$FIXTURES/fake-codex' "\$@"
SH
chmod +x "$CHAT_BIN/codex"
git init -q -b main "$REPO"
printf '# billing\n' >"$REPO/README.md"
git -C "$REPO" add README.md
git -C "$REPO" "${GIT_ID[@]}" commit -qm "first commit"
write_old_settings "\"project_repository\": { \"enabled\": false }, \"chats\": { \"enabled\": true, \"channels\": false, \"agents\": { \"codex\": { \"command\": \"$CHAT_BIN/codex\" } } }, \"work\": { \"repositories\": [ { \"name\": \"billing\", \"path\": \"$REPO\", \"deployments\": true, \"merge_is_ship\": true, \"branch_template\": \"{slug}\" } ] },"
mkdir -p "$WORK_ROOT/oneoffs"
launch_project
xdo mousemove 600 300 click 1
wait_for_settled
act keys ctrl+c w p n
act type_text Billing
act keys Return
assert_file "$PROJECT_DIR/task.toml"
python3 -I -c 'import re, sys
p = sys.argv[1]
t = open(p).read()
line = "repositories = [\"billing\"]"
if re.search(r"^repositories = .*$", t, re.M):
    t = re.sub(r"^repositories = .*$", line, t, count=1, flags=re.M)
else:
    t = re.sub(r"^(title = .*)$", lambda m: m.group(1) + "\n" + line, t, count=1, flags=re.M)
open(p, "w").write(t)' "$PROJECT_DIR/project.toml"
act keys ctrl+c w shift+n
act type_text billing
act keys Return
act type_text "Prorate invoices"
act keys Return
assert_file "$PROJECT_DIR/tasks/prorate-invoices/task.toml"
act keys ctrl+c w f
act type_text prorate
act keys Return
xdo mousemove 600 300 click 1
wait_for_settled
act keys ctrl+c c n
act type_text codex
act keys Return
act type_text "plan:"
act keys Return
assert_file "$FAKE_CLI_LOG" '^codex start$'
assert_file "$PROJECT_DIR/tasks/prorate-invoices/chats/"*.toml '^agent = "codex"'
capture agent-chat-started
errs=$(settings_errors)
[ -z "$errs" ] || fail "the log reports a settings error with the Chats panel: $errs"
quit_app

say "smoke: remove the agent UI: the old profile starts clean, no agent panel, button, sidebar or command, a chat starts"
