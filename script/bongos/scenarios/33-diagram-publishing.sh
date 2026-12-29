# Scenario for feature 33-diagram-publishing. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Debug builds only: it reads the diagram tab through
# `diagram: dump state` (`C-c d j` from the user keymap of the scenario's home, <logs>/diagram-state.json)
# and the canvas, the exports and the fake agent's files as files.
#
# The world: a throwaway HOME, a git repository as the project Billing's repository, a task, and a
# freeform diagram "Order flow" written into the task: every box kind (class, function, step, queue,
# external, service, db), every arrow style (call, async, data), a group, a collapsed group, a shared
# note, a shared note on a box an agent added, a human-only note and a human-only sticky holding
# sentinels. `chats.agents.claude.command` names fixtures/fake-claude-publish, which answers the
# publish skill's request file with a result for a fake url (the same for the same diagram), logs
# each request in $PUBLISH_DIR/publish.log, prints a decoy url that must never be used, and writes
# a result that is not valid JSON while $PUBLISH_DIR/malformed exists.
#   1. `C-c d e`, HTML, Export: the file exists, loads nothing from outside and holds no sentinel of a
#      human-only note or sticky (the shared notes are in it).
#   2. `C-c d p`, Publish: the canvas holds the record (the fake url), the clipboard (read through a
#      scratch buffer) holds that url, and the decoy url is in no file of the task, the logs or the
#      clipboard.
#   3. A box is dragged and `C-c d p` again: the fake was asked to update, and the url is the same.
#   4. The fake answers with a malformed result: the record is the one before, the diagram file is
#      byte for byte what it was, and the job directory is kept.
#   5. `diagram: duplicate diagram`, publish the copy: another url; the original's file is unchanged;
#      neither page the fake received holds a sentinel of a human-only note.
#   6. `C-c d l`: the row of a published diagram reads "published" (the pick is filtered by that word).
#   7. `C-c d u`, "Delete the artifact": the record is gone, the row is plain, the fake logged a
#      `delete` of the url.
#   8. A configuration whose Claude command is not there: `C-c d p` refuses (the fake is asked nothing, no record), and the
#      HTML export still writes the file.
# The failure toasts of 4 and 8 are read in the screenshots publish-malformed.png and
# publish-no-claude.png; the scenario asserts what they leave behind.
# The scenario leaves the app quit, restores settings.json and never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 33-diagram-publishing skipped under BONGOS_STOCK=1: the stock run has no diagrams"
  return 0
fi

for tool in git python3 find awk sed sha256sum; do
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
APP_LOG="$HOME/$BONGOS_LOG_PATH"
FIXTURE_AGENT="$BONGOS_ROOT/script/bongos/fixtures/fake-claude-publish"
GOAL="Ship orders"
SLUG=order-flow
COPY_SLUG=order-flow-copy
TITLE="Order flow"
PUBLISH_DIR="$RUN/publish-fake"
SHARED_SENTINEL=SENTINEL-SHARED-33a1
AGENT_SENTINEL=SENTINEL-AGENT-33b2
HIDDEN_SENTINEL=SENTINEL-HIDDEN-33c3
STICKY_SENTINEL=SENTINEL-STICKY-33d4
DECOY=https://claude.ai/decoy/must-never-be-used

export USER=kyle
export FAKE_PUBLISH_DIR="$PUBLISH_DIR"

