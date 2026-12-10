# Scenario for feature 23-diagram-canvas-freeform. Sourced by script/bongos/smoke after the base flow
# (the app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Debug builds only: it reads the diagram tab through
# `diagram: dump state` (`C-c d j` from the user keymap of the scenario's home, <logs>/diagram-state.json)
# and the canvas, outline, notes and exports as files.
#
# The world: a throwaway HOME, a git repository with one Kotlin file as the project Billing's
# repository, a task with a worktree, and a wrapper for `chats.agents.claude.command` that runs the
# fake Claude session of fixtures/fake-claude-freeform (it records what it is sent).
#   1. `C-c d n`, "billing-ingest": an empty freeform canvas with the palette.
#   2. Keyboard only: `b` and Tab, C-Tab, S-Tab, Down and C-k build boxes with arrows; `0`, `L`.
#   3. Mouse: the box tool drags a box, the title is typed, the arrow tool drags an arrow, `l` labels
#      it; a dragged box leaves the arrow attached to both ends.
#   4. Three boxes are grouped with `g`; `n` puts a note on the queue; `C-/` three times and `C-?`
#      three times restore the same file.
#   5. `M-w`, `C-y`: pasted copies with their arrow.
#   6. `C-c d c`, "New Claude session", RET: the fake agent is sent the path and the prompt; the
#      outline lists every box, arrow, group and note.
#   7. `C-c d e`, SVG and PNG: both files exist, the PNG is the SVG's size times `diagram.export_scale`.
#   8. `C-c d r` refuses; `C-c d b` binds a box from a code editor; `C-c d r` reopens it in review mode.
#   Stickies: the note tool on empty canvas writes sticky-1.md; a sticky an agent wrote meanwhile
#      (sticky-2.md) is never overwritten, so the next one is sticky-3.md; a human-only diagram's
#      sticky is human-only in the manifest before it is listed anywhere an agent reads.
#   9. A sketch of 300 boxes (made by fixtures/freeform-sketch/make-sketch.py) opens and fits.
# Not covered: dragging and panning the 300 boxes smoothly, a sticky following its box, and the
# deletion of a box with a sticky (looked at by hand); a sticky number taken while the click is
# being written is the unit tests' (the scenario can only take it before the click).
# The scenario leaves the app quit, restores settings.json and never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 23-diagram-canvas-freeform skipped under BONGOS_STOCK=1: the stock run has no diagrams"
  return 0
fi

