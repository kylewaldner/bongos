# Scenario for feature 19-review-surface. Sourced by script/bongos/smoke after the base flow (the app
# is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY,
# the proxy and the helpers of lib.sh. Debug builds only: it reads the Review tab through `review:
# dump state` (`C-c r j` from the user keymap of the scenario's home, <logs>/review-state.txt).
#
# The world: a throwaway HOME whose git config sends https://github.com/ to a local directory, a
# bare repository there with acme/billing (main, invoice-rounding-1 and invoice-rounding-2, and the
# refs/pull/412/head and refs/pull/418/head of the two stacked pull requests), a clone of it as the
# repository of the project "Billing", `review.gh_command` set to script/bongos/fixtures/fake-gh
# (canned JSON for #412, #418, #421 and #405; every write is logged to fake-gh.log), and
# `chats.agents.claude.command` naming a wrapper that plays the fake Claude of the chat tests and
# writes pr-explanation.md for the "explain PR" workflow. No request leaves the machine.
#   1. `C-c w r`, the URL of #418: a review task exists, the tab opens; the dump says "against
#      invoice-rounding-1", "stacked on #412" and lists only #418's five files; `C-c r t` shows the
#      cumulative diff, labelled "(cumulative)" with #412's file too; `C-c r t` again goes back.
#   2. `C-c r w`, key 1, RET: the explain workflow runs on the fake agent; pr-explanation.md is a chip
#      of the strip and listed by `chat: show artifacts`.
#   3. `N`, `P`, `n`, `]`, `[` move; `C-c r a`, text, `C-c C-c` writes one note `by: kyle` to notes.md; a note
#      appended to notes.md from the shell shows in the dump as `by: agent`.
#   4. `artifact: hide` on notes.md: the context.md of a new review chat (`C-c r h`) lists pr.md and
#      not notes.md.
#   5. `s` on the note, `y`: fake-gh.log has one comment and the note reads posted; `C-c r r` on a
#      thread, text, `n`: nothing logged; `C-c r X`, `y`: one resolve.
#   6. The fake's head of #418 and the ref of the remote move: `C-c r g` shows the head-moved banner,
#      the changed file and the explanation stale.
#   7. `C-c r S`, Approve, `C-c C-c`, `y`: one review is logged, its body holds the note whose line is
#      not in the diff as path:line, summary.md does not.
#   8. fake-gh logged out or offline: `C-c r g` shows the banner; `review.gh_command` naming a missing
#      file shows the install fix; `C-c r a` still writes a note.
#   9. Quit and relaunch: the Review tab, its pull request, file and layout are back and the proxy log
#      has no github.com request.
#  10. A fresh home, a fresh world and the pull request's own notes (seeded the way an agent writes
#      them): the eight design captures at 1440 x 900, `design-review-tab`, `design-submit-dialog`,
#      `design-start-dialog` and `design-pr-picker`, dark and then light, as $RUN/design-<name>-<tone>.png.
# Not covered: the window focus refresh (the harness has no second window to move the focus to).
# The scenario leaves the app quit, restores settings.json and never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 19-review-surface skipped under BONGOS_STOCK=1: the stock run has no review mode"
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
FIXTURE_GH="$BONGOS_ROOT/script/bongos/fixtures/fake-gh"
CHAT_FIXTURES="$BONGOS_ROOT/crates/bongos_chat/test-fixtures"
FLOW_FIXTURES="$BONGOS_ROOT/crates/bongos_workflow/test-fixtures"
URL_418="https://github.com/acme/billing/pull/418"
ROUNDING=billing/src/main/kotlin/com/acme/billing/InvoiceRounding.kt
TOTALS=billing/src/main/kotlin/com/acme/billing/InvoiceTotals.kt
MONEY=billing/src/main/kotlin/com/acme/billing/Money.kt
TOTALS_TEST=billing/src/test/kotlin/com/acme/billing/InvoiceTotalsTest.kt
MIGRATION=db/V12__rounding.sql
GENERATED=schema.generated.json

# The notes of this machine's user are written `by: kyle`.
export USER=kyle

mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-19.json"
ORIGINAL_HOME=$(readlink /tmp/h)
scenario_exit() {
  local rc=$?
  set +e
  ln -sfn "$ORIGINAL_HOME" /tmp/h
  cp "$RUN/config-backup/settings-19.json" "$SETTINGS_FILE"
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
  launch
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

# The wrapper the settings name as the Claude CLI: the headless runs of the workflows write the
# explanation the "explain PR" workflow asks for; everything else is the fake Claude of the chat tests.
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
    cat >/dev/null
    printf '# What this change does\n\nRounds invoice totals half-even, as the spec asks.\n\n# Where to look first\n\nInvoiceRounding.kt, line 17.\n' >pr-explanation.md
    sed -e 's/{"mode":"one-shot","why":"trivial"}/{"explanation":"pr-explanation.md"}/g' \
        -e 's/{\\\\"mode\\\\":\\\\"one-shot\\\\",\\\\"why\\\\":\\\\"trivial\\\\"}/{\\\\"explanation\\\\":\\\\"pr-explanation.md\\\\"}/g' \
        '$FLOW_FIXTURES/claude-success.jsonl'
    ;;
  *)
    exec '$CHAT_FIXTURES/fake-claude' "\$@"
    ;;
esac
SH
  chmod +x "$BIN_DIR/claude"
}

