# Scenario for feature 91-remove-zed-agent-ui. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY,
# the proxy and the helpers of lib.sh.
#
# The profile is the old-profile fixtures of the unit tests (crates/bongos/test_data/old_profile): a
# settings.json with the whole removed `agent` block, agent_servers, context_servers and the agent font
# sizes, and a keymap.json with rows for agent::ToggleFocus, assistant::InlineAssist and the agents
# sidebar. The third fixture, the window state with an open agent panel and sidebar, is a row of the
# window database; the harness has no way to seed that database from a shell scenario, so the restore
# of that state is covered by the unit tests, and this scenario covers the settings file and the keymap
# file.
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
#   - a plan chat starts on a task with C-c c n (a fake Claude records its start, the chat record is written);
#   - the settings editor opens on the old profile (captured for a reader);
#   - the language model providers that stayed work, against a fake Ollama server on 127.0.0.1 (the
#     app reaches it through `language_models.ollama.api_url` and `edit_predictions.ollama.api_url`
#     with NO_PROXY=127.0.0.1): with a file staged in a git project, the Git panel's generate commit
#     message action sends a chat request to the fake and the commit box changes, and typing in the
#     editor makes the edit prediction path send a generate request to the fake (the frames are saved).
# The harness has no way to read text off the screen: the text of the keymap notice, the commit message
# and the predicted text, and the rows of the settings editor (LLM providers and edit prediction
# present, no agent row) are captured as frames for a reader and not asserted.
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
  [ -z "${OLLAMA_PID:-}" ] || { kill "$OLLAMA_PID" 2>/dev/null; wait "$OLLAMA_PID" 2>/dev/null; }
  unset NO_PROXY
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

first_line_twice() { [ "$(grep -c '^fun main() {$' "$PROJ/Main.kt" 2>/dev/null || true)" = 2 ]; }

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
  # The palette filters 1309 rows on a software renderer: the frame can settle after the first letter, so let the typed text land.
  sleep 3
  capture "$1"
  act keys ctrl+g
}

# pixel_diff <frame a> <frame b> <geometry>: the number of pixels that differ in the crop. ImageMagick's
# compare exits 0 for equal crops, 1 for different ones and 2 on an error; an error, or an answer that is
# not a number, fails the scenario instead of reading as 0.
pixel_diff() {
  local out rc=0 n
  out=$(compare -metric AE -extract "$3" "$RUN/$1.png" "$RUN/$2.png" null: 2>&1) || rc=$?
  [ "$rc" -le 1 ] || fail "compare failed (status $rc) on $1 and $2 at $3: $out"
  n=$(printf '%s' "$out" | awk '{ print $1 }')
  [[ "$n" =~ ^[0-9]+$ ]] || fail "compare printed no pixel count for $1 and $2 at $3: $out"
  echo "$n"
}

counter_diff() { pixel_diff "$1" "$2" 60x24+860+94; }