for tool in git python3 find awk sed; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  exit 1
}

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME/${BONGOS_LOG_PATH%/*}"
DIAGRAM_STATE="$LOGS_DIR/diagram-state.json"
FIXTURE_AGENT="$BONGOS_ROOT/script/bongos/fixtures/fake-claude-freeform"
SKETCH_MAKER="$BONGOS_ROOT/script/bongos/fixtures/freeform-sketch/make-sketch.py"
GATEWAY=src/main/kotlin/com/acme/ingest/Gateway.kt
GOAL="Ingest billing events"
SLUG=billing-ingest

export USER=kyle

mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-23.json"
ORIGINAL_HOME=$(readlink /tmp/h)
scenario_exit() {
  local rc=$?
  set +e
  ln -sfn "$ORIGINAL_HOME" /tmp/h
  cp "$RUN/config-backup/settings-23.json" "$SETTINGS_FILE"
  (exit "$rc")
  cleanup
}
trap scenario_exit EXIT

# --- Input -----------------------------------------------------------------------------------

wkeys() { act keys ctrl+c w "$@"; }

choose() {
  act type_text "$1"
  act keys Return
}

click_at() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH * $1 / $2)) $((HEIGHT * $3 / $4)) click 1
  wait_for_settled
}

focus_editor() { click_at 1 5 1 3; }

launch_drawn() {
  launch "$@"
  wait_for_window
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

quit_any() {
  local pid=$APP_PID
  [ "${1:-}" = noclick ] || focus_editor
  keys ctrl+q
  APP_PID=
  if ! poll 4 "the app to quit" pid_gone "$pid"; then
    keys Return
  fi
  if ! poll 30 "the app to quit after the prompt" pid_gone "$pid"; then
    kill -TERM "$pid"
    return 1
  fi
  wait "$pid" || true
}

# --- Reading ----------------------------------------------------------------------------------

DUMP_LAST="$RUN/diagram-dump-last.json"

# Writes the dump of the diagram in view to $DIAGRAM_STATE and keeps a copy named after <$1>.
ddump() {
  rm -f "$DIAGRAM_STATE"
  keys ctrl+c d j
  poll 10 "the diagram state dump" file_has "$DIAGRAM_STATE" || return 1
  cp "$DIAGRAM_STATE" "$RUN/diagram-dump-$1.json"
  cp "$DIAGRAM_STATE" "$DUMP_LAST"
}

# dval <python expression>: prints the expression over the last dump: `d` (all), `v` (the view), `bx`
# (the boxes by id).
dval() {
  python3 -I -c '
import json, sys
d = json.load(open(sys.argv[1]))
v = d.get("view") or {}
bx = {b["id"]: b for b in v.get("box_list", [])}
print(eval(sys.argv[2]))' "$DUMP_LAST" "$1"
}

dump_ok() {
  ddump "$1" && python3 -I -c '
import json, sys
d = json.load(open(sys.argv[1]))
v = d.get("view") or {}
bx = {b["id"]: b for b in v.get("box_list", [])}
sys.exit(0 if eval(sys.argv[2]) else 1)' "$DUMP_LAST" "$2" 2>/dev/null
}

wait_d() { poll "${3:-30}" "the diagram dump $1 to satisfy $2" dump_ok "$1" "$2"; }

check_d() {
  ddump "$1" || fail "no diagram dump ($1)"
  dump_ok "$1" "$2" || fail "the diagram dump $1 does not satisfy $2: $(cat "$DUMP_LAST")"
}

# box_xy <id>: the screen point of the middle of the box in the last dump, as two integers.
box_xy() { dval "' '.join(str(round(c)) for c in (bx['$1']['screen']['x'], bx['$1']['screen']['y']))"; }

# free_xy: a point of the canvas at least 120 pixels from every box and 140 from the edges of the view.
free_xy() {
  python3 -I -c '
import json, sys
d = json.load(open(sys.argv[1]))
v = d["view"]
vp = v["viewport"]
pts = [(b["screen"]["x"], b["screen"]["y"]) for b in v["box_list"] if b["screen"]]
for y in [vp["y"] + vp["height"] - 140 - 40 * i for i in range(12)]:
    for x in [vp["x"] + 160 + 120 * j for j in range(6)]:
        if x < 860 and all((x - px) ** 2 + (y - py) ** 2 > 120 ** 2 for px, py in pts):
            print(int(x), int(y))
            sys.exit(0)
sys.exit(1)' "$DUMP_LAST"
}

# The canvas of the diagram <$1> as the python name `c`, evaluated by <$2>.
CANVAS_DIR=
canvas_val() {
  python3 -I -c '
import json, sys
c = json.load(open(sys.argv[1]))
nodes = {n["id"]: n for n in c["nodes"]}
edges = c["edges"]
print(eval(sys.argv[2]))' "$CANVAS_DIR/$1.canvas" "$2"
}

canvas_is() { [ "$(canvas_val "$1" "$2" 2>/dev/null)" = "$3" ]; }

wait_canvas() { poll "${4:-30}" "the canvas $1: $2 == $3" canvas_is "$1" "$2" "$3"; }

# ids_of <kind>: the ids of the boxes of the canvas $SLUG whose text starts with <$1>.
box_with() { canvas_val "$SLUG" "next(n['id'] for n in c['nodes'] if (n.get('text') or '').startswith('$1'))"; }

# drag <x0> <y0> <x1> <y1>: a press at the first point, the pointer moved in steps, a release at the last.
drag() {
  local dx=$(( ($3 - $1) / 4 )) dy=$(( ($4 - $2) / 4 ))
  xdo mousemove --window "$WIN" "$1" "$2" mousedown 1 mousemove_relative "$dx" "$dy" mousemove_relative "$dx" "$dy" mousemove_relative "$dx" "$dy" mousemove --window "$WIN" "$3" "$4" mouseup 1
  wait_for_settled
}

click_xy() {
  xdo mousemove --window "$WIN" "$1" "$2" click 1
  wait_for_settled
}

shift_click_xy() {
  xdo mousemove --window "$WIN" "$1" "$2" keydown shift click 1 keyup shift
  wait_for_settled
}

# idle: the writes of the canvas are done (nothing waits to be sent).
idle() { ddump idle && [ "$(dval "v['freeform']['unwritten']")" = "0" ]; }

settle_writes() { poll 30 "the canvas writes to finish" idle; }

# pasted: everything the fake agent was sent, as text.
pasted() {
  python3 -I -c 'import sys
print(bytes(int(token, 8) for token in open(sys.argv[1]).read().split()).decode(errors="replace"))' "$WORLD/fake-claude-input.txt"
}

agent_got() { [ -f "$WORLD/fake-claude-input.txt" ] && pasted | grep -qF -- "$1"; }

# --- The world --------------------------------------------------------------------------------

task_dir_of() {
  python3 -I -c 'import os, sys, tomllib
for base, dirs, files in os.walk(sys.argv[1]):
    dirs[:] = [d for d in dirs if d not in (".git", "chats", "runs", "proposals")]
    if "task.toml" not in files:
        continue
    try:
        with open(os.path.join(base, "task.toml"), "rb") as f:
            d = tomllib.load(f)
    except Exception:
        continue
    if d.get("goal") == sys.argv[2]:
        print(base)
        break' "$HOME/.bongos" "$1"
}

task_exists() { [ -n "$(task_dir_of "$1")" ]; }

toml() {
  python3 -I -c 'import sys, tomllib; d = tomllib.load(open(sys.argv[1], "rb")); print(eval(sys.argv[2]))' "$1" "$2"
}

toml_is() { [ -f "$1" ] && [ "$(toml "$1" "$2" 2>/dev/null)" = "$3" ]; }

wait_toml() { poll 15 "$1: $2 == $3" toml_is "$1" "$2" "$3"; }

create_project() {
  mkdir -p "$HOME/.bongos/oneoffs"
  wkeys p n
  choose Billing
  PROJECT_DIR="$HOME/.bongos/projects/billing"
  poll 15 "$PROJECT_DIR/project.toml" test -f "$PROJECT_DIR/project.toml"
  python3 -I -c 'import re, sys
p = sys.argv[1]
t = open(p).read()
line = "repositories = [\"billing\"]"
if re.search(r"^repositories = .*$", t, re.M):
    t = re.sub(r"^repositories = .*$", line, t, count=1, flags=re.M)
else:
    t = re.sub(r"^(title = .*)$", lambda m: m.group(1) + "\n" + line, t, count=1, flags=re.M)
open(p, "w").write(t)' "$PROJECT_DIR/project.toml"
  wait_toml "$PROJECT_DIR/project.toml" 'd["repositories"]' "['billing']"
}

focus_task() {
  wkeys f
  act type_text zzz
  act keys BackSpace BackSpace BackSpace
  choose "$1"
  focus_editor
}

build_world() {
  WORLD=$1
  REPO=$WORLD/repos/billing
  BIN_DIR=$WORLD/bin
  mkdir -p "$BIN_DIR" "$REPO/$(dirname "$GATEWAY")"
  git init -q -b main "$REPO"
  printf '# billing\n' >"$REPO/README.md"
  cat >"$REPO/$GATEWAY" <<'KT'
package com.acme.ingest

/** The front door of the ingest pipeline. */
class Gateway(private val auth: Auth) {
    fun accept(request: Request): Response {
        auth.check(request.token)
        return Response.ok(request.body)
    }

    fun reject(request: Request): Response = Response.denied(request.id)

    fun health(): Response = Response.ok("up")
}
KT
  git -C "$REPO" add README.md "$GATEWAY"
  git -C "$REPO" -c user.name=mara -c user.email=mara@example.invalid commit -qm "start ingest"
  cat >"$BIN_DIR/claude" <<SH
#!/bin/sh
FREEFORM_WORLD='$WORLD'
export FREEFORM_WORLD
exec '$FIXTURE_AGENT' "\$@"
SH
  chmod +x "$BIN_DIR/claude"
  cat >"$HOME/.gitconfig" <<GIT
[user]
	name = kyle
	email = kyle@example.invalid
GIT
  cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "project_repository": { "enabled": false },
  "theme": { "mode": "dark", "light": "The Inner Light", "dark": "True Dark" },
  "chats": {
    "enabled": true,
    "channels": false,
    "agents": { "claude": { "command": "$BIN_DIR/claude" } }
  },
  "diagram": { "rebind_debounce_ms": 300 },
  "work": {
    "repositories": [
      { "name": "billing", "path": "$REPO", "deployments": true, "merge_is_ship": true, "branch_template": "{slug}" }
    ]
  }
}
JSON
}

