# Scenario for feature 129-explicit-engine-wiring. Sourced by script/bongos/smoke after the base flow
# (the app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Debug builds only.
#
# Both kinds of process start their engine through one list of parts (`engine_parts::init`) and log
# one info line after the parts start: `engine parts (<role>): a, b, c`, the parts by name in start
# order. The stages:
#   1. A window on a fresh home: its log has the `engine parts (window)` line; the app is quit.
#   2. An engine host (`bongos --engine-host --checkout <clone>`, no display, its own home): its
#      log file (the engine host's own, under its home) has the `engine parts (host)` line; only that process is then stopped.
#   3. Every part both roles start is in both lines in the same relative order, and each role's
#      own parts are exactly the named ones.
# The lists below are written out from the order tables of the source.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 129-explicit-engine-wiring skipped under BONGOS_STOCK=1: the stock run has no engine parts"
  return 0
fi

for tool in git; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  exit 1
}

WORK_129="$RUN/wiring-129"
SEED_129="$WORK_129/seed"
BARE_129="$WORK_129/remote/wiring.git"
CHECKOUT_129="$WORK_129/checkout"
HOME_HOST_129="$WORK_129/host-home"
HOST_ERR_129="$WORK_129/host.err"
HOST_LOGS_129="$HOME_HOST_129/.local/share/bongos/logs"
HOST_OUT_129="$WORK_129/host.out"
HOST_LOG_129="$WORK_129/host.log"
WINDOW_LOG_129="$HOME/$BONGOS_LOG_PATH"
GIT_ID_129=(-c user.name=bongos -c user.email=bongos@example.invalid)

# The parts both roles start, in their one relative order.
BOTH_129="ApprovalsWatch InboxEngine Work Workflow Checks Lanes Notify Authority Mcp Graph Pools GroupJobs ProjectProfile ProjectCheck Unattended Supervision SupervisionWriter HostedEngine EngineHost"
# The parts only a window starts, and only an engine host starts.
WINDOW_ONLY_129="ApprovalSigner WindowHosting WorkSeams LandingGroup RecordsSink"
HOST_ONLY_129="HostedSetup NotifyHost CacheFacts"

# line_parts <file> <role>: the parts of the role's line, one per line; fails when there is no line.
line_parts() {
  local line
  line=$(grep -h -m1 -F "engine parts ($2): " "$1") || return 1
  printf '%s\n' "${line#*"engine parts ($2): "}" | tr -d ' ' | tr ',' '\n'
}

# without <names>: stdin's lines that are none of <names>.
without() {
  local name other keep
  while IFS= read -r name; do
    keep=1
    for other in $1; do
      [ "$name" = "$other" ] && keep=0
    done
    [ "$keep" = 1 ] && printf '%s\n' "$name"
  done
  return 0
}

# only <names>: stdin's lines that are one of <names>, in stdin's order.
only() {
  local name other
  while IFS= read -r name; do
    for other in $1; do
      [ "$name" = "$other" ] && printf '%s\n' "$name"
    done
  done
  return 0
}

words_of() { printf '%s\n' $1; }

host_line_logged() {
  kill -0 "$HOST_PID_129" 2>/dev/null || fail "the engine host exited: $(cat "$HOST_ERR_129")"
  compgen -G "$HOST_LOGS_129/engine-host-*.log" >/dev/null || return 1
  cat "$HOST_LOGS_129"/engine-host-*.log >"$HOST_LOG_129"
  file_has "$HOST_LOG_129" 'engine parts \(host\): '
}

# --- 1. The window ---------------------------------------------------------------------------