# write_settings <mode> <gh command>
write_settings() {
  cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "project_repository": { "enabled": false },
  "theme": { "mode": "$1", "light": "The Inner Light", "dark": "True Dark" },
  "chats": {
    "enabled": true,
    "channels": false,
    "agents": { "claude": { "command": "$BIN_DIR/claude" } }
  },
  "review": { "gh_command": "$2", "generated_patterns": ["*.generated.json"] },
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
  # `review: dump state` has no default key: this home's user keymap gives it one.
  printf '[{ "context": "Workspace", "bindings": { "ctrl-c r j": "review::DumpState" } }]\n' >"$home/$BONGOS_CONFIG_PATH/keymap.json"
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

# Runs the "explain PR" row (key 1) of the start dialog; waits for the chip of the strip.
run_explain() {
  act keys ctrl+c r w
  shot review-start-dialog
  keys 1
  wait_for_settled
  act keys Return
  wait_dump explained '^artifact: pr-explanation.md' 180
}

# Hides notes.md from the agents: `artifact: hide`, the task, the file.
hide_notes_md() {
  palette "artifact: hide"
  choose "review acme"
  choose "notes.md"
}

# ---------------------------------------------------------------------------------------------
step "Setup: the world, the fake gh, the fake Claude, the project Billing"
PROXY_LINES_BEFORE=$(wc -l <"$RUN/proxy.log")
fresh_home home-review
make_world "$RUN"
write_settings dark "$FIXTURE_GH"
launch_drawn
focus_editor
create_project
say "smoke: the world is built; head of #418 is $(head_418)"

# ---------------------------------------------------------------------------------------------
step "Review 1: C-c w r makes the task and opens the tab on #418, stacked on #412, with only its files"
open_review
shot review-opened
TASK_TOML=$(task_toml)
[ -n "$TASK_TOML" ] || fail "no review task was made: $(find "$HOME/.bongos/projects" -name task.toml)"
wait_dump opened '^files: 5$'
dump_has '^top bar number: #418$' "the pull request"
dump_has '^top bar base: against invoice-rounding-1$' "the base"
dump_has '^top bar stacked on: #412$' "the parent"
dump_has "^file: $ROUNDING " "the changed file"
dump_lacks "^file: $MONEY " "a file of #412"
say "smoke: #418 against invoice-rounding-1 (stacked on #412): $(grep -c '^file: ' "$REVIEW_STATE") files, none of #412's"
act keys ctrl+c r t
wait_dump cumulative '^top bar base: against main \(cumulative\)$'
wait_dump cumulative '^file: .*Money.kt '
dump_has '^files: 6$' "the cumulative list"
shot review-cumulative
act keys ctrl+c r t
wait_dump stacked '^top bar base: against invoice-rounding-1$'
wait_dump stacked '^files: 5$'
say "smoke: C-c r t (diff against trunk) shows the cumulative list labelled (against main (cumulative), 6 files) and back"

# ---------------------------------------------------------------------------------------------
step "Review 2: the explain workflow on the fake agent writes pr-explanation.md into the strip and chat: show artifacts"
run_explain
shot review-explained
palette "chat: show artifacts"
shot review-artifacts
keys Escape
wait_for_settled
poll 20 "pr-explanation.md in an artifact manifest" sh -c 'grep -rqs "pr-explanation.md" "$1" --include=artifacts.toml' _ "$(dirname "$TASK_TOML")"
say "smoke: pr-explanation.md is a chip of the strip, in the manifest and in $RUN/review-artifacts.png"

# ---------------------------------------------------------------------------------------------
step "Review 3: n, N, P, ] and [ move; C-c r a writes one note by kyle; a shell append is a note by agent"
click_at 100 1280 187 800
wait_dump nav0 '^selected file: '
# A code line near the top of the diff: the middle may be a thread card, which does not take N and P.
click_at 15 32 8 25
review_dump nav0
FIRST_FILE=$(sed -n 's/^selected file: //p' "$REVIEW_STATE")
[ -n "$FIRST_FILE" ] || fail "no file is selected: $(cat "$REVIEW_STATE")"
act keys shift+n
# The moves load the file they move into and land a moment later: dump until the line changes.
wait_moved nextfile 'selected file' "$FIRST_FILE"
SECOND_FILE=$(sed -n 's/^selected file: //p' "$REVIEW_STATE")
[ "$SECOND_FILE" != "$FIRST_FILE" ] || fail "N did not move to the next file (still $FIRST_FILE): $(cat "$REVIEW_STATE")"
act keys shift+p
wait_dump prevfile "^selected file: $FIRST_FILE\$"
keys bracketright
wait_dump thread1 '^current thread: '
THREAD_ONE=$(sed -n 's/^current thread: //p' "$REVIEW_STATE")
keys bracketright
wait_moved thread2 'current thread' "$THREAD_ONE"
THREAD_TWO=$(sed -n 's/^current thread: //p' "$REVIEW_STATE")
[ "$THREAD_TWO" != "$THREAD_ONE" ] || fail "] did not move to the next thread (still $THREAD_ONE): $(cat "$REVIEW_STATE")"
keys bracketleft
wait_dump threadback "^current thread: $THREAD_ONE\$"
keys n
wait_dump hunk '^cursor: '
say "smoke: N moves $FIRST_FILE to $SECOND_FILE and P back; ] reaches $THREAD_ONE then $THREAD_TWO and [ goes back; n moves the cursor to $(sed -n 's/^cursor: //p' "$REVIEW_STATE")"
act keys ctrl+c r a
shot review-note-editor
act type_text "tax lines still round per line"
act keys ctrl+c ctrl+c
NOTES_MD="$(pr_dir)/notes.md"
poll 20 "the note in notes.md" file_has "$NOTES_MD" 'by: kyle'
[ "$(grep -c '^## ' "$NOTES_MD")" = 1 ] || fail "notes.md does not hold exactly one note: $(cat "$NOTES_MD")"
wait_dump note1 '^note: .* by: kyle state: draft'
dump_has '^notes: 1$' "one note"
say "smoke: notes.md holds one note by kyle"
HEAD_418=$(head_418)
printf '\n## Half-even needs a test for 0.125\nfile: %s:17, new, %s\nby: agent\n\nThe test file has no case for 0.125.\n' "$ROUNDING" "$HEAD_418" >>"$NOTES_MD"
wait_dump note2 '^note: .* by: agent'
dump_has '^notes: 2$' "two notes"
say "smoke: an append to notes.md from the shell is a note by agent in the dump"

# ---------------------------------------------------------------------------------------------
step "Review 4: artifact: hide on notes.md keeps it out of the context.md of a new review chat"
hide_notes_md
poll 20 "notes.md human-only in a manifest" sh -c 'grep -rqs "human-only" "$1" --include=artifacts.toml' _ "$(dirname "$TASK_TOML")"
wait_dump locked '^artifact: notes.md .*locked'
focus_diff
act keys ctrl+c r h
choose claude
poll 60 "context.md of the review chat" sh -c 'find "$1/chats" -name context.md 2>/dev/null | grep -q .' _ "$DATA_DIR"
CONTEXT=$(find "$DATA_DIR/chats" -name context.md | head -n1)
assert_file "$CONTEXT" 'pr\.md'
if grep -q 'notes\.md' "$CONTEXT"; then fail "context.md names the hidden notes.md: $(cat "$CONTEXT")"; fi
shot review-chat
say "smoke: the review chat's context.md lists pr.md and not notes.md"
# The chat sits in the right dock: close the dock and go back to the Review tab (the second tab).
palette "workspace: close all docks"
click_at 215 1280 47 800
wait_dump back '^pr: '

# ---------------------------------------------------------------------------------------------
step "Review 5: s posts the note after y (one comment), a reply declined logs nothing, C-c r X posts one resolve"
focus_diff
review_dump post0
NOTE_LINE=$(sed -n 's/^note: .*:\([0-9]*\) by: kyle .*/\1/p' "$REVIEW_STATE" | head -n1)
[ -n "$NOTE_LINE" ] || fail "no note by kyle to post: $(cat "$REVIEW_STATE")"
log_count_is comment 0 || fail "fake-gh logged a comment before any post: $(cat "$FAKE_GH_DIR/fake-gh.log")"
goto_note() {
  local i
  for i in 1 2 3 4; do
    kk ctrl+c r n
    poll 4 "the cursor at the note" dump_matches goto "^cursor: .*:$NOTE_LINE\$" 2>/dev/null && return 0
  done
  return 1
}
goto_note || fail "the cursor did not reach the note at line $NOTE_LINE: $(cat "$REVIEW_STATE")"
act keys s
shot review-post-asked
keys y
wait_for_settled
poll 30 "one comment in fake-gh.log" log_count_is comment 1
wait_dump posted '^note: .* by: kyle state: posted '
say "smoke: s then y logged one comment and the note reads posted: $(grep '^comment ' "$FAKE_GH_DIR/fake-gh.log")"
until_open_thread() {
  local i key
  for key in bracketleft bracketleft bracketleft bracketleft bracketright bracketright bracketright bracketright bracketright; do
    keys "$key"
    poll 4 "the open thread" dump_matches thread '^current thread: PRRT_open$' 2>/dev/null && return 0
  done
  return 1
}
until_open_thread || fail "[ and ] did not reach the open thread: $(cat "$REVIEW_STATE")"
act keys ctrl+c r r
act type_text "Thanks, checking tax now"
act keys ctrl+c ctrl+c
shot review-reply-asked
keys n
wait_for_settled
log_count_is reply 0 || fail "a declined reply was logged: $(cat "$FAKE_GH_DIR/fake-gh.log")"
keys ctrl+c ctrl+k
wait_for_settled
log_count_is reply 0 || fail "a reply was logged: $(cat "$FAKE_GH_DIR/fake-gh.log")"
# The cancelled reply leaves the focus off the diff and the post refreshes the threads: go back
# to a code line and to the open thread before resolving it.
resolve_open_thread() {
  click_at 15 32 8 25
  until_open_thread || return 1
  act keys ctrl+c r shift+x
  shot review-resolve-asked
  keys y
  wait_for_settled
  poll 20 "one resolve in fake-gh.log" log_count_is resolve 1
}
resolve_open_thread || resolve_open_thread || fail "C-c r X then y logged no resolve: $(cat "$FAKE_GH_DIR/fake-gh.log")"
log_count_is comment 1 || fail "the log holds other comments: $(cat "$FAKE_GH_DIR/fake-gh.log")"
say "smoke: a declined reply logged nothing; C-c r X then y logged $(grep '^resolve ' "$FAKE_GH_DIR/fake-gh.log")"

# ---------------------------------------------------------------------------------------------
step "Review 6: the head of #418 moves; C-c r g shows the banner, the changed file and the explanation stale"
src checkout -q invoice-rounding-2
sed -i 's|^    fun tax(lines: List<Line>): Money = lines|    // tax rounds per line, never on the total\n    fun tax(lines: List<Line>): Money = lines|' "$WORK_CLONE/$ROUNDING"
src add -A
src commit -q -m "explain how tax rounds"
src push -q -f "$FAKE_GH_SRC/acme/billing.git" invoice-rounding-2 invoice-rounding-2:refs/pull/418/head
MOVED_418=$(head_418)
[ "$MOVED_418" != "$HEAD_418" ] || fail "the head of #418 did not move"
focus_diff
kk ctrl+c r g
wait_dump moved '^banner: The head moved from ' 60
wait_dump moved "^file: $ROUNDING .* changed"
wait_dump moved '^artifact: pr-explanation.md .*stale'
wait_dump moved "^note: $ROUNDING:17 by: agent state: stale"
shot review-head-moved
say "smoke: after C-c r g the banner says: $(sed -n 's/^banner: //p' "$REVIEW_STATE" | head -n1); the explanation is stale"

# ---------------------------------------------------------------------------------------------
step "Review 7: C-c r S, Approve, a summary: one review is logged, the note whose line left the diff is in its body and not in summary.md"
act keys ctrl+c r shift+s
shot review-submit-open
# C-c C-v picks the next verdict: Comment, then Approve. The summary keeps the focus.
act keys ctrl+c ctrl+v
act type_text "Looks good to me"
shot review-submit-approve
act keys ctrl+c ctrl+c
shot review-submit-asked
keys y
wait_for_settled
poll 30 "one review in fake-gh.log" log_count_is review 1
REVIEW_LINE=$(grep '^review ' "$FAKE_GH_DIR/fake-gh.log")
case "$REVIEW_LINE" in "review 418 APPROVE "*) ;; *) fail "the review was not an approval: $REVIEW_LINE" ;; esac
case "$REVIEW_LINE" in *"$ROUNDING:17"*) ;; *) fail "the review body lacks the folded note's path:line: $REVIEW_LINE" ;; esac
if [ -f "$(pr_dir)/summary.md" ] && grep -q "$ROUNDING:17" "$(pr_dir)/summary.md"; then fail "summary.md holds the folded note: $(cat "$(pr_dir)/summary.md")"; fi
log_count_is comment 1 || fail "the review sent inline comments: $(cat "$FAKE_GH_DIR/fake-gh.log")"
say "smoke: one review logged without inline comments: $REVIEW_LINE"