fresh_home() {
  local home="$RUN/$1"
  rm -rf "$home"
  mkdir -p "$home/$BONGOS_CONFIG_PATH"
  cp "$CONFIG_DIR/global_settings.json" "$home/$BONGOS_CONFIG_PATH/"
  # `diagram: dump state` has no default key: this home's user keymap gives it one.
  printf '[{ "context": "Workspace", "bindings": { "ctrl-c d j": "diagram::DumpState" } }]\n' >"$home/$BONGOS_CONFIG_PATH/keymap.json"
  ln -sfn "$home" /tmp/h
}

# ---------------------------------------------------------------------------------------------
step "Setup: the world, the fake agent, the project Billing and a task with a code root"
fresh_home home-freeform
build_world "$RUN/freeform-world"
launch_drawn "$REPO"
focus_editor
create_project
wkeys shift+n
choose billing
choose "$GOAL"
poll 15 "the task '$GOAL'" task_exists "$GOAL"
TASK_DIR=$(task_dir_of "$GOAL")
CANVAS_DIR="$TASK_DIR/diagrams"
wkeys s
choose Ingest
poll 15 "the worktree line in $TASK_DIR/task.toml" worktree_of "$TASK_DIR" >/dev/null
TREE=$(worktree_of "$TASK_DIR")
poll 15 "the worktree $TREE" test -d "$TREE"
focus_task Ingest
say "smoke: the world is built; the task is $TASK_DIR"

