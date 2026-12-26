# Scenario for feature 94-desktop-notifications. Sourced by script/bongos/smoke after the base flow
# (the app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Debug builds only (the file sink and `inbox: dump view`
# are debug features).
#
# The app runs with a data directory override (BONGOS_DATA_DIR), so the single-instance claim is made
# and not skipped, and with BONGOS_NOTIFY_SINK_FILE, so every notification it would show is one JSON
# line in a file. settings.json turns the inbox source and `when_focused` on (the window has focus
# while the scenario runs) and leaves the master switch off.
#   1. The inbox baseline is taken (the first `inbox: dump view` reads `unread: 0`). Five items are
#      written outside the inbox and renamed into new/ together: with the master switch off the sink
#      file gets no line, though the five items arrive.
#   2. The master switch is turned on in settings.json while the app runs. Five more items arrive
#      together. Once a send test has reached the sink (the proof the reload landed), the sink file
#      gets exactly one more line, "5 new inbox items".
#   3. The app is quit and settings.json holds only the old `lanes.desktop_notifications: true`. The app
#      is started again: the setting migrates in memory to `notifications.enabled: true`, so
#      `notifications: send test` puts a third line in the sink file.
#   4. Started once more with no sink file and no session bus, `notifications: send test` puts the
#      reason in the echo area.
# Deviations:
# - The migration is not written to settings.json (the app asks first, as for every settings
#   migration); the scenario sees it through its effect, the master switch being on.
# - The echo area has no dump: its reason text is read from the screenshot (notifications-test.png);
#   the scenario checks that the bottom strip of the window changed when the command ran.
# The scenario leaves the app quit; the settings it writes live in its own data directory, so the base
# settings.json is untouched.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 94-desktop-notifications skipped under BONGOS_STOCK=1: the stock run has no notifications"
  return 0
fi

# The data directory override moves the config and log directories under it.
BASE_CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
DATA_DIR="$HOME/nd"
SETTINGS_FILE="$DATA_DIR/config/settings.json"
LOGS_DIR="$DATA_DIR/logs"
DUMP_FILE="$LOGS_DIR/inbox-view.txt"
INBOX="$HOME/.bongos/inbox"
SINK="$RUN/notify-sink.jsonl"
STAGE="$RUN/notify-stage"
STRIP_ROWS=48

fail() {
  echo "bongos: $*" >&2
  exit 1
}

# Write in place: a rename over the file would end the app's watch on it.
write_settings() {
  cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "notifications": {
    "enabled": $1,
    "inbox": true,
    "when_focused": true
  }
}
JSON
}