# ---------------------------------------------------------------------------------------------
step "Review 8: logged out, offline and a missing gh show their banners; notes still save"
focus_diff
: >"$FAKE_GH_DIR/logged-out"
kk ctrl+c r g
wait_dump loggedout '^banner: The GitHub CLI is not logged in\. Run `gh auth login`'
shot review-logged-out
rm -f "$FAKE_GH_DIR/logged-out"
: >"$FAKE_GH_DIR/offline"
kk ctrl+c r g
wait_dump offline '^banner: GitHub is unreachable'
shot review-offline
rm -f "$FAKE_GH_DIR/offline"
kk ctrl+c r g
wait_dump recovered '^top bar number: #418$'
dump_lacks '^banner: GitHub is unreachable' "the offline banner after recovering"
write_settings dark "$RUN/no-such-gh"
wait_for_settled
kk ctrl+c r g
wait_dump missing '^banner: The GitHub CLI is not installed\. Install the GitHub CLI, then run `gh auth login`'
shot review-gh-missing
NOTES_BEFORE=$(grep -c '^## ' "$NOTES_MD")
focus_diff
act keys ctrl+c r a
act type_text "a note while gh is missing"
act keys ctrl+c ctrl+c
poll 20 "the note written while gh is missing" file_has "$NOTES_MD" 'a note while gh is missing'
[ "$(grep -c '^## ' "$NOTES_MD")" = $((NOTES_BEFORE + 1)) ] || fail "the note was not added: $(cat "$NOTES_MD")"
say "smoke: logged-out, offline and missing-gh banners shown; a note still saved with gh missing"
write_settings dark "$FIXTURE_GH"
wait_for_settled
kk ctrl+c r g
wait_dump back '^top bar number: #418$'

