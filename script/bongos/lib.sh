# Shared helpers. Source after env.sh:  . script/bongos/env.sh; . script/bongos/lib.sh

BONGOS_ROOT="${BONGOS_ROOT:-$(cd -P "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)}"

if [ "${BONGOS_STOCK:-}" = 1 ]; then
  BONGOS_BIN=${BONGOS_BIN:-$BONGOS_WORKSPACE/scratch/stock-zed/zed}
  BONGOS_CLASS=${BONGOS_CLASS:-dev.zed.Zed}
  BONGOS_TITLE=${BONGOS_TITLE:-project}
  BONGOS_LOG_PATH=.local/share/zed/logs/Zed.log
  BONGOS_CONFIG_PATH=.config/zed
fi
BONGOS_BIN=${BONGOS_BIN:-$CARGO_TARGET_DIR/debug/bongos}
BONGOS_CLASS=${BONGOS_CLASS:-dev.bongos.Bongos}
BONGOS_TITLE=${BONGOS_TITLE:-bongos}
BONGOS_LOG_PATH=${BONGOS_LOG_PATH:-.local/share/bongos/logs/bongos.log}
BONGOS_CONFIG_PATH=${BONGOS_CONFIG_PATH:-.config/bongos}
BONGOS_DISPLAY=${BONGOS_DISPLAY:-:99}
BONGOS_PROXY_PORT=${BONGOS_PROXY_PORT:-18080}

# Output contract, for every script: the full output goes to a log file under
# $BONGOS_LOG_DIR (default $BONGOS_WORKSPACE/scratch/logs/), and the terminal gets a summary: at most 30 lines on success, at
# most 80 on failure, and a last line "<name>: pass|FAIL <secs>s <details> log: <path>".
# log_init <name> sends stdout and stderr to the log and keeps fd 3 as the terminal. A script then
# prints with `say`, sets SUMMARY (and optionally defines summary_hook), and just exits: the EXIT
# trap prints the failing part of the log on a nonzero exit, then the last line. When a script
# runs inside another logged script (check calls check-hosts), it adds nothing to the terminal.
# script/bongos/tail-log shows the failing part of a log again.
BONGOS_LOG_DIR="${BONGOS_LOG_DIR:-$BONGOS_WORKSPACE/scratch/logs}"
LOG_NO_EXCERPT=""

log_init() {
  LOG_NAME=$1
  LOG_T0=$SECONDS
  SUMMARY=""
  if [ -n "${BONGOS_LOG_ACTIVE:-}" ]; then
    LOG_NESTED=1
    LOG=${BONGOS_LOG_FILE:-/dev/null}
  else
    LOG_NESTED=""
    mkdir -p "$BONGOS_LOG_DIR"
    LOG="$BONGOS_LOG_DIR/$1-$(date +%Y%m%d-%H%M%S).log"
    : >"$LOG"
    ln -sfn "$LOG" "$BONGOS_LOG_DIR/$1-latest.log"
    # Keep the 15 newest logs of each script.
    # shellcheck disable=SC2012
    ls -1t "$BONGOS_LOG_DIR"/"$1"-2*.log 2>/dev/null | tail -n +16 | xargs -r rm -f
    export BONGOS_LOG_ACTIVE=1 BONGOS_LOG_FILE=$LOG
    exec 3>&1 4>&2 >>"$LOG" 2>&1
  fi
  trap 'finish_report $?' EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
}

# Print to the terminal and the log.
say() {
  echo "$*"
  if [ -z "${LOG_NESTED:-}" ] && [ -n "${LOG:-}" ]; then echo "$*" >&3; fi
}