# crop_diff <frame a> <frame b> <width> <height>: the pixels that differ outside the bottom right corner
# above the status bar (where the keymap notice shows): the part above that corner, the part left of it
# and the status bar.
crop_diff() {
  local a=$1 b=$2 w=$3 h=$4 total=0 n geometry
  for geometry in "${w}x$((h - 470))+0+0" "$((w - 520))x440+0+$((h - 470))" "${w}x30+0+$((h - 30))"; do
    n=$(pixel_diff "$a" "$b" "$geometry") || exit 1
    total=$((total + n))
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
say "smoke: F9 (editor::Copy) and a yank duplicated the line: the row after the agent rows binds"

# ---------------------------------------------------------------------------------------------
step "Remove the agent UI: M-x lists no agent command"
palette_frame agent-palette-nonsense "qqzzxxqq"
palette_frame agent-palette-control "task f"
control=$(counter_diff agent-palette-control agent-palette-nonsense) || fail "comparing the palette control frames failed"
[ "$control" -gt 0 ] || fail "palette control: the counter of \"task f\" looks like the counter of a nonsense filter; the comparison cannot tell rows from none"
for word in "agent: new thread" "agent: toggle focus" "assistant: inline assist" "agent: open settings"; do
  name=agent-palette-${word//[^a-z]/-}
  palette_frame "$name" "$word"
  diff=$(counter_diff "$name" agent-palette-nonsense) || fail "comparing the palette frame for \"$word\" failed"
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
# A frame of the clean profile at 1600 with the palette open, for the positive control below.
palette_frame agent-clean-palette-1600 "task f"
quit_app
cp "$BONGOS_ROOT/script/bongos/fixtures/hello/Main.kt" "$PROJ/Main.kt"
for width in 800 1600; do
  d=$(crop_diff "agent-old-$width" "agent-clean-$width" "$width" "$OLD_H") || fail "comparing the old and clean profile frames at $width wide failed"
  say "smoke: window $width wide: $d pixels differ between the old profile and a clean profile"
  [ "$d" -eq 0 ] || fail "at $width wide the old profile draws differently from a clean profile ($d pixels): an agent panel, button or sidebar is drawn"
done
# Positive control: the crops see something drawn in the window (the palette, open in the area the crops
# cover), so a 0 above is a match and not a comparison that cannot see.
d=$(crop_diff agent-clean-1600 agent-clean-palette-1600 1600 "$OLD_H") || fail "comparing the clean frame and the palette frame failed"
say "smoke: crop control: $d pixels differ between the clean window and the clean window with the palette open"
[ "$d" -gt 0 ] || fail "crop control: an open palette changes no pixel of the compared crops; the comparison cannot see a drawn panel"

# ---------------------------------------------------------------------------------------------
step "Remove the agent UI: a chat starts"
mkdir -p "$CHAT_BIN" /tmp/agent-src
: >"$FAKE_CLI_LOG"
cat >"$CHAT_BIN/claude" <<SH
#!/bin/sh
FAKE_CLI_LOG='$FAKE_CLI_LOG'
export FAKE_CLI_LOG
exec '$FIXTURES/fake-claude' "\$@"
SH
chmod +x "$CHAT_BIN/claude"
git init -q -b main "$REPO"
printf '# billing\n' >"$REPO/README.md"
git -C "$REPO" add README.md
git -C "$REPO" "${GIT_ID[@]}" commit -qm "first commit"
write_old_settings "\"project_repository\": { \"enabled\": false }, \"chats\": { \"enabled\": true, \"channels\": false, \"agents\": { \"claude\": { \"command\": \"$CHAT_BIN/claude\" } } }, \"work\": { \"repositories\": [ { \"name\": \"billing\", \"path\": \"$REPO\", \"deployments\": true, \"merge_is_ship\": true, \"branch_template\": \"{slug}\" } ] },"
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
act type_text claude
act keys Return
act type_text "plan:"
act keys Return
assert_file "$FAKE_CLI_LOG" '^claude start$'
chat_record_written() {
  local f
  for f in "$PROJECT_DIR"/tasks/prorate-invoices/chats/*.toml; do
    [ -f "$f" ] && grep -q '^agent = "claude"' "$f" && return 0
  done
  return 1
}
poll 30 "a chat record for claude" chat_record_written
capture agent-chat-started
errs=$(settings_errors)
[ -z "$errs" ] || fail "the log reports a settings error with chats on: $errs"
quit_app

# ---------------------------------------------------------------------------------------------
step "Remove the agent UI: commit message generation and edit prediction through a fake Ollama"
OLLAMA_LOG="$RUN/fake-ollama.log"
OLLAMA_PORT_FILE="$RUN/fake-ollama.port"
GIT_PROJ="$RUN/remove-agent-git"
rm -f "$OLLAMA_LOG" "$OLLAMA_PORT_FILE"
python3 -I -u "$BONGOS_ROOT/script/bongos/fixtures/fake_ollama.py" "$OLLAMA_PORT_FILE" "$OLLAMA_LOG" >>"$RUN/fake-ollama.out" 2>&1 &
OLLAMA_PID=$!
poll 15 "the fake Ollama server" test -s "$OLLAMA_PORT_FILE"
OLLAMA_URL="http://127.0.0.1:$(cat "$OLLAMA_PORT_FILE")"
export NO_PROXY=127.0.0.1
# The old settings, with the models of the agent block pointed at the fake and the providers configured.
python3 -I -c 'import json, re, sys
src, dest, url = sys.argv[1:4]
text = "".join(line for line in open(src) if not line.lstrip().startswith("//"))
s = json.loads(text)
s["base_keymap"] = "Emacs"
s["cursor_blink"] = False
model = {"provider": "ollama", "model": "fake-chat"}
s["agent"]["default_model"] = model
s["agent"]["commit_message_model"] = model
s["language_models"] = {"ollama": {"api_url": url, "auto_discover": True}}
s["edit_predictions"] = {"provider": "ollama", "ollama": {"api_url": url, "model": "qwen2.5-coder:7b-base"}}
json.dump(s, open(dest, "w"), indent=2)' "$OLD_PROFILE/settings.json" "$SETTINGS_FILE" "$OLLAMA_URL"
cp -r "$BONGOS_ROOT/script/bongos/fixtures/hello" "$GIT_PROJ"
git init -q -b main "$GIT_PROJ"
git -C "$GIT_PROJ" add Main.kt
git -C "$GIT_PROJ" "${GIT_ID[@]}" commit -qm "first commit"
printf '\n// greet the user\n' >>"$GIT_PROJ/Main.kt"
git -C "$GIT_PROJ" add Main.kt
log_before=$(wc -l <"$LOG_FILE" 2>/dev/null || echo 0)
launch "$GIT_PROJ" "$GIT_PROJ/Main.kt"
wait_for_window
wait_for_title 'Main\.kt'
poll 60 "a rendered frame" ui_rendered
wait_for_settled
poll 30 "the model list request" file_has "$OLLAMA_LOG" '^GET /api/tags '
errs=$(settings_errors)
[ -z "$errs" ] || fail "the log reports a settings error with the fake Ollama: $errs"
# The Git panel, with the staged file, and the commit message box.
act keys alt+x
act type_text "git panel: toggle"
act keys Return
capture agent-commit-before
act keys alt+x
act type_text "git: generate commit message"
act keys Return
poll 30 "the chat request of the commit message" file_has "$OLLAMA_LOG" '^POST /api/chat .*"model":"fake-chat"'
grep -qE '^POST /api/chat .*greet the user' "$OLLAMA_LOG" || fail "the chat request of the commit message does not carry the staged change"
wait_for_settled
capture agent-commit-after
changed=$(pixel_diff agent-commit-before agent-commit-after "$(identify -format '%wx%h+0+0' "$RUN/agent-commit-before.png")") || fail "comparing the commit message frames failed"
say "smoke: the window changed: $changed pixels differ before and after generating a commit message (the request log above shows the request)"
[ "$changed" -gt 0 ] || fail "generating a commit message changed no pixel of the window"
# The edit prediction: typing in the editor makes the app ask the fake for a completion.
xdo mousemove 400 199 click 1
wait_for_settled
act type_text "val x = "
poll 30 "the generate request of the edit prediction" file_has "$OLLAMA_LOG" '^POST /api/generate .*"model":"qwen2.5-coder:7b-base"'
wait_for_settled
capture agent-edit-prediction
errs=$(settings_errors)
[ -z "$errs" ] || fail "the log reports a settings error after the fake Ollama requests: $errs"
quit_app
kill "$OLLAMA_PID" 2>/dev/null || true
wait "$OLLAMA_PID" 2>/dev/null || true
OLLAMA_PID=""
unset NO_PROXY

say "smoke: remove the agent UI: the old profile starts clean, no agent panel, button, sidebar or command, a chat starts, a commit message and an edit prediction come from a fake Ollama"
