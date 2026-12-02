# Scenario for feature 49-project-profile. Sourced by script/bongos/smoke after the base flow (the app
# is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the
# proxy and the helpers of lib.sh. Debug builds only.
#
# Setup: `"base_keymap": "Emacs"`, one code repository $HOME/src/storefront in `work.repositories`, and
# one project "storefront" built as a git repository and added with `project: add existing` from a local
# bare remote. The project has a lane table (kind `build`, two lanes, a portable `after_job` hook), a pool
# `compile`, a timer trigger `nightly-check`, three code tasks and two project profiles: `desk`, whose host
# pattern is this machine's host name, and `laptop`. `desk` expects a drive mounted at a folder of the run,
# sizes `build` at 2 lanes, links a folder of the home to the drive, runs a script at `after_job`, and
# carries its own scheduler adapter (a fake one that writes a timer file and a marker file, so no
# systemd is needed).
#
# The drive: this script runs as an ordinary user, so the drive is an overlay mount of folders of the run, made
# in a user and mount namespace of its own (`unshare -rm`) that the app and the command line enter
# (`nsenter`), because a mount made there is seen by them alone. Unmounting the overlay is what
# unplugging the drive is: the mount point stays, an empty folder on the parent's device.
#
# The stages, in order:
#   1. `C-c w p i`: the picker offers `desk` first (the host matches) and `laptop` second; its
#      confirmation view is drawn; `y` installs: last-install.txt says "Installed 5 of 5. Verify: all N
#      requirements ok." and the manifest names five actions; the lane directories, the link, the
#      timer files and the environment file exist. A second install (the view again, `y`) changes
#      nothing on the machine.
#   2. `count = 1` for `build` lands from a working copy; the status view and the Lanes view section
#      (read from `project profile: dump`) say "lane count build: 1 (from project profile Desk)" and
#      "1 script changed" (profile.toml is a script: it names commands); `bongos lanes start` starts a
#      host that runs build-1 alone.
#   3. An edit to scripts/after-job.py lands (with the host stopped); the status view counts it
#      ("2 scripts changed"); after the next start, the after-job hook of build-1 still runs the old
#      confirmed copy.
#   4. The drive is unmounted: `lanes: start` in a window (summary, confirmation, hand-over) and
#      `bongos lanes start` refuse naming the drive, the second with its hint, and run no lane and make
#      no run; a timer firing of `nightly-check` fails for the missing drive and the failed firing is in
#      `trigger list`; `bongos trigger fire nightly-check --scheduled` starts nothing; `bongos run` is
#      refused (exit 1, the drive on stderr) and the runs are recounted after the window's firings (none
#      started); after the drive is mounted again `C-c w p v` stores a report, `bongos profile verify`
#      passes, `bongos run` starts, and a second `bongos lanes start` starts a host that runs build-1.
#   5. `C-c w p u` with the lanes stopped: the printed list says "Removed 4, kept 1, not reversed 1";
#      the link, the timer files and one directory are gone, the directory holding a file the install
#      did not make is kept, the install record is gone, and a second uninstall says "No install
#      record".
# Where a stage is checked indirectly, each forced by what the build offers today:
# - A view is a pane of the window, and no script can read its text. The status view and the rows of
#   the Lanes view section are read from `project profile: dump`, which writes them as text; the views
#   themselves are drawn and screenshotted. The count line of the Lanes view itself is read from the
#   same fact in the status view's "Effective values".
# - The messages of a toast ("Installed 5 of 5 ...", "Removed 4, ...", "No install record ...") are
#   read from the files and the command line that carry the same text: last-install.txt and `bongos
#   profile uninstall`, which prints the report before it asks for a code.
# - A landing is asked in the window that holds the writer, and lanes run in a host that holds it, so
#   the two edits land while no host runs and take effect at the next start.
# - A profile hook runs as a Python program (a hook of the program hook runner), so the profile's hook
#   script is scripts/after-job.py.
# - A program node runs under the audit hook alone: the smoke sandbox is itself a bubblewrap sandbox
#   whose /tmp/h is a symlink, so a `bwrap` that always fails is put first on PATH.
# - The lane job has a merge node of its own; without one a finished job waits at a gate for a person.
# What is on the drive is read through `ns` (the namespace's own view of it), the rest from outside.
# The project has `[rebalance] on_landing = false`, so landing a change does not send the rebalancer to an
# agent that cannot run here.
# The scenario leaves the app quit, restores settings.json and never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 49-project-profile skipped under BONGOS_STOCK=1: the stock run has no project profiles"
  return 0
fi

for tool in git python3 find awk nsenter unshare mount umount; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  exit 1
}

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
STATE_DIR="$HOME/.local/state/bongos"
PROJECTS="$DATA_DIR/projects"
PROJ="$PROJECTS/storefront"
REPO="$PROJ/repository"
CODE="$HOME/src/storefront"
SEED="$RUN/seed-49"
BARE="$RUN/remote-49/storefront.git"
SCRATCH="$RUN/profile-49"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
DUMP_FILE="$LOGS_DIR/project-profile.txt"
HOST_NAME=$(cat /proc/sys/kernel/hostname)
FAKE_STORE="$RUN/fake-drive"
FAKE_DRIVE="$RUN/fake-drives/fast"

# --- Input -----------------------------------------------------------------------------------

wkeys() { act keys ctrl+c w "$@"; }

choose() {
  act type_text "$1"
  act keys Return
}

palette() {
  act keys ctrl+shift+p
  choose "$1"
}

focus_center() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH * 3 / 4)) $((HEIGHT / 3)) click 1
  wait_for_settled
}

