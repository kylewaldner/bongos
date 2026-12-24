# Scenario for feature 41-proposals-as-tool-calls. Sourced by script/bongos/smoke after the base flow
# (the app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, XDG_RUNTIME_DIR, the proxy and the helpers of lib.sh.
#
# One instance with its own HOME and its own data directory (--user-data-dir), set up as scenario
# 21-ide-mcp-server does: an external client attaches with `bongos --user-data-dir <data>
# --mcp-bridge` and the manual token, through a small JSON-RPC driver whose source is read out of
# scenario 21 (the two stay one copy). The caller is the manual session, which names its task with
# `task`; a manual session's proposal always waits for Kyle. The fake Claude of the chat scenarios
# (crates/bongos_chat/test-fixtures/fake-claude) reports a version that has the `--mcp-config` flag, and
# chat capabilities come from the version, so a chat started here gets the MCP server attached; this
# scenario starts no chat. The stages that need a chat as the caller (a proposal inside the chat's own
# subtree that applies at once, a second chat that names the first's id) are not here, and the unit
# tests of bongos_builder cover them.
#   1. `tools/list` through the bridge has `propose_tasks` as its last entry, with an input schema
#      whose `ProposedTask` has `children` of its own type, and `mcp: show tools` lists it as a
#      write tool.
#   2. A task is created through the bridge and landed with `project: approve`.
#   3. A cyclic proposal for that task (two children that wait for each other) is an error naming
#      both; nothing is saved. The corrected call is saved as proposal 1 and its answer says it
#      waits (a manual caller never applies on its own); the file is in the task's proposals/.
#   4. A bad token is refused and the refusal is in the call log (log.jsonl) without the token;
#      `mcp: show log` is saved as a screenshot, since the view is rows and not text.
#   5. Two bridges propose at the same moment: the numbers are distinct (2 and 3) and both files exist.
# The scenario quits the instance and leaves the base flow's HOME untouched.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 41-proposals-as-tool-calls skipped under BONGOS_STOCK=1: the stock run has no MCP server"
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
MCP_OUT="$RUN/mcp41"
mkdir -p "$MCP_OUT"
# A short path: the socket path must stay under 100 bytes. /tmp is private to this sandbox.
MCP_A_HOME=$(mktemp -d /tmp/pta.XXXXXX)
MCP_A_DATA="$MCP_A_HOME/data"
MCP_TITLE="proposal scenario task $$"

# The driver is scenario 21's: the text between its `cat` line and the closing PY.
sed -n "/^cat >\"\\\$MCP_DRIVER\" <<'PY'\$/,/^PY\$/p" "$BONGOS_ROOT/script/bongos/scenarios/21-ide-mcp-server.sh" | sed '1d;$d' >"$MCP_DRIVER"
[ -s "$MCP_DRIVER" ] || fail "could not read the MCP driver out of scenario 21"

mcp_call() {
  local name=$1 data=$2 bridges=$3 requests=$4
  shift 4
  printf '%s\n' "$requests" >"$MCP_OUT/$name-requests.json"
  timeout 120 python3 -I "$MCP_DRIVER" "$MCP_OUT/$name.json" "$bridges" "$MCP_OUT/$name-requests.json" "$@" \
    -- "$BONGOS_BIN" --user-data-dir "$data" --mcp-bridge || fail "the MCP driver failed for $name"
}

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

# The error text of tools/call answer <id> of bridge <n> in <file>; fails when it is not an error.
tool_error() {
  python3 -I -c 'import json, sys
answer = json.load(open(sys.argv[1]))["bridges"][int(sys.argv[2])]["answers"][sys.argv[3]]
result = answer.get("result") or {}
if not result.get("isError"):
    sys.exit("not an error: " + json.dumps(answer))
print(result["content"][0]["text"])' "$@"
}

mode_of() { stat -c %a "$1"; }

window_of_pid() {
  local found
  found=$(xdo search --all --onlyvisible --pid "$1" --class "$BONGOS_CLASS" 2>/dev/null | tail -n1)
  [ -n "$found" ] && WIN=$found
}

palette() {
  act keys ctrl+shift+p
  act type_text "$1"
  act keys Return
}

socket_ok() { [ -S "$1" ] && [ "$(mode_of "$1")" = 600 ]; }

# propose_call <name> <bridges> <arguments json>: one propose_tasks call as request 1 of <bridges>.
propose_call() {
  mcp_call "$1" "$MCP_A_DATA" "$2" "[{\"method\": \"tools/call\", \"params\": {\"name\": \"propose_tasks\", \"arguments\": $3}}]"
}

