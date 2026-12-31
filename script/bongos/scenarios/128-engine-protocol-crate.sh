# Scenario for feature 128-engine-protocol-crate. Sourced by script/bongos/smoke after the base flow (the
# app is quit), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY and the helpers of
# lib.sh. Debug builds only.
#
# On the hello fixture:
#   1. `bongos host status` reaches the window's writer over the typed client and prints its pid, the
#      pid of the running app.
#   2. `bongos github` with no verb and `bongos github nope` each exit 2 with clap's usage texts and
#      print nothing on stdout.
# The scenario leaves the app quit.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 128-engine-protocol-crate skipped under BONGOS_STOCK=1: the stock run has no engine host"
  return 0
fi

fail() {
  echo "bongos: $*" >&2
  exit 1
}

BONGOS_CLI=${BONGOS_CLI:-$(dirname "$BONGOS_BIN")/cli}
CLI_OUT="$RUN/cli-128.out"
CLI_ERR="$RUN/cli-128.err"
CLI_CODE=0

# cli <args>: runs `bongos <args>` in the project's folder with no display; output to $CLI_OUT and
# $CLI_ERR, the exit code to $CLI_CODE.
cli() {
  CLI_CODE=0
  (cd "$RUN/project" && env -u DISPLAY -u WAYLAND_DISPLAY "$BONGOS_CLI" "$@") >"$CLI_OUT" 2>"$CLI_ERR" || CLI_CODE=$?
}

host_status_has_pid() {
  cli host status
  [ "$CLI_CODE" = 0 ] && grep -qE '^pid: [0-9]+$' "$CLI_OUT"
}

step "128 host status over the typed client"
launch "$RUN/project"
wait_for_window
poll 60 "a rendered frame" ui_rendered
wait_for_settled
WRITER_APP_PID=$APP_PID
poll 60 "host status to print the writer's pid" host_status_has_pid ||
  fail "bongos host status did not reach the window's writer (exit $CLI_CODE): $(cat "$CLI_OUT") $(cat "$CLI_ERR")"
PRINTED_PID=$(sed -n 's/^pid: \([0-9][0-9]*\)$/\1/p' "$CLI_OUT" | head -n1)
[ "$PRINTED_PID" = "$WRITER_APP_PID" ] ||
  fail "host status printed pid $PRINTED_PID, not the app's $WRITER_APP_PID: $(cat "$CLI_OUT")"
say "smoke: host status printed the window's pid $PRINTED_PID"
quit_app

step "128 github usage errors exit 2"
cli github
[ "$CLI_CODE" = 2 ] || fail "bongos github exited $CLI_CODE: $(cat "$CLI_ERR")"
[ ! -s "$CLI_OUT" ] || fail "bongos github printed on stdout: $(cat "$CLI_OUT")"
grep -qxF "error: 'bongos github' requires a subcommand but one was not provided" "$CLI_ERR" ||
  fail "bongos github: unexpected text: $(cat "$CLI_ERR")"
cli github nope
[ "$CLI_CODE" = 2 ] || fail "bongos github nope exited $CLI_CODE: $(cat "$CLI_ERR")"
[ ! -s "$CLI_OUT" ] || fail "bongos github nope printed on stdout: $(cat "$CLI_OUT")"
grep -qxF "error: unrecognized subcommand 'nope'" "$CLI_ERR" ||
  fail "bongos github nope: unexpected text: $(cat "$CLI_ERR")"
say "smoke: bongos github and bongos github nope exit 2 with usage text"