launch_drawn() {
  launch "$@"
  wait_for_window
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

# --- The fake drive: a mount namespace the app and the command line enter --------------------------

mkdir -p "$FAKE_STORE/lower" "$FAKE_STORE/upper" "$FAKE_STORE/work" "$FAKE_DRIVE" "$RUN/ns-49"
unshare -rm -- sleep 86400 &
NS_PID=$!
disown "$NS_PID"
ns_ready() { [ "$(readlink "/proc/$NS_PID/ns/mnt" 2>/dev/null)" != "$(readlink /proc/self/ns/mnt)" ] && [ -e "/proc/$NS_PID/ns/user" ]; }
poll 30 "the mount namespace of the fake drive" ns_ready || fail "unshare -rm made no namespace; the scenario needs user namespaces"
ns() { nsenter -t "$NS_PID" -U -m --preserve-credentials -- "$@"; }
# An overlay mount keeps what was written in its upper folder across an unmount and a mount (the files of
# a real drive), has a device of its own and is listed as a disk (a tmpfs is not).
drive_mount() {
  ns mount -t overlay overlay -o "lowerdir=$FAKE_STORE/lower,upperdir=$FAKE_STORE/upper,workdir=$FAKE_STORE/work" "$FAKE_DRIVE"
}
drive_unmount() { ns umount -l "$FAKE_DRIVE"; }
drive_is_mounted() { ns sh -c 'grep -q " $1 " /proc/self/mountinfo' _ "$FAKE_DRIVE"; }

# The app and the command line run in that namespace, as its root (ZED_ALLOW_ROOT: it is the same user).
REAL_BIN=$BONGOS_BIN
REAL_CLI=${BONGOS_CLI:-$(dirname "$BONGOS_BIN")/cli}
for pair in "bongos:$REAL_BIN" "cli:$REAL_CLI"; do
  cat >"$RUN/ns-49/${pair%%:*}" <<SH
#!/bin/sh
exec nsenter -t $NS_PID -U -m --preserve-credentials --wd="\$PWD" env ZED_ALLOW_ROOT=true "${pair#*:}" "\$@"
SH
  chmod +x "$RUN/ns-49/${pair%%:*}"
done
export BONGOS_BIN="$RUN/ns-49/bongos"
BONGOS_CLI="$RUN/ns-49/cli"
cleanup_ns() { kill "$NS_PID" 2>/dev/null || true; }
# A failure before the end still stops the namespace holder: the cleanup joins the trap the base
# script set.
chain_exit_trap() {
  local previous
  eval "set -- $(trap -p EXIT)"
  previous=${3:-}
  # shellcheck disable=SC2064
  trap "rc=\$?; cleanup_ns; (exit \$rc); $previous" EXIT
}
chain_exit_trap

# --- The command line, with no display -------------------------------------------------------------

CLI_OUT="$RUN/cli-49.out"
CLI_ERR="$RUN/cli-49.err"
CLI_CODE=0

# cli <args>: `bongos <args> --project storefront` with no display; the output goes to $CLI_OUT and
# $CLI_ERR and the exit code to $CLI_CODE.
cli() {
  CLI_CODE=0
  env -u DISPLAY -u WAYLAND_DISPLAY "$BONGOS_CLI" "$@" --project "$PROJ" >"$CLI_OUT" 2>"$CLI_ERR" || CLI_CODE=$?
}
# `--project` follows the verb of `bongos profile`, as it does for every other word.
cli_profile() {
  CLI_CODE=0
  env -u DISPLAY -u WAYLAND_DISPLAY "$BONGOS_CLI" profile "$@" --project "$PROJ" >"$CLI_OUT" 2>"$CLI_ERR" || CLI_CODE=$?
}
cli_profile_ok() {
  cli_profile "$@"
  [ "$CLI_CODE" = 0 ] || fail "bongos profile $* exited $CLI_CODE: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
}
cli_ok() {
  cli "$@"
  [ "$CLI_CODE" = 0 ] || fail "bongos $* exited $CLI_CODE: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
}
cliq() { cli "$@"; [ "$CLI_CODE" = 0 ]; }

PYJ='import json, sys
d = json.load(open(sys.argv[1]))
L = {l["id"]: l for l in d.get("lanes", [])}
T = {t["name"]: t for t in d.get("triggers", [])}
A = sys.argv[3:]
'
jq_get() { python3 -I -c "$PYJ"'print(eval(sys.argv[2]))' "$CLI_OUT" "$@"; }
jq_true() { python3 -I -c "$PYJ"'sys.exit(0 if eval(sys.argv[2]) else 1)' "$CLI_OUT" "$@" 2>/dev/null; }
st_true() { local expr=$1; shift; cliq lanes status --json && jq_true "$expr" "$@"; }
trig_true() { local expr=$1; shift; cliq trigger list --json && jq_true "$expr" "$@"; }

host_json() {
  python3 -I - "$PROJ/state/host.json" "$1" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1]))
print(doc.get(sys.argv[2], ""))
PY
}
host_mode_is() { [ -f "$PROJ/state/host.json" ] && [ "$(host_json mode)" = "$1" ]; }
host_gone() { ! kill -0 "$1" 2>/dev/null; }
engine_hosts() { pgrep -f -- '--engine-host' || true; }

# --- The Work view and the state store (see scenarios 46 and 51) ------------------------------------

VIEW_FILE="$LOGS_DIR/work-view.txt"
STATE_DB="$PROJ/state/state.db"

dump_view() {
  rm -f "$VIEW_FILE"
  palette "work: dump view"
  assert_file "$VIEW_FILE"
}

breadcrumb() { head -n1 "$VIEW_FILE"; }

