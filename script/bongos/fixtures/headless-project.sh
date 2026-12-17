#!/usr/bin/env bash
# Builds the project that script/bongos/headless-verify runs under a headless binary, all under <dir>
# (absent or empty):
#   headless-project.sh <dir>
#
#   <dir>/code                 the code repository (one commit on main)
#   <dir>/worktrees/add-greeting  the task's worktree, made with `git worktree add` on the branch add-greeting
#   <dir>/project              the project repository, under local authority: a lane table with one lane kind
#                              (build, one lane), one workflow "headless check" of two nodes and one task
#   <dir>/parts                the project's working-copies, state and files folders; state/state.db holds the
#                              task as `task: start` leaves it (branch, base, worktree, first todo started)
#   <dir>/xdg/config/bongos/settings.json
#                              settings: programs run unsandboxed, the agent command is <dir>/fake-agent, the code
#                              repository is registered
#   <dir>/xdg/state/bongos/project-repositories.toml
#                              the project's location record (folder and repository are the checkout)
#   <dir>/fake-agent           the stand-in for the Claude CLI (see below)
#
# The workflow: node `write` is a program that writes headless-check/program.txt in the run's tree and
# commits it; node `ask` is an agent node whose agent is <dir>/fake-agent, which runs the MCP bridge command the
# engine hands it (the binary itself with --mcp-bridge), sends tools/list, writes the reply to tools-list.json and
# commits it; then the shipped `merge` node brings the run branch into the task branch. A binary that cannot
# re-enter itself as the bridge fails the run. A caller runs a binary with XDG_CONFIG_HOME, XDG_DATA_HOME,
# XDG_STATE_HOME and XDG_CACHE_HOME set to <dir>/xdg/{config,data,state,cache} and its own HOME.
# Nothing is read from or written to the caller's home or git configuration. No clock or network is used.
set -euo pipefail

[ $# -eq 1 ] && [ -n "$1" ] || { echo "usage: headless-project.sh <dir>" >&2; exit 1; }
for tool in git python3; do
  command -v "$tool" >/dev/null || { echo "headless-project: $tool is not installed" >&2; exit 1; }
done
if [ -e "$1" ] && { [ ! -d "$1" ] || [ -n "$(ls -A "$1")" ]; }; then
  echo "headless-project: $1 exists and is not an empty directory" >&2
  exit 1
fi
mkdir -p "$1"
dir="$(cd "$1" && pwd -P)"

# Git reads nothing of the caller's configuration.
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
git_id=(-c user.name=bongos -c user.email=bongos@example.invalid)

project_id=7d5a1c2e-3b4f-4a60-9c1d-0e2f3a4b5c6d
task_id=2b8e4f10-6a7c-4d39-8e51-9f0a1b2c3d4e
slug=add-greeting
code="$dir/code"
project="$dir/project"
parts="$dir/parts"
worktree="$dir/worktrees/$slug"
config="$dir/xdg/config/bongos"
state="$dir/xdg/state/bongos"
agent="$dir/fake-agent"
mkdir -p "$parts/working-copies" "$parts/state" "$parts/files" "$config" "$state" "$dir/xdg/data" "$dir/xdg/cache" "$dir/worktrees"

# --- The code repository and the task's worktree -----------------------------------------------------

git init -q -b main "$code"
printf '# greeting\n' >"$code/README.md"
git -C "$code" add README.md
git -C "$code" "${git_id[@]}" commit -qm "first commit"
base_sha=$(git -C "$code" rev-parse main)
git -C "$code" worktree add -q -b "$slug" "$worktree" main

# --- The project repository ----------------------------------------------------------------------------

git init -q -b main "$project"
printf '* text=auto\n' >"$project/.gitattributes"
mkdir -p "$project/definitions/lanes" "$project/definitions/tasks/$slug" "$project/definitions/workflows/headless-check"
: >"$project/definitions/plan.md"
cat >"$project/definitions/project.toml" <<TOML
schema = 1
id = "$project_id"
title = "Headless project"
repositories = ["greeting"]
TOML
cat >"$project/definitions/task.toml" <<TOML
schema = 1
id = "$project_id"
goal = "Headless project"
kind = "other"
created = 2026-01-01T00:00:00Z
TOML
cat >"$project/definitions/tasks/$slug/task.toml" <<TOML
schema = 1
id = "$task_id"
goal = "Add greeting"
kind = "pr-ship"
work_kind = "code"
areas = ["core"]
created = 2026-01-01T00:00:00Z

[[todos]]
name = "implement"
TOML
cat >"$project/definitions/lanes/lanes.toml" <<'TOML'
schema = 1
owner = "top"

[[kind]]
name = "build"
count = 1
unattended = false
rules = ["build"]

[rules.build]
work_kind = "code"
state = ["ready", "in-progress"]
workflow = "headless check"
TOML
wf="$project/definitions/workflows/headless-check"
cat >"$wf/workflow.toml" <<'TOML'
schema = 1
name = "headless check"
description = "A program node that commits a file, then an agent node that lists the MCP tools and commits them"
start = "write"

[defaults]
model = "haiku"
max_turns = 3
max_cost_usd = 0.5

[nodes.write]
kind = "program"
purpose = "Write a file and commit it"
script = "write.py"
language = "python"
permissions = { commands = ["git"], network = [], mcp = [] }
output = { result = { type = "choice", values = ["ok"] } }
routes = [{ to = "ask" }]

[nodes.ask]
kind = "agent"
agent = "claude"
purpose = "List the MCP tools through the bridge"
prompt = "ask.md"
output = { tools = { type = "text" } }
routes = [{ to = "merge" }]

[nodes.merge]
kind = "program"
purpose = "Bring the run branch into the task branch"
use = "merge"
with = { style = "merge-commit" }
output = { result = { type = "choice", values = ["merged", "conflict"] } }
routes = [
  { when = { result = "merged" }, to = "done" },
  { when = { result = "conflict" }, to = "stuck" },
]

[ends.done]
kind = "success"

[ends.stuck]
kind = "failure"
reason = "merge conflict needs a hand"
TOML
cat >"$wf/ask.md" <<'MD'
List the tools of the bongos MCP server.
MD
cat >"$wf/write.py" <<'PY'
import json
import os
import subprocess

tree = os.environ["BONGOS_WORKTREE"]
os.makedirs(os.path.join(tree, "headless-check"), exist_ok=True)
with open(os.path.join(tree, "headless-check", "program.txt"), "w") as handle:
    handle.write("written by the program node\n")
git = ["git", "-C", tree, "-c", "user.name=bongos", "-c", "user.email=bongos@example.invalid"]
subprocess.run(git + ["add", "headless-check/program.txt"], check=True)
subprocess.run(git + ["commit", "-q", "-m", "headless-check: program"], check=True)
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "ok"}, out)
PY
git -C "$project" add -A
git -C "$project" "${git_id[@]}" commit -qm "the headless project"