step "Wiring 1: a window logs the parts it started"
mkdir -p "$RUN/config-backup"
rm -rf "$WORK_129"
mkdir -p "$SEED_129/definitions" "$(dirname "$BARE_129")" "$HOME_HOST_129"
git init -q -b main "$SEED_129"
printf '* text=auto\n' >"$SEED_129/.gitattributes"
: >"$SEED_129/definitions/plan.md"
PROJECT_129=$(cat /proc/sys/kernel/random/uuid)
printf 'schema = 1\nid = "%s"\ntitle = "Wiring Sample"\nrepositories = []\n\n[rebalance]\non_landing = false\n' "$PROJECT_129" >"$SEED_129/definitions/project.toml"
printf 'schema = 1\nid = "%s"\ngoal = "Wiring Sample"\nkind = "other"\ncreated = %s\n' "$PROJECT_129" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" >"$SEED_129/definitions/task.toml"
git -C "$SEED_129" add -A
git -C "$SEED_129" "${GIT_ID_129[@]}" commit -qm "the sample project"
git init -q --bare -b main "$BARE_129"
git -C "$SEED_129" push -q "$BARE_129" main
git clone -q "$BARE_129" "$CHECKOUT_129"
git -C "$CHECKOUT_129" config user.name bongos
git -C "$CHECKOUT_129" config user.email bongos@example.invalid
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$HOME_HOST_129/.gitconfig"
# The host runs a project under local authority only when this machine's record locates it.
mkdir -p "$WORK_129/project/working-copies" "$WORK_129/project/state" "$WORK_129/project/files" "$HOME_HOST_129/.local/state/bongos"
printf 'schema = 1\n\n[[project]]\nid = "%s"\nfolder = "%s"\nrepository = "%s"\nworking_copies = "%s"\nstate = "%s"\nfiles = "%s"\n' \
  "$PROJECT_129" "$WORK_129/project" "$CHECKOUT_129" "$WORK_129/project/working-copies" "$WORK_129/project/state" "$WORK_129/project/files" \
  >"$HOME_HOST_129/.local/state/bongos/project-repositories.toml"
mkdir -p "$HOME_HOST_129/$BONGOS_CONFIG_PATH"
printf '{\n  "base_keymap": "Emacs",\n  "task_builder": { "enabled": false },\n  "project_repository": { "enabled": true }\n}\n' >"$HOME_HOST_129/$BONGOS_CONFIG_PATH/settings.json"

fresh_home
launch
wait_for_window
assert_file "$WINDOW_LOG_129" 'engine parts \(window\): '
WINDOW_PARTS_129=$(line_parts "$WINDOW_LOG_129" window) || fail "no engine parts line of the window in $WINDOW_LOG_129"
quit_app
say "smoke: window: $(grep -h -m1 -F 'engine parts (window): ' "$WINDOW_LOG_129" | cut -c1-400)"

# --- 2. The engine host ----------------------------------------------------------------------

step "Wiring 2: an engine host logs the parts it started"
env -u DISPLAY -u WAYLAND_DISPLAY HOME="$HOME_HOST_129" "$BONGOS_BIN" --engine-host --checkout "$CHECKOUT_129" >"$HOST_OUT_129" 2>"$HOST_ERR_129" </dev/null &
HOST_PID_129=$!
poll 120 "the engine host's engine parts line" host_line_logged || { kill "$HOST_PID_129" 2>/dev/null || true; fail "the engine host logged no parts line: $(cat "$HOST_ERR_129")"; }
HOST_PARTS_129=$(line_parts "$HOST_LOG_129" host) || fail "no engine parts line of the host"
kill "$HOST_PID_129" 2>/dev/null || true
wait "$HOST_PID_129" 2>/dev/null || true
say "smoke: host: $(grep -h -m1 -F 'engine parts (host): ' "$HOST_LOG_129" | cut -c1-400)"

# --- 3. The lists ----------------------------------------------------------------------------

step "Wiring 3: the shared parts agree, and each role's own parts are the named ones"
WANT_BOTH=$(words_of "$BOTH_129")
[ "$(printf '%s\n' "$WINDOW_PARTS_129" | only "$BOTH_129")" = "$WANT_BOTH" ] || fail "the window's shared parts differ from the list: $(printf '%s\n' "$WINDOW_PARTS_129" | only "$BOTH_129" | tr '\n' ' ')"
[ "$(printf '%s\n' "$HOST_PARTS_129" | only "$BOTH_129")" = "$WANT_BOTH" ] || fail "the host's shared parts differ from the list: $(printf '%s\n' "$HOST_PARTS_129" | only "$BOTH_129" | tr '\n' ' ')"
WINDOW_EXTRA=$(printf '%s\n' "$WINDOW_PARTS_129" | without "$BOTH_129" | sort)
HOST_EXTRA=$(printf '%s\n' "$HOST_PARTS_129" | without "$BOTH_129" | sort)
[ "$WINDOW_EXTRA" = "$(words_of "$WINDOW_ONLY_129" | sort)" ] || fail "the window's own parts are: $(printf '%s' "$WINDOW_EXTRA" | tr '\n' ' ')"
[ "$HOST_EXTRA" = "$(words_of "$HOST_ONLY_129" | sort)" ] || fail "the host's own parts are: $(printf '%s' "$HOST_EXTRA" | tr '\n' ' ')"
say "smoke: both roles start the same $(printf '%s\n' "$WANT_BOTH" | wc -l) shared parts in one order; the window adds $WINDOW_ONLY_129, the host adds $HOST_ONLY_129"

rm -rf "$WORK_129"
say "smoke: scenario 129-explicit-engine-wiring passed"