view_title() {
  awk -v goal="$1" 'NR > 1 && substr($0, 2, 1) != " " {
    t = substr($0, 2); if (t == goal || index(t, goal "  ") == 1) { print t; exit }
  }' "$VIEW_FILE"
}

go_top() {
  local i
  for i in 1 2 3 4 5; do
    dump_view
    [ "$(breadcrumb)" = Work ] && return 0
    palette "work: up"
  done
  fail "work: up did not reach the top level: $(breadcrumb)"
}

view_lists() { dump_view; [ -n "$(view_title "$1")" ]; }
wait_listed() {
  go_top
  poll 40 "$1 in the Work view" view_lists "$1" || fail "$1 is not in the Work view: $(cat "$VIEW_FILE")"
}

worktree_in_state() {
  python3 -I - "$STATE_DB" "$1" <<'PY'
import sqlite3, sys, tomllib
db = sqlite3.connect("file:" + sys.argv[1] + "?mode=ro", uri=True)
row = db.execute("select state_toml from tasks where id = ?", (sys.argv[2],)).fetchone()
path = tomllib.loads(row[0]).get("worktree", "") if row else ""
if not path:
    sys.exit(1)
print(path)
PY
}

# start_task <goal text> <task id>: `task: start`, then waits for the worktree in the state store.
start_task() {
  focus_center
  wkeys s
  choose "$1"
  poll 40 "the worktree of $1 in the state store" worktree_in_state "$2" ||
    fail "$1 was not started: no worktree in the state store"
  poll 20 "the worktree directory of $1" test -d "$(worktree_in_state "$2")"
}

# --- Working copies and landing (see scenario 46) -----------------------------------------------

copy_names() { ls -1 "$PROJ/working-copies" 2>/dev/null || true; }
copy_is_new() {
  local now
  now=$(copy_names)
  [ "$now" != "$1" ]
}

# `project: edit` with the name offered, the new working copy's name on stdout.
make_working_copy() {
  local before after
  before=$(copy_names)
  wkeys g e
  act keys Return
  poll 40 "a new working copy" copy_is_new "$before"
  after=$(copy_names)
  comm -13 <(printf '%s\n' "$before" | sort) <(printf '%s\n' "$after" | sort) | head -n1
}

# `project: land`: the only working copy in the list, then the subject offered.
land_copy() {
  # The window of the working copy opens after the directory exists; keys sent before its prompt is
  # up are lost, so give it time to settle first.
  wait_for_settled
  focus_center
  wkeys g l
  wait_for_settled
  choose "$1"
  wait_for_settled
  act keys Return
  wait_for_settled
}

# The master of the project holds <file under the profile folder> with the bytes of <path>.
master_has() { [ "$(git -C "$REPO" show "main:definitions/profiles/desk/$1" 2>/dev/null | sha256sum)" = "$2" ]; }

# land_edit <description> <python expression over the text `t` giving the new text> <file under the
# profile folder>: edits the file in a new working copy and lands it, waiting until master holds the edit.
# The window holds the writer: a landing is asked in the window that is the writer (see the notes above).
land_edit() {
  local copy file
  focus_center
  copy=$(make_working_copy)
  [ -n "$copy" ] || fail "no working copy was made for $1"
  file="$PROJ/working-copies/$copy/definitions/profiles/desk/$3"
  poll 40 "$3 in the working copy $copy" test -f "$file"
  python3 -I - "$file" "$2" <<'PY'
import sys
path, expr = sys.argv[1:]
text = open(path).read()
new = eval(expr, {"t": text})
assert new != text, "the edit changed nothing"
open(path, "w").write(new)
PY
  local landed_sum
  landed_sum=$(sha256sum <"$file")
  land_copy "$copy"
  poll 60 "master to take the landed edit ($1)" master_has "$3" "$landed_sum" || { shot land-failure; fail "$1 did not land: $(git -C "$REPO" log --oneline | head -n3)"; }
}

# --- The projects as files ---------------------------------------------------------------------

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }

write_task() {
  local dir="$1/definitions/tasks/$2"
  LAST_ID=$(new_id)
  mkdir -p "$dir"
  cat >"$dir/task.toml" <<TOML
schema = 1
id = "$LAST_ID"
goal = "$3"
kind = "pr-ship"
work_kind = "code"
areas = $4
created = $(iso_now)

[[todos]]
name = "implement"
TOML
}