# ---------------------------------------------------------------------------------------------
step "Freeform 1: C-c d n makes an empty freeform canvas with the palette"
act keys ctrl+c d n
act type_text "$SLUG"
act keys Return
wait_d created "v['slug'] == '$SLUG' and v['freeform']['file'] and v['all_boxes'] == 0" 60
check_d created "d['freeform_setting'] == True and d['palette'] == True and d['tool'] == 'Select' and d['keyboard']['canvas']"
[ -f "$CANVAS_DIR/$SLUG.canvas" ] || fail "no canvas file $CANVAS_DIR/$SLUG.canvas"
shot freeform-new
say "smoke: $SLUG is an empty freeform canvas with the palette and the Select tool"

# ---------------------------------------------------------------------------------------------
step "Freeform 2: the keyboard alone makes boxes and arrows; 0 fits and L lays out"
act keys b
wait_d boxtool "d['tool'] == 'Box' and d['selection']['nodes'] != []" 30
act type_text "API gateway"
act keys Tab
act type_text "Auth service"
act keys Tab
act type_text "Orders service"
act keys shift+Tab
wait_for_settled
# C-RET makes a box beside the selected one and edits its title; Down in the title makes a sibling
# across the flow, connected from the source of the box; C-k asks the kind of the box edited.
act keys ctrl+Return
wait_d newbox "len(bx) == 4 and d['selection']['nodes'] == ['n4']" 30
wait_for_settled
act type_text "Users db"
act keys Down
wait_d sibling "len(bx) == 5 and d['selection']['nodes'] == ['n5'] and bx['n4']['title'] == 'Users db'" 30
wait_for_settled
act type_text "Event queue"
act keys ctrl+k
wait_for_settled
act type_text "queue"
act keys Return
wait_d queue "bx['n5']['title'] == 'Event queue'" 30
act keys Escape
settle_writes
shot freeform-keyboard
# The kind of a box set from the canvas: select it, `k`, pick.
act keys v
wait_d seltool "d['tool'] == 'Select'" 30
act keys L
settle_writes
act keys 0
wait_d kinds "all(v['viewport']['x'] < b['screen']['x'] < v['viewport']['x'] + v['viewport']['width'] and v['viewport']['y'] < b['screen']['y'] < v['viewport']['y'] + v['viewport']['height'] for b in bx.values())" 30
read -r PX PY < <(box_xy n4)
say "smoke: clicking n4 at $PX $PY"
click_xy "$PX" "$PY"
act keys k
act type_text db
act keys Return
wait_canvas "$SLUG" "nodes['n4'].get('bongos', {}).get('kind')" db 30
shot freeform-keyboard-laid-out
say "smoke: the canvas: $(canvas_val "$SLUG" "[(n['id'], n.get('text'), n.get('bongos', {}).get('kind')) for n in c['nodes']]") arrows $(canvas_val "$SLUG" "[(e['fromNode'], e['toNode']) for e in edges]")"
check_d keyboard "len(bx) == 5 and v['edges'] == $(canvas_val "$SLUG" "len(edges)")"

# ---------------------------------------------------------------------------------------------
step "Freeform 3: the mouse draws a box and an arrow; l labels it; a dragged box keeps its arrow attached"
click_xy 35 113
wait_d boxtool2 "d['tool'] == 'Box'" 30
ddump free1
read -r FX FY < <(free_xy)
drag "$FX" "$FY" $((FX + 160)) $((FY + 60))
wait_d mousebox "len(bx) == 6" 30
wait_for_settled
act type_text "Notifier"
# Esc makes the Select tool active; a click on empty canvas then commits the title.
act keys Escape
click_xy 640 640
wait_canvas "$SLUG" "any((n.get('text') or '') == 'Notifier' for n in c['nodes'])" True 30
settle_writes
NOTIFIER=$(box_with Notifier)
act keys a
wait_d arrowtool "d['tool'] == 'Arrow'" 30
ddump free2
read -r AX AY < <(box_xy "$NOTIFIER")
read -r BX BY < <(box_xy n5)
EDGES_BEFORE=$(canvas_val "$SLUG" "len(edges)")
drag "$AX" "$AY" "$BX" "$BY"
settle_writes
wait_canvas "$SLUG" "len(edges)" $((EDGES_BEFORE + 1)) 30
shot freeform-mouse
say "smoke: the mouse drew $NOTIFIER and an arrow; selection $(dval "d['selection']")"