mkdir -p "$RUN/config-backup" "$PUBLISH_DIR"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-33.json"
ORIGINAL_HOME=$(readlink /tmp/h)
scenario_exit() {
  local rc=$?
  set +e
  ln -sfn "$ORIGINAL_HOME" /tmp/h
  cp "$RUN/config-backup/settings-33.json" "$SETTINGS_FILE"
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
    # The quit prompt lists the publish chats still running; d quits discarding.
    keys d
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

# free_xy [<width> <height>]: a point of the canvas where a rectangle of that size (a point when none is
# given) is at least 30 pixels from every box (a group counts as the whole of its frame) and 60 from
# the top and 140 from the other edges of the view, and left of the dump panel.
free_xy() {
  python3 -I -c '
import json, sys
d = json.load(open(sys.argv[1]))
w, h = float(sys.argv[2]), float(sys.argv[3])
v = d["view"]
vp = v["viewport"]
zoom = v["zoom"]
rects = []
for b in v["box_list"]:
    if b["screen"]:
        cx, cy = b["screen"]["x"], b["screen"]["y"]
        rects.append((cx - b["width"] * zoom / 2, cy - b["height"] * zoom / 2, cx + b["width"] * zoom / 2, cy + b["height"] * zoom / 2))
margin = 30
for y in [vp["y"] + vp["height"] - 140 - 40 * i for i in range(24)]:
    if y < vp["y"] + 60:
        break
    for x in [vp["x"] + 160 + 120 * j for j in range(6)]:
        if x + w < 860 and y + h < vp["y"] + vp["height"] - 60 and all(
            x + w + margin < r0 or x - margin > r2 or y + h + margin < r1 or y - margin > r3 for r0, r1, r2, r3 in rects
        ):
            print(int(x), int(y))
            sys.exit(0)
sys.exit(1)' "$DUMP_LAST" "${1:-0}" "${2:-0}"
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
  xdo mousemove --window "$WIN" "$1" "$2" mousedown 1 mousemove_relative -- "$dx" "$dy" mousemove_relative -- "$dx" "$dy" mousemove_relative -- "$dx" "$dy" mousemove --window "$WIN" "$3" "$4" mouseup 1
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


fresh_home() {
  local home="$RUN/$1"
  rm -rf "$home"
  mkdir -p "$home/$BONGOS_CONFIG_PATH"
  cp "$CONFIG_DIR/global_settings.json" "$home/$BONGOS_CONFIG_PATH/"
  # `diagram: dump state` has no default key: this home's user keymap gives it one.
  printf '[{ "context": "Workspace", "bindings": { "ctrl-c d j": "diagram::DumpState" } }]\n' >"$home/$BONGOS_CONFIG_PATH/keymap.json"
  ln -sfn "$home" /tmp/h
}

# --- Steps of the flow --------------------------------------------------------------------------

idle() { ddump idle && [ "$(dval "v['freeform']['unwritten']")" = "0" ]; }

settle_writes() { poll 30 "the canvas writes to finish" idle; }

# palette <command>: M-x, the command's name, RET.
palette() {
  act keys alt+x
  act type_text "$1"
  act keys Return
}

# The url the fake gives the diagram <$1>.
fake_url() {
  python3 -I -c 'import hashlib, sys
print("https://claude.ai/public/fake-" + hashlib.sha256(sys.argv[1].encode()).hexdigest()[:16])' "$1"
}

# The url the canvas <$1> records as its page, or nothing.
recorded_url() { canvas_val "$1" "(c['bongos'].get('published') or {}).get('url', '')"; }

url_recorded() { [ "$(recorded_url "$1" 2>/dev/null)" = "$2" ]; }

canvas_sum() { sha256sum "$CANVAS_DIR/$1.canvas" | cut -d' ' -f1; }

fake_lines() { grep -c "$1" "$PUBLISH_DIR/publish.log" 2>/dev/null || true; }

fake_logged() { [ "$(fake_lines "$1")" -ge "$2" ]; }

# open_diagram <title filter> <slug>: C-c d o, the filter, RET; waits for the tab of <slug>.
open_diagram() {
  act keys ctrl+c d o
  act type_text "$1"
  act keys Return
  wait_d "open-$2" "v['slug'] == '$2'" 60
}

log_lines() { wc -l <"$APP_LOG" 2>/dev/null || echo 0; }

# logged_since <line count> <text>: the app logged <text> after its log had <line count> lines,
# across a rotation of the log in between.
logged_since() {
  if [ "$(log_lines)" -ge "$1" ]; then
    grep -qF -- "$2" <(tail -n "+$(($1 + 1))" "$APP_LOG")
  else
    grep -qF -- "$2" <(tail -n "+$(($1 + 1))" "$APP_LOG.old" 2>/dev/null; cat "$APP_LOG")
  fi
}

# ask_summary <keys...>: sends the keys of a command that shows a publish summary, then waits until
# the app logs that the summary's question is open and has focus, and for the screen to settle.
ask_summary() {
  local from
  from=$(log_lines)
  keys "$@"
  poll 60 "the publish summary question to open" logged_since "$from" "publish summary question open: "
  wait_for_settled
}

# send_publish: C-c d p on the diagram in view, then the Publish row of the summary's question. The
# diagram's tab is in front again afterwards.
send_publish() {
  ask_summary ctrl+c d p
  act type_text Publish
  act keys Return
  wait_for_settled
}

has_result_json() { [ -n "$(find "$TASK_DIR/exports" -name result.json 2>/dev/null)" ]; }

# read_clip <name>: the text on the clipboard, through a new scratch buffer saved to $RUN/clip-<name>.txt.
# The diagram's tab is left behind; open it again.
read_clip() {
  rm -f "$RUN/clip-$1.txt"
  palette "buffer: new scratch"
  act keys Return
  palette "editor: paste"
  act keys ctrl+x ctrl+s
  # The save modal of a scratch buffer lists projects and fixed choices first; the file name is asked next.
  act type_text "Save as a file"
  act keys Return
  act type_text "$RUN/clip-$1.txt"
  act keys Return
  assert_file "$RUN/clip-$1.txt"
  CLIP=$(cat "$RUN/clip-$1.txt")
}

# files that hold the decoy url, over everything the scenario made.
decoy_files() {
  grep -rlF -- "$DECOY" "$TASK_DIR" "$LOGS_DIR" "$PUBLISH_DIR" "$RUN/app.out" "$RUN"/clip-*.txt 2>/dev/null || true
}

# export_html: C-c d e, HTML, the summary's Export row, then the default path.
export_html() {
  open_diagram "$TITLE  " "$SLUG"
  act keys ctrl+c d e
  act type_text HTML
  ask_summary Return
  act type_text Export
  act keys Return
  wait_for_settled
  act keys Return
}

# --- The world --------------------------------------------------------------------------------

write_settings() {
  cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "project_repository": { "enabled": false },
  "theme": { "mode": "dark", "light": "The Inner Light", "dark": "True Dark" },
  "chats": {
    "enabled": true,
    "channels": false,
    "agents": { $1 }
  },
  "work": {
    "repositories": [
      { "name": "billing", "path": "$REPO", "deployments": true, "merge_is_ship": true, "branch_template": "{slug}" }
    ]
  }
}
JSON
}

build_world() {
  WORLD=$1
  REPO=$WORLD/repos/billing
  mkdir -p "$REPO"
  git init -q -b main "$REPO"
  printf '# billing\n' >"$REPO/README.md"
  git -C "$REPO" add README.md
  git -C "$REPO" -c user.name=mara -c user.email=mara@example.invalid commit -qm "start billing"
  cat >"$HOME/.gitconfig" <<GIT
[user]
	name = kyle
	email = kyle@example.invalid
GIT
  write_settings "\"claude\": { \"command\": \"$FIXTURE_AGENT\" }"
}

# The diagram, its notes and the manifest of the task directory <$1>.
write_diagram() {
  python3 -I - "$1" "$SLUG" "$TITLE" "$SHARED_SENTINEL" "$AGENT_SENTINEL" "$HIDDEN_SENTINEL" "$STICKY_SENTINEL" <<'PYEOF'
import json
import os
import sys

task, slug, title, shared, agent, hidden, sticky = sys.argv[1:8]


def box(id, x, y, text, kind, parent=None, **meta):
    bongos = {"kind": kind}
    if parent:
        bongos["parent"] = parent
    bongos.update(meta)
    return {"id": id, "type": "text", "x": x, "y": y, "width": 200, "height": 80, "text": text, "bongos": bongos}


def group(id, x, y, width, height, label, **meta):
    return {"id": id, "type": "group", "x": x, "y": y, "width": width, "height": height, "label": label, "bongos": meta}


nodes = [
    group("g1", 0, 0, 760, 160, "Services"),
    box("s1", 40, 40, "# Orders API\nthe front door", "service", "g1"),
    box("c1", 280, 40, "# Order\nthe aggregate", "class", "g1"),
    box("f1", 520, 40, "# Price\nrounds half-even", "function", "g1", author="claude", note="notes/%s/f1.md" % slug),
    group("g2", 0, 220, 520, 160, "Storage", collapsed=True),
    box("d1", 40, 260, "# Orders table", "db", "g2"),
    box("q1", 280, 260, "# Order events", "queue", "g2"),
    box("x1", 900, 40, "# Payments", "external"),
    box("st1", 900, 180, "# Settle\nstep two", "step", note="notes/%s/st1.md" % slug),
    box("h1", 900, 320, "# Review", "step", note="notes/%s/h1.md" % slug),
    {"id": "sticky-1", "type": "file", "x": 900, "y": 460, "width": 240, "height": 120,
     "file": "notes/%s/sticky-1.md" % slug, "bongos": {"role": "sticky"}},
]
edges = [
    {"id": "e1", "fromNode": "s1", "toNode": "c1", "bongos": {"style": "call"}, "label": "calls"},
    {"id": "e2", "fromNode": "c1", "toNode": "f1", "bongos": {"style": "async"}},
    {"id": "e3", "fromNode": "f1", "toNode": "x1", "bongos": {"style": "data"}},
    {"id": "e4", "fromNode": "c1", "toNode": "d1", "bongos": {"style": "data"}},
    {"id": "e5", "fromNode": "st1", "toNode": "h1", "bongos": {"style": "call"}},
]
canvas = {"nodes": nodes, "edges": edges,
          "bongos": {"version": 1, "title": title, "kind": "freeform", "direction": "right"}}
os.makedirs(os.path.join(task, "diagrams"), exist_ok=True)
os.makedirs(os.path.join(task, "notes", slug), exist_ok=True)
with open(os.path.join(task, "diagrams", slug + ".canvas"), "w") as f:
    json.dump(canvas, f, indent=2)
notes = {
    "f1": ("# Price\n\n## Why\nhuman text\n\n## 2026-01-02 (agent)\n%s\n" % agent, "shared"),
    "st1": ("# Settle\n\n## Why\n%s\n" % shared, "shared"),
    "h1": ("# Review\n\n## Why\n%s\n" % hidden, "human-only"),
    "sticky-1": ("%s\n" % sticky, "human-only"),
}
manifest = 'schema = 1\n\n[[artifact]]\npath = "diagrams/%s.canvas"\ndescription = ""\nvisibility = "shared"\n' % slug
for name, (text, visibility) in notes.items():
    path = "notes/%s/%s.md" % (slug, name)
    with open(os.path.join(task, path), "w") as f:
        f.write(text)
    manifest += '\n[[artifact]]\npath = "%s"\ndescription = ""\nvisibility = "%s"\n' % (path, visibility)
with open(os.path.join(task, "artifacts.toml"), "w") as f:
    f.write(manifest)
PYEOF
}

# ---------------------------------------------------------------------------------------------
step "Setup: the world, the fake agent, the project Billing, a task and the diagram $TITLE"
fresh_home home-publish
build_world "$RUN/publish-world"
launch_drawn "$REPO"
focus_editor
create_project
wkeys shift+n
choose billing
choose "$GOAL"
poll 15 "the task '$GOAL'" task_exists "$GOAL"
TASK_DIR=$(task_dir_of "$GOAL")
CANVAS_DIR="$TASK_DIR/diagrams"
focus_task Ship
write_diagram "$TASK_DIR"
open_diagram "$TITLE" "$SLUG"
check_d opened "v['freeform']['file'] and v['all_boxes'] == 11"
shot publish-opened
say "smoke: the world is built; the task is $TASK_DIR and $TITLE shows $(dval "v['all_boxes']") boxes"

# ---------------------------------------------------------------------------------------------
step "Publish 1: C-c d e, HTML, Export writes a page that loads nothing and holds no human-only text"
export_html
PAGE="$TASK_DIR/exports/$SLUG.html"
assert_file "$PAGE" "<!DOCTYPE html>"
python3 -I - "$PAGE" "$SHARED_SENTINEL" "$AGENT_SENTINEL" "$HIDDEN_SENTINEL" "$STICKY_SENTINEL" <<'PYEOF' || fail "the exported page is not self-contained or leaks (above)"
import re
import sys

page, shared, agent, hidden, sticky = sys.argv[1:6]
html = open(page).read()
problems = []
for needle in (hidden, sticky):
    if needle in html:
        problems.append("the page holds " + needle)
for needle in (shared, agent):
    if needle not in html:
        problems.append("the page lacks the shared note text " + needle)
if '"agent":true' not in html:
    problems.append("the page marks no agent section")
if re.search(r"\b(src|href)\s*=", html):
    problems.append("a src or href attribute")
if "@import" in html or "<link" in html or "<image" in html:
    problems.append("an @import, link or image")
for at in (m.start() for m in re.finditer(r"url\(", html)):
    if not html[at:].startswith("url(#"):
        problems.append("an outside url( at %d" % at)
stripped = html.replace("http-equiv", "").replace("http://www.w3.org/2000/svg", "")
if "http" in stripped:
    problems.append("a url: " + stripped[stripped.index("http"):][:60])
if problems:
    print("\n".join(problems), file=sys.stderr)
    sys.exit(1)
PYEOF
say "smoke: $PAGE is $(wc -c <"$PAGE") bytes, self-contained, with the shared notes and no human-only text"

# ---------------------------------------------------------------------------------------------
step "Publish 2: C-c d p, Publish records the page, copies its url and uses no other"
URL1=$(fake_url "$SLUG")
send_publish
poll 90 "the record of $URL1 in $SLUG.canvas" url_recorded "$SLUG" "$URL1"
poll 30 "the fake to log the create" fake_logged "^create $SLUG " 1
read_clip first
[ "$CLIP" = "$URL1" ] || fail "the clipboard holds '$CLIP', not $URL1"
[ -z "$(decoy_files)" ] || fail "the decoy url is in: $(decoy_files)"
canvas_is "$SLUG" "sorted(k for k in c['bongos']['published'])" "['at', 'slug', 'task', 'url']" || fail "the record is not url, at, task and slug: $(canvas_val "$SLUG" "c['bongos']['published']")"
say "smoke: published $SLUG at $URL1; the clipboard holds it; the decoy url is nowhere"
open_diagram "$TITLE" "$SLUG"

# ---------------------------------------------------------------------------------------------
step "Publish 3: a box is moved and C-c d p again keeps the same page"
ddump moved-before
read -r BX BY < <(box_xy x1)
read -r FX FY < <(free_xy 200 80)
X1_BEFORE=$(canvas_val "$SLUG" "nodes['x1']['x']")
drag "$BX" "$BY" $((FX + 100)) $((FY + 40))
settle_writes
[ "$(canvas_val "$SLUG" "nodes['x1']['x']")" != "$X1_BEFORE" ] || fail "x1 did not move"
send_publish
poll 90 "the fake to log the update" fake_logged "^update $SLUG $URL1\$" 1
url_recorded "$SLUG" "$URL1" || fail "the record is $(recorded_url "$SLUG"), not $URL1 after a republish"
[ "$(fake_lines "^create $SLUG ")" = 1 ] || fail "the fake was asked to create $SLUG more than once"
say "smoke: the republish updated $URL1 in place"

# ---------------------------------------------------------------------------------------------
step "Publish 4: a malformed result fails, keeps the record and leaves the diagram file as it was"
touch "$PUBLISH_DIR/malformed"
SUM_BEFORE=$(canvas_sum "$SLUG")
UPDATES=$(fake_lines "^update $SLUG ")
send_publish
poll 90 "the fake to be asked again" fake_logged "^update $SLUG " $((UPDATES + 1))
poll 60 "the job directory with the malformed result" has_result_json
wait_for_settled
shot publish-malformed
frame_has_ui publish-malformed
[ -n "$(find "$TASK_DIR/exports" -name result.json 2>/dev/null)" ] || fail "no job directory with the result was kept"
[ "$(canvas_sum "$SLUG")" = "$SUM_BEFORE" ] || fail "the diagram file changed after a malformed result"
url_recorded "$SLUG" "$URL1" || fail "the record changed after a malformed result: $(recorded_url "$SLUG")"
rm -f "$PUBLISH_DIR/malformed"
say "smoke: the malformed result changed nothing (publish-malformed.png shows the failure)"

# ---------------------------------------------------------------------------------------------
step "Publish 5: diagram: duplicate diagram, and publishing the copy makes another page"
SUM_ORIGINAL=$(canvas_sum "$SLUG")
open_diagram "$TITLE  " "$SLUG"
palette "diagram: duplicate diagram"
wait_d copy "v['slug'] == '$COPY_SLUG'" 60
[ -z "$(recorded_url "$COPY_SLUG")" ] || fail "the copy names a page: $(recorded_url "$COPY_SLUG")"
URL2=$(fake_url "$COPY_SLUG")
[ "$URL1" != "$URL2" ] || fail "the fake gives one url to two diagrams"
send_publish
poll 90 "the record of $URL2 in $COPY_SLUG.canvas" url_recorded "$COPY_SLUG" "$URL2"
poll 30 "the fake to log the create of the copy" fake_logged "^create $COPY_SLUG " 1
[ "$(canvas_sum "$SLUG")" = "$SUM_ORIGINAL" ] || fail "publishing the copy changed the original's file"
url_recorded "$SLUG" "$URL1" || fail "the original's record changed: $(recorded_url "$SLUG")"
python3 -I - "$PUBLISH_DIR" "$HIDDEN_SENTINEL" "$STICKY_SENTINEL" <<'PYEOF' || fail "a page the fake received leaks a human-only note (above)"
import glob
import os
import sys

directory, hidden, sticky = sys.argv[1:4]
pages = sorted(glob.glob(os.path.join(directory, "page-*.html")))
if len(pages) < 3:
    print("the fake received %d pages, not 3: %s" % (len(pages), pages), file=sys.stderr)
    sys.exit(1)
bad = [p for p in pages if hidden in open(p).read() or sticky in open(p).read()]
if bad:
    print("human-only text in " + ", ".join(bad), file=sys.stderr)
    sys.exit(1)
PYEOF
[ -z "$(decoy_files)" ] || fail "the decoy url is in: $(decoy_files)"
say "smoke: the copy is at $URL2, the original stays at $URL1 and untouched"

# ---------------------------------------------------------------------------------------------
step "Publish 6: C-c d l shows published on the row of a published diagram"
open_diagram "$TITLE  " "$SLUG"
act keys ctrl+c d l
act type_text "copy published"
act keys Return
wait_d listed "v['slug'] == '$COPY_SLUG'" 30
say "smoke: the row of the copy matched the filter 'copy published' and opened it"

# ---------------------------------------------------------------------------------------------
step "Publish 7: C-c d u, Delete the artifact clears the record and asks the fake to delete the page"
act keys ctrl+c d u
wait_for_settled
act type_text "Delete the artifact"
act keys Return
poll 90 "the fake to log the delete" fake_logged "^delete $COPY_SLUG $URL2\$" 1
poll 30 "the record of the copy to go" url_recorded "$COPY_SLUG" ""
open_diagram "$TITLE  " "$SLUG"
act keys ctrl+c d l
act type_text "copy published"
# No row matches, so RET changes nothing on the screen (it says "no match").
keys Return
wait_for_settled
shot publish-list-plain
act keys ctrl+g
check_d plain "v['slug'] == '$SLUG'"
url_recorded "$SLUG" "$URL1" || fail "unpublishing the copy changed the original's record"
say "smoke: the copy is unpublished (delete logged), its row no longer reads published, the original stays at $URL1"

# ---------------------------------------------------------------------------------------------
step "Publish 8: with no Claude C-c d p refuses and the HTML export still works"
quit_any
write_settings "\"claude\": { \"command\": \"$RUN/no-such-claude\" }"
launch_drawn "$REPO"
focus_editor
focus_task Ship
open_diagram "$TITLE  " "$SLUG"
SUM_BEFORE=$(canvas_sum "$SLUG")
LOGGED=$(wc -l <"$PUBLISH_DIR/publish.log")
# The refusal toast is shown with the key's own effect, which act waits for.
act keys ctrl+c d p
shot publish-no-claude
frame_has_ui publish-no-claude
[ "$(wc -l <"$PUBLISH_DIR/publish.log")" = "$LOGGED" ] || fail "the fake was asked something with no Claude agent"
[ "$(canvas_sum "$SLUG")" = "$SUM_BEFORE" ] || fail "the refused publish changed the diagram file"
rm -f "$PAGE"
export_html
assert_file "$PAGE" "<!DOCTYPE html>"
say "smoke: with no Claude the publish was refused and the HTML export wrote $PAGE"
quit_any