# write_flow <seed> <folder> <workflow name> <token> <needs line>: a one-node workflow that holds while
# $SCRATCH/hold-<token> lists "*" or its task's goal.
write_flow() {
  mkdir -p "$1/definitions/workflows/$2"
  cat >"$1/definitions/workflows/$2/workflow.toml" <<TOML
schema = 1
name = "$3"
description = "A fake workflow that holds while its hold file says so"
start = "work"

[inputs]
goal = { type = "text", from = "$6" }

[nodes.work]
kind = "program"
purpose = "Hold, then pass"
script = "job.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
$5
output = { result = { type = "choice", values = ["ok"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
TOML
  cat >"$1/definitions/workflows/$2/job.py" <<PY
import json
import os
import time

control = "$SCRATCH"
token = "$4"


def listed(name):
    try:
        return open(control + "/" + name).read().splitlines()
    except OSError:
        return []


with open(os.environ["BONGOS_STATE"]) as state_file:
    goal = json.load(state_file).get("inputs", {}).get("goal", "")
print("job", token, goal, os.getpid(), flush=True)
while "*" in listed("hold-" + token) or (goal != "" and goal in listed("hold-" + token)):
    time.sleep(0.2)
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "ok"}, out)
PY
}

hold_all() { printf '%s\n' "${GOALS[@]}" >"$SCRATCH/hold-fake-job"; }
# unhold <goal>: the job of that task may end.
unhold() {
  python3 -I - "$SCRATCH/hold-fake-job" "$1" <<'PY'
import sys
path, goal = sys.argv[1:]
lines = [line for line in open(path).read().splitlines() if line != goal]
open(path, "w").write("\n".join(lines) + "\n")
PY
}

# The lane table: two build lanes with a portable after_job hook and one directory each.
LANE_TABLE='schema = 1
owner = "top"

[[kind]]
name = "build"
count = 2
rules = ["build"]
unattended = false

[kind.binding]
dirs = ["target"]

[kind.binding.hooks]
after_job = { run = "lanes/hooks/after.py", timeout = "2m" }

[rules.build]
work_kind = "code"
state = ["ready", "in-progress"]
workflow = "fake job"
'

# The profile `desk`: every place of the fake drive is under $FAKE_DRIVE.
write_desk() {
  local dir="$SEED/definitions/profiles/desk"
  mkdir -p "$dir/scripts" "$dir/schedulers"
  cat >"$dir/profile.toml" <<TOML
schema = 1
name = "Desk"
description = "the machine this scenario runs on"

[expects]
host = "$HOST_NAME"
os = "linux"
scheduler = "fake-timer"

[drives.fast]
mount = "$FAKE_DRIVE"
role = "builds"
hint = "mount the fake drive, then retry"

[links.workspace]
path = "{home}/workspace"
target = "{drive.fast}/workspace"

[lanes.build]
count = 2
[[lanes.build.lane]]
match = "build-{lane_index}"
drive = "fast"
dirs = { target = { path = "{drive.fast}/target-{lane_index}", drive = "fast" } }

[pools.compile]
size = 1

[timers.nightly-check]
every = "1m"

[[variable]]
scope = "timer:nightly-check"
name = "RELEASE_FLAG"
value = "1"

[tools.git]
version = ["git", "--version"]
pattern = "^git version"
hint = "install git with the system package manager"

[hooks.kinds.build]
after_job = "scripts/after-job.py"

[[install]]
id = "lane-dirs"
make_directory = ["{loc.lanes.build.*.target}"]
[[install]]
id = "workspace-link"
make_link = "workspace"
[[install]]
id = "release-env"
set_variable = "timer:nightly-check"
[[install]]
id = "nightly"
install_timer = "nightly-check"
[[install]]
id = "seed-index"
run_command = { script = "scripts/seed-index.sh" }
TOML
  printf 'print("after-job version 1", flush=True)\n' >"$dir/scripts/after-job.py"
  printf '#!/bin/sh\necho seeded\n' >"$dir/scripts/seed-index.sh"
  chmod +x "$dir/scripts/seed-index.sh"
  cat >"$dir/schedulers/fake-timer.toml" <<'TOML'
schema = 1
name = "fake-timer"
os = "linux"
unit = "bongos-{project}-{profile}-{trigger}"

[[file]]
path = "{xdg_config_home}/fake-timers/{unit}.timer"
template = """
trigger={trigger}
{slots}
run={exec_quoted}
"""

[slot]
at = "at {HH}:{MM}"
at_day = "at {Dow} {HH}:{MM}"
every = "every {seconds}"
join = "\n"

[commands]
activate = [["touch", "{xdg_config_home}/fake-timers/{unit}.enabled"]]
deactivate = [["rm", "-f", "{xdg_config_home}/fake-timers/{unit}.enabled"]]
status = ["sh", "-c", "test -e {xdg_config_home}/fake-timers/{unit}.enabled && echo state=enabled; echo next=soon"]
enabled_pattern = "state=enabled"
next_pattern = "next=(.+)"
TOML
  # The second profile belongs to another host.
  mkdir -p "$SEED/definitions/profiles/laptop"
  cat >"$SEED/definitions/profiles/laptop/profile.toml" <<'TOML'
schema = 1
name = "Laptop"
description = "a machine this scenario does not run on"

[expects]
host = "no-such-host-*"
os = "linux"
TOML
}

build_seed() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions" "$SCRATCH"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  PROJECT_ID=$(new_id)
  printf 'schema = 1\nid = "%s"\ntitle = "Storefront"\nrepositories = ["storefront"]\n\n[rebalance]\non_landing = false\n' "$PROJECT_ID" >"$SEED/definitions/project.toml"
  cat >"$SEED/definitions/task.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
goal = "Storefront"
kind = "other"
created = $(iso_now)
TOML
  write_task "$SEED" cart-totals "Cart totals" '["cart"]'
  CART_ID=$LAST_ID
  write_task "$SEED" search-index "Search index" '["search"]'
  SEARCH_ID=$LAST_ID
  write_task "$SEED" billing-page "Billing page" '["billing"]'
  BILLING_ID=$LAST_ID
  # The task of a hand start (`bongos run`): no lane takes it, since only the three above are started.
  write_task "$SEED" release-notes "Release notes" '["docs"]'
  NOTES_ID=$LAST_ID
  mkdir -p "$SEED/definitions/pools" "$SEED/definitions/triggers" "$SEED/definitions/lanes/hooks"
  cat >"$SEED/definitions/pools/pools.toml" <<'TOML'
schema = 1

[[pool]]
name = "compile"
kind = "slots"
size = 3
TOML
  cat >"$SEED/definitions/triggers/triggers.toml" <<'TOML'
schema = 1

[[trigger]]
name = "nightly-check"
title = "nightly check"
on = { timer = { at = ["04:30"] } }
action = { workflow = "release check", repo = "storefront" }
unattended = false
TOML
  printf '%s' "$LANE_TABLE" >"$SEED/definitions/lanes/lanes.toml"
  printf 'print("after-job portable", flush=True)\n' >"$SEED/definitions/lanes/hooks/after.py"
  write_flow "$SEED" fake-job "fake job" fake-job '' 'task.goal'
  # The lane job ends in a merge node of its own: without one, a finished job waits at a gate for a person.
  cat >"$SEED/definitions/workflows/fake-job/workflow.toml" <<'TOML'
schema = 1
name = "fake job"
description = "A job that waits while its goal is in the hold file"
start = "work"

[inputs]
goal = { type = "text", from = "task.goal" }

[nodes.work]
kind = "program"
purpose = "Hold, then pass"
script = "job.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { result = { type = "choice", values = ["ok"] } }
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
  write_flow "$SEED" release-check "release check" release-check '' 'literal:none'
  write_desk
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the storefront project"
  mkdir -p "$(dirname "$BARE")"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
}

