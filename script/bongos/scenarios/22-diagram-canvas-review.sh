# Scenario for feature 22-diagram-canvas-review. Sourced by script/bongos/smoke after the base flow
# (the app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Debug builds only: it reads the diagram tab through
# `diagram: dump state` (`C-c d j` from the user keymap of the scenario's home, <logs>/diagram-state.json)
# and the Review tab through `review: dump state` (`C-c r j`).
#
# The world: the one of scenario 19-review-surface (a throwaway HOME whose git config sends
# https://github.com/ to a local directory, acme/billing with the pull requests #412 and #418, the
# clone of it as the repository of the project "Billing", script/bongos/fixtures/fake-gh as
# `review.gh_command`), plus a Kotlin file of async code (fixtures/diagram-flow/SettlementFlow.kt) on
# main, and a wrapper for `chats.agents.claude.command` that plays the headless Claude of the
# workflows through fixtures/fake-claude-diagram: it writes the canned diagram draft the prompt asks
# for. No request leaves the machine.
#   1. Select a function of SettlementFlow.kt, `C-c d g`: the diagram opens with five boxes, all
#      bound and ok in the dump.
#   2. Tab visits every box; `+` and `-` open and shut the group of a small diagram made here; RET
#      enters focus mode (the code pane at the box's range, the note pane, the keys on the canvas),
#      `n` writes the note into the note pane, text and a save fill it, `]` moves both panes, Esc
#      leaves.
#   3. A dragged box keeps its nudge, and the zoom and pan, after `q` and a reopen; `L` keeps the nudge.
#   4. An edit above the ranges moves the boxes; `b` accepts one; its note keeps its text.
#   5. `C-c d G` with a draft that drops a box: the notes and the pin are kept, the dropped box's
#      note is Unattached in the dump and on disk.
#   Carry-over: the live search prompt (typing, M-r, C-s, C-r, RET, C-g) and the minimap (`m`).
#   6. Review #418 with "explain and diagram PR": the diagram chip is in the strip; a click on a box
#      shows the diff chip; `C-c r m` then a click opens code; quit and relaunch keep the mode.
#   7. The head of #418 moves: the diagram reads stale.
#   8. `C-c d h`: a new review chat's context lacks the diagram and its draft.
#   9. A diagram of 500 boxes (made here, not checked in) opens, `0` fits, keys pan it.
# Not covered: smoothness of panning and zooming (looked at by hand).
# The scenario leaves the app quit, restores settings.json and never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 22-diagram-canvas-review skipped under BONGOS_STOCK=1: the stock run has no diagrams"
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
DATA_DIR="${LOGS_DIR%/logs}"
REVIEW_STATE="$LOGS_DIR/review-state.txt"
DIAGRAM_STATE="$LOGS_DIR/diagram-state.json"
FIXTURE_GH="$BONGOS_ROOT/script/bongos/fixtures/fake-gh"
FIXTURE_FAKE_CLAUDE="$BONGOS_ROOT/script/bongos/fixtures/fake-claude-diagram"
FLOW_FIXTURE="$BONGOS_ROOT/script/bongos/fixtures/diagram-flow"
CHAT_FIXTURES="$BONGOS_ROOT/crates/bongos_chat/test-fixtures"
FLOW_FIXTURES="$BONGOS_ROOT/crates/bongos_workflow/test-fixtures"
URL_418="https://github.com/acme/billing/pull/418"
ROUNDING=billing/src/main/kotlin/com/acme/billing/InvoiceRounding.kt
TOTALS=billing/src/main/kotlin/com/acme/billing/InvoiceTotals.kt
MONEY=billing/src/main/kotlin/com/acme/billing/Money.kt
TOTALS_TEST=billing/src/test/kotlin/com/acme/billing/InvoiceTotalsTest.kt
MIGRATION=db/V12__rounding.sql
GENERATED=schema.generated.json
FLOW=billing/src/main/kotlin/com/acme/billing/SettlementFlow.kt
FLOW_GOAL="Settle invoices asynchronously"

# The notes of this machine's user are written `by: kyle`.
export USER=kyle

mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-22.json"
ORIGINAL_HOME=$(readlink /tmp/h)
scenario_exit() {
  local rc=$?
  set +e
  ln -sfn "$ORIGINAL_HOME" /tmp/h
  cp "$RUN/config-backup/settings-22.json" "$SETTINGS_FILE"
  (exit "$rc")
  cleanup
}
trap scenario_exit EXIT

# --- Input -----------------------------------------------------------------------------------

wkeys() { act keys ctrl+c w "$@"; }

# Keys whose effect may leave the screen as it is.
kk() {
  keys "$@"
  wait_for_settled
}

choose() {
  act type_text "$1"
  act keys Return
}

palette() {
  act keys ctrl+shift+p
  choose "$1"
}

# Clicks a point of the window, as a fraction (numerator over denominator) of its width and height.
click_at() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH * $1 / $2)) $((HEIGHT * $3 / $4)) click 1
  wait_for_settled
}

focus_editor() { click_at 1 5 1 3; }

# The middle of the window is the diff of the Review tab.
focus_diff() { click_at 1 2 1 2; }