# l on the arrow: select it with a click on its middle, then label it.
ARROW=$(canvas_val "$SLUG" "next(e['id'] for e in edges if e['fromNode'] == '$NOTIFIER')")
ddump arrowmid
read -r AX AY < <(box_xy "$NOTIFIER")
read -r BX BY < <(box_xy n5)
act keys v
wait_d seltool2 "d['tool'] == 'Select'" 30
ddump arrowmid2
read -r AX AY < <(box_xy "$NOTIFIER")
# A double click on an arrow selects it and asks for its label; C-g leaves the question, the arrow
# stays selected and `l` asks it again.
xdo mousemove --window "$WIN" "$AX" $((AY - 45)) click --repeat 2 --delay 120 1
wait_for_settled
wait_d arrowsel "d['selection']['edges'] == ['$ARROW']" 30
act keys ctrl+g
act keys l
wait_for_settled
act type_text "enqueue"
act keys Return
wait_canvas "$SLUG" "next(e.get('label') for e in edges if e['id'] == '$ARROW')" enqueue 30
say "smoke: l labeled the arrow $ARROW from $NOTIFIER to n5: enqueue"

# arrows_attached <canvas slug>: every arrow joins two boxes of the canvas, and the straight line between
# the middles of the two does not cross a third box (an arrow is drawn from where the boxes are).
arrows_attached() {
  python3 -I - "$CANVAS_DIR/$1.canvas" <<'PY'
import json
import sys

c = json.load(open(sys.argv[1]))
nodes = {n["id"]: n for n in c["nodes"]}


def middle(n):
    return float(n["x"]) + float(n["width"]) / 2, float(n["y"]) + float(n["height"]) / 2


def crosses(a, b, n):
    x0, y0 = float(n["x"]), float(n["y"])
    x1, y1 = x0 + float(n["width"]), y0 + float(n["height"])
    lo, hi = 0.0, 1.0
    for s, d, r0, r1 in ((a[0], b[0] - a[0], x0, x1), (a[1], b[1] - a[1], y0, y1)):
        if d == 0:
            if not r0 < s < r1:
                return False
            continue
        t0, t1 = sorted(((r0 - s) / d, (r1 - s) / d))
        lo, hi = max(lo, t0), min(hi, t1)
    return lo < hi


for e in c["edges"]:
    if e["fromNode"] not in nodes or e["toNode"] not in nodes:
        sys.exit("arrow %s is not attached to two boxes" % e["id"])
    a, b = middle(nodes[e["fromNode"]]), middle(nodes[e["toNode"]])
    for n in c["nodes"]:
        if n["id"] not in (e["fromNode"], e["toNode"]) and n.get("type") != "group" and crosses(a, b, n):
            sys.exit("arrow %s crosses the box %s" % (e["id"], n["id"]))
PY
}

arrows_attached "$SLUG" || fail "an arrow is not attached before the drag"
FIRST=n1
ddump dragfirst
read -r DX DY < <(box_xy "$FIRST")
X0=$(canvas_val "$SLUG" "nodes['$FIRST']['x']")
Y0=$(canvas_val "$SLUG" "nodes['$FIRST']['y']")
drag "$DX" "$DY" 700 480
settle_writes
wait_canvas "$SLUG" "(nodes['$FIRST']['x'], nodes['$FIRST']['y']) != ($X0, $Y0)" True 30
arrows_attached "$SLUG" || fail "after dragging $FIRST an arrow is detached or crosses a box: $(cat "$CANVAS_DIR/$SLUG.canvas")"
canvas_is "$SLUG" "[(e['fromNode'], e['toNode']) for e in edges if '$FIRST' in (e['fromNode'], e['toNode'])]" "[('n1', 'n2')]" || fail "the arrow of $FIRST changed"
shot freeform-dragged
say "smoke: $FIRST was dragged to $(canvas_val "$SLUG" "(nodes['$FIRST']['x'], nodes['$FIRST']['y'])"); its arrow stays attached and crosses no box"