# ---------------------------------------------------------------------------------------------
step "Proposal tool 1: the instance starts and tools/list has propose_tasks"
mkdir -p "$MCP_A_DATA/config"
cp "$HOME/$BONGOS_CONFIG_PATH/global_settings.json" "$MCP_A_DATA/config/global_settings.json"
cp -r "$BONGOS_ROOT/script/bongos/fixtures/hello" "$MCP_A_HOME/project"
git -C "$MCP_A_HOME/project" init -q
env HOME="$MCP_A_HOME" "$BONGOS_BIN" --user-data-dir "$MCP_A_DATA" "$MCP_A_HOME/project" >>"$RUN/app-proposals.out" 2>&1 &
APP_PID=$!
PID_A=$APP_PID
poll 120 "a window of instance $APP_PID" window_of_pid "$APP_PID"
WIN_A=$WIN
xdo windowfocus --sync "$WIN"
poll 60 "a rendered frame" ui_rendered
wait_for_settled
SOCK_A="$MCP_A_DATA/run/mcp-$PID_A.sock"
poll 30 "the socket $SOCK_A (mode 600)" socket_ok "$SOCK_A"
palette "mcp: show setup"
assert_file "$MCP_A_DATA/mcp/manual-token" '^[0-9a-f]{64}$'
mcp_call tools "$MCP_A_DATA" 1 '[{"method": "tools/list"}]'
python3 -I -c 'import json, sys
tools = json.load(open(sys.argv[1]))["bridges"][0]["answers"]["1"]["result"]["tools"]
if tools[-1]["name"] != "propose_tasks":
    sys.exit("the last tool is %s, not propose_tasks" % tools[-1]["name"])
schema = tools[-1]["inputSchema"]
children = schema["$defs"]["ProposedTask"]["properties"]["children"]["items"]["$ref"]
if children != "#/$defs/ProposedTask":
    sys.exit("children is not recursive: %s" % children)
if schema.get("required") != ["root"]:
    sys.exit("required is %s" % schema.get("required"))' "$MCP_OUT/tools.json" || fail "propose_tasks is not listed with its schema"
palette "mcp: show tools"
keys ctrl+a ctrl+c
act keys ctrl+grave
wait_for_terminal
type_text "cat > $MCP_OUT/show-tools.txt"
keys Return
keys ctrl+shift+v
keys ctrl+d
assert_file "$MCP_OUT/show-tools.txt" '^propose_tasks \(write\): '
shot proposals-tools
say "smoke: tools/list ends with propose_tasks and its recursive children schema; mcp: show tools lists it as a write tool"

# ---------------------------------------------------------------------------------------------
step "Proposal tool 2: a task to propose for"
mcp_call create "$MCP_A_DATA" 1 "[
  {\"method\": \"tools/call\", \"params\": {\"name\": \"create_task\", \"arguments\": {\"title\": \"$MCP_TITLE\"}}}
]"
CREATE_TEXT=$(jq_py "$MCP_OUT/create.json" 'd["bridges"][0]["answers"]["1"]["result"]["content"][0]["text"]')
TASK_ID=$(sed -n 's/^`\([^`]*\)` is proposed but not created yet.*/\1/p' <<<"$CREATE_TEXT")
[ -n "$TASK_ID" ] || fail "no task id in: $CREATE_TEXT"
xdo windowraise "$WIN_A"
xdo windowfocus --sync "$WIN_A"
wait_for_settled
palette "project: approve"
act keys Return
lists_task() {
  mcp_call list "$MCP_A_DATA" 1 '[{"method": "tools/call", "params": {"name": "list_tasks", "arguments": {}}}]' &&
    tool_result "$MCP_OUT/list.json" 0 1 | grep -qF -- "\"$TASK_ID\""
}
poll 60 "task $TASK_ID in list_tasks after the approval" lists_task
say "smoke: task $TASK_ID created through the bridge and approved"