launch_drawn() {
  launch "$@"
  wait_for_window
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

# quit_any [noclick]: quits; with no argument a click first gives the workspace the keys (it lands on a file row of the Review tab).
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

toml() {
  python3 -I -c 'import sys, tomllib; d = tomllib.load(open(sys.argv[1], "rb")); print(eval(sys.argv[2]))' "$1" "$2"
}

toml_is() { [ -f "$1" ] && [ "$(toml "$1" "$2" 2>/dev/null)" = "$3" ]; }

wait_toml() { poll 15 "$1: $2 == $3" toml_is "$1" "$2" "$3"; }

# Writes the dump of the active Review tab to $REVIEW_STATE and keeps a copy named after <$1>.
review_dump() {
  rm -f "$REVIEW_STATE"
  keys ctrl+c r j
  poll 10 "the review state dump" file_has "$REVIEW_STATE" || return 1
  cp "$REVIEW_STATE" "$RUN/review-dump-$1.txt"
}

dump_matches() { review_dump "$1" && grep -qE -- "$2" "$REVIEW_STATE"; }

# wait_dump <name> <regex> [seconds]: dumps again until a line matches.
wait_dump() { poll "${3:-30}" "the review dump $1 to match $2" dump_matches "$1" "$2"; }

# moved_from <name> <field> <old value>: the dump has a `<field>: ` line whose value is not <old value>.
moved_from() {
  review_dump "$1" || return 1
  local now
  now=$(sed -n "s/^$2: //p" "$REVIEW_STATE")
  [ -n "$now" ] && [ "$now" != "$3" ]
}

# wait_moved <name> <field> <old value>: dumps again until <field> has a value other than <old value>;
# the check after it fails with the dump when it never does.
wait_moved() { poll 30 "the review dump $1 to move $2 off $3" moved_from "$1" "$2" "$3" || true; }

# dump_has <regex> <what>: the last dump has a line matching <regex>.
dump_has() { grep -qE -- "$1" "$REVIEW_STATE" || fail "the review dump has no '$1' ($2): $(cat "$REVIEW_STATE")"; }

dump_lacks() { ! grep -qE -- "$1" "$REVIEW_STATE" || fail "the review dump has '$1' ($2): $(cat "$REVIEW_STATE")"; }

# The number of lines of the fake gh's log that start with <$1>.
log_count() {
  local n
  n=$(grep -c "^$1 " "$FAKE_GH_DIR/fake-gh.log" 2>/dev/null || true)
  echo "${n:-0}"
}

log_count_is() { [ "$(log_count "$1")" = "$2" ]; }

task_toml() { grep -l 'Review acme/billing#418' $(find "$HOME/.bongos/projects" -name task.toml -not -path '*/.git/*' 2>/dev/null) 2>/dev/null | head -n1; }

# The directory of the files of the review of #418 (notes.md, summary.md, pr.md ...).
pr_dir() { echo "$(dirname "$(task_toml)")/review/acme/billing/418"; }

# --- The world --------------------------------------------------------------------------------

# A commit of the source repository.
src() { git -C "$WORK_CLONE" -c user.name=mara -c user.email=mara@example.invalid "$@"; }

# build_source: the bare repository of acme/billing and the clone that is the project's repository.
build_source() {
  rm -rf "$WORK_CLONE" "$FAKE_GH_SRC" "$REPO"
  mkdir -p "$WORK_CLONE" "$FAKE_GH_SRC/acme" "$(dirname "$REPO")"
  git init -q -b main "$WORK_CLONE"
  local main_dir="$WORK_CLONE/billing/src/main/kotlin/com/acme/billing"
  mkdir -p "$main_dir" "$WORK_CLONE/billing/src/test/kotlin/com/acme/billing" "$WORK_CLONE/db"
  printf '# billing\n' >"$WORK_CLONE/README.md"
  cat >"$main_dir/InvoiceRounding.kt" <<'KT'
package com.acme.billing

import java.math.RoundingMode

/**
 * Rounding rules for invoices.
 *
 * Every amount is a Money value in cents.
 */
object InvoiceRounding {
    const val SCALE = 2

    /** The total of an invoice. */
    fun total(lines: List<Line>): Money {
        val sum = lines.fold(Money.ZERO) { acc, l -> acc + l.amount }
        return sum.round(RoundingMode.HALF_UP)
    }

    fun tax(lines: List<Line>): Money = lines.fold(Money.ZERO) { acc, l -> acc + l.tax }

    fun discount(lines: List<Line>): Money = lines.fold(Money.ZERO) { acc, l -> acc + l.discount }

    fun due(lines: List<Line>): Money = total(lines) - discount(lines)
}
KT
  cat >"$main_dir/InvoiceTotals.kt" <<'KT'
package com.acme.billing

/** The totals printed at the bottom of an invoice. */
class InvoiceTotals(private val lines: List<Line>) {
    fun subtotal(): Money =
        lines.fold(Money.ZERO) { acc, l -> acc + l.amount }

    fun taxTotal(): Money =
        lines.fold(Money.ZERO) { acc, l -> acc + l.tax }

    // the grand total is the subtotal plus tax
    fun grandTotal(): Money = subtotal() + taxTotal()

    fun lineCount(): Int = lines.size

    fun isEmpty(): Boolean = lines.isEmpty()
}
KT
  cp "$FLOW_FIXTURE/SettlementFlow.kt" "$main_dir/SettlementFlow.kt"
  src add -A
  src commit -q -m "start billing"

  # #412: invoice-rounding-1 rounds each line.
  src checkout -q -b invoice-rounding-1
  cat >"$main_dir/Money.kt" <<'KT'
package com.acme.billing

import java.math.RoundingMode

@JvmInline
value class Money(val cents: Long) {
    operator fun plus(other: Money) = Money(cents + other.cents)

    operator fun minus(other: Money) = Money(cents - other.cents)

    fun round(mode: RoundingMode): Money = this

    fun roundLine(): Money = round(RoundingMode.HALF_UP)

    companion object {
        val ZERO = Money(0)
    }
}
KT
  sed -i 's/acc + l.amount }/acc + l.amount.roundLine() }/' "$main_dir/InvoiceTotals.kt"
  src add -A
  src commit -q -m "round each invoice line"

  # #418: invoice-rounding-2 rounds the total half-even.
  src checkout -q -b invoice-rounding-2
  sed -i 's|^        return sum.round(RoundingMode.HALF_UP)|        // spec 4.2: invoice totals round half-even\n        return sum.round(RoundingMode.HALF_EVEN)|' "$main_dir/InvoiceRounding.kt"
  sed -i 's|^    fun grandTotal(): Money = subtotal() + taxTotal()|    fun grandTotal(): Money = InvoiceRounding.total(lines) + taxTotal()|' "$main_dir/InvoiceTotals.kt"
  sed -i 's|^    fun isEmpty(): Boolean = lines.isEmpty()|    fun isEmpty(): Boolean = lines.isEmpty()\n\n    fun roundedTax(): Money = InvoiceRounding.tax(lines)\n\n    fun roundedDiscount(): Money = InvoiceRounding.discount(lines)|' "$main_dir/InvoiceTotals.kt"
  cat >"$WORK_CLONE/billing/src/test/kotlin/com/acme/billing/InvoiceTotalsTest.kt" <<'KT'
package com.acme.billing

import kotlin.test.Test
import kotlin.test.assertEquals

class InvoiceTotalsTest {
    private fun line(cents: Long) = Line(amount = Money(cents), tax = Money.ZERO, discount = Money.ZERO)

    @Test
    fun emptyInvoiceIsZero() {
        assertEquals(Money.ZERO, InvoiceTotals(emptyList()).grandTotal())
    }

    @Test
    fun halfEvenRoundsDownOnTies() {
        val totals = InvoiceTotals(listOf(line(1005)))
        assertEquals(Money(1000), totals.grandTotal())
    }

    @Test
    fun halfEvenRoundsUpOnOddTies() {
        val totals = InvoiceTotals(listOf(line(1015)))
        assertEquals(Money(1020), totals.grandTotal())
    }

    @Test
    fun linesAreCounted() {
        val totals = InvoiceTotals(listOf(line(1), line(2), line(3)))
        assertEquals(3, totals.lineCount())
    }
}
KT
  printf -- '-- invoice totals round half-even\nALTER TABLE invoice\n  ADD COLUMN rounding_mode TEXT NOT NULL\n  DEFAULT '"'"'HALF_EVEN'"'"';\n' >"$WORK_CLONE/$MIGRATION"
  awk 'BEGIN { print "{"; for (i = 1; i <= 410; i++) printf "  \"column_%d\": \"text\",\n", i; print "  \"version\": 12"; print "}" }' >"$WORK_CLONE/$GENERATED"
  src add -A
  src commit -q -m "round invoice totals half-even"

  # #421 (a draft above #418) and #405 (on main), which the picker lists.
  src checkout -q -b invoice-rounding-3
  printf '// prints the rounding mode in the footer\n' >>"$main_dir/InvoiceTotals.kt"
  src add -A
  src commit -q -m "show the rounding mode"
  src checkout -q -b tax-rounding main
  printf '// tax rounds per line for EU invoices\n' >>"$main_dir/InvoiceRounding.kt"
  src add -A
  src commit -q -m "round tax per line"
  git init -q -b main --bare "$FAKE_GH_SRC/acme/billing.git"
  git -C "$FAKE_GH_SRC/acme/billing.git" config uploadpack.allowFilter true
  git -C "$FAKE_GH_SRC/acme/billing.git" config uploadpack.allowAnySHA1InWant true
  ln -s billing.git "$FAKE_GH_SRC/acme/billing"
  src push -q "$FAKE_GH_SRC/acme/billing.git" main invoice-rounding-1 invoice-rounding-2
  src push -q "$FAKE_GH_SRC/acme/billing.git" invoice-rounding-3 tax-rounding
  src push -q "$FAKE_GH_SRC/acme/billing.git" invoice-rounding-1:refs/pull/412/head invoice-rounding-2:refs/pull/418/head invoice-rounding-3:refs/pull/421/head tax-rounding:refs/pull/405/head
  # The project's repository names the remote by a path that ends in acme/billing, as GitHub's does.
  git clone -q "$FAKE_GH_SRC/acme/billing" "$REPO"
}

# The head of #418 in the remote, in full.
head_418() { git --git-dir "$FAKE_GH_SRC/acme/billing.git" rev-parse refs/pull/418/head; }

# The project Billing, with the clone as its repository.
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

# `task: new review` with the URL of #418; waits until the Review tab answers and closes the start dialog.
tab_up() {
  review_dump tab-up && grep -q '^pr: ' "$REVIEW_STATE"
}

open_review() {
  act keys ctrl+c w r
  act type_text "$URL_418"
  keys Return
  poll 120 "the Review tab of #418" tab_up
  keys ctrl+g
  wait_for_settled
}

# --- The world of this scenario ------------------------------------------------------------

# The wrapper the settings name as the Claude CLI: the headless runs of the workflows are played by
# fixtures/fake-claude-diagram; everything else is the fake Claude of the chat tests.
write_wrapper() {
  cat >"$BIN_DIR/claude" <<SH
#!/bin/sh
FAKE_CLI_LOG='$WORLD/fake-cli.log'
FAKE_CLI_INPUT='$WORLD/fake-claude-input.txt'
export FAKE_CLI_LOG FAKE_CLI_INPUT
case "\$1" in
  --version)
    echo "2.1.322 (Claude Code)"
    ;;
  --help | -h)
    cat <<'HELP'
