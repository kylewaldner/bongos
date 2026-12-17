# Scenario for feature 81-shell-path. Sourced by script/bongos/smoke after the base flow (the app is
# quit), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the proxy and the
# helpers of lib.sh. Debug builds only: it reads the Chats panel through `chat: dump view`
# (<logs>/chat-view.txt).
#
# The login shell is a fake: SHELL names a script made here that logs each run, then (mode "ok") puts
# a folder with a fake `claude` ahead of PATH and runs the command the capture gives it, or (mode
# "fail") prints to stderr and exits with status 3, which prints no environment. The home is the
# throwaway home of the run. The start PATH is the sandbox's PATH without any folder that holds a
# `claude`, plus a folder of its own, so the only `claude` there is lives in the fake shell's folder.
#   1. A start with the fake shell in mode ok: the shell ran once, chat health finds the fake claude
#      (`claude: ready`), `shell environment: show` lists the shell, status ready, the fake shell's
#      folder ahead of the start PATH, and no failure notice was shown.
#   2. A start with the fake shell in mode fail: the notice is shown exactly once (and not again by
#      `shell environment: show`), the report says failed and lists the start PATH without the fake
#      shell's folder, and chat health no longer finds claude.
#   3. A start in mode ok again, then in the settings editor the inherit switch off and `settings:
#      apply`: settings.json says inherit false, the report says off with the start PATH only, the
#      fake shell ran no more, and chat health no longer finds claude.
#   4. In the same page the inherit switch on again and one extra folder, then `settings: apply`: the
#      shell ran once more, the extra folder is the first entry of PATH, the fake shell's folder is
#      next, and chat health finds claude again.
# The log lines `shell environment: notice shown: ...` and `shell environment: report shown:` (the
# text of the report, indented lines after it) are what the app writes when it shows the notice and
# the report. Every wait is a poll on a file or the log with a generous bound. The scenario leaves
# the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 81-shell-path skipped under BONGOS_STOCK=1: the stock run has no shell environment service"
  return 0
fi

command -v python3 >/dev/null || { echo "bongos: python3 is not installed; the scenario needs it" >&2; exit 1; }
command -v import >/dev/null || { echo "bongos: ImageMagick is not installed; the scenario needs it" >&2; exit 1; }

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOG_FILE="$HOME/$BONGOS_LOG_PATH"
LOGS_DIR="$HOME/${BONGOS_LOG_PATH%/*}"
CHAT_VIEW="$LOGS_DIR/chat-view.txt"
FIXTURES="$BONGOS_ROOT/crates/bongos_chat/test-fixtures"
FAKE="$RUN/shell-path"
SHELL_BIN="$FAKE/shell-bin"
START_BIN="$FAKE/start-bin"
EXTRA_BIN="$FAKE/extra-bin"
FAKE_SHELL="$FAKE/shell/bash"
SHELL_MODE="$FAKE/mode"
SHELL_RUNS="$FAKE/runs.log"
export FAKE_CLI_LOG="$FAKE/fake-cli.log"
# The settings editor's page after `settings: open general` with its pane zoomed (shift-Escape, which
# makes the page the same size whatever docks are open): the inherit switch and the extra folders' Add button; after four wheel
# clicks (60 px each) the new item's field is under the item's title.
INHERIT_X=40
INHERIT_Y=579
ADD_X=37
ADD_Y=682
ITEM_X=100
ITEM_Y=470

fail() {
  echo "bongos: $*" >&2
  exit 1
}

# --- The fakes ---------------------------------------------------------------------------------

mkdir -p "$SHELL_BIN" "$START_BIN" "$EXTRA_BIN" "$FAKE/shell" "$RUN/config-backup"
: >"$FAKE_CLI_LOG"
: >"$SHELL_RUNS"
cat >"$SHELL_BIN/claude" <<SH
#!/bin/sh
FAKE_CLI_LOG='$FAKE_CLI_LOG'
export FAKE_CLI_LOG
exec '$FIXTURES/fake-claude' "\$@"
SH
chmod +x "$SHELL_BIN/claude"
# The capture runs \`<shell> -l -i -c "<cd and bongos --printenv >&0>"\`: the command is the last
# argument. A failing run prints no environment block.
cat >"$FAKE_SHELL" <<SH
#!/bin/bash
# Anything but a capture (a terminal's shell, say) is a plain bash.
if [ "\$1" != -l ] || [ "\$2" != -i ] || [ "\$3" != -c ]; then
  exec /bin/bash "\$@"
fi
mode=\$(cat '$SHELL_MODE')
printf 'run %s %s\n' "\$mode" "\${@: -1}" >>'$SHELL_RUNS'
# A bug must not turn into a loop of shells.
[ "\$(wc -l <'$SHELL_RUNS')" -lt 200 ] || exit 9
if [ "\$mode" = fail ]; then
  echo "the fake shell refuses to run" >&2
  exit 3
fi
export PATH='$SHELL_BIN':"\$PATH"
eval "\${@: -1}"
SH
chmod +x "$FAKE_SHELL"
printf ok >"$SHELL_MODE"

