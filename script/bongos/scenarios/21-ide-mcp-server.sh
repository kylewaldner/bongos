# Scenario for feature 21-ide-mcp-server. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, XDG_RUNTIME_DIR, the proxy and the helpers of lib.sh.
#
# Two instances, A and B, each with its own HOME (so its own Work store, ~/.bongos) and its own
# empty data directory given with --user-data-dir (so its own socket directory, <data>/run, its own
# call log and its own manual token). Nothing turns the server on: `mcp.enabled` is on by default.
# An external client attaches the way `mcp: show setup` says: `bongos --user-data-dir <data>
# --mcp-bridge`, which finds the single live socket and reads <data>/mcp/manual-token. A small
# JSON-RPC driver (mcp-driver.py, written below) runs bridges, sends `initialize` and the requests,
# and waits for every answer under a hang guard.
#   1. First use: A's data directory does not exist before launch; after it the server listens on
#      <data>/run/mcp-<pid>.sock (socket 0600, directory 0700) and <data>/mcp/log.jsonl exists with
#      mode 0600 (directory 0700). `mcp: show setup` mints the manual token, mode 0600.
#   2. `mcp: show tools` (copied out through A's terminal) lists the same eleven tools, in the same
#      order and with the same descriptions, as `tools/list` through the bridge.
#   3. B is launched the same way: two sockets, each named after its own pid.
#   4. create_task through A's bridge, with no project and project repositories on (the default),
#      makes the one-offs project and proposes the task; the manual session's change waits for a
#      person, so `project: approve` in A lands it. The task is then in A's list_tasks and log and
#      absent from B's list_tasks, B's log and B's files; while A's bridge is connected, B's socket
#      has no connection (its client count is 0) and A's has one.
#   5. A wrong token is refused (the bridge exits 1 and says why), the refusal is in A's log, and
#      the token is not; no TCP listener belongs to either app process.
#   6. Two bridges on A send a call at the same moment; both are answered.
# The scenario quits both instances and leaves the base flow's HOME untouched.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 21-ide-mcp-server skipped under BONGOS_STOCK=1: the stock run has no MCP server"
  return 0
fi

for tool in python3 stat; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  exit 1
}

MCP_DRIVER="$RUN/mcp-driver.py"
MCP_OUT="$RUN/mcp"
mkdir -p "$MCP_OUT"
# Short paths: the socket path must stay under 100 bytes. /tmp is private to this sandbox.
MCP_A_HOME=$(mktemp -d /tmp/mcpa.XXXXXX)
MCP_B_HOME=$(mktemp -d /tmp/mcpb.XXXXXX)
MCP_A_DATA="$MCP_A_HOME/data"
MCP_B_DATA="$MCP_B_HOME/data"
MCP_TITLE="mcp scenario task $$"

cat >"$MCP_DRIVER" <<'PY'
# A JSON-RPC driver for the bongos MCP bridge.
#   mcp-driver.py <out.json> <bridges> <requests.json> [watch socket...] -- <bridge argv...>
# Starts <bridges> bridges, sends each `initialize` and `notifications/initialized`, then writes
# each request of <requests.json> (a list of {"method", "params"}) in turn: to every bridge before
# reading any bridge's answer, so the calls of several bridges are in flight together. While the bridges are still
# connected it counts the connections of each watched socket in /proc/net/unix. Then it closes
# stdin and writes {"bridges": [{"answers": {id: message}, "exit": code, "stderr": text}],
# "connections": {socket: count}}. A bridge that ends early (a refusal) keeps its partial answers.
import json
import os
import queue
import subprocess
import sys
import threading
import time

GUARD = 60.0

argv = sys.argv[1:]
split = argv.index("--")
out_path, count, requests_path, *watch = argv[:split]
command = argv[split + 1:]
requests = json.load(open(requests_path))
env = {key: value for key, value in os.environ.items() if not key.startswith("BONGOS_MCP_")}
for key in ("BONGOS_MCP_SOCKET", "BONGOS_MCP_TOKEN"):
    if os.environ.get("DRIVER_" + key):
        env[key] = os.environ["DRIVER_" + key]