Usage: claude [options] [command] [prompt]

Options:
  -h, --help                            Display help for command
  -v, --version                         Output the version number
  -c, --continue                        Continue the most recent conversation
  -r, --resume [value]                  Resume a conversation by session ID
  --session-id <uuid>                   Use a specific session ID
  --fork-session                        Create a new session ID when resuming
  -n, --name <name>                     Set a display name for the session
  --append-system-prompt <prompt>       Append a system prompt
  --plugin-dir <path>                   Load plugins from a directory
  --settings <file-or-json>             Load additional settings
  --allowedTools, --allowed-tools <tools...>
  --disallowedTools, --disallowed-tools <tools...>
  --json-schema <schema>                JSON Schema for structured output
  --max-budget-usd <amount>             Maximum dollar amount to spend
  --model <model>                       Model for the current session
  --output-format <format>              Output format
  --permission-mode <mode>              Permission mode to use for the session
  --permission-prompts <target>         Who answers permission prompts
  -p, --print                           Print response and exit
  --verbose                             Override verbose mode setting

Commands:
  mcp                                   Configure and manage MCP servers
  auth                                  Manage authentication
HELP
    ;;
  mcp)
    exec '$FLOW_FIXTURES/fake-claude-headless' "\$@"
    ;;
  -p)
    DIAGRAM_WORLD='$WORLD'
    CLAUDE_SUCCESS='$FLOW_FIXTURES/claude-success.jsonl'
    export DIAGRAM_WORLD CLAUDE_SUCCESS
    exec '$FIXTURE_FAKE_CLAUDE'
    ;;
  *)
    exec '$CHAT_FIXTURES/fake-claude' "\$@"
    ;;
esac
SH
  chmod +x "$BIN_DIR/claude"
}

# write_settings <gh command>
write_settings() {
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
  "review": { "gh_command": "$1", "generated_patterns": ["*.generated.json"] },
  "work": {
    "repositories": [
      { "name": "billing", "path": "$REPO", "deployments": true, "merge_is_ship": true, "branch_template": "{slug}" }
    ]
  }
}
JSON
}

