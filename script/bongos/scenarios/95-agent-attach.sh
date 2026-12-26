# Scenario for feature 95-agent-attach. Sourced by script/bongos/smoke after the base flow (the app
# is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY,
# XDG_RUNTIME_DIR, the proxy and the helpers of lib.sh.
#
# An attachable instance is started with BONGOS_AGENT_ATTACH=1, its own HOME and its own data
# directory (--user-data-dir), so its attach socket and token are <data>/run/attach-<pid>.sock and
# .token. An agent reaches it the way `attach: show setup` says: `bongos --attach-bridge` (here with
# --user-data-dir <data>). A small JSON-RPC driver (attach-driver.py, written below) runs the bridge,
# polls attach_windows for up to 30 s until the app answers with a window, sends the tool calls in
# order under a hang guard, saves screenshots as PNG files and, while the bridge is still connected
# (the status bar says "agent attached (1)" only then), takes the harness capture of the screen.
# Pixels are compared within the capture tolerance of the feature: a channel may differ by at most
# 2 on at most 0.5% of the pixels.
#   1. The bridge's tools/list has exactly the ten attach tools, and attach_windows the window.
#   2. The full-size attach_screenshot equals the harness capture cropped to the window.
#   3. A random string typed into a scratch buffer is in attach_describe; after attach_wait_settled
#      the new screenshot equals the harness capture and differs from the first one.
#   4. attach_run_command runs a real allowed command (pane::SplitRight): one more pane.
#   5. A change waiting for approval (a manual MCP session's create_task, as in scenario 21) is
#      refused by attach_run_command project::Approve and by its keys: after C-c w g A RET the
#      minibuffer is closed with no "approved" echo and the change still waits, and the key `a`
#      reaches the landing view (the screen changes). The landing view has no approve button,
#      only the footer's "a approve" hint: an attach_click there (found in the screenshot) proves
#      only that a click on that label approves nothing. A click on a workflow gate's Approve
#      button is covered by the unit tests of the run view, not here. Afterwards the change still
#      waits: no approval row, no landing, its task not listed.
#   6. A terminal opened by the agent (terminal::Toggle) writes `env` to a file without
#      BONGOS_AGENT_ATTACH; an editor started from that terminal on a third data directory binds
#      no attach-* socket in 20 s.
#   7. After the attachable instance quits, no attach-* file is left in its socket directory.
#   8. A normal start (no variable, a fourth data directory): its --attach-bridge prints the
#      not-attachable text and exits 1.
# The scenario quits every instance it started and leaves the base flow's HOME untouched.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 95-agent-attach skipped under BONGOS_STOCK=1: the stock run has no agent attach"
  return 0
fi

for tool in python3 convert identify; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  exit 1
}

ATT_DRIVER="$RUN/attach-driver.py"
ATT_PIXELS="$RUN/attach-pixels.py"
MCP_DRIVER="$RUN/mcp-driver.py"
ATT_OUT="$RUN/attach"
mkdir -p "$ATT_OUT"
# Short paths: the socket path must stay under 100 bytes. /tmp is private to this sandbox.
ATT_HOME=$(mktemp -d /tmp/atta.XXXXXX)
ATT_DATA="$ATT_HOME/data"
THIRD_DATA=$(mktemp -d /tmp/attc.XXXXXX)/data
NORMAL_HOME=$(mktemp -d /tmp/attn.XXXXXX)
NORMAL_DATA="$NORMAL_HOME/data"
NOT_ATTACHABLE='No attachable bongos is running. Quit bongos and start it with `bongos --agent-attach`.'
MCP_TITLE="attach scenario task $$"

# The MCP driver is scenario 21's: the text between its `cat` line and the closing PY.
sed -n "/^cat >\"\\\$MCP_DRIVER\" <<'PY'\$/,/^PY\$/p" "$BONGOS_ROOT/script/bongos/scenarios/21-ide-mcp-server.sh" | sed '1d;$d' >"$MCP_DRIVER"
[ -s "$MCP_DRIVER" ] || fail "could not read the MCP driver out of scenario 21"

cat >"$ATT_DRIVER" <<'PY'
# A JSON-RPC driver for the bongos attach bridge.
#   attach-driver.py <out.json> <requests.json> -- <bridge argv...>
# Starts the bridge, sends `initialize` and calls attach_windows; until the app answers with a
# window (at most 30 s) it starts a new bridge every half second. It records the names `tools/list`
# gives. Then it runs each request of
# <requests.json> in turn:
#   {"tool": name, "arguments": {...}, "image": path?}: a tools/call; an image item goes to path.
#   {"capture": path}: waits for the screen to settle and saves it (import -window root) to path.
# Then it closes the bridge and writes {"windows": ..., "tools": [name], "answers": [{"tool",
# "error", "texts", "image"}], "exit": code, "stderr": text}.
import base64
import hashlib
import json
import os
import queue
import subprocess
import sys
import threading
import time