# --- The stand-in for the Claude CLI ---------------------------------------------------------------------
# It answers --version, --help and `mcp list` as Claude Code does, and for a run it starts the MCP bridge named
# by --mcp-config, initializes it, asks for tools/list, commits the reply as tools-list.json in its working
# directory and answers with a structured result. Any failure to do so exits 1.
cat >"$agent" <<'PY'
#!/usr/bin/env python3
import json
import os
import signal
import subprocess
import sys

HELP = """Usage: claude [options] [command] [prompt]

Options:
  --allowedTools, --allowed-tools <tools...>
  --append-system-prompt-file <file>    Append a system prompt from a file
  --disallowedTools, --disallowed-tools <tools...>
  --json-schema <schema>                JSON Schema for structured output
  --max-budget-usd <amount>             Maximum dollar amount to spend
  --max-turns <turns>                   Maximum number of turns
  --mcp-config <configs...>             Load MCP servers from JSON files
  --model <model>                       Model for the current session
  --output-format <format>              Output format
  --permission-mode <mode>              Permission mode to use for the session
  --permission-prompts <target>         Who answers permission prompts
  -p, --print                           Print response and exit
  --session-id <uuid>                   Use a specific session ID
  --settings <file-or-json>             Path to a settings JSON file or a JSON string
  --verbose                             Override verbose mode setting

Commands:
  mcp                                   Configure and manage MCP servers
"""
SESSION = "00000000-0000-4000-8000-000900000001"


def fail(message):
    print("fake-agent: " + message, file=sys.stderr)
    sys.exit(1)


def on_alarm(*_):
    fail("timed out")


args = sys.argv[1:]
if args[:1] == ["--version"]:
    print("2.1.322 (Claude Code)")
    sys.exit(0)
if args[:1] == ["--help"]:
    print(HELP, end="")
    sys.exit(0)
if args[:2] == ["mcp", "list"]:
    print("No MCP servers configured. Use `claude mcp add` to add a server.")
    sys.exit(0)

sys.stdin.read()
signal.signal(signal.SIGALRM, on_alarm)
signal.alarm(120)
if "--mcp-config" not in args or args.index("--mcp-config") + 1 >= len(args):
    fail("no --mcp-config: the engine handed no MCP server")
config_path = args[args.index("--mcp-config") + 1]
try:
    with open(config_path) as handle:
        server = json.load(handle)["mcpServers"]["bongos"]
except (OSError, KeyError, ValueError) as error:
    fail("cannot read the bongos server from %s: %s" % (config_path, error))