# fresh_home <name>: a new throwaway home (no workspace, no tasks, no review state) with the base flow's
# global settings. /tmp/h is the HOME of this shell and of the app.
fresh_home() {
  local home="$RUN/$1"
  rm -rf "$home"
  mkdir -p "$home/$BONGOS_CONFIG_PATH"
  cp "$CONFIG_DIR/global_settings.json" "$home/$BONGOS_CONFIG_PATH/"
  # `review: dump state` and `diagram: dump state` have no default key: this home's user keymap gives them one.
  printf '[{ "context": "Workspace", "bindings": { "ctrl-c r j": "review::DumpState", "ctrl-c d j": "diagram::DumpState" } }]\n' >"$home/$BONGOS_CONFIG_PATH/keymap.json"
  ln -sfn "$home" /tmp/h
}

# make_world <dir>: the source repository, the project's clone, the wrapper and the git config of $HOME.
make_world() {
  WORLD=$1
  FAKE_GH_DIR=$WORLD
  FAKE_GH_SRC=$WORLD/review-src
  WORK_CLONE=$WORLD/src-work
  REPO=$WORLD/repos/billing
  BIN_DIR=$WORLD/bin
  export FAKE_GH_DIR FAKE_GH_SRC
  mkdir -p "$BIN_DIR"
  : >"$FAKE_GH_DIR/fake-gh.log"
  rm -f "$FAKE_GH_DIR/fake-gh-state.json" "$FAKE_GH_DIR/logged-out" "$FAKE_GH_DIR/offline"
  printf 'all\n' >"$WORLD/flow-variant"
  build_source
  write_wrapper
  cat >"$HOME/.gitconfig" <<GIT
[user]
	name = kyle
	email = kyle@example.invalid
[url "$FAKE_GH_SRC/"]
	insteadOf = https://github.com/
GIT
}

# --- Reading the diagram dump -----------------------------------------------------------------

DUMP_LAST="$RUN/diagram-dump-last.json"

# Writes the dump of the diagram in view to $DIAGRAM_STATE and keeps a copy named after <$1>.
ddump() {
  rm -f "$DIAGRAM_STATE"
  keys ctrl+c d j
  poll 10 "the diagram state dump" file_has "$DIAGRAM_STATE" || return 1
  cp "$DIAGRAM_STATE" "$RUN/diagram-dump-$1.json"
  cp "$DIAGRAM_STATE" "$DUMP_LAST"
}

# dval <python expression>: prints the expression over the last dump: `d` (all), `v` (the view), `f`
# (focus mode, None outside it), `bx` (the boxes by id).
dval() {
  python3 -I -c '
import json, sys
d = json.load(open(sys.argv[1]))
v = d.get("view") or {}
f = d.get("focus")
bx = {b["id"]: b for b in v.get("box_list", [])}
print(eval(sys.argv[2]))' "$DUMP_LAST" "$1"
}

dump_ok() {
  ddump "$1" && python3 -I -c '
import json, sys
d = json.load(open(sys.argv[1]))
v = d.get("view") or {}
f = d.get("focus")
bx = {b["id"]: b for b in v.get("box_list", [])}
sys.exit(0 if eval(sys.argv[2]) else 1)' "$DUMP_LAST" "$2" 2>/dev/null
}

# wait_d <name> <python expression> [seconds]: dumps again until the expression holds.
wait_d() { poll "${3:-30}" "the diagram dump $1 to satisfy $2" dump_ok "$1" "$2"; }

# dumps once and fails with the dump when the expression does not hold.
check_d() {
  ddump "$1" || fail "no diagram dump ($1)"
  dump_ok "$1" "$2" || fail "the diagram dump $1 does not satisfy $2: $(cat "$DUMP_LAST")"
}

# box_xy <id>: the screen point of the middle of the box in the last dump, as two integers.
box_xy() { dval "' '.join(str(round(c)) for c in (bx['$1']['screen']['x'], bx['$1']['screen']['y']))"; }

click_xy() {
  xdo mousemove --window "$WIN" "$1" "$2" click 1
  wait_for_settled
}

# tab_to <id>: Tab until the box is the selected one.
tab_to() {
  local i
  for i in 1 2 3 4 5 6 7; do
    ddump tabto || return 1
    [ "$(dval "v.get('selected')")" = "$1" ] && return 0
    act keys Tab
  done
  return 1
}

reopen_flow() {
  act keys ctrl+c d o
  act type_text "Settlement"
  act keys Return
  wait_d reopened "len(bx) > 0 and v['slug'] == '$FLOW_SLUG'" 30
}

# tab_closed <slug>: no tab shows the diagram <slug>. The dump names the diagram tab in view or of
# the active diagram; with no diagram open at all it writes nothing ("No diagram is open").
tab_closed() {
  rm -f "$DIAGRAM_STATE"
  keys ctrl+c d j
  poll 5 "a diagram state dump" file_has "$DIAGRAM_STATE" 2>/dev/null || return 0
  cp "$DIAGRAM_STATE" "$DUMP_LAST"
  [ "$(dval "(d.get('view') or {}).get('slug')")" != "$1" ]
}

# The directory of the task whose goal is <$1>.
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

focus_task() {
  wkeys f
  act type_text zzz
  act keys BackSpace BackSpace BackSpace
  choose "$1"
  focus_editor
}

# ---------------------------------------------------------------------------------------------
step "Setup: the world, the fake gh, the fake Claude, the project Billing and a task with a code root"
fresh_home home-diagram
make_world "$RUN"
write_settings "$FIXTURE_GH"
launch_drawn "$REPO"
focus_editor
create_project
wkeys shift+n
choose billing
choose "$FLOW_GOAL"
poll 15 "the task '$FLOW_GOAL'" task_exists "$FLOW_GOAL"
FLOW_TASK_DIR=$(task_dir_of "$FLOW_GOAL")
wkeys s
choose Settle
poll 15 "the worktree line in $FLOW_TASK_DIR/task.toml" worktree_of "$FLOW_TASK_DIR" >/dev/null
FLOW_TREE=$(worktree_of "$FLOW_TASK_DIR")
poll 15 "the worktree $FLOW_TREE" test -d "$FLOW_TREE"
# HOME is a symlink here (/tmp/h): the task file names the worktree through it, the editor names
# the file by its real path, and C-c d g takes them for the same place.
[ "$FLOW_TREE" != "$(realpath "$FLOW_TREE")" ] || say "smoke: the worktree path has no link in it here"
focus_task Settle
act keys ctrl+x ctrl+f
act type_text "SettlementFlow.kt"
keys Return
wait_for_title 'SettlementFlow\.kt'
wait_for_settled
say "smoke: the world is built; the task is $FLOW_TASK_DIR"
shot diagram-task-focused
frame_has_ui diagram-task-focused