# --- Reading what an install made ------------------------------------------------------------

PROFILE_STORE() { echo "$STATE_DIR/project-profiles/$PROJECT_ID"; }
MANIFEST() { echo "$(PROFILE_STORE)/desk/manifest.toml"; }
LAST_INSTALL() { echo "$(PROFILE_STORE)/desk/last-install.txt"; }
TIMER_DIR="$HOME/.config/fake-timers"

profile_dump() {
  rm -f "$DUMP_FILE"
  palette "project profile: dump"
  assert_file "$DUMP_FILE" "status view:"
  assert_file "$DUMP_FILE" "Lanes view section:"
}
# A window reads master a moment after it opens: dump again until the status view has the active profile.
dump_with_active() { profile_dump && grep -q '^Active project profile: Desk' "$DUMP_FILE"; }
profile_dump_ready() { poll 90 "the status view to show the active project profile" dump_with_active || fail "the status view shows no active profile: $(cat "$DUMP_FILE")"; }

hook_logs() { find "$LOGS_DIR" "$DATA_DIR" -name '*-after_job.log' 2>/dev/null; }
hook_logged() { [ -n "$(hook_logs)" ] && cat $(hook_logs) | grep -q "$1"; }

# ---------------------------------------------------------------------------------------------
step "setup: the code repository, the project as a repository with two project profiles, a window"
# The folder a timer's files go to exists on a machine with a user scheduler; it is not the install's.
mkdir -p "$RUN/config-backup" "$HOME/.config/fake-timers"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-49.json"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$HOME/.gitconfig"
git init -q -b main "$CODE"
printf '# storefront\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
drive_mount || fail "the fake drive could not be mounted"
build_seed
GOALS=("Cart totals" "Search index" "Billing page")
hold_all
mkdir -p "$RUN/no-bwrap"
printf '#!/bin/sh\necho "bwrap is not available in this scenario" >&2\nexit 1\n' >"$RUN/no-bwrap/bwrap"
chmod +x "$RUN/no-bwrap/bwrap"
export PATH="$RUN/no-bwrap:$PATH"
cat >"$SETTINGS_FILE" <<'JSON'
{
  "base_keymap": "Emacs",
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": true },
  "work": {
    "repositories": [
      { "name": "storefront", "path": "~/src/storefront", "deployments": true, "merge_is_ship": true, "branch_template": "{slug}" }
    ]
  },
  "lanes": { "reevaluate_interval": 2, "on_interruption": "ask" },
  "workflows": { "programs": { "unsandboxed": "allow" } }
}
JSON
launch_drawn
focus_center
wkeys g a
choose "$BARE"
poll 90 "the clone in $PROJ" test -d "$PROJ/repository/.git"
poll 30 "the project list" test -s "$HOME/.local/state/bongos/project-repositories.toml"
wait_listed Storefront
for pair in "cart totals:$CART_ID" "search index:$SEARCH_ID" "billing page:$BILLING_ID"; do
  start_task "${pair%%:*}" "${pair#*:}"
done
say "smoke: project storefront added from $BARE; three code tasks started; host name $HOST_NAME; fake drive $FAKE_DRIVE mounted in namespace $NS_PID"