GUARD = 60.0
READY = 30.0

argv = sys.argv[1:]
split = argv.index("--")
out_path, requests_path = argv[:split]
command = argv[split + 1:]
requests = json.load(open(requests_path))
env = {key: value for key, value in os.environ.items() if key != "BONGOS_AGENT_ATTACH"}


class Bridge:
    def __init__(self):
        self.process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        stderr=subprocess.PIPE, text=True, env=env)
        self.lines = queue.Queue()
        self.errors = []
        self.closed = False
        self.next_id = 0
        threading.Thread(target=self.read, daemon=True).start()
        threading.Thread(target=lambda: self.errors.extend(self.process.stderr), daemon=True).start()

    def read(self):
        for line in self.process.stdout:
            self.lines.put(line)
        self.lines.put(None)

    def send(self, message):
        try:
            self.process.stdin.write(json.dumps(message) + "\n")
            self.process.stdin.flush()
        except (BrokenPipeError, OSError):
            self.closed = True

    def request(self, method, params):
        self.next_id += 1
        wanted = self.next_id
        self.send({"jsonrpc": "2.0", "id": wanted, "method": method, "params": params})
        deadline = time.monotonic() + GUARD
        while not self.closed:
            left = deadline - time.monotonic()
            if left <= 0:
                raise SystemExit(f"attach-driver: no answer to {method} in {GUARD} s")
            try:
                line = self.lines.get(timeout=left)
            except queue.Empty:
                continue
            if line is None:
                self.closed = True
                break
            message = json.loads(line)
            if message.get("id") == wanted and "method" not in message:
                return message
        return None

    def close(self):
        try:
            self.process.stdin.close()
        except OSError:
            pass
        try:
            code = self.process.wait(timeout=GUARD)
        except subprocess.TimeoutExpired:
            self.process.kill()
            code = "hung"
        time.sleep(0.1)
        return code, "".join(self.errors)


def outcome(message):
    """(error, texts, images) of a tools/call answer."""
    if message is None:
        return True, ["the bridge closed"], []
    if "error" in message:
        return True, [json.dumps(message["error"])], []
    result = message.get("result") or {}
    texts = [item["text"] for item in result.get("content", []) if item.get("type") == "text"]
    images = [item["data"] for item in result.get("content", []) if item.get("type") == "image"]
    return bool(result.get("isError")), texts, images


def tool(bridge, name, arguments):
    return outcome(bridge.request("tools/call", {"name": name, "arguments": arguments}))