env = dict(os.environ)
env.update(server.get("env", {}))
try:
    bridge = subprocess.Popen(
        [server["command"]] + server.get("args", []),
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        env=env,
        text=True,
    )
except OSError as error:
    fail("cannot start the MCP bridge %s: %s" % (server.get("command"), error))


def send(message):
    bridge.stdin.write(json.dumps(message) + "\n")
    bridge.stdin.flush()


def answer(number):
    while True:
        line = bridge.stdout.readline()
        if not line:
            fail("the MCP bridge closed before answering %d" % number)
        reply = json.loads(line)
        if reply.get("id") == number and "method" not in reply:
            return reply


send({"jsonrpc": "2.0", "id": 1, "method": "initialize",
      "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                 "clientInfo": {"name": "fake-agent", "version": "1"}}})
if "error" in answer(1):
    fail("initialize failed")
send({"jsonrpc": "2.0", "method": "notifications/initialized"})
send({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
reply = answer(2)
tools = reply.get("result", {}).get("tools")
if not tools:
    fail("tools/list returned no tools: %s" % json.dumps(reply))
bridge.stdin.close()
bridge.wait(timeout=30)

with open("tools-list.json", "w") as handle:
    json.dump(reply, handle, sort_keys=True)
    handle.write("\n")
git = ["git", "-c", "user.name=bongos", "-c", "user.email=bongos@example.invalid"]
subprocess.run(git + ["add", "tools-list.json"], check=True)
subprocess.run(git + ["commit", "-q", "-m", "headless-check: agent"], check=True)

output = {"tools": "%d tools" % len(tools)}
print(json.dumps({"type": "system", "subtype": "init", "cwd": os.getcwd(), "session_id": SESSION,
                  "tools": ["StructuredOutput"], "mcp_servers": [{"name": "bongos", "status": "connected"}],
                  "model": "claude-haiku-5-5", "permissionMode": "acceptEdits",
                  "claude_code_version": "2.1.322"}))
print(json.dumps({"type": "result", "subtype": "success", "is_error": False, "num_turns": 1,
                  "total_cost_usd": 0, "session_id": SESSION, "permission_denials": [],
                  "result": json.dumps(output), "structured_output": output}))
PY
chmod +x "$agent"

# --- The task as `task: start` leaves it, in the state store (with the verified commit) ---------------------------------------------
python3 -I - "$parts/state/state.db" "$task_id" "$slug" "$base_sha" "$worktree" "$(git -C "$project" rev-parse main)" <<'PY'
import sqlite3
import sys

path, task, branch, base_sha, worktree, verified = sys.argv[1:]
db = sqlite3.connect(path)
db.execute("CREATE TABLE IF NOT EXISTS tasks (id TEXT PRIMARY KEY NOT NULL, state_toml TEXT NOT NULL)")
db.execute(
    "CREATE TABLE IF NOT EXISTS todos (task_id TEXT NOT NULL, position INTEGER NOT NULL, todo_id TEXT, "
    "state TEXT NOT NULL, started TEXT, PRIMARY KEY (task_id, position))"
)
state = 'status = "open"\nbranch = "%s"\nbase = "main"\nbase_sha = "%s"\nworktree = "%s"\n' % (branch, base_sha, worktree)
db.execute("INSERT INTO tasks (id, state_toml) VALUES (?, ?)", (task, state))
db.execute("INSERT INTO todos (task_id, position, todo_id, state, started) VALUES (?, 0, NULL, 'open', ?)",
           (task, "2026-01-01T00:00:01Z"))
# The commit of the project's definitions that passed the checks, which `lanes start` needs.
db.execute("CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL)")
db.execute("INSERT INTO meta (key, value) VALUES ('verified_commit', ?)", (verified,))
db.execute("PRAGMA user_version=1")
db.commit()
db.close()
PY

# --- The location record and the settings -----------------------------------------------------------------
cat >"$state/project-repositories.toml" <<TOML
schema = 1

[[project]]
id = "$project_id"
folder = "$project"
repository = "$project"
working_copies = "$parts/working-copies"
state = "$parts/state"
files = "$parts/files"
TOML
python3 -I - "$config/settings.json" "$code" "$agent" <<'PY'
import json
import sys

path, code, agent = sys.argv[1:]
settings = {
    "project_repository": {"enabled": True},
    "work": {"repositories": [{"name": "greeting", "path": code, "branch_template": "{slug}"}]},
    "workflows": {"programs": {"unsandboxed": "allow"}},
    "chats": {"agents": {"claude": {"command": agent}}},
    "lanes": {"reevaluate_interval": 2},
}
with open(path, "w") as handle:
    json.dump(settings, handle, indent=2)
    handle.write("\n")
PY