OLD_PATH=$PATH
OLD_SHELL=${SHELL:-}
START_PATH="$START_BIN"
IFS=: read -r -a path_folders <<<"$OLD_PATH"
for folder in "${path_folders[@]}"; do
  [ -x "$folder/claude" ] || START_PATH="$START_PATH:$folder"
done
export PATH="$START_PATH" SHELL="$FAKE_SHELL"
command -v claude >/dev/null && fail "a claude is on the start PATH: $(command -v claude)"

cp "$SETTINGS_FILE" "$RUN/config-backup/settings-81.json"
cat >"$SETTINGS_FILE" <<JSON
{
  "project_repository": { "enabled": false },
  "chats": { "enabled": true, "channels": false },
  "settings_editor": { "enabled": true },
  "shell_environment": { "inherit": true }
}
JSON

# --- Input and reading the app -------------------------------------------------------------------

click_window() { xdo mousemove --window "$WIN" "$1" "$2" click 1; }

choose() {
  act type_text "$1"
  act keys Return
}

palette() {
  act keys ctrl+shift+p
  choose "$1"
}

start_app() {
  launch
  wait_for_window
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

# The runs of the shell environment service start in the home folder; a project's own environment
# runs the shell in the project folder.
shell_runs() { { grep -c "^run .* cd $HOME;" "$SHELL_RUNS" || true; } | head -n1; }
all_runs() { wc -l <"$SHELL_RUNS"; }
runs_are() { [ "$(shell_runs)" = "$1" ]; }

LOG_MARK=0
mark_log() { LOG_MARK=$(wc -l <"$LOG_FILE"); }
log_since() { tail -n +$((LOG_MARK + 1)) "$LOG_FILE"; }
log_count() { { log_since | grep -c -- "$1" || true; } | head -n1; }
log_has() { [ "$(log_count "$1")" -ge 1 ]; }

# The notices since a start, which does not move with the marks of the reports.
STAGE_MARK=0
mark_stage() { STAGE_MARK=$(wc -l <"$LOG_FILE"); }
notice_lines() { tail -n +$((STAGE_MARK + 1)) "$LOG_FILE" | grep 'notice shown:' || true; }
notice_count() { notice_lines | grep -c . || true; }
notice_shown() { [ "$(notice_count)" -ge 1 ]; }

# The last report the app logged since the mark: the lines after `report shown:` up to the next
# timestamped line.
last_report() {
  log_since | awk '
    /report shown:/ { text = ""; on = 1; next }
    on && /^[0-9]{4}-[0-9]{2}-[0-9]{2}T/ { on = 0 }
    on { text = text $0 "\n" }
    END { printf "%s", text }'
}

# The folders of PATH in the last report, one per line.
report_path() { last_report | awk '/^PATH:$/ { on = 1; next } on { sub(/^ +/, ""); print }'; }
report_has() { last_report | grep -qE -- "$1"; }

# show_report <regex>: runs `shell environment: show` until the report it logs has a line that
# matches (the service answers a change of settings a moment later).
show_report() {
  local tries
  for tries in $(seq 12); do
    mark_log
    palette "shell environment: show"
    poll 30 "the report in the log" log_has 'report shown:'
    if report_has "$1"; then
      return 0
    fi
  done
  fail "no report matched $1: $(last_report)"
}

# dump_chats <regex>: the Chats panel's text until a line matches.
dump_chats() {
  local tries
  for tries in $(seq 12); do
    rm -f "$CHAT_VIEW"
    wait_for_settled
    palette "chat: dump view"
    assert_file "$CHAT_VIEW"
    cp "$CHAT_VIEW" "$RUN/chat-view-81-$2.txt"
    if grep -qE -- "$1" "$CHAT_VIEW"; then
      return 0
    fi
  done
  fail "the Chats panel never had a line matching $1: $(cat "$CHAT_VIEW")"
}

open_chats() {
  palette "chat: toggle panel"
  wait_for_settled
}

# open_general: `settings: open general`, the page with the shell environment rows near its top.
open_general() {
  act keys ctrl+shift+p
  act type_text "settings: open general"
  LAST_SCREEN=$(screen_hash)
  keys Return
  poll 60 "the settings editor's page" screen_changed
  wait_for_settled
}

header_says() { poll 30 "the header log line to match $1" log_has "settings editor: header: .*$1"; }

# ---------------------------------------------------------------------------------------------
step "Shell path 1: a login shell with a claude ahead of PATH; chat health finds it"
mark_log
mark_stage
start_app
poll 120 "the fake shell's first run" runs_are 1
open_chats
dump_chats '^ *claude: ready' health-ok
grep -qx 'claude --version' "$FAKE_CLI_LOG" || fail "the fake claude was not asked for its version: $(cat "$FAKE_CLI_LOG")"
show_report '^Status: ready$'
report_has "^Shell: $FAKE_SHELL\$" || fail "the report does not name the fake shell: $(last_report)"
[ "$(report_path | head -n1)" = "$SHELL_BIN" ] || fail "the fake shell's folder is not first on PATH: $(report_path)"
report_path | grep -qxF "$START_BIN" || fail "the start PATH is not kept after the shell's: $(report_path)"
[ "$(notice_count)" = 0 ] || fail "a failure notice was shown for a working shell: $(notice_lines)"
shot shell-path-ok
frame_has_ui shell-path-ok || fail "shell-path-ok.png is blank"
say "smoke: the fake shell ran once; claude found there by chat health; PATH starts with $SHELL_BIN"
quit_app

# ---------------------------------------------------------------------------------------------
step "Shell path 2: a login shell that fails shows the notice once and keeps the start PATH"
printf fail >"$SHELL_MODE"
mark_stage
start_app
poll 120 "the second run of the fake shell" runs_are 2
poll 60 "the failure notice in the log" notice_shown
wait_for_settled
shot shell-path-notice
frame_has_ui shell-path-notice || fail "shell-path-notice.png is blank"
show_report '^Status: failed: '
[ "$(notice_count)" = 1 ] || fail "the notice was not shown exactly once: $(notice_lines)"
notice_lines | grep -qF "Could not read the environment from $FAKE_SHELL: it exited with status 3" ||
  fail "the notice does not say what failed: $(notice_lines)"
[ "$(report_path | head -n1)" = "$START_BIN" ] || fail "the start PATH is not what PATH is after a failure: $(report_path)"
report_path | grep -qxF "$SHELL_BIN" && fail "the failed shell's folder is on PATH: $(report_path)"
open_chats
dump_chats '^ *claude: not found' health-failed
say "smoke: the failing shell showed the notice once; PATH is the start PATH; claude is not found"
quit_app

# ---------------------------------------------------------------------------------------------
step "Shell path 3: inherit off and Apply in the settings editor keeps the start entries and starts no shell"
printf ok >"$SHELL_MODE"
mark_log
start_app
poll 120 "the third run of the fake shell" runs_are 3
open_chats
dump_chats '^ *claude: ready' health-back
open_general
act keys shift+Escape
shot general
frame_has_ui general || fail "general.png is blank"
act click_window "$INHERIT_X" "$INHERIT_Y"
grep -qF '"inherit": false' "$SETTINGS_FILE" && fail "the switch was written before Apply: $(cat "$SETTINGS_FILE")"
mark_log
runs_before_off=$(all_runs)
palette "settings: apply"
header_says 'Applied'
poll 30 "settings.json to hold inherit false" file_has "$SETTINGS_FILE" '"inherit": false'
show_report '^Status: off$'
report_has '^Inherit: off$' || fail "the report does not say inherit is off: $(last_report)"
[ "$(report_path | head -n1)" = "$START_BIN" ] || fail "the start PATH is not what PATH is with inherit off: $(report_path)"
report_path | grep -qxF "$SHELL_BIN" && fail "the shell's folder is on PATH with inherit off: $(report_path)"
[ "$(all_runs)" = "$runs_before_off" ] || fail "the fake shell ran after inherit was turned off: $(tail -n +$((runs_before_off + 1)) "$SHELL_RUNS")"
shot shell-path-off
say "smoke: inherit off applied; PATH is the start PATH; the fake shell ran $(shell_runs) times in all"

# ---------------------------------------------------------------------------------------------
step "Shell path 4: inherit on again with an extra folder puts the folder first"
# The report is the pane's active tab now; the page comes back in the same zoomed pane.
open_general
act click_window "$INHERIT_X" "$INHERIT_Y"
act click_window "$ADD_X" "$ADD_Y"
xdo mousemove --window "$WIN" 640 400 click --repeat 4 --delay 200 5
wait_for_settled
act click_window "$ITEM_X" "$ITEM_Y"
act type_text "$EXTRA_BIN"
act click_window 900 300
shot general-extra
mark_log
palette "settings: apply"
header_says 'Applied'
poll 60 "the fourth run of the fake shell" runs_are 4
poll 30 "settings.json to hold the extra folder" file_has "$SETTINGS_FILE" "$EXTRA_BIN"
show_report '^Status: ready$'
report_has '^Inherit: on$' || fail "the report does not say inherit is on: $(last_report)"
[ "$(report_path | sed -n 1p)" = "$EXTRA_BIN" ] || fail "the extra folder is not first on PATH: $(report_path)"
[ "$(report_path | sed -n 2p)" = "$SHELL_BIN" ] || fail "the shell's folder is not second on PATH: $(report_path)"
open_chats
dump_chats '^ *claude: ready' health-extra
shot shell-path-extra
say "smoke: the extra folder is first on PATH, then the shell's folder"
quit_app

cp "$RUN/config-backup/settings-81.json" "$SETTINGS_FILE"
export PATH="$OLD_PATH"
if [ -n "$OLD_SHELL" ]; then export SHELL="$OLD_SHELL"; else unset SHELL; fi
assert_no_zed_hosts
assert_no_marketplace_host
assert_no_manifest_host