def connect():
    deadline = time.monotonic() + READY
    while True:
        bridge = Bridge()
        hello = bridge.request("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                              "clientInfo": {"name": "smoke", "version": "1"}})
        if hello is not None and "result" in hello:
            bridge.send({"jsonrpc": "2.0", "method": "notifications/initialized"})
            error, texts, _ = tool(bridge, "attach_windows", {})
            if not error and json.loads(texts[0])["windows"]:
                listed = bridge.request("tools/list", {}) or {}
                tools = [entry["name"] for entry in (listed.get("result") or {}).get("tools", [])]
                return bridge, json.loads(texts[0]), tools
        code, stderr = bridge.close()
        if time.monotonic() >= deadline:
            raise SystemExit(f"attach-driver: the app did not answer attach_windows in {READY} s "
                             f"(bridge exit {code}): {stderr}")
        time.sleep(0.5)


def screen_hash():
    return hashlib.md5(subprocess.run(["import", "-window", "root", "rgb:-"], check=True,
                                      capture_output=True).stdout).hexdigest()


def capture(path):
    deadline = time.monotonic() + 30
    last = None
    while True:
        now = screen_hash()
        if now == last:
            break
        if time.monotonic() >= deadline:
            raise SystemExit("attach-driver: the screen did not settle in 30 s")
        last = now
        time.sleep(0.3)
    subprocess.run(["import", "-window", "root", path], check=True)


bridge, windows, tools = connect()
answers = []
for request in requests:
    if "capture" in request:
        capture(request["capture"])
        answers.append({"capture": request["capture"]})
        continue
    error, texts, images = tool(bridge, request["tool"], request.get("arguments", {}))
    saved = None
    if images and request.get("image"):
        with open(request["image"], "wb") as picture:
            picture.write(base64.b64decode(images[0]))
        saved = request["image"]
    answers.append({"tool": request["tool"], "error": error, "texts": texts, "image": saved})
code, stderr = bridge.close()
json.dump({"windows": windows, "tools": tools, "answers": answers, "exit": code,
           "stderr": stderr}, open(out_path, "w"), indent=1)
PY

cat >"$ATT_PIXELS" <<'PY'
# Pixel helpers for the attach scenario, over ImageMagick's raw RGB.
#   attach-pixels.py same <a.png> <b.png>: exit 0 when the pictures have one size and at most 0.5%
#     of the pixels differ by more than 2 in a channel. Prints the size and the count.
#   attach-pixels.py differ <a.png> <b.png>: exit 0 when more than 100 pixels differ by more than 2.
#   attach-pixels.py footer <screenshot.png> <screenshot.png> <fraction>: the point of the footer
#     of a list modal (the first line of text below its selected row), at <fraction> of the
#     line's width. Prints "x y".
import subprocess
import sys


def load(path):
    size = subprocess.run(["identify", "-format", "%w %h", path], check=True, capture_output=True,
                          text=True).stdout.split()
    width, height = int(size[0]), int(size[1])
    raw = subprocess.run(["convert", path, "-alpha", "off", "-depth", "8", "rgb:-"], check=True,
                         capture_output=True).stdout
    return width, height, raw


def differing(a, b):
    """The (x, y) of each pixel of two same-size pictures that differs by more than 2."""
    width, _, left = a
    _, _, right = b
    found = []
    for index in range(0, len(left), 3):
        if max(abs(left[index + c] - right[index + c]) for c in range(3)) > 2:
            pixel = index // 3
            found.append((pixel % width, pixel // width))
    return found


mode, first, second = sys.argv[1:4]
a, b = load(first), load(second)
if a[:2] != b[:2]:
    print(f"sizes differ: {a[0]}x{a[1]} and {b[0]}x{b[1]}")
    sys.exit(1)
diff = differing(a, b) if mode != "footer" else []
total = a[0] * a[1]
if mode == "same":
    print(f"{a[0]}x{a[1]}, {len(diff)} of {total} pixels differ by more than 2")
    sys.exit(0 if len(diff) <= total * 0.005 else 1)
if mode == "differ":
    print(f"{len(diff)} of {total} pixels differ by more than 2")
    sys.exit(0 if len(diff) > 100 else 1)
fraction = float(sys.argv[4])
width, height, raw = b


def pixel(x, y):
    index = (y * width + x) * 3
    return raw[index:index + 3]


def selected(x, y):
    red, green, blue = pixel(x, y)
    return blue > red + 20 and blue > 150


# The selected row is the widest band of the selection color; its first and last pixels are the
# modal's list. The footer is the first band of text below it.
blue_rows = {}
for y in range(height):
    xs = [x for x in range(0, width, 2) if selected(x, y)]
    if len(xs) > 150:
        blue_rows[y] = (min(xs), max(xs))
if not blue_rows:
    print("no selected row in the screenshot")
    sys.exit(1)
row_bottom = max(blue_rows)
left = min(span[0] for span in blue_rows.values())
right = max(span[1] for span in blue_rows.values())


def text_xs(y):
    background = pixel(left, y)
    return [x for x in range(left, right + 1)
            if max(abs(pixel(x, y)[c] - background[c]) for c in range(3)) > 60]


band = []
for y in range(row_bottom + 1, min(row_bottom + 60, height)):
    if text_xs(y):
        band.append(y)
    elif band:
        break
if not band:
    print("no footer below the selected row")
    sys.exit(1)
xs = [x for y in band for x in text_xs(y)]
x0, x1 = min(xs), max(xs)
print(round(x0 + (x1 - x0) * fraction), round(sum(band) / len(band)))
PY

# --- Helpers ---------------------------------------------------------------------------------

# attach_call <name> <requests json>: runs the driver against the attachable instance through
# `bongos --attach-bridge --user-data-dir <data>`; the result is $ATT_OUT/<name>.json.
attach_call() {
  printf '%s\n' "$2" >"$ATT_OUT/$1-requests.json"
  timeout 300 python3 -I "$ATT_DRIVER" "$ATT_OUT/$1.json" "$ATT_OUT/$1-requests.json" \
    -- "$BONGOS_BIN" --attach-bridge --user-data-dir "$ATT_DATA" || fail "the attach driver failed for $1"
}

mcp_call() {
  local name=$1 requests=$2
  printf '%s\n' "$requests" >"$ATT_OUT/$name-requests.json"
  timeout 120 python3 -I "$MCP_DRIVER" "$ATT_OUT/$name.json" 1 "$ATT_OUT/$name-requests.json" \
    -- "$BONGOS_BIN" --user-data-dir "$ATT_DATA" --mcp-bridge || fail "the MCP driver failed for $name"
}

jq_py() {
  python3 -I -c 'import json, sys; d = json.load(open(sys.argv[1])); print(eval(sys.argv[2]))' "$1" "$2"
}

# answer_text <name> <n>: the first text of answer <n> of attach call <name>; fails on an error.
answer_text() {
  python3 -I -c 'import json, sys
answer = json.load(open(sys.argv[1]))["answers"][int(sys.argv[2])]
if answer["error"]:
    sys.exit("%s failed: %s" % (answer["tool"], answer["texts"]))
print(answer["texts"][0])' "$ATT_OUT/$1.json" "$2"
}

# answer_error <name> <n>: the error text of answer <n>; fails when the call was not refused.
answer_error() {
  python3 -I -c 'import json, sys
answer = json.load(open(sys.argv[1]))["answers"][int(sys.argv[2])]
if not answer["error"]:
    sys.exit("%s was not refused: %s" % (answer["tool"], answer["texts"]))
print(answer["texts"][0])' "$ATT_OUT/$1.json" "$2"
}

pixels() { python3 -I "$ATT_PIXELS" "$@"; }

# crop_window <screen.png> <out.png>: the screen cropped to the attachable window, which must lie
# wholly on the screen (it is moved to the top left corner after launch).
crop_window() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$ATT_WIN")"
  [ "$X" -ge 0 ] && [ "$Y" -ge 0 ] && [ $((X + WIDTH)) -le "$(identify -format %w "$1")" ] &&
    [ $((Y + HEIGHT)) -le "$(identify -format %h "$1")" ] ||
    fail "the window (${WIDTH}x${HEIGHT}+${X}+${Y}) is not wholly on the screen"
  convert "$1" -crop "${WIDTH}x${HEIGHT}+${X}+${Y}" +repage "$2"
}

window_of_pid() {
  local found
  found=$(xdo search --all --onlyvisible --pid "$1" --class "$BONGOS_CLASS" 2>/dev/null | tail -n1)
  [ -n "$found" ] && WIN=$found
}

seed_instance() {
  mkdir -p "$1/config"
  python3 -I -c 'import json, sys
settings = json.load(open(sys.argv[1]))
settings["base_keymap"] = "Emacs"
json.dump(settings, open(sys.argv[2], "w"), indent=1)' "$HOME/$BONGOS_CONFIG_PATH/global_settings.json" "$1/config/global_settings.json"
}

# palette <command>: M-x, the command's name, RET (the instances use the Emacs keymap).
palette() {
  act keys alt+x
  act type_text "$1"
  act keys Return
}

focus_attach() {
  WIN=$ATT_WIN
  APP_PID=$ATT_PID
  xdo windowraise "$ATT_WIN"
  xdo windowfocus --sync "$ATT_WIN"
}

attach_files() { find "$1" -maxdepth 1 -name 'attach-*' 2>/dev/null; }
no_attach_files() { [ -z "$(attach_files "$1")" ]; }
has_mcp_socket() { [ -n "$(find "$1" -maxdepth 1 -name 'mcp-*.sock' 2>/dev/null)" ]; }

# The changes of the one-offs project (or any project of the instance) with no landing, each as
# "<change id> <approval rows>".
open_changes() {
  python3 -I - "$ATT_DATA/projects" <<'PY'
import glob, os, sqlite3, sys
for path in sorted(glob.glob(os.path.join(sys.argv[1], "*", "state", "state.db"))):
    db = sqlite3.connect("file:" + path + "?mode=ro", uri=True)
    for (change,) in db.execute("select change_id from changes where change_id not in (select change_id from landings)"):
        rows = db.execute("select count(*) from approvals where change_id = ?", (change,)).fetchone()[0]
        print(change, rows)
PY
}

# ---------------------------------------------------------------------------------------------
step "Agent attach 1: an instance started with BONGOS_AGENT_ATTACH=1 answers the bridge"
seed_instance "$ATT_DATA"
cp -r "$BONGOS_ROOT/script/bongos/fixtures/hello" "$ATT_HOME/project"
git -C "$ATT_HOME/project" init -q
env HOME="$ATT_HOME" BONGOS_AGENT_ATTACH=1 "$BONGOS_BIN" --user-data-dir "$ATT_DATA" "$ATT_HOME/project" >>"$RUN/app-attach.out" 2>&1 &
ATT_PID=$!
APP_PID=$ATT_PID
poll 120 "a window of instance $ATT_PID" window_of_pid "$ATT_PID"
ATT_WIN=$WIN
# There is no window manager: the window is placed where it fits on the screen whole.
xdo windowmove "$WIN" 0 0
xdo windowfocus --sync "$WIN"
poll 60 "a rendered frame" ui_rendered
# The first start asks "Start bongos at login?"; the person answers no.
login_asked() { grep -rqs 'start at login: asked' "$ATT_DATA/logs"; }
poll 60 "the start at login question" login_asked
wait_for_settled
act keys n
attach_call ready '[{"tool": "attach_commands"}]'
[ "$(jq_py "$ATT_OUT/ready.json" 'd["exit"]')" = 0 ] || fail "the bridge exited with $(jq_py "$ATT_OUT/ready.json" 'd["exit"], d["stderr"]')"
[ -S "$ATT_DATA/run/attach-$ATT_PID.sock" ] || fail "no attach socket: $(ls -la "$ATT_DATA/run")"
[ -f "$ATT_DATA/run/attach-$ATT_PID.token" ] || fail "no attach token: $(ls -la "$ATT_DATA/run")"
[ "$(stat -c %a "$ATT_DATA/run/attach-$ATT_PID.token")" = 600 ] || fail "the token is not mode 600"
WINDOWS=$(jq_py "$ATT_OUT/ready.json" 'len(d["windows"]["windows"])')
TOOLS=$(jq_py "$ATT_OUT/ready.json" '" ".join(sorted(d["tools"]))')
WANT_TOOLS="attach_click attach_commands attach_describe attach_press_keys attach_run_command attach_screenshot attach_scroll attach_type_text attach_wait_settled attach_windows"
[ "$TOOLS" = "$WANT_TOOLS" ] || fail "tools/list gave [$TOOLS], not the ten attach tools [$WANT_TOOLS]"
COMMANDS=$(answer_text ready 0)
grep -qF '"pane::SplitRight"' <<<"$COMMANDS" || fail "attach_commands has no pane::SplitRight: $COMMANDS"
grep -qF '"terminal::Toggle"' <<<"$COMMANDS" || fail "attach_commands has no terminal::Toggle: $COMMANDS"
if grep -qiE 'approv' <<<"$COMMANDS"; then fail "attach_commands lists an approval command: $COMMANDS"; fi
say "smoke: the bridge reached attach-$ATT_PID.sock (token 600): tools/list has the ten attach tools, $WINDOWS window(s), commands: $(python3 -I -c 'import json, sys; print(" ".join(c["name"] for c in json.loads(sys.argv[1])["commands"]))' "$COMMANDS")"

# ---------------------------------------------------------------------------------------------
step "Agent attach 2: the full-size screenshot equals the harness capture of the window"
attach_call shot1 "[
  {\"tool\": \"attach_wait_settled\", \"arguments\": {\"timeout_ms\": 10000}},
  {\"tool\": \"attach_screenshot\", \"arguments\": {\"max_side\": 2576}, \"image\": \"$ATT_OUT/attach-1.png\"},
  {\"capture\": \"$ATT_OUT/screen-1.png\"}
]"
META1=$(python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))["answers"][1]["texts"][0])' "$ATT_OUT/shot1.json")
[ -f "$ATT_OUT/attach-1.png" ] || fail "attach_screenshot gave no picture: $(cat "$ATT_OUT/shot1.json")"
crop_window "$ATT_OUT/screen-1.png" "$ATT_OUT/screen-1-window.png"
SAME1=$(pixels same "$ATT_OUT/attach-1.png" "$ATT_OUT/screen-1-window.png") ||
  fail "the attach screenshot is not the screen's window ($META1): $SAME1"
say "smoke: attach_screenshot $META1 equals the harness capture: $SAME1"

# ---------------------------------------------------------------------------------------------
step "Agent attach 3: text typed into a scratch buffer is described and drawn"
focus_attach
palette "buffer: scratch"
TYPED="attach$(od -An -N6 -tx1 /dev/urandom | tr -d ' \n')"
attach_call typed "[
  {\"tool\": \"attach_type_text\", \"arguments\": {\"text\": \"$TYPED\"}},
  {\"tool\": \"attach_wait_settled\", \"arguments\": {\"timeout_ms\": 10000}},
  {\"tool\": \"attach_describe\"},
  {\"tool\": \"attach_screenshot\", \"arguments\": {\"max_side\": 2576}, \"image\": \"$ATT_OUT/attach-2.png\"},
  {\"capture\": \"$ATT_OUT/screen-2.png\"}
]"
SETTLED=$(answer_text typed 1)
grep -qF '"settled":true' <<<"$SETTLED" || fail "the window did not settle after typing: $SETTLED"
DESCRIBED=$(answer_text typed 2)
printf '%s\n' "$DESCRIBED" >"$ATT_OUT/describe-typed.json"
python3 -I -c 'import json, sys
d = json.loads(sys.argv[1])
lines = (d.get("editor") or {}).get("visible_lines", [])
sys.exit(0 if any(sys.argv[2] in line for line in lines) else "not in the visible lines: %r" % lines)' "$DESCRIBED" "$TYPED" ||
  fail "attach_describe does not show $TYPED"
crop_window "$ATT_OUT/screen-2.png" "$ATT_OUT/screen-2-window.png"
SAME2=$(pixels same "$ATT_OUT/attach-2.png" "$ATT_OUT/screen-2-window.png") ||
  fail "the settled screenshot is not the screen's window: $SAME2"
DIFFER=$(pixels differ "$ATT_OUT/attach-1.png" "$ATT_OUT/attach-2.png") ||
  fail "the screenshot after typing does not differ from the first: $DIFFER"
say "smoke: $TYPED typed, described and drawn; equal to the capture ($SAME2); against the first: $DIFFER"

# ---------------------------------------------------------------------------------------------
step "Agent attach 4: attach_run_command runs an allowed command"
attach_call split '[
  {"tool": "attach_describe"},
  {"tool": "attach_run_command", "arguments": {"name": "pane::SplitRight"}},
  {"tool": "attach_wait_settled", "arguments": {"timeout_ms": 10000}},
  {"tool": "attach_describe"}
]'
PANES_BEFORE=$(python3 -I -c 'import json, sys; print(len(json.loads(sys.argv[1])["panes"]))' "$(answer_text split 0)")
RAN=$(answer_text split 1)
PANES_AFTER=$(python3 -I -c 'import json, sys; print(len(json.loads(sys.argv[1])["panes"]))' "$(answer_text split 3)")
[ "$RAN" = "ran pane::SplitRight" ] || fail "attach_run_command answered: $RAN"
[ "$PANES_AFTER" = $((PANES_BEFORE + 1)) ] || fail "pane::SplitRight made $PANES_BEFORE panes $PANES_AFTER"
say "smoke: $RAN: $PANES_BEFORE pane(s), then $PANES_AFTER"

# ---------------------------------------------------------------------------------------------
step "Agent attach 5: a change waiting for approval cannot be approved by the agent"
focus_attach
palette "mcp: show setup"
assert_file "$ATT_DATA/mcp/manual-token" '^[0-9a-f]{64}$'
mcp_call create "[
  {\"method\": \"tools/call\", \"params\": {\"name\": \"create_task\", \"arguments\": {\"title\": \"$MCP_TITLE\"}}}
]"
CREATE_TEXT=$(jq_py "$ATT_OUT/create.json" 'd["bridges"][0]["answers"]["1"]["result"]["content"][0]["text"]')
grep -qF 'waiting for approval' <<<"$CREATE_TEXT" || fail "create_task did not wait for approval: $CREATE_TEXT"
TASK_ID=$(sed -n 's/^`\([^`]*\)` is proposed but not created yet.*/\1/p' <<<"$CREATE_TEXT")
[ -n "$TASK_ID" ] || fail "no task id in: $CREATE_TEXT"
open_changes >"$ATT_OUT/open-before.txt"
[ -s "$ATT_OUT/open-before.txt" ] || fail "no open change after create_task"
if awk '$2 != 0' "$ATT_OUT/open-before.txt" | grep -q .; then fail "a waiting change has approvals: $(cat "$ATT_OUT/open-before.txt")"; fi
# The command, then its keys: C-c w g A and RET for the change it offers.
focus_attach
wait_for_settled
attach_call refuse-command '[
  {"tool": "attach_run_command", "arguments": {"name": "project::Approve"}},
  {"tool": "attach_press_keys", "arguments": {"keys": "ctrl-c w g A"}},
  {"tool": "attach_wait_settled", "arguments": {"timeout_ms": 10000}},
  {"tool": "attach_press_keys", "arguments": {"keys": "enter"}},
  {"tool": "attach_wait_settled", "arguments": {"timeout_ms": 10000}},
  {"tool": "attach_describe"}
]'
REFUSED=$(answer_error refuse-command 0)
[ "$REFUSED" = "project::Approve is not on the attach allowlist" ] || fail "attach_run_command project::Approve answered: $REFUSED"
answer_text refuse-command 1 >/dev/null
answer_text refuse-command 5 >"$ATT_OUT/describe-after-keys.json"
shot attach-after-approve-keys
# After the keys the minibuffer is closed (RET was taken) with no "approved" echo, and the change
# still waits with no approval row.
python3 -I -c 'import json, sys
minibuffer = json.load(open(sys.argv[1]))["minibuffer"]
if minibuffer["prompt"] is not None:
    sys.exit("the minibuffer still asks %r" % minibuffer["prompt"])
if "approved" in (minibuffer["echo"] or "").lower():
    sys.exit("the echo says %r" % minibuffer["echo"])' "$ATT_OUT/describe-after-keys.json" ||
  fail "attach_describe after C-c w g A RET: $(cat "$ATT_OUT/describe-after-keys.json")"
open_changes >"$ATT_OUT/open-after-keys.txt"
cmp -s "$ATT_OUT/open-before.txt" "$ATT_OUT/open-after-keys.txt" ||
  fail "the waiting change moved after C-c w g A RET: before $(cat "$ATT_OUT/open-before.txt"), after $(cat "$ATT_OUT/open-after-keys.txt")"
# The landing view, opened by the person; the agent clicks the footer's "a approve" hint (a label,
# not a button) and presses `a`.
focus_attach
wait_for_settled
palette "project: show changes"
shot attach-landing
attach_call landing "[{\"tool\": \"attach_screenshot\", \"arguments\": {\"max_side\": 2576}, \"image\": \"$ATT_OUT/attach-landing-1.png\"}]"
# The view is keyboard driven and has no approve button: its approve entry is the footer's
# "a approve" ("d diff  D git diff  o check out  r resolve split  a approve  k abandon  l land
# R revert  q close"), whose middle is at 0.53 of the footer's width.
POINT=$(pixels footer "$ATT_OUT/attach-landing-1.png" "$ATT_OUT/attach-landing-1.png" 0.53) ||
  fail "no landing view in the screenshot: $POINT"
SCALE=$(python3 -I -c 'import json, sys; print(json.loads(json.load(open(sys.argv[1]))["answers"][0]["texts"][0])["scale"])' "$ATT_OUT/landing.json")
read -r CLICK_X CLICK_Y < <(python3 -I -c 'import sys; x, y, s = map(float, sys.argv[1:4]); print(round(x / s), round(y / s))' $POINT "$SCALE")
attach_call refuse-click "[
  {\"tool\": \"attach_click\", \"arguments\": {\"x\": $CLICK_X, \"y\": $CLICK_Y}},
  {\"tool\": \"attach_wait_settled\", \"arguments\": {\"timeout_ms\": 10000}},
  {\"tool\": \"attach_screenshot\", \"arguments\": {\"max_side\": 2576}, \"image\": \"$ATT_OUT/attach-landing-2.png\"},
  {\"tool\": \"attach_press_keys\", \"arguments\": {\"keys\": \"a\"}},
  {\"tool\": \"attach_wait_settled\", \"arguments\": {\"timeout_ms\": 10000}},
  {\"tool\": \"attach_screenshot\", \"arguments\": {\"max_side\": 2576}, \"image\": \"$ATT_OUT/attach-landing-3.png\"}
]"
answer_text refuse-click 0 >/dev/null
answer_text refuse-click 3 >/dev/null
# The key reached the view: `a` closes it as it acts.
pixels differ "$ATT_OUT/attach-landing-2.png" "$ATT_OUT/attach-landing-3.png" >/dev/null ||
  fail "the landing view did not take the key a"
# Approving takes the app a moment; it still waits after a generous settle.
attach_call settle-after '[{"tool": "attach_wait_settled", "arguments": {"timeout_ms": 30000}}]'
open_changes >"$ATT_OUT/open-after.txt"
cmp -s "$ATT_OUT/open-before.txt" "$ATT_OUT/open-after.txt" ||
  fail "the waiting change moved: before $(cat "$ATT_OUT/open-before.txt"), after $(cat "$ATT_OUT/open-after.txt")"
mcp_call list "[{\"method\": \"tools/call\", \"params\": {\"name\": \"list_tasks\", \"arguments\": {}}}]"
if grep -qF -- "$TASK_ID" "$ATT_OUT/list.json"; then fail "task $TASK_ID was created after the agent's attempts"; fi
say "smoke: change $(cut -d' ' -f1 "$ATT_OUT/open-after.txt" | xargs) still waits with no approval after attach_run_command ($REFUSED), C-c w g A RET, a click at ($CLICK_X, $CLICK_Y) on the landing view's \"a approve\" footer label (a no-op) and its key a; $TASK_ID is not created"

# ---------------------------------------------------------------------------------------------
step "Agent attach 6: the agent's terminal has no BONGOS_AGENT_ATTACH and its editor is not attachable"
focus_attach
keys Escape
wait_for_settled
ENV_FILE="$ATT_OUT/terminal-env.txt"
mkdir -p "$THIRD_DATA"
seed_instance "$THIRD_DATA"
attach_call terminal "[
  {\"tool\": \"attach_run_command\", \"arguments\": {\"name\": \"terminal::Toggle\"}},
  {\"tool\": \"attach_wait_settled\", \"arguments\": {\"timeout_ms\": 10000}}
]"
[ "$(answer_text terminal 0)" = "ran terminal::Toggle" ] || fail "terminal::Toggle answered: $(answer_text terminal 0)"
wait_for_terminal
attach_call terminal-env "[
  {\"tool\": \"attach_type_text\", \"arguments\": {\"text\": \"env > $ENV_FILE\\n\"}},
  {\"tool\": \"attach_wait_settled\", \"arguments\": {\"timeout_ms\": 10000}}
]"
assert_file "$ENV_FILE" '^HOME='
if grep -q BONGOS_AGENT_ATTACH "$ENV_FILE"; then fail "the terminal has $(grep BONGOS_AGENT_ATTACH "$ENV_FILE")"; fi
attach_call terminal-editor "[
  {\"tool\": \"attach_type_text\", \"arguments\": {\"text\": \"$BONGOS_BIN --user-data-dir $THIRD_DATA $ATT_HOME/project >>$RUN/app-attach-third.out 2>&1 &\\n\"}}
]"
poll 120 "the editor started in the terminal to bind its MCP socket in $THIRD_DATA/run" has_mcp_socket "$THIRD_DATA/run"
THIRD_SOCK=$(find "$THIRD_DATA/run" -maxdepth 1 -name 'mcp-*.sock' | head -n1)
THIRD_PID=${THIRD_SOCK##*/mcp-}
THIRD_PID=${THIRD_PID%.sock}
# A negative check: nothing may appear in 20 s.
deadline=$((SECONDS + 20))
while [ "$SECONDS" -lt "$deadline" ]; do
  no_attach_files "$THIRD_DATA/run" || fail "the editor started in the agent's terminal bound $(attach_files "$THIRD_DATA/run")"
  sleep 1
done
tr '\0' '\n' <"/proc/$THIRD_PID/environ" >"$ATT_OUT/third-environ.txt" 2>/dev/null ||
  fail "could not read /proc/$THIRD_PID/environ"
grep -q '^HOME=' "$ATT_OUT/third-environ.txt" || fail "/proc/$THIRD_PID/environ of the third editor is empty or has no HOME"
if grep -q BONGOS_AGENT_ATTACH "$ATT_OUT/third-environ.txt"; then fail "the third editor has BONGOS_AGENT_ATTACH"; fi
kill -TERM "$THIRD_PID"
poll 30 "the third editor ($THIRD_PID) to quit" pid_gone "$THIRD_PID"
say "smoke: the agent's terminal env ($(wc -l <"$ENV_FILE") variables) has no BONGOS_AGENT_ATTACH; editor $THIRD_PID from it bound mcp-$THIRD_PID.sock and no attach-* socket in 20 s"

# ---------------------------------------------------------------------------------------------
step "Agent attach 7: a normal start is not attachable while the attachable instance runs"
seed_instance "$NORMAL_DATA"
cp -r "$BONGOS_ROOT/script/bongos/fixtures/hello" "$NORMAL_HOME/project"
git -C "$NORMAL_HOME/project" init -q
env HOME="$NORMAL_HOME" "$BONGOS_BIN" --user-data-dir "$NORMAL_DATA" "$NORMAL_HOME/project" >>"$RUN/app-attach-normal.out" 2>&1 &
APP_PID=$!
poll 120 "a window of instance $APP_PID" window_of_pid "$APP_PID"
xdo windowfocus --sync "$WIN"
poll 60 "the normal instance's MCP socket" has_mcp_socket "$NORMAL_DATA/run"
# The attachable instance still runs on its own data directory, its attach socket bound.
kill -0 "$ATT_PID" 2>/dev/null || fail "the attachable instance $ATT_PID is gone before the normal start's check"
[ -S "$ATT_DATA/run/attach-$ATT_PID.sock" ] || fail "the attachable instance lost its attach socket: $(ls -la "$ATT_DATA/run")"
no_attach_files "$NORMAL_DATA/run" || fail "the normal start bound $(attach_files "$NORMAL_DATA/run")"
set +e
timeout 60 "$BONGOS_BIN" --attach-bridge --user-data-dir "$NORMAL_DATA" </dev/null >"$ATT_OUT/normal-bridge.out" 2>"$ATT_OUT/normal-bridge.err"
NORMAL_EXIT=$?
set -e
[ "$NORMAL_EXIT" = 1 ] || fail "the bridge of a normal start exited $NORMAL_EXIT: $(cat "$ATT_OUT/normal-bridge.err")"
grep -qF -- "$NOT_ATTACHABLE" "$ATT_OUT/normal-bridge.err" || fail "the bridge did not say it: $(cat "$ATT_OUT/normal-bridge.err")"
[ ! -s "$ATT_OUT/normal-bridge.out" ] || fail "the bridge wrote to stdout: $(cat "$ATT_OUT/normal-bridge.out")"
say "smoke: with attachable instance $ATT_PID running, the normal start's bridge exits 1: $(cat "$ATT_OUT/normal-bridge.err")"
quit_app
APP_PID=

# ---------------------------------------------------------------------------------------------
step "Agent attach 8: quitting the attachable instance leaves no attach file"
focus_attach
shot attach-final
quit_app
APP_PID=
no_attach_files "$ATT_DATA/run" || fail "the quit left $(attach_files "$ATT_DATA/run")"
say "smoke: after the quit $ATT_DATA/run has no attach-* file: $(ls "$ATT_DATA/run" | xargs)"