# <$1> is a batch name. Five items are written under $STAGE, outside the inbox, then renamed into
# new/ one after the other with no wait between them, so the watcher sees them as one burst.
deliver_batch() {
  local batch=$1 i
  rm -rf "$STAGE"
  mkdir -p "$STAGE"
  for i in 1 2 3 4 5; do
    {
      printf '%s\n' '---' 'inbox-version: 1' 'kind: run-finished'
      printf 'created: %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
      printf 'source: bongos/notify-%s\n' "$batch"
      printf 'summary: Notify %s item %s\n' "$batch" "$i"
      printf '%s\n' 'actions: [open]' '---'
      printf 'Notify %s item %s\n' "$batch" "$i"
    } >"$STAGE/20261226T0${batch}${i}0Z-bongos-notify-000$i.md"
  done
  mv "$STAGE"/*.md "$INBOX/new/"
}

palette() {
  act keys alt+x
  act type_text "$1"
  keys Return
}

dump() {
  rm -f "$DUMP_FILE"
  palette "inbox: dump view"
  poll 30 "the inbox dump" test -s "$DUMP_FILE"
  wait_for_settled
}

unread_is() { [ "$(head -n1 "$DUMP_FILE")" = "unread: $1" ]; }

# dump_until <count>: dumps until the unread count is <count>, for at most 90 seconds.
dump_until() {
  local deadline=$((SECONDS + 90))
  while :; do
    dump
    unread_is "$1" && return 0
    [ "$SECONDS" -lt "$deadline" ] || fail "the inbox did not reach unread $1: $(cat "$DUMP_FILE")"
    sleep 1
  done
}

has_two_lines() { [ "$(sink_lines)" -ge 2 ]; }
has_three_lines() { [ "$(sink_lines)" -ge 3 ]; }
has_line() { [ "$(sink_lines)" -ge 1 ]; }
# launch_window: starts the app on the base flow's project and focuses its window.
launch_window() {
  launch "$RUN/project"
  wait_for_window
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
  xdo windowfocus --sync "$WIN"
  xdo mousemove 700 500 click 1
  wait_for_settled
}

sink_lines() { if [ -f "$SINK" ]; then wc -l <"$SINK"; else echo 0; fi; }

bottom_hash() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  DISPLAY="$BONGOS_DISPLAY" import -window root \
    -crop "${WIDTH}x${STRIP_ROWS}+${X}+$((Y + HEIGHT - STRIP_ROWS))" rgb:- | md5sum
}

strip_changed() { [ "$(bottom_hash)" != "$before" ]; }

# ---------------------------------------------------------------------------------------------
step "notifications: setup, master switch off, the file sink and a data directory"
rm -rf "$INBOX" "$SINK" "$STAGE" "$DATA_DIR"
mkdir -p "$DATA_DIR/config"
cp "$BASE_CONFIG_DIR/global_settings.json" "$DATA_DIR/config/global_settings.json"
write_settings false
export BONGOS_DATA_DIR="$DATA_DIR"
export BONGOS_NOTIFY_SINK_FILE="$SINK"
export BONGOS_INBOX_RESCAN_SECS=86400
launch_window
poll 30 "the inbox directories" test -d "$INBOX/new" -a -d "$INBOX/cur" -a -d "$INBOX/tmp"
# The first dump reads the inbox as the app holds it: empty, and the baseline of the notifier.
dump_until 0

# ---------------------------------------------------------------------------------------------
step "notifications 1: five items arrive with the master switch off, the sink file stays empty"
deliver_batch 1
dump_until 5
sleep 6
[ "$(sink_lines)" = 0 ] || fail "the master switch is off but the sink file has lines: $(cat "$SINK")"

# ---------------------------------------------------------------------------------------------
step "notifications 2: master switch on, five more items arrive together: one more line"
write_settings true
reload_deadline=$((SECONDS + 60))
# The reload is seen through its effect: send test reaches the sink only once the switch is on.
switch_is_on() {
  palette "notifications: send test"
  poll 5 "a line in the sink file" has_line
}
until switch_is_on; do
  [ "$SECONDS" -lt "$((reload_deadline))" ] || fail "the master switch never took effect"
done
[ "$(sink_lines)" = 1 ] || fail "expected the one test line in the sink file, got $(sink_lines): $(cat "$SINK")"
deliver_batch 2
dump_until 10
poll 30 "the batch line in the sink file" has_two_lines
sleep 6
[ "$(sink_lines)" = 2 ] || fail "expected exactly two lines in the sink file, got $(sink_lines): $(cat "$SINK")"
tail -n1 "$SINK" | grep -qF '"body":"5 new inbox items"' || fail "the last line is not '5 new inbox items': $(cat "$SINK")"
say "smoke: notification lines: $(cat "$SINK")"
quit_app

# ---------------------------------------------------------------------------------------------
step "notifications 3: lanes.desktop_notifications migrates: the master switch is on, so send test reaches the sink"
cat >"$SETTINGS_FILE" <<'JSON'
{
  "base_keymap": "Emacs",
  "lanes": {
    "desktop_notifications": true
  }
}
JSON
launch_window
palette "notifications: send test"
poll 30 "the test notification in the sink file" has_three_lines
[ "$(sink_lines)" = 3 ] || fail "expected three lines in the sink file, got $(sink_lines): $(cat "$SINK")"
say "smoke: test notification line: $(tail -n1 "$SINK")"
quit_app

# ---------------------------------------------------------------------------------------------
step "notifications 4: with no session bus, send test puts the reason in the echo area"
unset BONGOS_NOTIFY_SINK_FILE
launch_window
before=$(bottom_hash)
palette "notifications: send test"
poll 30 "the echo area to change" strip_changed
wait_for_settled
shot notifications-test
say "smoke: screenshot $RUN/notifications-test.png (the echo area gives the reason: no session bus)"
[ "$(sink_lines)" = 3 ] || fail "the sink file changed without the sink variable: $(cat "$SINK")"
quit_app