# ---------------------------------------------------------------------------------------------
step "Review 9: quit and relaunch restore the tab, the pull request, the file and the layout; no github.com request"
act keys ctrl+c r l
wait_dump layout '^layout: bottom$'
review_dump beforequit
SELECTED_BEFORE=$(sed -n 's/^selected file: //p' "$REVIEW_STATE")
quit_any noclick
launch_drawn
wait_dump restored '^pr: acme/billing#418$' 60
wait_dump restored "^selected file: $SELECTED_BEFORE\$" 30
dump_has '^layout: bottom$' "the layout after the relaunch"
shot review-restored
if grep -q 'github\.com' "$RUN/proxy.log"; then fail "the proxy saw a github.com request: $(grep 'github\.com' "$RUN/proxy.log")"; fi
say "smoke: relaunch restored the Review tab of #418, $SELECTED_BEFORE and the bottom layout; the proxy saw no github.com request"
act keys ctrl+c r l
quit_any

# ---------------------------------------------------------------------------------------------
# The design captures. A fresh home and a fresh world (fake-gh is the fixture again, the head has not
# moved, nothing is posted), a window of 1440 x 900, the pull request's own notes seeded the way an
# agent writes them, the explanation made by the explain workflow, notes.md hidden from the agents.

click_px() {
  xdo mousemove --window "$WIN" "$1" "$2" click 1
  wait_for_settled
}