# ---------------------------------------------------------------------------------------------
step "Freeform 4: g groups three boxes, n puts a note on the queue, C-/ and C-? restore the file"
act keys v
wait_d seltool3 "d['tool'] == 'Select'" 30
ddump three
read -r PX PY < <(box_xy n4)
click_xy "$PX" "$PY"
read -r PX PY < <(box_xy n5)
shift_click_xy "$PX" "$PY"
read -r PX PY < <(box_xy "$NOTIFIER")
shift_click_xy "$PX" "$PY"
wait_d three "sorted(d['selection']['nodes']) == ['n4', 'n5', '$NOTIFIER']" 30
act keys g
wait_for_settled
act type_text "Ingest"
act keys Escape
click_xy 640 700
wait_canvas "$SLUG" "[n.get('label') for n in c['nodes'] if n['type'] == 'group']" "['Ingest']" 30
settle_writes
GROUP=$(canvas_val "$SLUG" "next(n['id'] for n in c['nodes'] if n['type'] == 'group')")
canvas_is "$SLUG" "sorted(n['id'] for n in c['nodes'] if (n.get('bongos') or {}).get('parent') == '$GROUP')" "['n4', 'n5', '$NOTIFIER']" || fail "the group $GROUP does not hold the three boxes: $(cat "$CANVAS_DIR/$SLUG.canvas")"
shot freeform-grouped
say "smoke: g made the group $GROUP, Ingest, around n4 n5 $NOTIFIER"
act keys n
wait_d notetool "d['tool'] == 'Note'" 30
ddump onqueue
read -r PX PY < <(box_xy n5)
click_xy "$PX" "$PY"
poll 30 "the note file of n5" test -f "$TASK_DIR/notes/$SLUG/n5.md"
shot freeform-note
act type_text "at-least-once"
act keys ctrl+x ctrl+s
assert_file "$TASK_DIR/notes/$SLUG/n5.md" "at-least-once"
reopen_sketch() {
  act keys ctrl+c d o
  act type_text "$1"
  act keys Return
  wait_d reopened "v['slug'] == '$2'" 30
}
reopen_sketch "billing" "$SLUG"
check_d notekept "bx['n5']['notes'] == 1 and d['keyboard']['canvas']"
settle_writes
say "smoke: n put the note on n5: $(cat "$TASK_DIR/notes/$SLUG/n5.md" | tr '\n' ' ')"

# Three undos change the file, three redos give back the same one.
snap() { python3 -I -c 'import json, sys; print(json.dumps(json.load(open(sys.argv[1])), sort_keys=True))' "$CANVAS_DIR/$SLUG.canvas"; }
BEFORE_UNDO=$(snap)
act keys ctrl+slash
act keys ctrl+slash
act keys ctrl+slash
settle_writes
AFTER_UNDO=$(snap)
[ "$AFTER_UNDO" != "$BEFORE_UNDO" ] || fail "three C-/ left the canvas as it was"
act keys ctrl+question
act keys ctrl+question
act keys ctrl+question
settle_writes
AFTER_REDO=$(snap)
[ "$AFTER_REDO" = "$BEFORE_UNDO" ] || fail "three C-/ and three C-? did not restore the canvas: before $BEFORE_UNDO, after $AFTER_REDO"
shot freeform-undo-redo
say "smoke: three C-/ changed the canvas and three C-? restored the same file"

# ---------------------------------------------------------------------------------------------
step "Freeform 5: M-w and C-y paste copies of two boxes with their arrow"
act keys v
wait_d seltool4 "d['tool'] == 'Select'" 30
ddump copy
NODES_BEFORE=$(canvas_val "$SLUG" "len(c['nodes'])")
EDGES_BEFORE=$(canvas_val "$SLUG" "len(edges)")
read -r PX PY < <(box_xy n1)
click_xy "$PX" "$PY"
read -r PX PY < <(box_xy n2)
shift_click_xy "$PX" "$PY"
wait_d two "sorted(d['selection']['nodes']) == ['n1', 'n2']" 30
act keys alt+w
act keys ctrl+y
wait_canvas "$SLUG" "len(c['nodes'])" $((NODES_BEFORE + 2)) 30
settle_writes
wait_canvas "$SLUG" "len(edges)" $((EDGES_BEFORE + 1)) 30
canvas_is "$SLUG" "sorted(n['text'] for n in c['nodes'] if n.get('text') in ('API gateway', 'Auth service'))" "['API gateway', 'API gateway', 'Auth service', 'Auth service']" || fail "the paste has no copies of n1 and n2: $(cat "$CANVAS_DIR/$SLUG.canvas")"
shot freeform-pasted
say "smoke: M-w and C-y pasted two copies and one more arrow ($(canvas_val "$SLUG" "[(e['fromNode'], e['toNode']) for e in edges]"))"