# ---------------------------------------------------------------------------------------------
step "Project profile 1: C-c w p i suggests desk; the view is drawn; y installs 5 of 5; a second install changes nothing"
focus_center
wkeys p i
shot profile-install-picker
act keys Return
wait_for_settled
shot profile-install-view
act keys y
assert_file "$(LAST_INSTALL)" 'Installed 5 of 5\. Verify: all [0-9]+ requirements ok'
say "smoke: $(head -n1 "$(LAST_INSTALL)")"
[ -f "$(MANIFEST)" ] || fail "no install record of desk: $(ls -R "$(PROFILE_STORE)" | head -20)"
[ -d "$(PROFILE_STORE)/laptop" ] && fail "laptop was installed: the picker did not offer desk first"
python3 -I - "$(MANIFEST)" <<'PY' || fail "the install record does not list the five actions of desk"
import sys, tomllib
doc = tomllib.load(open(sys.argv[1], "rb"))
entries = doc["entry"]
assert [entry["id"] for entry in entries] == ["lane-dirs", "workspace-link", "release-env", "nightly", "seed-index"], entries
assert all(entry["state"] == "done" for entry in entries), entries
PY
ns test -d "$FAKE_DRIVE/target-1" && ns test -d "$FAKE_DRIVE/target-2" || fail "the lane directories are not on the drive: $(ns find "$FAKE_DRIVE" | head)"
[ "$(readlink "$HOME/workspace")" = "$FAKE_DRIVE/workspace" ] || fail "the link is $(readlink "$HOME/workspace")"
ls "$TIMER_DIR"/*.timer "$TIMER_DIR"/*.enabled >/dev/null || fail "the fake scheduler holds no timer: $(ls -la "$TIMER_DIR")"
ls "$(PROFILE_STORE)/desk/env"/* >/dev/null || fail "no environment file of the timer"
# What a second install must leave as it was: the drive, the link, the timer files and the environment files.
machine_sum() {
  { ns find "$FAKE_DRIVE" -printf '%p %y %s\n' | sort; readlink "$HOME/workspace"
    (cd "$TIMER_DIR" && find . -type f -print0 | sort -z | xargs -0 sha256sum)
    (cd "$(PROFILE_STORE)/desk/env" && find . -type f -print0 | sort -z | xargs -0 sha256sum); } | sha256sum
}
BEFORE_SUM=$(machine_sum)
BEFORE_STAMP=$(stat -c %y "$(LAST_INSTALL)")
shot profile-installed
wkeys p i
act keys Return
wait_for_settled
shot profile-second-install-view
act keys y
install_rewritten() { [ "$(stat -c %y "$(LAST_INSTALL)")" != "$BEFORE_STAMP" ]; }
poll 60 "the second install to write its result" install_rewritten || { shot second-install-failure; fail "the second install wrote no result"; }
shot profile-second-install
say "smoke: the second install: $(head -n1 "$(LAST_INSTALL)")"
[ "$(machine_sum)" = "$BEFORE_SUM" ] || fail "the second install changed the machine"
cli_profile_ok verify --json
jq_true 'd["passed"] is True and d["profile"] == "desk" and d["counts"]["failed"] == 0' || fail "profile verify --json: $(cat "$CLI_OUT")"
say "smoke: installed 5 of 5; the second install changed nothing on the machine; verify: $(jq_get 'json.dumps(d["counts"])')"

# ---------------------------------------------------------------------------------------------
step "Project profile 2: count = 1 lands; one build lane runs; the views say 1, from project profile Desk"
land_edit "count = 1 for build" 't.replace("[lanes.build]\ncount = 2", "[lanes.build]\ncount = 1")' profile.toml
shot profile-count-landed
profile_dump_ready
grep -q 'lane count build: 1 (from project profile Desk)' "$DUMP_FILE" || fail "the status view does not say the count of build: $(cat "$DUMP_FILE")"
sed -n '/^Lanes view section:/,$p' "$DUMP_FILE" | grep -q 'project profile Desk' || fail "the Lanes view section does not name the profile: $(cat "$DUMP_FILE")"
act keys ctrl+c f shift+l L
shot lanes-view
frame_has_ui lanes-view
grep -q '1 script changed since you confirmed it' "$DUMP_FILE" || fail "the status view does not say profile.toml changed: $(cat "$DUMP_FILE")"
say "smoke: the status view says: lane count build: 1 (from project profile Desk); $(grep 'script changed' "$DUMP_FILE" | sed 's/^ *//')"
quit_app
hold_all
poll 60 "lanes start to be taken" cliq lanes start || fail "lanes start: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
say "smoke: lanes start: $(cat "$CLI_OUT")"
host_mode_is host || fail "host.json does not say host: $(cat "$PROJ/state/host.json")"
HOST_PID=$(host_json pid)
poll 90 "build-1 to run a job" st_true 'L["build-1"]["state"] == "running"' || fail "build-1 does not run: $(cat "$CLI_OUT") $(cat "$CLI_ERR")"
GOAL1=$(jq_get 'L["build-1"]["goal"]')
jq_true '"build-2" not in L or L["build-2"]["state"] == "stopped"' || fail "build-2 runs with a count of 1: $(cat "$CLI_OUT")"
say "smoke: host pid $HOST_PID; with count = 1 only build-1 runs ($GOAL1): $(jq_get 'json.dumps({i: l["state"] for i, l in L.items()})')"

# ---------------------------------------------------------------------------------------------
step "Project profile 3: an edit to the after-job script lands; the view counts it; the next job's hook runs the old copy"
hook_log_of() { find "$LOGS_DIR" "$DATA_DIR" -name "$1-after_job.log" 2>/dev/null | head -n1; }
hook_said() { local log; log=$(hook_log_of "$1"); [ -n "$log" ] && grep -q "$2" "$log"; }
# The lanes run in a host, which holds the writer, so the host stops while the edit lands and runs again.
: >"$SCRATCH/hold-fake-job"
cli_ok lanes stop
poll 90 "the lanes to stop" st_true 'all(l["state"] == "stopped" for l in L.values())' || fail "the lanes did not stop: $(cat "$CLI_OUT")"
cli_ok host stop
poll 60 "the host to exit" host_gone "$HOST_PID" || fail "the host $HOST_PID did not exit after host stop"
launch_drawn
poll 30 "the window to take the writer" host_mode_is window || fail "host.json does not say window: $(cat "$PROJ/state/host.json")"
land_edit "a new after-job script" '"print(\"after-job version 2\", flush=True)\n"' scripts/after-job.py
profile_dump_ready
# profile.toml is a script too (it names commands), so the count edit of stage 2 already counted: 2 now.
grep -q '2 scripts changed since you confirmed them' "$DUMP_FILE" || fail "the status view does not say two scripts changed: $(cat "$DUMP_FILE")"
say "smoke: the status view says: $(grep 'scripts changed' "$DUMP_FILE" | sed 's/^ *//')"
quit_app
hold_all
poll 60 "lanes start to be taken" cliq lanes start || fail "lanes start: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
HOST_PID=$(host_json pid)
poll 90 "build-1 to run a job" st_true 'L["build-1"]["state"] == "running"' || fail "build-1 does not run: $(cat "$CLI_OUT")"
GOAL1=$(jq_get 'L["build-1"]["goal"]')
unhold "$GOAL1"
poll 60 "the after_job hook of build-1 to run" hook_said build-1 'after-job' || fail "build-1's after_job hook did not run: $(find "$LOGS_DIR" "$DATA_DIR" -name '*after_job*')"
hook_said build-1 'after-job version 1' || fail "the hook of build-1 did not run the confirmed copy: $(cat "$(hook_log_of build-1)")"
if hook_said build-1 'version 2'; then fail "the hook of build-1 ran the landed edit: $(cat "$(hook_log_of build-1)")"; fi
say "smoke: the next job's after_job hook ran the old copy: $(grep after-job "$(hook_log_of build-1)" | head -n1)"

