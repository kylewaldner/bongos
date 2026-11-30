# Scenario for feature 29-rich-markdown. Sourced by script/bongos/smoke after the base flow (the app
# is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY,
# the proxy and the helpers of lib.sh.
#
# Emacs is the default base keymap, so the scenario drops the base flow's VSCode pin from
# global_settings.json, as 06 does, and sets a huge avy_timeout so Return shows the labels at once.
# The live view is on by default. notes.md holds a heading, bold, a link, bullets, tasks, a table, a
# code block, a local PNG and a scratch line; table-live.md and table-source.md hold one table each.
# Every check of the text reads a saved file; what the live view draws is read from screenshots.
#   1. notes.md opens in the live view (markdown-live.png, the PNG shows below its link). C-f onto the
#      bold word reveals its asterisks and nothing else (markdown-reveal-bold.png). An avy jump to a
#      word inside the link text (markdown-avy-link.png) and a mouse click on the heading
#      (markdown-click-heading.png) each reveal that element's markup and no other.
#   2. C-k kills the scratch line, then the heading line; C-y at the end yanks the heading and M-y
#      swaps it for the scratch line. The saved file lacks the heading and nothing else.
#   3. A rectangle over two table rows is killed and yanked in the live view of table-live.md; the same
#      edit in the source mode of table-source.md (C-c M v) gives the same bytes.
#   4. C-c M v shows notes.md as source (markdown-source.png) and C-c M v goes back. C-c M p swaps the
#      third bullet with the second, and C-/ puts it back. C-c M x checks the first task.
#   5. prompts.txt opens as plain text (markdown-plain.png) and the live view commands leave it alone.
# The scenario leaves the app quit and restores global_settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 29-rich-markdown skipped under BONGOS_STOCK=1: the stock run has no markdown live view"
  return 0
fi

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
GLOBAL_FILE="$CONFIG_DIR/global_settings.json"
PROJECT="$RUN/project"
NOTES="$PROJECT/notes.md"
TABLE_LIVE="$PROJECT/table-live.md"
TABLE_SOURCE="$PROJECT/table-source.md"
PROMPTS="$PROJECT/prompts.txt"

command -v import >/dev/null || { echo "bongos: ImageMagick is not installed; the scenario needs it" >&2; exit 1; }

fail() {
  echo "bongos: $*" >&2
  exit 1
}

# lines <line>...: the text of a file with these lines, each ending in a newline.
lines() { printf '%s\n' "$@"; }

# file_is <path> <line>...: the file holds exactly these lines.
file_is() {
  local path=$1
  shift
  [ "$(cat "$path")" = "$(lines "$@")" ]
}

# save_and_expect <path> <line>...: saves the active file and waits for it to hold the lines.
save_and_expect() {
  local path=$1
  shift
  keys ctrl+x ctrl+s
  poll 30 "$(basename "$path") to hold the expected text" file_is "$path" "$@" ||
    fail "$path is $(od -c "$path" | head -n12)"
  # Let the save finish in the app (the file event and the clean state) before the next key.
  sleep 1
}