# seed_design_notes <notes.md> <head>: three unposted notes as the design draws them.
seed_design_notes() {
  python3 -I - "$1" "$2" "$ROUNDING" "$TOTALS" "$TOTALS_TEST" <<'PY'
import sys

path, head, rounding, totals, tests = sys.argv[1:6]


def body_hash(body):
    value = 0xCBF29CE484222325
    for byte in body.replace("\r\n", "\n").strip().encode():
        value ^= byte
        value = (value * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return "%04x" % ((value ^ (value >> 16) ^ (value >> 32) ^ (value >> 48)) & 0xFFFF)


first = "tax is rounded per line, this change only covers the total"
text = "# Review notes: acme/billing#418\n"
text += "\n## %s\nfile: %s:17, new, %s\nid: n1 \u00b7 by: kyle \u00b7 state: draft\n" % (first, rounding, head)
text += "```snippet\n        return sum.round(RoundingMode.HALF_EVEN)\n```\n\n%s\n\n" % first
text += "### Verdict\nby: agent \u00b7 checked: %s\n" % body_hash(first)
text += "confirmed, tax rounds per line in InvoiceTotals.kt:41; not covered here.\n"
text += "\n## add a half-odd case for 0.125\nfile: %s:30, new, %s\nid: n2 \u00b7 by: kyle \u00b7 state: draft\n\n" % (tests, head)
text += "add a half-odd case for 0.125\n"
text += "\n## check half-even for tax lines\nfile: %s:41, old, %s\nid: n3 \u00b7 by: kyle \u00b7 state: draft\n\n" % (totals, head)
text += "check half-even for tax lines\n"
open(path, "w").write(text)
PY
}

# Opens #<$1> in the tab through the picker, so the picker has its title, branch and checks.
visit_pr() {
  act keys ctrl+c r p
  act type_text "$1"
  act keys Return
  wait_dump "visit-$1" "^pr: acme/billing#$1\$" 60
  wait_dump "visit-$1" "^top bar number: #$1\$" 60
}

# The four pull requests of the task, as a task of a stack has them: `task: clear result` (a result
# is never overwritten), then `task: set result` with the kind prs, the four URLs and no state.
give_task_four_prs() {
  palette "task: clear result"
  choose "Review acme/billing#418"
  palette "task: set result"
  choose "Review acme/billing#418"
  choose "prs"
  choose "https://github.com/acme/billing/pull/412 https://github.com/acme/billing/pull/418 https://github.com/acme/billing/pull/421 https://github.com/acme/billing/pull/405"
  act keys Return
  wait_for_settled
}

# True once the picker lists #<$1> and opens it; closes the picker and fails when it does not.
picker_takes() {
  act keys ctrl+c r p
  act type_text "$1"
  keys Return
  wait_for_settled
  if review_dump "picker-takes-$1" && grep -qE -- "^pr: acme/billing#$1\$" "$REVIEW_STATE"; then
    return 0
  fi
  keys ctrl+g
  wait_for_settled
  return 1
}

# The four captures of one theme: <$1> is "dark" or "light".
design_round() {
  local tone=$1
  focus_diff
  shot "design-review-tab-$tone"
  act keys ctrl+c r shift+s
  shot "design-submit-dialog-$tone"
  act keys ctrl+g
  act keys ctrl+c r w
  shot "design-start-dialog-$tone"
  act keys ctrl+g
  act keys ctrl+c r p
  shot "design-pr-picker-$tone"
  act keys ctrl+g
  for shot_name in review-tab submit-dialog start-dialog pr-picker; do
    frame_has_ui "design-$shot_name-$tone" || fail "design-$shot_name-$tone shows no UI"
    say "smoke: screenshot $RUN/design-$shot_name-$tone.png"
  done
}

step "Design 1: a fresh home and world, a window of 1440 x 900, #418 with its notes, threads and strip"
kill "$XVFB_PID" 2>/dev/null || true
wait "$XVFB_PID" 2>/dev/null || true
BONGOS_SCREEN=1440x900x24 start_display
fresh_home home-design
make_world "$RUN/design-world"
write_settings dark "$FIXTURE_GH"
launch_drawn
xdo windowsize --sync "$WIN" 1440 900 || true
xdo windowmove "$WIN" 0 0 || true
wait_for_settled
focus_editor
create_project
open_review
TASK_TOML=$(task_toml)
[ -n "$TASK_TOML" ] || fail "no review task in the design world"
HEAD_418=$(head_418)
seed_design_notes "$(pr_dir)/notes.md" "$HEAD_418"
wait_dump seeded '^notes: 3$'
run_explain
hide_notes_md
wait_dump locked '^artifact: notes.md .*locked'
# The workflow reads the task's one pull request: the task has four only once it has run.
give_task_four_prs
poll 60 "the app to pick up the four pull requests (the picker takes #412)" picker_takes 412
for number in 412 421 405 418; do
  visit_pr "$number"
done
palette "workspace: clear all notifications"
click_px 100 187
wait_dump designfile '^selected file: '
log_count_is comment 0 || fail "the design world posted a comment"
design_round dark

step "Design 2: the same window in the light theme"
write_settings light "$FIXTURE_GH"
wait_for_settled
design_round light
log_count_is comment 0 || fail "the design captures posted a comment: $(cat "$FAKE_GH_DIR/fake-gh.log")"
quit_any

# ---------------------------------------------------------------------------------------------
step "Privacy: no request to GitHub, and none beyond the two kinds every launch makes"
registry_host=$(sed -nE 's|^const REGISTRY_URL: &str = "https://([^/"]+)/.*|\1|p' \
  "$BONGOS_ROOT/crates/project/src/agent_registry_store.rs")
[ -n "$registry_host" ] || fail "no REGISTRY_URL host in crates/project/src/agent_registry_store.rs"
strays=$(tail -n +"$((PROXY_LINES_BEFORE + 1))" "$RUN/proxy.log" |
  awk -v registry="CONNECT $registry_host" 'NF && $0 != registry && $0 != "GET localhost"')
[ -z "$strays" ] || fail "the proxy got other requests during the scenario: $strays"

trap - EXIT
ln -sfn "$ORIGINAL_HOME" /tmp/h
cp "$RUN/config-backup/settings-19.json" "$SETTINGS_FILE"
trap cleanup EXIT