def reader(stream, sink):
    for line in stream:
        sink.put(line)
    sink.put(None)


bridges = []
for index in range(int(count)):
    process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                               stderr=subprocess.PIPE, text=True, env=env)
    lines = queue.Queue()
    threading.Thread(target=reader, args=(process.stdout, lines), daemon=True).start()
    bridges.append({"process": process, "lines": lines, "answers": {}, "closed": False})


def send(bridge, message):
    try:
        bridge["process"].stdin.write(json.dumps(message) + "\n")
        bridge["process"].stdin.flush()
    except (BrokenPipeError, OSError):
        bridge["closed"] = True


def wait_for(bridge, ids):
    deadline = time.monotonic() + GUARD
    while not bridge["closed"] and not ids <= set(bridge["answers"]):
        left = deadline - time.monotonic()
        if left <= 0:
            raise SystemExit(f"mcp-driver: no answer to {sorted(ids - set(bridge['answers']))} in {GUARD} s")
        try:
            line = bridge["lines"].get(timeout=left)
        except queue.Empty:
            continue
        if line is None:
            bridge["closed"] = True
            break
        message = json.loads(line)
        if "id" in message and "method" not in message:
            bridge["answers"][str(message["id"])] = message


for bridge in bridges:
    send(bridge, {"jsonrpc": "2.0", "id": 0, "method": "initialize",
                  "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                             "clientInfo": {"name": "smoke", "version": "1"}}})
for bridge in bridges:
    wait_for(bridge, {"0"})
    send(bridge, {"jsonrpc": "2.0", "method": "notifications/initialized"})
for number, request in enumerate(requests, start=1):
    for bridge in bridges:
        send(bridge, {"jsonrpc": "2.0", "id": number, **request})
    for bridge in bridges:
        wait_for(bridge, {str(number)})


def connections(path):
    total = 0
    with open("/proc/net/unix") as table:
        next(table)
        for row in table:
            fields = row.split()
            if len(fields) >= 8 and fields[7] == path and fields[5] == "03":
                total += 1
    return total


counted = {path: connections(path) for path in watch}
result = {"bridges": [], "connections": counted}
for bridge in bridges:
    process = bridge["process"]
    try:
        process.stdin.close()
    except OSError:
        pass
    try:
        code = process.wait(timeout=GUARD)
    except subprocess.TimeoutExpired:
        process.kill()
        code = "hung"
    result["bridges"].append({"answers": bridge["answers"], "exit": code,
                              "stderr": process.stderr.read()})
json.dump(result, open(out_path, "w"), indent=1)
PY

# --- Helpers ---------------------------------------------------------------------------------

# mcp_call <name> <data dir> <bridges> <requests json> [watch socket...]: runs the driver against
# the instance of <data dir> through `bongos --user-data-dir <data dir> --mcp-bridge`; the result is
# $MCP_OUT/<name>.json.
mcp_call() {
  local name=$1 data=$2 bridges=$3 requests=$4
  shift 4
  printf '%s\n' "$requests" >"$MCP_OUT/$name-requests.json"
  timeout 120 python3 -I "$MCP_DRIVER" "$MCP_OUT/$name.json" "$bridges" "$MCP_OUT/$name-requests.json" "$@" \
    -- "$BONGOS_BIN" --user-data-dir "$data" --mcp-bridge || fail "the MCP driver failed for $name"
}

# jq_py <file> <python expression over d>: prints the expression's value for the JSON file.
jq_py() {
  python3 -I -c 'import json, sys; d = json.load(open(sys.argv[1])); print(eval(sys.argv[2]))' "$1" "$2"
}

# The structured result of tools/call answer <id> of bridge <n> in <file>, as JSON.
tool_result() {
  python3 -I -c 'import json, sys
answer = json.load(open(sys.argv[1]))["bridges"][int(sys.argv[2])]["answers"][sys.argv[3]]
result = answer.get("result") or {}
if "error" in answer or result.get("isError"):
    sys.exit("tool call failed: " + json.dumps(answer))
content = result.get("structuredContent")
if content is None:
    content = json.loads(result["content"][0]["text"])
print(json.dumps(content))' "$@"
}

mode_of() { stat -c %a "$1"; }

window_of_pid() {
  local found
  found=$(xdo search --all --onlyvisible --pid "$1" --class "$BONGOS_CLASS" 2>/dev/null | tail -n1)
  [ -n "$found" ] && WIN=$found
}

# launch_instance <home> <data dir>: starts an instance on <home>/project with its own HOME and data
# directory, waits for its window and makes it the window the helpers drive. Sets APP_PID and WIN.
launch_instance() {
  local home=$1 data=$2
  cp -r "$BONGOS_ROOT/script/bongos/fixtures/hello" "$home/project"
  git -C "$home/project" init -q
  env HOME="$home" "$BONGOS_BIN" --user-data-dir "$data" "$home/project" >>"$RUN/app-mcp.out" 2>&1 &
  APP_PID=$!
  poll 120 "a window of instance $APP_PID" window_of_pid "$APP_PID"
  xdo windowfocus --sync "$WIN"
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

# The settings of an instance: the base flow's global settings, in its own config directory (a
# custom data directory keeps its config there). mcp.enabled is left at its default.
seed_instance_settings() {
  mkdir -p "$1/config"
  cp "$HOME/$BONGOS_CONFIG_PATH/global_settings.json" "$1/config/global_settings.json"
}

palette() {
  act keys ctrl+shift+p
  act type_text "$1"
  act keys Return
}

quit_instance() {
  local pid=$1
  WIN=$2
  xdo windowfocus --sync "$WIN"
  keys ctrl+q
  if ! poll 30 "instance $pid to quit" pid_gone "$pid"; then
    kill -TERM "$pid"
    return 1
  fi
  wait "$pid" || true
}

socket_ok() { [ -S "$1" ] && [ "$(mode_of "$1")" = 600 ]; }

# ---------------------------------------------------------------------------------------------
step "MCP 1: first use on an empty data directory starts the server and its log"
[ ! -e "$MCP_A_DATA" ] || fail "A's data directory exists before the first launch"
seed_instance_settings "$MCP_A_DATA"
[ ! -e "$MCP_A_DATA/mcp" ] || fail "A's data directory already has mcp/"
launch_instance "$MCP_A_HOME" "$MCP_A_DATA"
PID_A=$APP_PID
WIN_A=$WIN
SOCK_A="$MCP_A_DATA/run/mcp-$PID_A.sock"
poll 30 "A's socket $SOCK_A (mode 600)" socket_ok "$SOCK_A"
[ "$(mode_of "$MCP_A_DATA/run")" = 700 ] || fail "A's socket directory has mode $(mode_of "$MCP_A_DATA/run"), not 700"
assert_file "$MCP_A_DATA/mcp/log.jsonl"
[ "$(mode_of "$MCP_A_DATA/mcp/log.jsonl")" = 600 ] || fail "A's log has mode $(mode_of "$MCP_A_DATA/mcp/log.jsonl"), not 600"
[ "$(mode_of "$MCP_A_DATA/mcp")" = 700 ] || fail "A's mcp directory has mode $(mode_of "$MCP_A_DATA/mcp"), not 700"
[ ! -e "$MCP_A_DATA/mcp/manual-token" ] || fail "the manual token exists before mcp: show setup"
palette "mcp: show setup"
assert_file "$MCP_A_DATA/mcp/manual-token" '^[0-9a-f]{64}$'
[ "$(mode_of "$MCP_A_DATA/mcp/manual-token")" = 600 ] || fail "the manual token has mode $(mode_of "$MCP_A_DATA/mcp/manual-token"), not 600"
shot mcp-setup
frame_has_ui mcp-setup
say "smoke: A (pid $PID_A) listens on ${SOCK_A#"$MCP_A_HOME"/} (600 in 700), log.jsonl 600, manual token 600 ($RUN/mcp-setup.png)"

# ---------------------------------------------------------------------------------------------
step "MCP 2: tools/list through the bridge matches mcp: show tools"
mcp_call tools "$MCP_A_DATA" 1 '[{"method": "tools/list"}]'
[ "$(jq_py "$MCP_OUT/tools.json" 'd["bridges"][0]["exit"]')" = 0 ] || fail "the bridge exited with $(jq_py "$MCP_OUT/tools.json" 'd["bridges"][0]')"
TOOL_COUNT=$(jq_py "$MCP_OUT/tools.json" 'len(d["bridges"][0]["answers"]["1"]["result"]["tools"])')
[ "$TOOL_COUNT" = 11 ] || fail "tools/list returned $TOOL_COUNT tools, not 11"
palette "mcp: show tools"
# The command opens the list in a buffer; it goes to a file through the terminal's paste.
keys ctrl+a ctrl+c
act keys ctrl+grave
wait_for_terminal
type_text "cat > $MCP_OUT/show-tools.txt"
keys Return
keys ctrl+shift+v
keys ctrl+d
assert_file "$MCP_OUT/show-tools.txt" '^report_outcome \(write\): '
assert_file "$MCP_OUT/show-tools.txt" '^propose_tasks \(write\): '
python3 -I -c 'import json, sys
tools = json.load(open(sys.argv[1]))["bridges"][0]["answers"]["1"]["result"]["tools"]
shown = [line for line in open(sys.argv[2]).read().splitlines() if line.strip()]
if len(shown) != len(tools):
    sys.exit(f"mcp: show tools has {len(shown)} lines, tools/list {len(tools)} tools")
for line, tool in zip(shown, tools):
    name, description = tool["name"], tool["description"]
    if not (line.startswith(name + " (read): ") or line.startswith(name + " (write): ")) or not line.endswith("): " + description):
        sys.exit(f"mcp: show tools line {line!r} is not tool {name}: {description}")
' "$MCP_OUT/tools.json" "$MCP_OUT/show-tools.txt" || fail "mcp: show tools and tools/list differ"
shot mcp-tools
say "smoke: tools/list gives $TOOL_COUNT tools, the same names, order and descriptions as mcp: show tools"

# ---------------------------------------------------------------------------------------------
step "MCP 3: a second instance with its own data directory has its own socket"
seed_instance_settings "$MCP_B_DATA"
launch_instance "$MCP_B_HOME" "$MCP_B_DATA"
PID_B=$APP_PID
WIN_B=$WIN
[ "$WIN_B" != "$WIN_A" ] || fail "B has no window of its own"
SOCK_B="$MCP_B_DATA/run/mcp-$PID_B.sock"
poll 30 "B's socket $SOCK_B (mode 600)" socket_ok "$SOCK_B"
[ "$PID_A" != "$PID_B" ] || fail "both instances have pid $PID_A"
[ "$(find "$MCP_A_DATA/run" "$MCP_B_DATA/run" -name 'mcp-*.sock' | wc -l)" = 2 ] || fail "the socket directories do not hold exactly two sockets"
palette "mcp: show setup"
assert_file "$MCP_B_DATA/mcp/manual-token" '^[0-9a-f]{64}$'
cmp -s "$MCP_A_DATA/mcp/manual-token" "$MCP_B_DATA/mcp/manual-token" && fail "A and B have the same manual token"
say "smoke: A on mcp-$PID_A.sock, B on mcp-$PID_B.sock, each with its own manual token"

# ---------------------------------------------------------------------------------------------
step "MCP 4: a task created through A is A's only"
LOG_B_BEFORE=$(wc -l <"$MCP_B_DATA/mcp/log.jsonl")
# Project repositories are on by default: a one-off with no project goes in the one-offs project,
# which the call makes, and a manual session's change waits for a person's approval.
mcp_call create-a "$MCP_A_DATA" 1 "[
  {\"method\": \"tools/call\", \"params\": {\"name\": \"create_task\", \"arguments\": {\"title\": \"$MCP_TITLE\"}}}
]"
CREATE_TEXT=$(jq_py "$MCP_OUT/create-a.json" 'd["bridges"][0]["answers"]["1"]["result"]["content"][0]["text"]')
grep -qF 'waiting for approval' <<<"$CREATE_TEXT" || fail "create_task through A did not wait for approval: $CREATE_TEXT"
TASK_ID=$(sed -n 's/^`\([^`]*\)` is proposed but not created yet.*/\1/p' <<<"$CREATE_TEXT")
[ -n "$TASK_ID" ] || fail "no task id in: $CREATE_TEXT"
# There is no window manager: A is raised over B, so the screen shows what the keys do.
xdo windowraise "$WIN_A"
xdo windowfocus --sync "$WIN_A"
WIN=$WIN_A
APP_PID=$PID_A
wait_for_settled
palette "project: approve"
act keys Return
a_lists_task() {
  mcp_call list-a "$MCP_A_DATA" 1 '[{"method": "tools/call", "params": {"name": "list_tasks", "arguments": {}}}]' "$SOCK_A" "$SOCK_B" &&
    tool_result "$MCP_OUT/list-a.json" 0 1 | grep -qF -- "\"$TASK_ID\""
}
poll 60 "task $TASK_ID in A's list_tasks after the approval" a_lists_task
tool_result "$MCP_OUT/list-a.json" 0 1 | grep -qF -- "\"$MCP_TITLE\"" || fail "A's list_tasks has $TASK_ID without its title"
grep -rqF -- "$MCP_TITLE" "$MCP_A_HOME/project" "$MCP_A_HOME/.bongos" "$MCP_A_DATA/projects" 2>/dev/null || fail "A's files do not have the task $TASK_ID"
shot mcp-approved
CONN_A=$(jq_py "$MCP_OUT/list-a.json" "d['connections']['$SOCK_A']")
CONN_B=$(jq_py "$MCP_OUT/list-a.json" "d['connections']['$SOCK_B']")
[ "$CONN_A" = 1 ] || fail "A's socket had $CONN_A connections while A's bridge was connected, not 1"
[ "$CONN_B" = 0 ] || fail "B's socket had $CONN_B connections while only A's bridge was connected"
grep -qF -- "$MCP_TITLE" "$MCP_A_DATA/mcp/log.jsonl" || fail "A's log does not have the create_task call"
mcp_call list-b "$MCP_B_DATA" 1 '[{"method": "tools/call", "params": {"name": "list_tasks", "arguments": {"include_archived": true}}}]'
LIST_B=$(tool_result "$MCP_OUT/list-b.json" 0 1) || fail "list_tasks through B failed"
if grep -qF -- "$MCP_TITLE" <<<"$LIST_B" || grep -qF -- "$TASK_ID" <<<"$LIST_B"; then
  fail "B's list_tasks has A's task: $LIST_B"
fi
if grep -qF -- "$MCP_TITLE" "$MCP_B_DATA/mcp/log.jsonl"; then fail "B's log has A's task"; fi
[ "$(wc -l <"$MCP_B_DATA/mcp/log.jsonl")" -gt "$LOG_B_BEFORE" ] || fail "B's log did not record B's own list_tasks"
if grep -rqF -- "$MCP_TITLE" "$MCP_B_HOME" "$MCP_B_DATA" 2>/dev/null; then fail "B's files have A's task"; fi
say "smoke: task $TASK_ID through A landed after project: approve and is in A's list and log; B's list, log and files lack it; B had 0 connections, A 1"

# ---------------------------------------------------------------------------------------------
step "MCP 5: a wrong token is refused and logged; no TCP listener"
BAD_TOKEN=$(printf '0%.0s' $(seq 64))
DRIVER_BONGOS_MCP_TOKEN=$BAD_TOKEN mcp_call refused "$MCP_A_DATA" 1 '[]'
REFUSED_EXIT=$(jq_py "$MCP_OUT/refused.json" 'd["bridges"][0]["exit"]')
REFUSED_ERR=$(jq_py "$MCP_OUT/refused.json" 'd["bridges"][0]["stderr"]')
[ "$REFUSED_EXIT" = 1 ] || fail "the bridge with a wrong token exited $REFUSED_EXIT, not 1"
grep -qF 'the server refused: unknown token' <<<"$REFUSED_ERR" || fail "the bridge did not say why: $REFUSED_ERR"
refusal_logged() {
  python3 -I -c 'import json, sys
for line in open(sys.argv[1]):
    entry = json.loads(line)
    if entry["flags"].get("refused") and entry["session"]["label"] == "refused connection" and entry.get("error") == "unknown token":
        sys.exit(0)
sys.exit(1)' "$MCP_A_DATA/mcp/log.jsonl"
}
poll 15 "the refusal in A's log" refusal_logged
if grep -qF -- "$BAD_TOKEN" "$MCP_A_DATA/mcp/log.jsonl"; then fail "the refused token is in A's log"; fi
if command -v ss >/dev/null; then
  listeners=$(ss -lntpH 2>/dev/null || true)
  for pid in "$PID_A" "$PID_B"; do
    if grep -qE "pid=$pid," <<<"$listeners"; then fail "instance $pid listens on TCP: $(grep -E "pid=$pid," <<<"$listeners")"; fi
  done
  TCP_NOTE="ss -lntp shows no TCP listener of either instance"
elif command -v lsof >/dev/null; then
  for pid in "$PID_A" "$PID_B"; do
    if lsof -nP -a -p "$pid" -iTCP -sTCP:LISTEN >/dev/null 2>&1; then fail "instance $pid listens on TCP"; fi
  done
  TCP_NOTE="lsof shows no TCP listener of either instance"
else
  # Neither tool: match each instance's socket inodes against the LISTEN rows of /proc/net/tcp*.
  python3 -I -c 'import os, sys
inodes = set()
for pid in sys.argv[1:]:
    fd_dir = "/proc/%s/fd" % pid
    for fd in os.listdir(fd_dir):
        try:
            target = os.readlink(os.path.join(fd_dir, fd))
        except OSError:
            continue
        if target.startswith("socket:["):
            inodes.add(target[len("socket:["):-1])
for table in ("/proc/net/tcp", "/proc/net/tcp6"):
    try:
        rows = open(table).read().splitlines()[1:]
    except OSError:
        continue
    for row in rows:
        fields = row.split()
        if len(fields) > 9 and fields[3] == "0A" and fields[9] in inodes:
            sys.exit("an instance listens on TCP: " + row.strip())' "$PID_A" "$PID_B" || fail "an instance listens on TCP"
  TCP_NOTE="/proc shows no TCP listener of either instance"
fi
say "smoke: a wrong token: bridge exit 1 (unknown token), refusal logged without the token; $TCP_NOTE"

# ---------------------------------------------------------------------------------------------
step "MCP 6: two bridges on A call at the same moment; both are answered"
mcp_call concurrent "$MCP_A_DATA" 2 '[{"method": "tools/call", "params": {"name": "list_tasks", "arguments": {}}}]' "$SOCK_A"
for n in 0 1; do
  tool_result "$MCP_OUT/concurrent.json" "$n" 1 | grep -qF -- "\"$MCP_TITLE\"" || fail "bridge $n of two was not answered with A's tasks"
done
CONN_BOTH=$(jq_py "$MCP_OUT/concurrent.json" "d['connections']['$SOCK_A']")
[ "$CONN_BOTH" = 2 ] || fail "A's socket had $CONN_BOTH connections with two bridges, not 2"
say "smoke: two bridges (2 connections on A) sent list_tasks together; both got A's tasks"

shot mcp-final
quit_instance "$PID_B" "$WIN_B"
quit_instance "$PID_A" "$WIN_A"
APP_PID=
[ ! -e "$SOCK_A" ] || fail "A left its socket behind after quitting"
[ ! -e "$SOCK_B" ] || fail "B left its socket behind after quitting"
say "smoke: both instances quit and removed their sockets"