# ---------------------------------------------------------------------------------------------
step "Proposal tool 3: a cyclic call is an error naming both tasks; the corrected call is proposal 1"
proposals_files() { find "$MCP_A_HOME" -path '*/proposals/*.proposal.txt' 2>/dev/null | sort; }
[ -z "$(proposals_files)" ] || fail "proposal files exist before the first call: $(proposals_files)"
CYCLE="{\"task\": \"$TASK_ID\", \"why\": \"smoke\", \"root\": {\"label\": \"top\", \"goal\": \"Top\", \"children\": [
  {\"label\": \"alpha\", \"goal\": \"Alpha\", \"result\": \"alpha is done\", \"after\": [{\"task\": \"beta\"}]},
  {\"label\": \"beta\", \"goal\": \"Beta\", \"result\": \"beta is done\", \"after\": [{\"task\": \"alpha\"}]}]}}"
propose_call cyclic 1 "$CYCLE"
CYCLE_ERROR=$(tool_error "$MCP_OUT/cyclic.json" 0 1) || fail "the cyclic call was not an error: $(cat "$MCP_OUT/cyclic.json")"
grep -qF alpha <<<"$CYCLE_ERROR" && grep -qF beta <<<"$CYCLE_ERROR" || fail "the cycle error does not name both tasks: $CYCLE_ERROR"
grep -qF 'Nothing was saved' <<<"$CYCLE_ERROR" || fail "the cycle error does not say nothing was saved: $CYCLE_ERROR"
[ -z "$(proposals_files)" ] || fail "the refused call saved a file: $(proposals_files)"
FIXED="{\"task\": \"$TASK_ID\", \"why\": \"smoke\", \"root\": {\"label\": \"top\", \"goal\": \"Top\", \"children\": [
  {\"label\": \"alpha\", \"goal\": \"Alpha\", \"result\": \"alpha is done\"},
  {\"label\": \"beta\", \"goal\": \"Beta\", \"result\": \"beta is done\", \"after\": [{\"task\": \"alpha\"}]}]}}"
propose_call fixed 1 "$FIXED"
FIXED_RESULT=$(tool_result "$MCP_OUT/fixed.json" 0 1) || fail "the corrected call failed"
[ "$(python3 -I -c 'import json, sys; print(json.loads(sys.argv[1])["proposal"])' "$FIXED_RESULT")" = 1 ] || fail "the corrected call is not proposal 1: $FIXED_RESULT"
[ "$(python3 -I -c 'import json, sys; print(json.loads(sys.argv[1])["status"])' "$FIXED_RESULT")" = pending ] || fail "a manual caller's proposal did not wait: $FIXED_RESULT"
[ "$(proposals_files | wc -l)" = 1 ] || fail "not exactly one proposal file: $(proposals_files)"
case "$(proposals_files)" in */"1.proposal.txt") ;; *) fail "the file is not 1.proposal.txt: $(proposals_files)" ;; esac
grep -qF 'task alpha' "$(proposals_files)" || fail "proposal 1 does not have alpha"
shot proposals-pending
say "smoke: the cycle was refused naming alpha and beta with nothing saved; the corrected call is proposal 1, pending (a manual caller waits)"

# ---------------------------------------------------------------------------------------------
step "Proposal tool 4: a bad token is refused and is in mcp: show log"
BAD_TOKEN=$(printf '0%.0s' $(seq 64))
DRIVER_BONGOS_MCP_TOKEN=$BAD_TOKEN mcp_call refused "$MCP_A_DATA" 1 '[]'
[ "$(jq_py "$MCP_OUT/refused.json" 'd["bridges"][0]["exit"]')" = 1 ] || fail "the bridge with a bad token did not exit 1"
refusal_logged() {
  python3 -I -c 'import json, sys
for line in open(sys.argv[1]):
    entry = json.loads(line)
    if entry["flags"].get("refused") and entry["session"]["label"] == "refused connection" and entry.get("error") == "unknown token":
        sys.exit(0)
sys.exit(1)' "$MCP_A_DATA/mcp/log.jsonl"
}
poll 15 "the refusal in the call log" refusal_logged
if grep -qF -- "$BAD_TOKEN" "$MCP_A_DATA/mcp/log.jsonl"; then fail "the refused token is in the log"; fi
# The view is a list of rows, not text: it is saved as a screenshot (the refused connection row
# reads "unknown token") for the orchestrator to read.
palette "mcp: show log"
shot proposals-log
say "smoke: the bad token was refused; the call log has it without the token and mcp: show log is saved as proposals-log.png"

# ---------------------------------------------------------------------------------------------
step "Proposal tool 5: two bridges propose at the same moment and get distinct numbers"
propose_call concurrent 2 "$FIXED"
N0=$(python3 -I -c 'import json, sys; print(json.loads(sys.argv[1])["proposal"])' "$(tool_result "$MCP_OUT/concurrent.json" 0 1)")
N1=$(python3 -I -c 'import json, sys; print(json.loads(sys.argv[1])["proposal"])' "$(tool_result "$MCP_OUT/concurrent.json" 1 1)")
[ "$N0" != "$N1" ] || fail "both bridges got proposal $N0"
[ "$(printf '%s\n%s\n' "$N0" "$N1" | sort -n | tr '\n' ' ')" = "2 3 " ] || fail "the numbers are $N0 and $N1, not 2 and 3"
[ "$(proposals_files | wc -l)" = 3 ] || fail "not three proposal files: $(proposals_files)"
say "smoke: two bridges proposed together and got proposals $N0 and $N1; three files in proposals/"

shot proposals-final
xdo windowfocus --sync "$WIN_A"
keys ctrl+q
if ! poll 30 "instance $PID_A to quit" pid_gone "$PID_A"; then
  kill -TERM "$PID_A"
  fail "the instance did not quit"
fi
wait "$PID_A" || true
APP_PID=
[ ! -e "$SOCK_A" ] || fail "the instance left its socket behind after quitting"
say "smoke: the instance quit and removed its socket"