# The failing part of a log, at most <max> lines: test failures, else compiler errors, else
# formatting diffs, else the "bongos:" error lines and the end of the log.
failure_excerpt() {
  local f=$1 max=${2:-60}
  {
    if grep -qE '^---- .* stdout ----$' "$f"; then
      awk '/^---- .* stdout ----$/ {on = 1; n = 0} /^failures:$/ {on = 0}
           on && NF && n < 14 {print; n++}' "$f"
    elif grep -qE '^[[:space:]]*(FAIL|TIMEOUT) \[' "$f"; then
      # cargo-nextest: the Summary line, then each distinct failed test with the start of its
      # stderr block (only the first occurrence has the blocks; the final list repeats the line).
      grep -E '^[[:space:]]*Summary \[' "$f" | tail -n1 | sed 's/^[[:space:]]*//'
      awk '/^[[:space:]]*(FAIL|TIMEOUT) \[/ {
             key = $0; sub(/^[^]]*\][[:space:]]*/, "", key); sub(/^\([0-9]+\/[0-9]+\)[[:space:]]*/, "", key)
             if (key in seen) {on = 0; next}
             seen[key] = 1; on = 1; err = 0; n = 0
             sub(/^[[:space:]]*/, ""); print; next
           }
           /^[[:space:]]*(SLOW|PASS|Summary|Starting|Cancelling) / {on = 0}
           on && /^[[:space:]]*stderr ───/ {err = 1; next}
           on && err && NF && n < 14 {sub(/^[[:space:]]+/, "  "); print; n++}' "$f"
    elif grep -qE '^error(\[[A-Z0-9]+\])?:' "$f"; then
      awk '/^error(\[[A-Z0-9]+\])?:/ {
             if ($0 ~ /^error: (aborting|could not compile|test failed|build failed)/) {print; on = 0; next}
             on = 1; n = 0
           }
           /^$/ {on = 0}
           on && n < 14 {print; n++}' "$f"
    elif grep -q '^Diff in ' "$f"; then
      grep '^Diff in ' "$f"
    else
      if [ "$(wc -l <"$f")" -le 40 ]; then
        grep -v '^smoke: ' "$f" || true
      else
        { grep '^bongos:' "$f" || true; tail -n 12 "$f"; } | awk '!seen[$0]++'
      fi
    fi
  } | cut -c1-240 | head -n "$max" || true
}

finish_report() {
  local rc=$1 secs=$((SECONDS - LOG_T0)) line
  trap - EXIT
  set +e
  rm -f "${TMPDIR:-/nonexistent}/meta.$$.json"
  if declare -F summary_hook >/dev/null; then summary_hook "$rc"; fi
  if [ -n "${LOG_NESTED:-}" ]; then
    [ "$rc" = 0 ] && echo "$LOG_NAME: ${SUMMARY:-ok}"
    exit "$rc"
  fi
  if [ "$rc" = 0 ]; then
    line="$LOG_NAME: pass ${secs}s${SUMMARY:+ $SUMMARY} log: $LOG"
  else
    [ -z "$LOG_NO_EXCERPT" ] && failure_excerpt "$LOG" 60 >&3
    line="$LOG_NAME: FAIL ${secs}s exit=$rc${SUMMARY:+ $SUMMARY} log: $LOG"
  fi
  echo "$line"
  echo "$line" >&3
  exit "$rc"
}

# run_check <label> <command...>: run one check of the check script. Its output goes to the log; the
# terminal gets one line, and the failing part of the output when it fails.
run_check() {
  local label=$1 start=$SECONDS section rc=0
  shift
  section=$(mktemp "$TMPDIR/check.XXXXXX")
  echo "=== $label: $*"
  "$@" >"$section" 2>&1 || rc=$?
  cat "$section"
  if [ "$rc" = 0 ]; then
    say "check: $label ok ($((SECONDS - start))s)"
  else
    say "check: $label FAIL ($((SECONDS - start))s)"
    failure_excerpt "$section" 40 | sed 's/^/  /' >&3
  fi
  rm -f "$section"
  return "$rc"
}

# Run a command with unified features off (see env.sh), for inspections of the dependency graph: they
# must describe the app as it ships, not the workspace-wide feature set. A RUSTC_BOOTSTRAP the caller
# set stays; only the one env.sh set is removed.
cargo_plain() {
  (
    unset CARGO_UNSTABLE_FEATURE_UNIFICATION CARGO_RESOLVER_FEATURE_UNIFICATION
    if [ -n "${BONGOS_SET_RUSTC_BOOTSTRAP:-}" ]; then unset RUSTC_BOOTSTRAP; fi
    "$@"
  )
}