# ---------------------------------------------------------------------------------------------
step "Project profile 4: the drive is unplugged; every start is refused naming it; a scheduled firing starts nothing; mounted again, verify is ok"
: >"$SCRATCH/hold-fake-job"
cli_ok lanes stop
poll 90 "the lanes to stop" st_true 'all(l["state"] == "stopped" for l in L.values())' || fail "the lanes did not stop: $(cat "$CLI_OUT")"
cli_ok host stop
poll 60 "the host to exit" host_gone "$HOST_PID" || fail "the host $HOST_PID did not exit after host stop"
drive_unmount
if drive_is_mounted; then fail "the fake drive is still mounted"; fi
# The runs that started: a run the profile refused is on record (failed, then cancelled, with no tree) but
# never started.
count_runs() {
  local n=0 d
  for d in $(find "$PROJ/files" -path '*runs/*/run.toml' -printf '%h\n' 2>/dev/null); do
    grep -qs profile_verify_failed "$d"/attempts/*/events.jsonl || n=$((n + 1))
  done
  echo "$n"
}
RUNS_BEFORE=$(count_runs)
# A command line start with no live preflight in front of it first starts a host, which refuses; nothing
# runs and no run is made, and the idle host is stopped here.
nothing_started() {
  if host_mode_is host; then
    local pid
    pid=$(host_json pid)
    cliq lanes status --json || fail "status after a refused start: $(cat "$CLI_ERR")"
    jq_true 'd["header"]["dispatcher"] in ("not started", "ended") and all(l["state"] != "running" for l in L.values())' || fail "lanes run after a refused start: $(cat "$CLI_OUT")"
    cli_ok host stop --now
    poll 60 "the idle host to exit" host_gone "$pid" || fail "the idle host $pid did not exit"
  fi
  RUNS_AFTER=$(count_runs)
  [ "$RUNS_AFTER" = "$RUNS_BEFORE" ] || fail "a run was created with the drive unmounted: $RUNS_BEFORE then $RUNS_AFTER"
}
refused() {
  cli "$@"
  [ "$CLI_CODE" = 1 ] || fail "bongos $* exited $CLI_CODE with the drive unmounted: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
  grep -q "$FAKE_DRIVE" "$CLI_ERR" || fail "bongos $* did not name the drive on stderr: $(cat "$CLI_ERR")"
  grep -q 'mount the fake drive, then retry' "$CLI_ERR" || fail "bongos $* did not say the hint on stderr: $(cat "$CLI_ERR")"
  say "smoke: bongos $*: exit 1, stderr: $(head -n1 "$CLI_ERR")"
  nothing_started
}
# A hand start of a workflow: refused with the problems on stderr (the hint is the verify report's).
refused_run() {
  cli run "$@"
  [ "$CLI_CODE" = 1 ] || fail "bongos run $* exited $CLI_CODE with the drive unmounted: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
  grep -q "$FAKE_DRIVE" "$CLI_ERR" || fail "bongos run $* did not name the drive on stderr: $(cat "$CLI_ERR")"
  say "smoke: bongos run $*: exit 1, stderr: $(head -n1 "$CLI_ERR")"
  nothing_started
}
scheduled_starts_nothing() {
  cli trigger fire nightly-check --scheduled
  say "smoke: trigger fire --scheduled with the drive unmounted: exit $CLI_CODE; $(head -n1 "$CLI_ERR") $(head -n1 "$CLI_OUT")"
  nothing_started
}
# `lanes: start` in a window that holds the writer: a summary, a confirmation, then the hand-over to a new
# host, whose dispatcher refuses.
launch_drawn
poll 30 "the window to take the writer" host_mode_is window || fail "host.json does not say window: $(cat "$PROJ/state/host.json")"
act keys ctrl+c f shift+l s
wait_for_settled
shot lanes-start-confirm
click_confirm() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH / 2)) $((HEIGHT - 12)) click 1
  wait_for_settled
}
click_confirm
keys Return
refusal_stored() {
  python3 -I - "$PROJ/state/state.db" "$FAKE_DRIVE" <<'PY'
import sqlite3, sys
db = sqlite3.connect("file:" + sys.argv[1] + "?mode=ro", uri=True)
for row in db.execute("select * from kv"):
    if row[0] == "project-profile" and row[1] == "last-refusal":
        text = str(row[2])
        sys.exit(0 if sys.argv[2] in text and "is not mounted" in text else 1)
sys.exit(1)
PY
}
poll 60 "the refusal to be stored" refusal_stored || { shot lanes-start-refused; fail "lanes: start stored no refusal naming the drive"; }
shot lanes-start-refused
say "smoke: lanes: start refused: the stored refusal names the drive"
nothing_started
quit_app
# The command line, with no writer: every start is refused and runs nothing.
refused lanes start
scheduled_starts_nothing
# A hand start of a workflow from a shell is checked too: refused with the problems on stderr.
refused_run "release check" --task "$NOTES_ID"
# The timer of the project runs in a window that holds the writer: its firing finds the drive gone and
# fails, which the history of the trigger shows. A firing never starts a run while the drive is gone,
# even in a window that has just started.
launch_drawn
poll 30 "the window to take the writer" host_mode_is window || fail "host.json does not say window: $(cat "$PROJ/state/host.json")"
refused_firing() { trig_true 'any(h.get("result", {}).get("kind") == "failed" and "is not mounted" in h["result"].get("why", "") for h in T["nightly-check"]["history"])'; }
poll 240 "a timer firing of nightly-check to be refused for the missing drive" refused_firing || fail "no failed firing in the history of nightly-check: $(cat "$CLI_OUT")"
cli_ok trigger list --json
RUNS_AFTER=$(count_runs)
[ "$RUNS_AFTER" = "$RUNS_BEFORE" ] || fail "a run was started while the drive was unmounted: $RUNS_BEFORE then $RUNS_AFTER"
say "smoke: the failed firing shows: $(jq_get 'json.dumps([h for h in T["nightly-check"]["history"] if h.get("result", {}).get("kind") == "failed"][-1], sort_keys=True)')"
drive_mount || fail "the fake drive could not be mounted again"
focus_center
LAST_VERIFY_BEFORE=$(stat -c %y "$(PROFILE_STORE)/last-verify.toml" 2>/dev/null || echo 0)
verified_again() { [ "$(stat -c %y "$(PROFILE_STORE)/last-verify.toml" 2>/dev/null || echo 0)" != "$LAST_VERIFY_BEFORE" ]; }
wkeys p v
poll 60 "the verify report to be stored" verified_again || fail "C-c w p v stored no report"
shot profile-verify-mounted
quit_app
cli_profile_ok verify --json
# Every requirement is ok but the advisory one that says the landed scripts are not reviewed yet.
jq_true 'd["passed"] is True and all(r["status"] == "ok" or (r["advisory"] and r["id"] == "confirmation") for r in d["results"])' || fail "verify after the drive is mounted again: $(cat "$CLI_OUT")"
say "smoke: the drive is mounted again: verify passed, $(jq_get 'json.dumps(d["counts"])')"
# With the drive back a hand start of a workflow goes through.
cli_ok run "release check" --task "$NOTES_ID"
say "smoke: bongos run after the drive is mounted again started: $(head -n1 "$CLI_OUT")"
RUN_HOST_PID=$(host_json pid)
cli_ok host stop --now
poll 60 "the host of the run to exit" host_gone "$RUN_HOST_PID" || fail "the host of the run did not exit"
hold_all
poll 60 "the second lanes start to be taken" cliq lanes start || fail "the second lanes start: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
host_mode_is host || fail "the second start made no host: $(cat "$PROJ/state/host.json")"
HOST_PID=$(host_json pid)
poll 90 "build-1 to run a job" st_true 'L["build-1"]["state"] == "running"' || fail "build-1 does not run after the second start: $(cat "$CLI_OUT")"
say "smoke: the second lanes start made host $HOST_PID and build-1 runs"

# ---------------------------------------------------------------------------------------------
step "Project profile 5: C-c w p u with the lanes stopped removes 4, keeps 1, cannot reverse 1; a second uninstall finds no record"
: >"$SCRATCH/hold-fake-job"
cli_ok lanes stop
poll 90 "the lanes to stop" st_true 'all(l["state"] == "stopped" for l in L.values())' || fail "the lanes did not stop: $(cat "$CLI_OUT")"
cli_ok host stop
poll 60 "the host to exit" host_gone "$HOST_PID" || fail "the host $HOST_PID did not exit after host stop"
ns sh -c 'echo "not made by the install" >"$1"' _ "$FAKE_DRIVE/target-1/keep.txt"
cli_profile_ok uninstall
say "smoke: the uninstall list: $(cat "$CLI_OUT")"
grep -q 'Removed 4, kept 1, not reversed 1' "$CLI_OUT" || fail "the uninstall list does not say 4, 1, 1: $(cat "$CLI_OUT")"
[ -f "$(MANIFEST)" ] || fail "printing the list removed the install record"
launch_drawn
focus_center
wkeys p u
shot profile-uninstall-view
act keys y
no_manifest() { [ ! -f "$(MANIFEST)" ]; }
poll 60 "the install record to be removed" no_manifest || { shot uninstall-failure; fail "the uninstall left the install record"; }
[ ! -L "$HOME/workspace" ] || fail "the link is still there"
if ns test -e "$FAKE_DRIVE/target-2"; then fail "the directory of build-2 is still there"; fi
ns test -f "$FAKE_DRIVE/target-1/keep.txt" || fail "the kept directory lost its file"
if ls "$TIMER_DIR"/*.timer "$TIMER_DIR"/*.enabled >/dev/null 2>&1; then fail "the fake scheduler still holds the timer: $(ls -la "$TIMER_DIR")"; fi
[ -d "$(PROFILE_STORE)/desk/confirmed" ] || fail "the confirmation record went with the uninstall"
say "smoke: uninstalled: the link, the timer and the empty directories are gone, the directory with a stray file is kept, the install record is gone"
wkeys p u
shot profile-uninstall-none
quit_app
cli_profile uninstall
[ "$CLI_CODE" = 1 ] || fail "a second uninstall exited $CLI_CODE: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
grep -q 'No install record' "$CLI_ERR" || fail "a second uninstall did not say there is no record: $(cat "$CLI_ERR")"
say "smoke: a second uninstall: $(head -n1 "$CLI_ERR")"
cleanup_ns
cp "$RUN/config-backup/settings-49.json" "$CONFIG_DIR/settings.json"

