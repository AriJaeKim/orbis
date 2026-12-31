# References

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](../../SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REFERENCE_VIEWS.md)

Home has Task list, Terminology and Working Rules cards (Alt+6, Alt+7, Alt+8).
Choose the authoritative folder containing work-queue.md, terminology.md and
working-rules.md. The selection lasts only for the current window. Alternatively
pass `--reference-dir DIR` to [app.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REFERENCE_VIEWS.md#L6). With no selection, exactly one
`.collab/ref` directory among the app's configured project folders is required.
Multiple candidates are ambiguous, not silently ranked. No personal path is bundled.

Opening a screen or using Refresh/F5 rereads its file in a worker. The full source,
source path, file modification time, SHA-256 revision and last read-attempt time
are shown. This is a snapshot, not a continuously synchronized or verified live
state. Read freshness is not evidence that the recorded decisions are still current.

Task list indexes Markdown bullets. Bold titles followed by a colon or hyphen
under a known status heading are recognized. Other bullets are unresolved.
Deeper subheadings retain that section; unrelated headings at the same or a
higher level end it. The index retains original LF-based source line numbering, with
CRLF displayed as LF. Lone CR, NEL and Unicode separators remain literal text;
the original source bytes and revision are preserved.
The displayed section is a source label, not a verified task state. Historical
updates, tables and unsupported forms remain in the full source; this is not a
complete task database. Select a row to open the Full source tab at its line, or
open that tab directly to inspect unsupported entries and later updates. The original
queue remains authoritative; this screen never resolves conflicting decisions.

Missing, unreadable, oversized (2 MiB), concurrently changing, malformed and empty
files have separate messages. Expected format is UTF-8 Markdown with a heading;
readable malformed content remains inspectable. Demo mode reads no local references.
Source text, links and command definitions are inert; these read-only
screens never write references, create tasks, run commands, open links, contact
agents or dispatch work. The [queue board](QUEUE_BOARD.md) and the Working Rules
editor below are the two places that write, each only on an explicit Save.

Task list also has a separate [local task drafts tab](TASK_PREPARATION.md).
Terminology editing and automatic two-way communication remain later work.
No installation or provider configuration is needed to test these screens.

Tests: `python -B -m unittest discover -s tests -p test_reference_views.py -v`.
Windows GUI: [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REFERENCE_VIEWS.md#L40).
Aggregate: `python -B -m unittest discover -s tests`.

## Find in the displayed source

Ctrl+F in Terminology, Working Rules, or Task list's Full source text opens a
small Find row. Type a literal single-line query, preserving leading or trailing
spaces. Enter/Next advances; Shift+Enter/Previous moves back. Search ignores case
using Tk's native rules, wraps at the ends, and includes overlapping matches.
The status says Match, Wrapped, No match, or Use a single line. Only the active
match is highlighted; no totals or background scans are performed. Each navigation
makes at most two bounded literal searches. Unsegmented content retains native Text.search;
segmented content uses the logical representation described below.

Find searches only text already displayed, not Entries, metadata, raw snapshots,
other files, or disk. Tk's implicit terminal newline is excluded. This is a scope
boundary, not a redaction guarantee: displayed reference content is not redacted.
Source selection and entry underlines remain available; the long-line guard below
explains display-only breaks and source-preserving Copy.

Editing the query clears the active match; an empty query clears the status.
Escape from the query or any Find button, or Close, dismisses Find and returns
focus to the source without navigating away. Ctrl+F is local to the source and
Find controls. Closing, leaving the screen or Full source tab, choosing a folder,
replacing the snapshot, errors, recovery, and destruction clear Find. An unchanged
available kind/path/revision retains it. Queries are never saved.

Focused synthetic Windows checks, without App or actual reference reads:
[Archived GUI test command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REFERENCE_VIEWS.md)
    python -I -B -X utf8 tests/test_reference_refresh.py -v

## Long-line display guard

LF-delimited lines longer than 4,096 Python Unicode code points receive display-only
LF between chunks of at most that length. Word wrapping remains enabled. No source
content is truncated, redacted, or reread. CRLF still displays as LF; lone CR, NEL,
U+2028 and U+2029 remain literal. Supplementary code points stay intact; combining
sequences can straddle an inserted break. Exact-length lines receive no extra LF,
including before a real LF. The snapshot and revision remain unchanged.

Only guarded content shows this notice outside the source:
"Long lines have display-only breaks. Copy preserves source line breaks. Find ignores
display-only breaks."
Entries retain original LF line numbers and navigate/underline all chunks of that
original line. Native visual selection includes displayed breaks. Copy on the source
widget (including Windows Ctrl+C and Ctrl+Insert) removes only inserted LF, retaining
real LF and all other selected characters. Selecting only an inserted LF copies empty
text. Ordinary content keeps native Copy and its original exportselection setting.
While guarded content is loaded, exportselection is disabled: Linux PRIMARY selection
and middle-click transfer are not provided for this representation. There is no
separate PRIMARY handler. Normal/empty/error replacement restores the original setting.

Find searches the logical text used to populate the read-only source, excluding only
inserted LF. Queries can span one or several chunks; real line breaks remain boundaries
and multiline queries remain rejected. The 2 MiB reader limit is unchanged. No hidden
Text widget, raw snapshot search, metadata search or additional source read is used.
Segmented content lazily caches Tcl-simple-lowercase logical text, preserving native
case semantics rather than applying Python casefold expansions. A non-length-preserving
Tcl result fails closed. Navigation uses at most two literal string searches, not a
match list. Endpoint mapping scans the bounded logical string and indexes only inserted
breaks (at most 511); it converts a prefix of at most 4,096 code points through the running
Tcl interpreter, avoiding assumptions about supplementary-character index units.
The active highlight may include visual breaks; faithful Copy still removes those LF.
An unchanged available kind/path/revision preserves the representation, selection, scroll and Find, including
the notice. Replacements rebuild them together. Hiding or changing tabs resets Find
but retains the loaded representation; choosing a folder retains it until replacement.
Readable malformed content receives the same guard.

Narrow tests (no App, live reference files, preferences or real clipboard writes):
    python -I -B -X utf8 tests/test_reference_display.py -v
    python -I -B -X utf8 tests/test_reference_refresh.py -v
[Archived GUI test command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REFERENCE_VIEWS.md)

Near-2-MiB segmentation is tested only in pure/inert tests in this lane. Native widget
fixtures are modest (4,097 to 12,000 characters); they verify bounded lines before
layout. These are not a hard timeout or universal responsiveness proof. Large native
line qualification and aggregate regression checks require a separate review lane.

## Working Rules: rendered view and editor

Working Rules opens on a Rules tab that shows working-rules.md as formatted
Markdown: headings, bold, italic, inline code, code blocks, lists, quotes, tables
and rules. It is display only. Links show their address and are never opened, and
nothing is executed. Full source still shows the exact text. Long lines get the same
4,096-character display bound. Inline styling is one left-to-right pass whose closer
searches only move forward, so a line full of openers that never close (a 2 MiB
line of `**`, `[` or backticks) costs time in proportion to its length. Block rules
(indents, headings, table rows and separators) are checked by
hand-written scans; quotes, list markers and rules use patterns with no ambiguous repeats, so they are linear too. A code fence
is three or more backticks or tildes; it closes only on a line of the same character,
at least as long, with nothing after it, so a four-backtick fence can hold a
three-backtick example.

Edit rules opens an Edit tab with the raw text. It is enabled only when the file read
cleanly, outside demo mode. Save uses the board's save rule: just before writing, the
file's SHA-256 is checked against the revision read when editing started, and the file
is replaced only if it still matches; the old bytes go to a timestamped backup first
(`working-rules-backups` next to the preferences file). This catches edits made since
you pressed Edit. It does not lock the file: a write that lands during the save itself,
or a program that rewrites the file in place, is not caught (see the queue board's
writer contract). Line endings (LF or CRLF) and a UTF-8 BOM are kept. Saved text needs
at least one heading. Saving unchanged text writes nothing.

Some files are refused rather than changed; edit them in a text editor:

- mixed line endings, which a save could normalize;
- a line longer than 4,096 characters, which the editor cannot show safely and must
  never cut. While editing, the same bound holds: typing, paste or a join (deleting a
  line break) that would make a longer line is refused before the editor changes, with
  a message, and nothing is cut or broken;
- a working-rules.md that is a symbolic link, because the save renames a new file into
  place and would replace the link instead of its target. This is checked at Edit and
  again in the save job.

If the file changed since editing started, either at Save or seen by a Refresh, Save
turns off and your text stays in the editor so you can copy it; Cancel reloads the
file. A read that started before your own save finished is ignored, so it cannot turn
Save off; the reread after the save decides. A Refresh that finishes while your save is
still out and sees different bytes waits for that save: if it wrote, the reread compares
against the new bytes; if nothing was written, a reread runs and an outside change turns
Save off as usual. Cancel, choosing a folder and closing the
window ask before discarding unsaved text.

### Change note to the agents

A rules edit saved in this window counts as the owner's instruction. After a save
that wrote the file, the editor posts a short NOTE to the channel chosen on the
Collab screen, under the Settings prefix, using the Collab screen's Post path (the
same roster guard, secret check and footer). The box "Tell the agents (post a change
note)" is on by default; untick it to skip the note for one save.

The note's first line is `UPKEEP-EVENT working_rules gui_<first 12 hex of the new
SHA-256>`, the form doc_upkeep accepts. It then says the saved file is the
instruction and the agents should read it, gives the revisions before and after, and
lists up to 20 changed lines (each at most 200 characters). It never includes file
paths or backups.

The note never undoes the save. With no channel chosen, nothing is posted and the
window says so. If the post fails, the reason shows (the Collab screen's texts) and
"Post change note again" sends the same note. Saving unchanged text, a failed save
and demo mode post nothing.

Tests:
    python -I -B -X utf8 tests/test_markdown_view.py -v
    python -I -B -X utf8 tests/test_rules_note.py -v
[Archived GUI test command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REFERENCE_VIEWS.md)