# One line in the log and on the terminal when the unified-features switch is on (see env.sh).
say_unified_features() {
  if [ "${BONGOS_UNIFIED_FEATURES:-}" = 1 ]; then
    say "bongos: unified features on (BONGOS_UNIFIED_FEATURES=1); the first build after a change recompiles everything"
  fi
}

# Cached cargo metadata for this run; the file is removed by finish_report.
cargo_meta_file() {
  local f="$TMPDIR/meta.$$.json"
  [ -s "$f" ] || (cd "$BONGOS_ROOT" && cargo_plain cargo metadata --no-deps --format-version 1 --locked >"$f")
  echo "$f"
}

# Free space on the target drive, in whole GB.
target_free_gb() {
  echo $(( $(df --output=avail -k "$CARGO_TARGET_DIR" | tail -n1 | tr -d ' ') / 1024 / 1024 ))
}

# Hard stop only: when the target drive has less than BONGOS_HARD_FREE_GIB GB free (an integer,
# default 15), print a line starting "bongos: disk below floor:" (the marker the workflow runner
# matches to report an environment failure, not a red gate) and return 75. It never deletes
# anything; to reclaim space by hand, run
# script/bongos/sweep (stale artifacts) or remove build output you no longer need. An empty or
# non-integer value falls back to 15; 0 turns the stop off. The check runs only when a command
# starts, so a cold workspace compile can still write tens of GB after a start at 16 GB free.
require_space() {
  local avail_gb floor_gb="${BONGOS_HARD_FREE_GIB:-15}"
  case $floor_gb in ''|*[!0-9]*) floor_gb=15 ;; esac
  avail_gb=$(target_free_gb)
  if [ "$avail_gb" -lt "$floor_gb" ]; then
    local marker="bongos: disk below floor: ${avail_gb} GB free for $CARGO_TARGET_DIR, floor ${floor_gb} GB"
    echo "$marker" >&2
    # log_init sends stderr to the log; fd 4 is the caller's own stderr, where the runner reads it.
    if { true >&4; } 2>/dev/null; then echo "$marker" >&4; fi
    echo "bongos: free space by hand, for example with script/bongos/sweep, or lower BONGOS_HARD_FREE_GIB" >&2
    return 75
  fi
}

# Total memory in KB.
mem_total_kb() { awk '/^MemTotal:/ {print $2}' /proc/meminfo; }