# ---------------------------------------------------------------------------------------------
step "Stickies: the note tool on empty canvas, a number an agent took, and a human-only diagram"
# sticky <name>: a sticky note at a free spot of the diagram in view; returns once its node is on the canvas.
make_sticky() {
  act keys n
  wait_d stickytool "d['tool'] == 'Note'" 30
  ddump stickyspot
  read -r FX FY < <(free_xy)
  click_xy "$FX" "$FY"
  act keys v
  wait_d stickydone "d['tool'] == 'Select'" 30
}
make_sticky
poll 30 "the sticky note sticky-1.md" test -f "$TASK_DIR/notes/$SLUG/sticky-1.md"
wait_canvas "$SLUG" "'sticky-1' in nodes" True 30
# An agent writes sticky-2.md while the person goes on: the person's next sticky is sticky-3.md and
# the agent's file is never overwritten.
printf 'agent sticky\n' >"$TASK_DIR/notes/$SLUG/sticky-2.md"
make_sticky
poll 30 "the sticky note sticky-3.md" test -f "$TASK_DIR/notes/$SLUG/sticky-3.md"
wait_canvas "$SLUG" "'sticky-3' in nodes and 'sticky-2' not in nodes" True 30
grep -qx 'agent sticky' "$TASK_DIR/notes/$SLUG/sticky-2.md" || fail "the agent's sticky-2.md was overwritten: $(cat "$TASK_DIR/notes/$SLUG/sticky-2.md")"
settle_writes
shot freeform-stickies
say "smoke: the stickies are sticky-1 and sticky-3; the agent's sticky-2.md is untouched"