# ---------------------------------------------------------------------------------------------
step "Diagram 1: a selected function and C-c d g open a canvas with five boxes whose bindings are ok"
act keys alt+g g
act type_text 14
act keys Return
SELECT=()
for _ in $(seq 31); do SELECT+=(shift+Down); done
act keys "${SELECT[@]}"
shot diagram-selection
act keys ctrl+c d g
shot diagram-generate-started
wait_d generated "v.get('boxes') == 5 and len(bx) == 5" 120
shot diagram-opened
wait_d bound "all(b['live'] == 'ok' for b in bx.values())" 30
check_d bound "all(b['path'] == '$FLOW' for b in bx.values())"
ls "$FLOW_TASK_DIR/diagrams"/*.canvas >/dev/null || fail "no canvas file under $FLOW_TASK_DIR/diagrams"
FLOW_SLUG=$(dval "v['slug']")
say "smoke: the diagram $FLOW_SLUG has five boxes, all bound and ok: $(dval "', '.join(sorted(bx))")"

# ---------------------------------------------------------------------------------------------
step "Diagram 2: Tab, +, RET (focus mode), n with a note, ] and Esc"
declare -A VISITED=()
for _ in 1 2 3 4 5; do
  act keys Tab
  ddump tab
  VISITED[$(dval "v['selected']")]=1
done
[ "${#VISITED[@]}" = 5 ] || fail "Tab visited ${#VISITED[@]} boxes, not five: ${!VISITED[*]}"
say "smoke: Tab visited ${!VISITED[*]}"
act keys Tab
ddump first
NOTE_BOX=$(dval "v['selected']")
say "smoke: the first box is $NOTE_BOX"
# `+` and `-` on a group: a small diagram whose group starts collapsed (made here, not checked in).
python3 -I - "$FLOW_TASK_DIR/diagrams/grouped-steps.canvas" <<'PY'
import json
import sys

def box(id, x, y, parent=None, collapsed=None):
    meta = {"kind": "step"}
    if parent:
        meta["parent"] = parent
    if collapsed is not None:
        meta["collapsed"] = collapsed
    return {"id": id, "type": "text", "x": x, "y": y, "width": 200, "height": 80,
            "text": "# " + id, "bongos": meta}

json.dump({"nodes": [box("outer", 0, 0, collapsed=True), box("inner-a", 20, 120, "outer"),
                     box("inner-b", 260, 120, "outer")],
           "edges": [{"id": "e1", "fromNode": "inner-a", "toNode": "inner-b"}],
           "bongos": {"version": 1, "title": "Grouped steps", "kind": "review"}},
          open(sys.argv[1], "w"))
PY
act keys ctrl+c d o
act type_text "Grouped steps"
act keys Return
wait_d grouped "v['slug'] == 'grouped-steps' and 'outer' in bx" 30
tab_to outer || fail "Tab did not reach the group outer: $(cat "$DUMP_LAST")"
check_d groupshut "bx['outer']['collapsed'] == True"
act keys plus
wait_d groupopen "bx['outer']['collapsed'] == False and 'inner-a' in bx and bx['inner-a']['visible']" 30
act keys minus
wait_d groupshut2 "bx['outer']['collapsed'] == True" 30
say "smoke: + expanded the group outer and - collapsed it again"
act keys q
poll 15 "the diagram tab grouped-steps to close" tab_closed grouped-steps
reopen_flow
check_d backtoflow "v['selected'] == '$NOTE_BOX'"
act keys Return
wait_d focus "f is not None and f['code_pane'] and f['note_pane'] and f['box'] == '$NOTE_BOX'" 60
wait_d focus "f['code_rows'] == [[bx['$NOTE_BOX']['start_line'], bx['$NOTE_BOX']['end_line']]]" 30
check_d focus "f['code_path'].endswith('$FLOW') and f['note_placeholder'] and d['keyboard']['canvas']"
shot diagram-focus
# The canvas keeps the keys after RET: `n` writes the note and shows it in the note pane, which
# takes the keys.
NOTE_PATH="notes/$FLOW_SLUG/$NOTE_BOX.md"
act keys n
poll 15 "the note file $NOTE_PATH" test -f "$FLOW_TASK_DIR/$NOTE_PATH" || { ddump nfailed; fail "n wrote no note $NOTE_PATH: $(cat "$DUMP_LAST")"; }
wait_d focusnote "f['note_path'] == '$NOTE_PATH' and not f['note_placeholder'] and not d['keyboard']['canvas']" 30
shot diagram-focus-note
NOTE_TEXT="the settle loop awaits each step in order"
act type_text "$NOTE_TEXT"
act keys ctrl+x ctrl+s
assert_file "$FLOW_TASK_DIR/$NOTE_PATH" "$NOTE_TEXT"
wait_d noted "bx['$NOTE_BOX']['notes'] == 1 and bx['$NOTE_BOX']['note'] == '$NOTE_PATH' and '$NOTE_TEXT' in f['note_text']" 30
say "smoke: n put the note $NOTE_PATH in the note pane; it holds the text and the box links to it"
# C-c d o on the open diagram gives the canvas the keys back.
reopen_flow
act keys bracketright
wait_d next "f['box'] != '$NOTE_BOX' and f['code_rows'] != [[bx['$NOTE_BOX']['start_line'], bx['$NOTE_BOX']['end_line']]] and (f['note_placeholder'] or f['note_path'] != '$NOTE_PATH')" 30
check_d next "f['code_pane'] and f['note_pane'] and v['selected'] == f['box']"
shot diagram-focus-next
act keys bracketleft
wait_d back "f['box'] == '$NOTE_BOX' and f['note_path'] == '$NOTE_PATH' and '$NOTE_TEXT' in f['note_text']" 30
shot diagram-focus-back
act keys Escape
wait_d exited "f is None" 30
shot diagram-focus-exited

# ---------------------------------------------------------------------------------------------
step "Diagram 3: a dragged box keeps its nudge, the zoom and the pan after q and a reopen; L keeps the nudge"
act keys 0
wait_d fitted "bx['load']['screen']['x'] > 0" 30
DRAG_X0=$(dval "bx['load']['x']")
read -r PX PY < <(box_xy load)
xdo mousemove --window "$WIN" "$PX" "$PY" mousedown 1 mousemove_relative 12 8 mousemove_relative 12 8 mousemove_relative 12 8 mousemove_relative 12 8 mouseup 1
wait_for_settled
wait_d dragged "abs(bx['load']['x'] - $DRAG_X0) > 5 and bx['load']['pinned']" 30
NUDGED_X=$(dval "bx['load']['x']")
shot diagram-dragged
ddump beforezoom
ZOOM0=$(dval "v['zoom']")
act keys ctrl+equal ctrl+equal
wait_d zoomed "abs(v['zoom'] - $ZOOM0) > 1e-6" 15
ZOOM=$(dval "v['zoom']")
PAN0=$(dval "(v['pan']['x'], v['pan']['y'])")
act keys ctrl+f ctrl+f ctrl+n
wait_d panned "(v['pan']['x'], v['pan']['y']) != $PAN0 and abs(v['zoom'] - $ZOOM) < 1e-6" 15
PAN=$(dval "(v['pan']['x'], v['pan']['y'])")
say "smoke: load nudged from $DRAG_X0 to $NUDGED_X; C-= zoomed $ZOOM0 to $ZOOM, C-f C-n panned $PAN0 to $PAN"
poll 20 "the nudge on disk" sh -c 'python3 -I -c "
import json, sys
n = {x[\"id\"]: x for x in json.load(open(sys.argv[1]))[\"nodes\"]}
sys.exit(0 if abs(float(n[\"load\"][\"x\"]) - float(sys.argv[2])) < 1 else 1)" "$1" "$2"' _ "$FLOW_TASK_DIR/diagrams/$FLOW_SLUG.canvas" "$NUDGED_X"
act keys q
poll 15 "the diagram tab $FLOW_SLUG to close" tab_closed "$FLOW_SLUG"
reopen_flow
check_d reopened "abs(bx['load']['x'] - $NUDGED_X) < 0.5 and abs(v['zoom'] - $ZOOM) < 1e-6 and (v['pan']['x'], v['pan']['y']) == $PAN"
shot diagram-reopened
act keys L
wait_for_settled
check_d layout "abs(bx['load']['x'] - $NUDGED_X) < 0.5 and bx['load']['pinned']"
say "smoke: q and a reopen kept the nudge, the zoom and the pan; L kept the nudge"

# ---------------------------------------------------------------------------------------------
step "Diagram 4: an edit above the ranges moves the boxes, b accepts one, its note keeps its text"
act keys ctrl+x ctrl+f
act type_text "SettlementFlow.kt"
keys Return
wait_for_title 'SettlementFlow\.kt'
act keys ctrl+Home
act type_text "// edited above the ranges"
act keys Return
act keys ctrl+x ctrl+s
wait_d moved "bx['$NOTE_BOX']['live'] == 'moved' and bx['$NOTE_BOX']['moved_to'][0] == bx['$NOTE_BOX']['start_line'] + 1" 60
OLD_START=$(dval "bx['$NOTE_BOX']['start_line']")
shot diagram-moved
reopen_flow
shot diagram-moved-canvas
tab_to "$NOTE_BOX" || fail "Tab did not reach $NOTE_BOX"
act keys b
wait_d accepted "bx['$NOTE_BOX']['live'] == 'ok' and bx['$NOTE_BOX']['start_line'] > $OLD_START" 30
check_d accepted "bx['$NOTE_BOX']['notes'] == 1"
grep -q "$NOTE_TEXT" "$FLOW_TASK_DIR/$NOTE_PATH" || fail "the note lost its text after b: $(cat "$FLOW_TASK_DIR/$NOTE_PATH")"
say "smoke: the boxes read moved after the edit; b accepted $NOTE_BOX and its note still says: $NOTE_TEXT"

# ---------------------------------------------------------------------------------------------
step "Diagram 5: C-c d G keeps the notes; the dropped box's note is Unattached in the dump and on disk"
tab_to notify || fail "Tab did not reach notify"
act keys n
DROPPED_PATH="notes/$FLOW_SLUG/notify.md"
poll 30 "the note file $DROPPED_PATH" test -f "$FLOW_TASK_DIR/$DROPPED_PATH"
act type_text "notify is dropped by the next draft"
act keys ctrl+x ctrl+s
assert_file "$FLOW_TASK_DIR/$DROPPED_PATH" "notify is dropped"
act keys ctrl+x k
reopen_flow
printf 'fewer\n' >"$WORLD/flow-variant"
# A run completes an open todo of the task, and the first generation used the one the task had.
wkeys d a
choose Settle
choose "Draw the settlement flow again"
poll 15 "a second todo in the task" sh -c '[ "$(grep -c "^\[\[todos\]\]" "$1")" -ge 2 ]' _ "$FLOW_TASK_DIR/task.toml"
act keys ctrl+c d shift+g
shot diagram-regenerate-started
wait_d regenerated "len(bx) == 4 and 'notify' not in bx" 120
wait_d unattached "any(p.endswith('/notify.md') for p in v['unattached'])" 30
check_d unattached "bx['$NOTE_BOX']['notes'] == 1"
check_d pinkept "bx['load']['pinned'] and abs(bx['load']['x'] - $NUDGED_X) < 0.5"
[ -f "$FLOW_TASK_DIR/$DROPPED_PATH" ] || fail "the note of the dropped box is gone from disk"
grep -q "notify is dropped" "$FLOW_TASK_DIR/$DROPPED_PATH" || fail "the dropped box's note lost its text"
grep -q "$NOTE_TEXT" "$FLOW_TASK_DIR/$NOTE_PATH" || fail "the kept note lost its text"
shot diagram-regenerated
say "smoke: the regenerated diagram has four boxes; $NOTE_BOX keeps its note and load its pin; $DROPPED_PATH is Unattached and on disk"

# ---------------------------------------------------------------------------------------------
step "Search: C-s opens the prompt in the DiagramSearch context; typing, C-s, C-r, RET and C-g"
check_d beforesearch "True"
BEFORE_SEARCH=$(dval "v.get('selected')")
act keys ctrl+s
# Each box's line of the search has its kind once (the note of settle names the file again,
# so a search for the file would find a second match in the same box).
act type_text "function"
shot diagram-search
wait_d typed "v['search'] is not None and v['search']['string'] == 'function' and not v['search']['failing'] and v['search']['current_box'] is not None" 30
FIRST_HIT=$(dval "v['search']['current_box']")
check_d typed "v['selected'] == '$FIRST_HIT'"
act keys alt+r
wait_d regexp "v['search']['regexp']" 15
act keys alt+r
wait_d plain "not v['search']['regexp']" 15
act keys ctrl+s
wait_d next "v['search']['current_box'] not in (None, '$FIRST_HIT') and v['selected'] == v['search']['current_box']" 15
act keys ctrl+r
wait_d previous "v['search']['current_box'] == '$FIRST_HIT'" 15
say "smoke: M-r switched to a regexp search and back; C-s went to the next box and C-r back"
act type_text "zzz"
wait_d failing "v['search']['failing']" 30
act keys BackSpace BackSpace BackSpace
wait_d recovered "not v['search']['failing']" 30
act keys Return
wait_d accepted "v['search'] is None and v['selected'] == '$FIRST_HIT'" 30
act keys ctrl+s
act type_text "load"
wait_d second "v['search'] is not None and v['search']['current_box'] == 'load'" 30
act keys ctrl+g
wait_d cancelled "v['search'] is None and v['selected'] == '$FIRST_HIT'" 30
say "smoke: the search typed, failed and recovered, RET kept $FIRST_HIT and C-g put the selection back"

# ---------------------------------------------------------------------------------------------
step "Minimap: m shows it and paints it; m hides it"
act keys m
wait_d minimap "v['minimap']['shown'] and v['minimap']['painted_width'] > 0 and v['minimap']['painted_height'] > 0" 30
shot diagram-minimap
act keys m
wait_d minimap_off "not v['minimap']['shown']" 30
say "smoke: the minimap painted $(dval "v['minimap']['painted_width']") x $(dval "v['minimap']['painted_height']") and hides again"
# The review part has one diagram tab only: close this one.
act keys q
wait_for_settled

# ---------------------------------------------------------------------------------------------
# make_pr_draft: the draft the fake Claude writes for #418: boxes bound to the first hunk of two
# files of the pull request (as `git diff` shows them) and to code of main.
make_pr_draft() {
  python3 -I - "$WORK_CLONE" "$WORLD/pr-draft.json" "$ROUNDING" "$TOTALS" "$TOTALS_TEST" <<'PY'
import json
import re
import subprocess
import sys

clone, out, rounding, totals, tests = sys.argv[1:6]


def first_hunk(path):
    diff = subprocess.run(
        ["git", "-C", clone, "diff", "-U3", "invoice-rounding-1", "invoice-rounding-2", "--", path],
        check=True, capture_output=True, text=True).stdout
    match = re.search(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@", diff, re.M)
    start, length = int(match.group(1)), int(match.group(2) or 1)
    return {"path": path, "side": "RIGHT", "new_start": start, "new_len": length}


draft = {
    "schema": "bongos-diagram-draft/1",
    "title": "Invoice rounding structure",
    "boxes": [
        {"id": "rounding-total", "title": "InvoiceRounding.total", "kind": "function",
         "hunks": [first_hunk(rounding)],
         "code": {"path": rounding, "start_line": 21, "end_line": 24, "symbol": "total"}},
        {"id": "totals-grand", "title": "InvoiceTotals.grandTotal", "kind": "function",
         "hunks": [first_hunk(totals)],
         "code": {"path": totals, "start_line": 11, "end_line": 12, "symbol": "grandTotal"}},
        {"id": "half-even-tests", "title": "Half-even tests", "kind": "class",
         "hunks": [first_hunk(tests)]},
    ],
    "edges": [
        {"from": "totals-grand", "to": "rounding-total", "label": "rounds with", "style": "call"},
        {"from": "half-even-tests", "to": "totals-grand", "label": "checks", "style": "call"},
    ],
}
json.dump(draft, open(out, "w"), indent=2)
PY
}

step "Review 6a: explain and diagram PR (row 4) on #418: the diagram chip is in the strip"
make_pr_draft
open_review
act keys ctrl+c r w
shot review-start-dialog
keys 4
wait_for_settled
act keys Return
wait_dump explained '^artifact: pr-explanation.md' 240
wait_dump diagram_chip '^artifact: .*diagram' 240
dump_has '^artifact: [^:]*diagram( stale)?( locked)?:' "the diagram chip"
shot review-diagram-chip
REVIEW_TASK_DIR=$(dirname "$(task_toml)")
ls "$REVIEW_TASK_DIR/diagrams"/*.canvas >/dev/null || fail "no diagram file in $REVIEW_TASK_DIR/diagrams"
say "smoke: the strip has: $(grep '^artifact: ' "$REVIEW_STATE" | tr '\n' ';')"

# ---------------------------------------------------------------------------------------------
step "Review 6b: a click on a box shows the diff chip; C-c r m then a click opens code; the mode survives a relaunch"
act keys ctrl+c d l
act type_text "Invoice rounding"
act keys Return
wait_d prdiagram "len(bx) == 3 and v['slug'] == 'pr-structure'" 60
act keys 0
wait_d prfit "all(b['screen']['x'] > 0 for b in bx.values())" 30
read -r PX PY < <(box_xy rounding-total)
click_xy "$PX" "$PY"
wait_dump chip '^node chip: from diagram: ' 30
shot review-diff-chip
say "smoke: the click showed: $(grep '^node chip: ' "$REVIEW_STATE")"
kk ctrl+c r m
shot review-click-mode
act keys ctrl+c d l
act type_text "Invoice rounding"
act keys Return
wait_d code "v.get('click_mode') == 'code'" 30
act keys 0
wait_d prfit2 "all(b['screen']['x'] > 0 for b in bx.values())" 30
read -r PX PY < <(box_xy rounding-total)
click_xy "$PX" "$PY"
wait_for_title 'InvoiceRounding\.kt'
shot review-code-opened
say "smoke: in code mode the click opened InvoiceRounding.kt"
quit_any noclick
launch_drawn
wait_d restoredmode "v.get('click_mode') == 'code'" 60
shot review-mode-restored
say "smoke: after the relaunch the click mode is still code"

# ---------------------------------------------------------------------------------------------
step "Review 7: the head of #418 moves; the diagram reads stale"
src checkout -q invoice-rounding-2
sed -i 's|^    fun tax(lines: List<Line>): Money = lines|    // tax rounds per line, never on the total\n    fun tax(lines: List<Line>): Money = lines|' "$WORK_CLONE/$ROUNDING"
src add -A
src commit -q -m "explain how tax rounds"
src push -q -f "$FAKE_GH_SRC/acme/billing.git" invoice-rounding-2 invoice-rounding-2:refs/pull/418/head
# The code the click opened is the active tab after the relaunch: bring the diagram back, then show
# the Review tab with a click on a box in diff mode (C-c r m twice goes code, ask, diff); the dump
# right after the click reads the chip of the Review tab the click made active.
act keys ctrl+c d l
act type_text "Invoice rounding"
act keys Return
wait_d prback "v['slug'] == 'pr-structure' and v['viewport']['width'] > 0" 30
kk ctrl+c r m
kk ctrl+c r m
wait_d diffmode "v.get('click_mode') == 'diff'" 30
act keys 0
wait_d prfit3 "all(b['screen']['x'] > 0 for b in bx.values())" 30
read -r PX PY < <(box_xy rounding-total)
click_xy "$PX" "$PY"
wait_dump chip2 '^node chip: from diagram: ' 30
kk ctrl+c r g
wait_dump moved '^banner: The head moved from ' 60
wait_dump moved '^artifact: [^:]*diagram stale' 60
shot review-head-moved
act keys ctrl+c d l
act type_text "Invoice rounding"
act keys Return
wait_d stalebox "any(b['live'] == 'stale' for b in bx.values())" 60
shot review-diagram-stale
say "smoke: after the head moved the diagram chip is stale and the boxes read: $(dval "[(b['id'], b['live']) for b in bx.values()]")"

# ---------------------------------------------------------------------------------------------
step "Review 8: C-c d h keeps the diagram from a new review chat's context"
new_chat_context() {
  local before after
  before=$(find "$DATA_DIR/chats" -name context.md 2>/dev/null | sort)
  act keys ctrl+c r h
  choose claude
  poll 60 "a new context.md" sh -c '[ "$(find "$1/chats" -name context.md | wc -l)" -gt "$2" ]' _ "$DATA_DIR" "$(echo "$before" | grep -c .)"
  after=$(find "$DATA_DIR/chats" -name context.md | sort)
  comm -13 <(echo "$before") <(echo "$after") | head -n1
}
# The Review tab must be the active tab for C-c r h: click a box in diff mode again.
review_tab_up() {
  act keys 0
  wait_d prfit4 "all(b['screen']['x'] > 0 for b in bx.values())" 30
  read -r PX PY < <(box_xy totals-grand)
  click_xy "$PX" "$PY"
  wait_dump chip3 '^node chip: from diagram: ' 30
}
review_tab_up
SHARED_CONTEXT=$(new_chat_context)
[ -n "$SHARED_CONTEXT" ] || fail "no context.md for the first review chat"
grep -q 'pr-structure' "$SHARED_CONTEXT" || fail "the context.md of a chat before C-c d h does not name the diagram: $(cat "$SHARED_CONTEXT")"
# The new chat's terminal has the keys: a click on the Review tab gives them back to the workspace.
focus_editor
act keys ctrl+c d l
act type_text "Invoice rounding"
act keys Return
wait_d prdiagram2 "v['slug'] == 'pr-structure'" 30
act keys ctrl+c d h
wait_for_settled
shot review-diagram-human-only
poll 20 "the diagram human-only in a manifest" sh -c 'grep -rqs "human-only" "$1" --include=artifacts.toml' _ "$REVIEW_TASK_DIR"
review_tab_up
HIDDEN_CONTEXT=$(new_chat_context)
[ -n "$HIDDEN_CONTEXT" ] || fail "no context.md for the second review chat"
# Nothing of the diagram is left: not the canvas, not the draft the workflow wrote (diagram-draft-pr-structure.json).
if grep -q 'pr-structure' "$HIDDEN_CONTEXT"; then fail "the context.md of a chat after C-c d h names the diagram or its draft: $(cat "$HIDDEN_CONTEXT")"; fi
shot review-chat-without-diagram
say "smoke: the chat before C-c d h had the diagram in its context.md; the one after has neither it nor its draft"

# ---------------------------------------------------------------------------------------------
step "Large diagram: 500 boxes open, 0 fits them and keys pan them"
# Made here, never checked in: a grid of 25 by 20 boxes, each joined to the next of its row (the
# diagram the paint tests build).
python3 -I - "$REVIEW_TASK_DIR/diagrams/big-grid.canvas" <<'PY'
import json
import sys

kinds = ["class", "function", "step", "queue", "external"]
nodes, edges = [], []
for row in range(20):
    for column in range(25):
        n = row * 25 + column
        nodes.append({"id": "n%d" % n, "type": "text", "x": column * 220, "y": row * 120,
                      "width": 160, "height": 60, "text": "# Box n%d\nmore" % n,
                      "bongos": {"kind": kinds[n % 5]}})
        if column > 0:
            edges.append({"id": "e%d" % n, "fromNode": "n%d" % (n - 1), "toNode": "n%d" % n})
json.dump({"nodes": nodes, "edges": edges,
           "bongos": {"version": 1, "title": "Five hundred boxes", "kind": "review"}},
          open(sys.argv[1], "w"))
PY
act keys ctrl+c d o
act type_text "Five hundred"
act keys Return
wait_d big "v['slug'] == 'big-grid' and v['all_boxes'] == 500 and v['boxes'] == 500" 60
shot diagram-500-opened
act keys 0
wait_d fit500 "v['zoom'] < 0.5 and v['viewport']['width'] > 0" 30
shot diagram-500-fit
check_d fit500 "v['boxes'] == 500 and v['edges'] == 480"
FIT_PAN=$(dval "(v['pan']['x'], v['pan']['y'])")
act keys ctrl+f ctrl+f ctrl+f ctrl+n ctrl+n
wait_d panned "(v['pan']['x'], v['pan']['y']) != $FIT_PAN" 30
shot diagram-500-panned
say "smoke: the 500-box diagram opened, 0 fitted it (zoom $(dval "v['zoom']")) and the pan keys moved it from $FIT_PAN to $(dval "(v['pan']['x'], v['pan']['y'])")"
quit_any