# open_file <name> <title pattern>: C-x C-f opens a file of the project.
open_file() {
  act keys ctrl+x ctrl+f
  type_text "$1"
  sleep 1
  keys Return
  wait_for_title "$2"
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

# shot_named <name>: a screenshot, reported on the terminal.
shot_named() {
  shot "$1"
  frame_has_ui "$1" || fail "$1.png is blank"
  say "smoke: screenshot $RUN/$1.png"
}

# The fixture text. FIRST_TASK_LINE and the others are named for the edits the scenario makes.
HEADING='# Project notes'
PARAGRAPH='Some **bold** words and a [see zebraquux docs](https://example.com) here.'
SCRATCH='scratch'
notes_before=(
  "$HEADING" ''
  "$PARAGRAPH" ''
  '- alpha' '- beta' '- gamma' ''
  '- [ ] first task' '- [x] second task' ''
  '| item | qty |' '|---|---|' '| apple | 3 |' '| pears | 5 |' '| plums | 7 |' ''
  '```text' 'code here' '```' ''
  '![logo](logo.png)' ''
  "$SCRATCH"
)
# After step 2: the heading line is gone and the rest is as it was.
notes_no_heading=("${notes_before[@]:1}")
# After C-c M p on the third bullet: it swapped with the second.
notes_moved=("${notes_no_heading[@]}")
notes_moved[4]='- gamma'
notes_moved[5]='- beta'
# After C-c M x on the first task.
notes_checked=("${notes_no_heading[@]}")
notes_checked[7]='- [x] first task'
table_before=(
  '| item | qty |' '|---|---|' '| apple | 3 |' '| pears | 5 |' '| plums | 7 |' '' 'end'
)
# The rectangle over the apple and pears rows, killed and yanked at the end of the file.
table_after=(
  '| item | qty |' '|---|---|' '' '' '| plums | 7 |' '' 'end' '| apple | 3 |' '| pears | 5 |'
)
prompts_text=('# not a heading' 'not **bold**, not [a link](x)')

# ---------------------------------------------------------------------------------------------
step "Rich markdown: live view, reveal at point, kill ring, rectangles, block keys, plain text"
mkdir -p "$RUN/config-backup"
cp "$GLOBAL_FILE" "$RUN/config-backup/global-29.json"
# A huge avy_timeout keeps the char timer from firing on a slow machine; Return labels at once.
grep -v '"base_keymap"' "$RUN/config-backup/global-29.json" |
  sed '0,/{/s//{ "emacs": { "avy_timeout": 60000 },/' >"$GLOBAL_FILE"

lines "${notes_before[@]}" >"$NOTES"
lines "${table_before[@]}" >"$TABLE_LIVE"
lines "${table_before[@]}" >"$TABLE_SOURCE"
lines "${prompts_text[@]}" >"$PROMPTS"
# A 160 x 40 PNG: a diagonal gradient, so a drawn image is easy to tell from a blank frame.
python3 -I -c '
import struct, sys, zlib
w, h = 160, 40
rows = b"".join(b"\0" + b"".join(bytes(((x * 255) // w, (y * 255) // h, 160)) for x in range(w)) for y in range(h))
def chunk(kind, data):
    body = kind + data
    return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))
png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b"")
open(sys.argv[1], "wb").write(png)
' "$PROJECT/logo.png"

launch
wait_for_window
wait_for_title 'Main\.kt'
poll 60 "a rendered frame" ui_rendered
wait_for_settled
# The base flow left two panes; one pane gives notes.md the whole width.
act keys ctrl+x 1

# 1. The live view, reveal at point, avy and a click.
open_file notes.md 'notes\.md'
keys ctrl+Home
# Let the background parse, the image size and the layers land.
sleep 3
wait_for_settled
shot_named markdown-live

# C-f onto the bold word: five characters take point to the edge of the strong element.
keys ctrl+n ctrl+n ctrl+a
for _ in 1 2 3 4 5; do keys ctrl+f; done
sleep 1
shot_named markdown-reveal-bold

# An avy jump to the word inside the link text.
act keys alt+semicolon
act keys z e b r a q u u x Return
act keys a
sleep 1
shot_named markdown-avy-link

# A click on the heading.
xdo mousemove 120 158 click 1
sleep 1
shot_named markdown-click-heading

# 2. Kill the scratch line, then the heading line; yank at the end and swap with M-y.
keys ctrl+End ctrl+p ctrl+a
sleep 0.3
keys ctrl+k
sleep 0.5
keys ctrl+Home
sleep 0.5
keys ctrl+k
sleep 0.5
keys ctrl+End
sleep 0.3
keys ctrl+y
sleep 0.5
keys alt+y
sleep 0.5
save_and_expect "$NOTES" "${notes_no_heading[@]}"

# 3. A rectangle over two table rows, killed and yanked in the live view and in the source mode.
rectangle() {
  keys ctrl+Home
  sleep 0.5
  keys ctrl+n ctrl+n ctrl+a
  keys ctrl+space
  keys ctrl+n ctrl+e
  sleep 0.5
  keys ctrl+x r k
  sleep 0.5
  keys ctrl+End
  sleep 0.5
  keys ctrl+x r y
  sleep 0.5
}
open_file table-live.md 'table-live\.md'
sleep 2
rectangle
save_and_expect "$TABLE_LIVE" "${table_after[@]}"
open_file table-source.md 'table-source\.md'
sleep 2
act keys ctrl+c M v
rectangle
save_and_expect "$TABLE_SOURCE" "${table_after[@]}"
cmp -s "$TABLE_LIVE" "$TABLE_SOURCE" || fail "the live and source rectangle edits differ"

# 4. The mode toggle, a block move with its undo, and a checkbox.
open_file notes.md 'notes\.md'
sleep 2
keys ctrl+Home
sleep 0.5
act keys ctrl+c M v
sleep 1
shot_named markdown-source
act keys ctrl+c M v
sleep 1
save_and_expect "$NOTES" "${notes_no_heading[@]}"

keys ctrl+Home ctrl+n ctrl+n ctrl+n ctrl+n ctrl+n
sleep 0.5
keys ctrl+c M p
sleep 0.5
save_and_expect "$NOTES" "${notes_moved[@]}"
keys ctrl+slash
sleep 0.5
save_and_expect "$NOTES" "${notes_no_heading[@]}"

keys ctrl+Home ctrl+n ctrl+n ctrl+n ctrl+n ctrl+n ctrl+n ctrl+n
sleep 0.5
keys ctrl+c M x
sleep 0.5
save_and_expect "$NOTES" "${notes_checked[@]}"

# 5. A plain text file stays plain: no markup is hidden, and its text is not changed by the saves.
open_file prompts.txt 'prompts\.txt'
sleep 1
shot_named markdown-plain
keys ctrl+c M x
sleep 0.5
save_and_expect "$PROMPTS" "${prompts_text[@]}"

sleep 2
quit_app
cp "$RUN/config-backup/global-29.json" "$GLOBAL_FILE"
rm -f "$NOTES" "$TABLE_LIVE" "$TABLE_SOURCE" "$PROMPTS" "$PROJECT/logo.png"