# A human-only diagram: its sticky is human-only in the manifest as soon as it exists.
act keys ctrl+c d n
act type_text "hidden-sketch"
act keys Return
wait_d hidden "v['slug'] == 'hidden-sketch' and v['freeform']['file']" 60
act keys ctrl+c d h
poll 20 "hidden-sketch human-only in a manifest" sh -c 'grep -rqs "human-only" "$1" --include=artifacts.toml' _ "$TASK_DIR"
make_sticky
poll 30 "the sticky note of hidden-sketch" test -f "$TASK_DIR/notes/hidden-sketch/sticky-1.md"
visibility_of() {
  python3 -I -c 'import sys, tomllib
for name in sys.argv[2:]:
    try:
        with open(name, "rb") as f:
            for a in tomllib.load(f).get("artifact", []):
                if a.get("path") == sys.argv[1]:
                    print(a.get("visibility", ""))
                    sys.exit(0)
    except OSError:
        pass
print("none")' "$1" $(find "$TASK_DIR" -name artifacts.toml -not -path '*/.git/*')
}
[ "$(visibility_of notes/hidden-sketch/sticky-1.md)" = human-only ] || fail "the sticky of hidden-sketch is not human-only in the manifest: $(visibility_of notes/hidden-sketch/sticky-1.md)"
[ "$(visibility_of notes/$SLUG/sticky-1.md)" != human-only ] || fail "the sticky of the shared diagram is human-only"
# Send to chat refuses a human-only diagram: nothing reaches an agent.
act keys ctrl+c d c
shot freeform-human-only-refused
[ ! -f "$WORLD/fake-claude-input.txt" ] || fail "the agent was sent something from a human-only diagram: $(pasted)"
say "smoke: the sticky of hidden-sketch is human-only in the manifest and send to chat refuses the diagram"
reopen_sketch "billing" "$SLUG"

# ---------------------------------------------------------------------------------------------
step "Freeform 6: C-c d c starts a new Claude session with the path and the prompt; the outline lists everything"
act keys ctrl+c d c
act type_text "New Claude"
act keys Return
wait_for_settled
shot freeform-send-prompt
act keys Return
poll 60 "the fake agent to be sent the diagram path" agent_got "diagrams/$SLUG.canvas"
poll 30 "the fake agent to be sent the whole message" agent_got "Build this system"
agent_got "$SLUG.outline.md" || fail "the agent was not sent the outline path: $(pasted)"
agent_got "notes/$SLUG" || fail "the agent was not sent the notes folder: $(pasted)"
OUTLINE="$CANVAS_DIR/$SLUG.outline.md"
[ -f "$OUTLINE" ] || fail "no outline $OUTLINE"
cp "$OUTLINE" "$RUN/outline.md"
for id in $(canvas_val "$SLUG" "' '.join(n['id'] for n in c['nodes'] if n['type'] != 'group' and n['id'] != 'sticky-1' and n['id'] != 'sticky-3')"); do
  grep -qE "^- $id \"" "$OUTLINE" || fail "the outline has no box $id: $(cat "$OUTLINE")"
done
for id in $(canvas_val "$SLUG" "' '.join(e['id'] for e in edges)"); do
  grep -qE "^- $id: " "$OUTLINE" || fail "the outline has no arrow $id: $(cat "$OUTLINE")"
done
grep -qE '^- '"$GROUP"' "Ingest": ' "$OUTLINE" || fail "the outline has no group $GROUP: $(cat "$OUTLINE")"
grep -q 'at-least-once' "$OUTLINE" || fail "the outline has no note of n5: $(cat "$OUTLINE")"
grep -q 'sticky-1' "$OUTLINE" || fail "the outline has no sticky note: $(cat "$OUTLINE")"
say "smoke: the agent was sent the canvas, outline and notes paths and the prompt; the outline lists every box, arrow, group and note"

# ---------------------------------------------------------------------------------------------
step "Freeform 7: C-c d e exports the SVG and the PNG; the PNG is the SVG's size times diagram.export_scale"
act keys Escape
export_as() {
  act keys ctrl+c d e
  act type_text "$1"
  act keys Return
  wait_for_settled
  act keys Return
}
export_as SVG
assert_file "$TASK_DIR/exports/$SLUG.svg" "<svg"
export_as PNG
assert_file "$TASK_DIR/exports/$SLUG.png"
EXPORT_SCALE=2
grep -qE '"export_scale": *2' "$BONGOS_ROOT/assets/settings/default.json" || fail "the default of diagram.export_scale is not $EXPORT_SCALE"
python3 -I - "$TASK_DIR/exports/$SLUG.svg" "$TASK_DIR/exports/$SLUG.png" "$EXPORT_SCALE" <<'PYEOF'
import math
import re
import struct
import sys

svg, png, scale = open(sys.argv[1]).read(), open(sys.argv[2], "rb").read(), int(sys.argv[3])
root = re.search(r"<svg[^>]*>", svg).group(0)
width = float(re.search(r'\bwidth="([0-9.]+)', root).group(1))
height = float(re.search(r'\bheight="([0-9.]+)', root).group(1))
assert png[:8] == b"\x89PNG\r\n\x1a\n", "not a PNG"
w, h = struct.unpack(">II", png[16:24])
want = (math.ceil(width * scale), math.ceil(height * scale))
assert (w, h) == want, "the PNG is %dx%d, the SVG is %sx%s times %d = %s" % (w, h, width, height, scale, want)
print("%dx%d" % (w, h))
PYEOF
say "smoke: the SVG and the PNG exist; the PNG is the SVG's bounds times $EXPORT_SCALE"

# ---------------------------------------------------------------------------------------------
step "Freeform 8: C-c d r refuses with no bound box; C-c d b binds a box from a code editor; C-c d r reopens it in review mode"
act keys ctrl+c d r
wait_for_settled
shot freeform-convert-refused
check_d refused "v['mode'] == 'freeform' and v['freeform']['file']"
canvas_is "$SLUG" "c['bongos']['kind']" freeform || fail "the canvas kind changed with no bound box"
act keys v
wait_d seltool5 "d['tool'] == 'Select'" 30
ddump bindbox
read -r PX PY < <(box_xy n4)
click_xy "$PX" "$PY"
wait_d bindsel "d['selection']['nodes'] == ['n4']" 30
act keys ctrl+x ctrl+f
act type_text "Gateway.kt"
act keys Return
wait_for_title 'Gateway\.kt'
wait_for_settled
act keys alt+g g
act type_text 5
act keys Return
act keys shift+Down shift+Down shift+Down
keys ctrl+c d b
wait_canvas "$SLUG" "(nodes['n4'].get('bongos', {}).get('code') or {}).get('path')" "$GATEWAY" 30
canvas_is "$SLUG" "(nodes['n4']['bongos']['code']['startLine'], nodes['n4']['bongos']['code']['endLine'])" "(5, 7)" || fail "n4 is not bound to lines 5 to 7: $(canvas_val "$SLUG" "nodes['n4']")"
say "smoke: C-c d b bound n4 to $GATEWAY lines 5 to 7"
reopen_sketch "billing" "$SLUG"
act keys ctrl+c d r
wait_canvas "$SLUG" "c['bongos']['kind']" review 30
wait_d review "v['mode'] == 'review'" 30
shot freeform-converted
say "smoke: C-c d r made the diagram a review diagram, shown in review mode"

# ---------------------------------------------------------------------------------------------
step "Freeform 9: a sketch of 300 boxes opens and fits (dragging and panning it are looked at by hand)"
python3 -I "$SKETCH_MAKER" "$CANVAS_DIR/big-sketch.canvas" 300
act keys ctrl+c d o
act type_text "Big sketch"
act keys Return
wait_d big "v['slug'] == 'big-sketch' and v['all_boxes'] == 300 and v['freeform']['file']" 60
act keys 0
wait_d bigfit "v['zoom'] < 0.5 and v['viewport']['width'] > 0" 30
shot freeform-300-fit
say "smoke: the sketch of 300 boxes opened, 0 fit it at zoom $(dval "v['zoom']")"
quit_any