# Run cargo in a memory-limited systemd scope, so an OOM ends cargo and not the desktop: the cap is
# 90% of total RAM and swap is 0. Falls back to plain cargo if the scope cannot start.
# BONGOS_NICE=<n> runs cargo under nice -n <n>. BONGOS_CARGO_NO_NET=1 runs it in a network namespace
# with loopback only (bwrap brings loopback up), with the real filesystem still writable.
# BONGOS_CARGO_SLICE=<name>.slice puts the scope in that slice, which is kept running between builds so
# its page cache stays charged to it; with BONGOS_CARGO_MEMORY_LOW=<n>[K|M|G] the slice is given that
# MemoryLow, so the kernel reclaims other cgroups' page cache first. Both unset: no slice. A value that
# is not a plain slice name or a size is ignored. When systemd refuses the slice before anything starts,
# the scope runs without it (one warning); cargo itself is never run twice.
cargo_limited() {
  local cmd=(cargo)
  [ -n "${BONGOS_CARGO_NO_NET:-}" ] && cmd=(env CARGO_NET_OFFLINE=true bwrap --unshare-net --dev-bind / / cargo)
  [ -n "${BONGOS_NICE:-}" ] && cmd=(nice -n "$BONGOS_NICE" "${cmd[@]}")
  local cap=$(( $(mem_total_kb) * 9 / 10 ))K
  local slice_args=() slice=${BONGOS_CARGO_SLICE:-} low=${BONGOS_CARGO_MEMORY_LOW:-}
  if [[ $slice =~ ^[A-Za-z0-9][A-Za-z0-9_.:@-]{0,60}\.slice$ ]]; then
    slice_args=(--slice="$slice")
    if [[ $low =~ ^[1-9][0-9]{0,8}[KMG]?$ ]]; then
      timeout 10 systemctl --user set-property --runtime "$slice" "MemoryLow=$low" >/dev/null 2>&1 || true
    fi
    timeout 10 systemctl --user start "$slice" >/dev/null 2>&1 || true
  fi
  if [ ${#slice_args[@]} -gt 0 ]; then
    local sliced=1 started rc
    systemd-run --user --scope -q "${slice_args[@]}" -p "MemoryMax=$cap" -p MemorySwapMax=0 true >/dev/null 2>&1 || sliced=""
    if [ -n "$sliced" ]; then
      # the wrapper touches "$started.s" when cargo's command is about to start: a failure without it
      # is systemd refusing the scope, never cargo's own exit code, so only that falls back
      started=$(mktemp 2>/dev/null) || started=""
      rc=0
      systemd-run --user --scope -q "${slice_args[@]}" -p "MemoryMax=$cap" -p MemorySwapMax=0 \
        bash -c 'if [ -n "$1" ]; then : >"$1.s"; fi; shift; exec "$@"' bongos-slice "$started" "${cmd[@]}" "$@" || rc=$?
      if [ -z "$started" ] || [ -e "$started.s" ] || [ "$rc" -eq 0 ]; then
        [ -z "$started" ] || rm -f "$started" "$started.s"
        return "$rc"
      fi
      rm -f "$started"
    fi
    local warned="${BONGOS_TMPDIR:-${TMPDIR:-}}/.cargo-slice-warned"
    if [ "$warned" = "/.cargo-slice-warned" ] || [ ! -e "$warned" ]; then
      echo "bongos: systemd refused slice $slice; running cargo without it" >&2
      [ "$warned" = "/.cargo-slice-warned" ] || : >"$warned" 2>/dev/null || true
    fi
  fi
  if systemd-run --user --scope -q -p "MemoryMax=$cap" -p MemorySwapMax=0 true >/dev/null 2>&1; then
    systemd-run --user --scope -q -p "MemoryMax=$cap" -p MemorySwapMax=0 "${cmd[@]}" "$@"
  else
    echo "bongos: systemd scope unavailable; running cargo without a memory limit" >&2
    "${cmd[@]}" "$@"
  fi
}

# start_fixture_http <dir> [port]: serve a directory on 127.0.0.1 with fixtures/fake_manifest_host.py,
# on a free port, or on <port> to bring a stopped server back at the same URLs. Sets
# FIXTURE_HTTP_PORT, FIXTURE_HTTP_PID and FIXTURE_HTTP_LOG ($RUN/fixture-http.log: one line
# `<method> <path> <status>` per request, `# aborted ...` when a client left early). A file can be
# held part way (fixture_http_hold) so a download stalls until fixture_http_release. The app reaches
# it only with NO_PROXY=127.0.0.1. stop_fixture_http stops it; the caller's exit trap must too.
start_fixture_http() {
  local dir=$1 port=${2:-0} port_file="${RUN:-$TMPDIR}/fixture-http.port"
  FIXTURE_HTTP_LOG="${RUN:-$TMPDIR}/fixture-http.log"
  rm -f "$port_file"
  python3 -I -u "$BONGOS_ROOT/script/bongos/fixtures/fake_manifest_host.py" "$dir" "$port_file" \
    "$FIXTURE_HTTP_LOG" "$port" >>"${RUN:-$TMPDIR}/fixture-http.out" 2>&1 &
  FIXTURE_HTTP_PID=$!
  poll 15 "the fixture http server" test -s "$port_file"
  FIXTURE_HTTP_PORT=$(cat "$port_file")
}

stop_fixture_http() {
  [ -n "${FIXTURE_HTTP_PID:-}" ] || return 0
  kill "$FIXTURE_HTTP_PID" 2>/dev/null || true
  wait "$FIXTURE_HTTP_PID" 2>/dev/null || true
  FIXTURE_HTTP_PID=""
}

# fixture_http_control <json>: a control request (see fake_manifest_host.py); prints the answer.
fixture_http_control() {
  curl -s -f --max-time 5 --noproxy '*' -X POST --data "$1" "http://127.0.0.1:$FIXTURE_HTTP_PORT/control"
}

# fixture_http_hold <path> <bytes>: send at most <bytes> of the file at <path>, then stall.
fixture_http_hold() {
  fixture_http_control "{\"op\": \"hold\", \"path\": \"$1\", \"bytes\": $2}" >/dev/null
}

fixture_http_release() {
  fixture_http_control "{\"op\": \"hold\", \"path\": \"$1\", \"bytes\": null}" >/dev/null
}

# fixture_http_sent_at_least <path> <bytes>: the newest response of <path> sent that much.
fixture_http_sent_at_least() {
  local sent
  sent=$(fixture_http_control "{\"op\": \"sent\", \"path\": \"$1\"}" | python3 -I -c 'import json, sys; print(json.load(sys.stdin)["sent"])') || return 1
  [ "$sent" -ge "$2" ]
}

# Print the software (lavapipe) Vulkan driver file. Names differ by distro: lvp_icd.x86_64.json on
# Debian, lvp_icd.json on newer Arch. Prefers this machine's architecture, never the 32-bit file.
find_lvp_icd() {
  local d f arch found=""
  arch=$(uname -m)
  for d in /usr/share/vulkan/icd.d /etc/vulkan/icd.d; do
    for f in "$d/lvp_icd.$arch.json" "$d/lvp_icd.json"; do
      [ -f "$f" ] && { echo "$f"; return 0; }
    done
    for f in "$d"/lvp_icd*.json; do
      case "$f" in *i686*|*i386*) continue ;; esac
      [ -f "$f" ] && found=$f && break
    done
    [ -n "$found" ] && { echo "$found"; return 0; }
  done
  echo "bongos: no software Vulkan driver (lvp_icd*.json) in /usr/share/vulkan/icd.d or /etc/vulkan/icd.d;" >&2
  echo "bongos: install mesa-vulkan-drivers (Debian) or vulkan-swrast (Arch)" >&2
  return 1
}

# The Zed commit bongos was forked from: the "Zed commit:" line of ORIGIN.md.
origin_commit() {
  sed -n 's/^Zed commit: *//p' "$BONGOS_ROOT/ORIGIN.md" 2>/dev/null | head -n1
}

# The Zed tag bongos was forked from: the "Zed tag:" line of ORIGIN.md.
origin_tag() {
  sed -n 's/^Zed tag: *//p' "$BONGOS_ROOT/ORIGIN.md" 2>/dev/null | head -n1
}

# 0 when the ORIGIN.md commit is an object of this clone. Zed's history is not part of bongos (its first
# commit is a squash), so a clean clone does not have it until `stock-build` fetches the Zed tag.
origin_commit_present() {
  local c
  c=$(origin_commit)
  [ -n "$c" ] && git -C "$BONGOS_ROOT" cat-file -e "$c^{commit}" 2>/dev/null
}

# Where this branch left main: merge-base of HEAD and origin/main, else the fork commit.
branch_base() {
  local b
  b=$(git -C "$BONGOS_ROOT" merge-base HEAD origin/main 2>/dev/null) || b=""
  echo "${b:-$(origin_commit)}"
}

# Package names of crates changed on this branch since it left origin/main.
changed_crates() {
  local base dirs meta
  base=$(branch_base)
  dirs=$(git -C "$BONGOS_ROOT" diff --name-only "$base" HEAD -- crates \
    | awk -F/ 'NF>=2 {print $1"/"$2}' | sort -u)
  [ -n "$dirs" ] || return 0
  meta=$(cargo_meta_file)
  printf '%s\n' "$dirs" | python3 -I -c '
import json, sys, os
root = sys.argv[1]
dirs = {os.path.join(root, d.strip()) for d in sys.stdin if d.strip()}
for p in json.load(open(sys.argv[2]))["packages"]:
    if os.path.dirname(p["manifest_path"]) in dirs:
        print(p["name"])
' "$BONGOS_ROOT" "$meta"
}

# The rest is for script/bongos/smoke and its scenarios, which set RUN and run in bwrap.

# poll <seconds> <what> <command...>: wait for a command to succeed; give up early if the app dies.
poll() {
  local deadline=$((SECONDS + $1)) what=$2
  shift 2
  until "$@"; do
    if [ -n "${APP_PID:-}" ] && ! kill -0 "$APP_PID" 2>/dev/null; then
      echo "bongos: app exited while waiting for $what" >&2
      return 1
    fi
    if [ "$SECONDS" -ge "$deadline" ]; then
      echo "bongos: timed out waiting for $what" >&2
      return 1
    fi
    sleep 0.2
  done
}

# Every X client goes through here, so nothing can reach another display.
xdo() {
  if [ "${DISPLAY:-}" != "$BONGOS_DISPLAY" ] || [ "$DISPLAY" = ":0" ]; then
    echo "bongos: refusing xdotool on DISPLAY=${DISPLAY:-unset}" >&2
    return 1
  fi
  timeout 15 xdotool "$@"
}

# No Composite: it adds the 32-bit visual GPUI prefers, and lavapipe's frames on it stay black.
start_display() {
  Xvfb "$BONGOS_DISPLAY" -screen 0 "${BONGOS_SCREEN:-1280x800x24}" -ac -nolisten tcp -extension Composite \
    >>"$RUN/xvfb.out" 2>&1 &
  XVFB_PID=$!
  poll 15 "Xvfb" test -S "/tmp/.X11-unix/X${BONGOS_DISPLAY#:}"
}

start_proxy() {
  python3 -I "$BONGOS_ROOT/script/bongos/fixtures/log_proxy.py" "$BONGOS_PROXY_PORT" "$RUN/proxy.log" \
    >>"$RUN/proxy.out" 2>&1 &
  PROXY_PID=$!
  poll 15 "proxy" test -f "$RUN/proxy.log"
}

# Point this shell at the throwaway home, the virtual display, lavapipe and the proxy.
sandbox_env() {
  mkdir -p "$RUN/home" "$RUN/tmp"
  mkdir -p -m 700 "$RUN/xdg"
  # A short HOME, as the app's socket in it must fit sun_path (108 bytes). /tmp is private here.
  ln -sfn "$RUN/home" /tmp/h
  export HOME=/tmp/h TMPDIR="$RUN/tmp" XDG_RUNTIME_DIR="$RUN/xdg"
  export DISPLAY="$BONGOS_DISPLAY" XDG_SESSION_TYPE=x11
  # Default is software rendering, so results compare across machines. BONGOS_REAL_GPU=1 leaves the
  # GPU and the Vulkan driver choice to the app.
  if [ "${BONGOS_REAL_GPU:-}" != 1 ]; then
    export ZED_ALLOW_EMULATED_GPU=1
    VK_ICD_FILENAMES=$(find_lvp_icd) || return 1
    export VK_ICD_FILENAMES
    export VK_DRIVER_FILES=$VK_ICD_FILENAMES
  fi
  export ALL_PROXY="http://127.0.0.1:$BONGOS_PROXY_PORT" HTTPS_PROXY="http://127.0.0.1:$BONGOS_PROXY_PORT"
  export HTTP_PROXY="http://127.0.0.1:$BONGOS_PROXY_PORT"
  unset WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS NO_PROXY no_proxy RUST_LOG
  unset XDG_CONFIG_HOME XDG_DATA_HOME XDG_CACHE_HOME XDG_STATE_HOME
}

# The "Unrecognized Project" modal takes all keys, and a blinking cursor would hide when the UI has
# settled. global_settings.json fixes both, and leaves settings.json and keymap.json for the app
# to create. It pins the base keymap to VSCode, because the base flow presses VS Code keys while
# the app default is Emacs (a scenario drops the pin to test the default). It also points the
# Kotlin language server at the fake server, so opening a .kt file starts the fake and never
# downloads anything, and it empties kotlin.manifest_url, so the app never asks for a server manifest.
BONGOS_FAKE_KOTLIN_SERVER=${BONGOS_FAKE_KOTLIN_SERVER:-$CARGO_TARGET_DIR/debug/bongos-fake-kotlin-server}
seed_settings() {
  mkdir -p "$HOME/$BONGOS_CONFIG_PATH"
  cat >"$HOME/$BONGOS_CONFIG_PATH/global_settings.json" <<JSON
{
  "session": { "trust_all_worktrees": true },
  "base_keymap": "VSCode",
  "cursor_blink": false,
  "terminal": { "blinking": "off" },
  "lsp": { "kotlin": { "binary": { "path": "$BONGOS_FAKE_KOTLIN_SERVER" } } },
  "kotlin": { "manifest_url": "" }
}
JSON
}

# fresh_home: a machine that never ran the app. Empties the throwaway home and the runtime dir the
# sandbox points the app at (the XDG_* variables that hold state are unset, so they live in the
# home), then recreates them empty, so no config, state, marker or log is left. Call it with the app
# quit; it leaves no seeded settings, so the app writes its own.
fresh_home() {
  find "$RUN/home" -mindepth 1 -delete
  find "$RUN/xdg" -mindepth 1 -delete
  find "$RUN/tmp" -mindepth 1 -delete
  mkdir -p "$RUN/home" "$RUN/tmp"
  mkdir -p -m 700 "$RUN/xdg"
}

launch() {
  "$BONGOS_BIN" "$@" >>"$RUN/app.out" 2>&1 &
  APP_PID=$!
}

window_found() {
  WIN=$(xdo search --onlyvisible --class "$BONGOS_CLASS" 2>/dev/null | tail -n1)
  [ -n "$WIN" ]
}

wait_for_window() {
  poll 120 "a window of class $BONGOS_CLASS" window_found
  xdo windowfocus --sync "$WIN"
}

title_matches() { xdo getwindowname "$WIN" 2>/dev/null | grep -qE -- "$1"; }

wait_for_title() { poll 60 "title matching $1" title_matches "$1"; }

keys() { xdo key --delay 80 "$@"; }

type_text() { xdo type --delay 40 "$1"; }

shot() { DISPLAY="$BONGOS_DISPLAY" import -window root "$RUN/$1.png"; }

# Reject a blank or black frame. Reading the picture stays the orchestrator's job.
frame_has_ui() { [ "$(identify -format '%k' "$RUN/$1.png")" -ge 64 ]; }

screen_hash() { DISPLAY="$BONGOS_DISPLAY" import -window root rgb:- | md5sum; }

screen_changed() { [ "$(screen_hash)" != "$LAST_SCREEN" ]; }

screen_settled() {
  local now
  now=$(screen_hash)
  [ "$now" = "$LAST_SCREEN" ] && return
  LAST_SCREEN=$now
  sleep 0.3
  return 1
}

wait_for_settled() { LAST_SCREEN=""; poll 30 "the screen to settle" screen_settled; }

# A frame presented before the window is mapped is lost, and an idle UI never repaints, so the
# window stays black until something redraws it. Moving the pointer over it does.
ui_rendered() {
  xdo mousemove $((600 + RANDOM % 80)) 400
  sleep 0.5
  shot launch && frame_has_ui launch
}

# act <command...>: run an input command, then wait for its effect to reach the screen. Keys sent
# before a modal or panel takes focus are lost, and no title or file shows when that has happened.
act() {
  LAST_SCREEN=$(screen_hash)
  "$@"
  poll 30 "the screen to change after: $*" screen_changed
  wait_for_settled
}

file_has() { [ -f "$1" ] && { [ -z "${2:-}" ] || grep -qE -- "$2" "$1"; }; }

# assert_file <path> [pattern]: waits, since saves and shell commands land asynchronously.
assert_file() { poll 30 "$1${2:+ to match $2}" file_has "$1" "${2:-}"; }

# The app's child on a terminal: the shell of the terminal panel, which rules out helpers.
terminal_shell_up() { ps --ppid "$APP_PID" -o tty= | grep -q pts; }

wait_for_terminal() { poll 60 "a terminal shell" terminal_shell_up; }

pid_gone() { ! kill -0 "$1" 2>/dev/null; }

# Quit with ctrl+q. When the app is still there after a few seconds it is asking whether to quit
# (the quit prompt of a long-lived app with unsaved work or running tasks): answer d, "quit
# discarding". Nothing is typed when the app quits on its own.
quit_app() {
  local pid=$APP_PID waited=0
  keys ctrl+q
  APP_PID=
  while [ "$waited" -lt 25 ] && ! pid_gone "$pid"; do
    sleep 0.2
    waited=$((waited + 1))
  done
  if ! pid_gone "$pid"; then
    keys d
  fi
  if ! poll 30 "the app to quit" pid_gone "$pid"; then
    kill -TERM "$pid"
    return 1
  fi
  wait "$pid"
}

zed_hosts() {
  awk '{print $2}' "$RUN/proxy.log" | grep -E '(^|\.)(zed\.dev|zed\.industries)$' | sort -u
}

# Prints the worktree path a task records in its task.toml (`worktree = "..."`), with a leading ~
# expanded to $HOME. Fails with a message on stderr when the file or the line is missing, so use it
# after wait_worktree_line, which waits for the app to write the line.
worktree_of() {
  local file="$1/task.toml" path
  [ -f "$file" ] || { echo "worktree_of: no task.toml in $1" >&2; return 1; }
  path=$(python3 -I -c 'import sys, tomllib; print(tomllib.load(open(sys.argv[1], "rb")).get("worktree", ""))' "$file" 2>/dev/null) ||
    { echo "worktree_of: cannot read $file" >&2; return 1; }
  [ -n "$path" ] || { echo "worktree_of: $file has no worktree line" >&2; return 1; }
  case "$path" in "~"/*) path="$HOME/${path#"~/"}" ;; esac
  printf '%s\n' "$path"
}

# Waits up to 10 seconds for the task's worktree line; the caller fails the scenario if it never comes.
wait_worktree_line() { poll 10 "the worktree line in $1/task.toml" worktree_of "$1" >/dev/null 2>&1; }

# Fails when bongos reached a Zed host or made a blocked request. Not for stock, which does.
assert_no_zed_hosts() {
  local hosts blocked
  hosts=$(zed_hosts | xargs || true)
  blocked=$(grep -c 'bongos_net: blocked' "$HOME/$BONGOS_LOG_PATH" || true)
  if [ -n "$hosts" ] || [ "$blocked" != 0 ]; then
    say "smoke: FAIL Zed hosts: ${hosts:-none}; blocked requests: $blocked"
    exit 1
  fi
}

# The marketplace is off: bongos must never reach api.zed.dev. Not for stock, which does.
assert_no_marketplace_host() {
  if awk '{print $2}' "$RUN/proxy.log" | grep -qE '(^|\.)api\.zed\.dev$'; then
    say "smoke: FAIL api.zed.dev in proxy.log: the marketplace is off"
    exit 1
  fi
}

# The Kotlin server manifest is off in the base flow (the seed empties kotlin.manifest_url): bongos
# must never reach its default host. Not for stock, which has no such setting.
assert_no_manifest_host() {
  if awk '{print $2}' "$RUN/proxy.log" | grep -qE '(^|\.)bongos\.rocks$'; then
    say "smoke: FAIL bongos.rocks in proxy.log: kotlin.manifest_url is empty in the base flow"
    exit 1
  fi
}

# Negative control: stock must reach Zed's hosts, or the detector proves nothing.
assert_zed_hosts() {
  poll 120 "a Zed host in proxy.log" zed_hosts >/dev/null
  say "smoke: Zed hosts seen: $(zed_hosts | xargs)"
}
