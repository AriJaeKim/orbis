# Work-queue board model

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](../../SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/QUEUE_BOARD.md)

[queue_board.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/QUEUE_BOARD.md#L3) is the Tk-free model behind the Tasks board for
`work-queue.md`. It parses the file, applies pure edits and saves only when
the file is unchanged. The GUI and separate read-only Archive tab are described below.

## Parse

`parse(text)` returns a `Board` whose segments cover the text exactly:
`serialize(parse(text)) == text` byte for byte, including CRLF, LF and mixed line
endings, a missing final newline, an empty file, a BOM, tabs and unicode.

- Columns are the level-1 headings `# To-Do`, `# In Progress`, `# Needs Review`
  and `# Done` (the same `SECTIONS` as `reference_views`). Any other `#` heading
  ends the column.
- `##` headings inside a column are groups (for example `FW`, `Sample Project`). Items
  before the first group have group `None`.
- A card is a line starting with `- ` at column 0 inside a column. It runs to the
  next such item or heading, so it includes indented sub-bullets, wrapped text and
  blank lines. Blank lines at its end are kept as the card's `trailer` and travel
  with it. Lines inside fenced code blocks are never headings or cards.
- Card ids look like `To-Do|FW|0` (column, group, ordinal). They are stable only
  for one parse; reparse after every edit.
- Each card has `title` (the bold lead without its trailing colon, or the first
  line), `human` (the text up to the first sub-bullet) and `detail` (the rest).
- Everything else (preamble, other headings, tables, notes) is opaque and kept as is.

## Edit

`move_card`, `edit_card` and `add_card` return a new `Board`; nothing is mutated.
Only the affected card's bytes change, so a diff shows just that card.

- A moved or added card goes right after the last card of the target group (or at
  the group's end when it has none). A missing group gets a `## group` heading at
  the end of the column. A missing column raises `MissingColumn`; columns are never
  created. Duplicate headings: the first match is used.
- New text is normalised to the file's dominant line ending and starts with `- `.
- Each edit is reparsed and must leave every other card unchanged. Text that would
  create a heading, a second top-level item or an unclosed fence raises
  `BoardError`, and nothing is applied.
- Fences are checked directly as well, because an unclosed fence on the last card
  swallows nothing the card compare can see. New card text must close every fence it
  opens, and an edit must not change whether the file ends inside a fence.
- The archive model moves explicitly selected Done cards and restores board-marked entries. Legacy archive text remains read only.

## Save

`save(path, new_text, expected_sha256, backup_dir)`:

1. Rereads the file. If its SHA-256 differs (or the file is gone), it returns
   `Clash` and writes nothing, not even a backup.
2. Copies the current bytes to `backup_dir/<name>.<UTC timestamp>.bak` and writes
   the new bytes to a temp file in the same folder. Both are flushed and fsynced.
   On POSIX it also checks that the folder supports hard links (see below).
3. Moves the current file aside with one atomic `os.replace(path, aside)`, where
   `aside` is `.<name>.<timestamp>.<random>.aside` in the same folder.
4. Hashes the aside bytes. If they differ, another writer landed first: their file
   is put back with a no-clobber rename and `Clash` carries their SHA-256.
5. Renames the temp file in with a no-clobber rename (`os.rename` on Windows, which
   refuses an existing target; `os.link` plus `os.unlink` on POSIX). If the file
   exists again, the newcomer's file is kept and `Clash` is returned.
6. Removes the aside file (its bytes equal the backup) and returns `Saved`.

It returns `Saved(sha256, backup_path)`. Text is written as UTF-8 bytes exactly as
given; the file's BOM state is kept. Files or text over 2 MiB give
`SaveFailed('too_large')`, and any `OSError` gives `SaveFailed('os_error')` with
the original put back and no temp file left. The clock and `fsync` are injectable.

`Clash.kept_path` is `None` unless the save had to leave bytes outside `path`:

- Step 4 could not put the other writer's file back because a third writer had
  already created `path`. The aside file is left where it is and `kept_path` names
  it. It is never deleted.
- Step 5 found a new file. The aside file is a duplicate of the fsynced backup, so
  the aside file is removed and `kept_path` names the backup, which holds the
  original bytes. The newcomer's file stays at `path`.

If an `OSError` happens after step 3 and the original cannot be put back, the aside
file is kept and `SaveFailed.detail` names it.

### Writer contract

What is guaranteed:

- Any change by another writer that completes before our move-aside is detected
  and reported as `Clash`. Their bytes end up at `path` (or, if a third writer
  recreated `path` meanwhile, in the reported aside file). They are never
  overwritten or deleted.
- A file created at `path` during the swap (between the move-aside and the
  rename-in) is never overwritten.
- Only this save's own temp file (and its unused backup on a clash) is ever
  removed. No failure path deletes the only copy of anyone's bytes.

What is not covered:

- A writer that truncates and writes in place through a file descriptor it opened
  earlier. On POSIX it can keep writing into the aside inode after our hash, and
  those bytes are then removed with the aside file. On Windows the open handle
  normally blocks our rename (no delete sharing), which gives `SaveFailed` with the
  original untouched.
- Readers can briefly see no file at `path` while the swap is in progress.
- POSIX filesystems without hard links cannot do the no-clobber rename. On POSIX,
  step 2 therefore proves a hard link works (a probe link to the temp file, then
  removed) before the original is moved. Without hard links the save returns
  `SaveFailed` with the original never moved.

Other queue writers (agents' scripts that read, modify and write with
`open('wb')`) are not coordinated by a lock. The board only detects their
changes; it cannot stop them from overwriting a board save made after their read.

### Bounded-contract validation

The board is already implemented; these tests validate its existing contract,
not a shared-writer protocol or a universal no-data-loss guarantee. Byte-level
`fsync` does not establish directory-entry durability across a power loss.

- Model fixtures put synthetic reference and append-only collaboration files next
  to the queue. Success, a three-writer clash and a failed restore must leave those
  sentinels identical. The success case compares the entire queue against one
  exact card replacement, preserving all opaque text and original line endings.
- Recovery checks read the actual backup/aside named by each result and verify
  which original or competing bytes it contains. Directory inventories reject
  unexpected fixture files or leftover temporary files. Recovery evidence is not
  automatically merged, applied or discarded by the board.
- The GUI fixture uses the real saver for success, clash and failed restore. It
  checks the displayed recovery path against an existing readable artifact,
  retains the unsaved editor text, and checks unchanged neighboring files.
- One POSIX-only test characterizes the excluded pre-opened-descriptor case with
  a single deterministic hook after the aside read. The in-place writer's bytes
  remain on its open descriptor but are not retained by pathname after success.
  That outcome documents the limitation; it does not certify protection from it.
  Windows skips this test rather than pretending to have POSIX handle semantics.

All added fixtures are temporary and synthetic. They use no live queue, daemon,
network, child process or timing-based race harness. They do not prove behavior
of real agent writers, Windows open-handle sharing, filesystem crash recovery,
or actual pointer gestures. The collaboration log is only a test sentinel, never
a board write target. GUI interaction and layout work remain separate slices.

## Board screen

Tasks > Board ([board.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/QUEUE_BOARD.md#L142)) shows the queue as cards in To-Do, In
Progress, Needs Review and Done, with the `##` groups inside each column. A card
shows its human part with the bold lead as its title; the AI detail (the indented
lines) is folded behind "Show AI detail".

- **Where the file is.** The same setting as the Task list tab: the folder chosen
  with "Choose reference folder" (or `--reference-dir`), else the single
  `<folder>/.collab/ref` among the Watch folders. With neither, the board says so
  and offers the folder picker. No path is built in.
- **Move.** Drag a card onto another column, use its "Move to..." menu, or focus
  it and press Ctrl+Right / Ctrl+Left. A moved card keeps its group. Columns that
  are not in the file are shown as missing and are not move targets.
  A pending pointer gesture is cancelled when the board reloads, the reference
  folder picker opens, or the cards are rerendered. Release also checks the source
  path, revision and card existence before moving anything, so a parse-local id
  cannot silently become a different card after reload. A rejected release makes
  no save and shows a short retry message. Keyboard and menu moves are unchanged.
- **Edit and add.** Enter (or "Edit") opens the card text; "+ Add card" opens an
  empty editor for that column with a group picker. Ctrl+Enter or "Save to file"
  saves. There is no delete or archive action.
- **Keys on a focused card.** Up/Down: next card in the column. Space: AI detail.
- **Saving.** Every change goes through `save` against the revision the board
  read; the old file is copied to `queue-board-backups` next to the Fleet Watch
  preferences file. On `Clash` nothing is written: the board says the file
  changed, keeps an open edit, shows `kept_path` when set, and allows no further
  change until "Reload from file". On `SaveFailed` the reason is shown and the
  change stays on screen.
- **The open editor after a save or reload.** Card ids are positions in one read.
  The board's own saves (edit, add, move) each change positions in a known way,
  so after a save the open editor follows its card by its place in the file's card
  order, never by text: copies of one text stay apart. An added or moved card is
  followed to where the model actually put it (the first of repeated `##` group
  headings). A reload of the same unchanged file keeps the
  editor on its card. A reload that finds the file changed by someone else can
  only go by text: exactly one card with that text anywhere in the file, or the
  editor becomes a new card (the same if the card is gone). A reload of another
  folder never points the editor at a card there. A save runs in the background;
  text typed while it runs is kept: the editor stays open on the saved card
  instead of closing. A Reload or folder choice made while a save runs is read
  as soon as the save ends.
- Demo mode reads and writes nothing.

Tests: [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/QUEUE_BOARD.md#L184).

The gesture regressions generate Tk press, motion and release events through the
installed bindings with synthetic temporary queues on a private Windows desktop.
They cover one intended save, no-motion/threshold/outside/same-column/missing-column
releases, reload and folder-switch cancellation, rerender cancellation, the final
path/revision/card guard and editor draft retention. Popup return/error cleanup
uses bounded mocks: native Windows popup presentation and Escape dismissal remain
unverified because its modal loop did not dispatch the synthetic idle callback.
This is not physical-pointer, live-queue or cross-platform gesture certification.

## Archive tab

Tasks > Archive lazily constructs its view on first selection and
reads `work-queue-archive.md` through the existing bounded reference reader.
It uses the selected session reference folder, or the same unambiguous configured
reference-folder fallback as Task list. Opening Tasks or another tab does not
read the archive. Demo mode reads no archive, even when the tab is selected.

The archive is historical text, not a current task index: legacy headings,
bullets and cleanup notes are not parsed into cards or rewritten. Board-created
marked entries can be selected for restore as described below.
Source details exposes the path, SHA-256 revision, modified time, read-at time
and freshness limitation in a read-only scrollable panel. Refresh and returning
to the tab reread the source; missing, empty, malformed, oversized and concurrent
read-change states retain the reader's existing distinctions. A missing file is
never created. Choosing a folder changes only the session's shared selection.

The source uses the existing local Ctrl+F, Enter/Shift+Enter and Escape behavior.
Long lines receive display-only breaks after 4,096 code points. Copy omits those
inserted breaks, while original line endings are displayed/copied as LF for CRLF,
matching other reference views. Find matches across display-only breaks, retaining
real line boundaries. It searches only the already displayed logical text, without
reading another source.
The original text and byte-level revision are retained in the snapshot.

Synthetic tests cover lazy selection, demo isolation, metadata, coalesced reads,
folder changes, missing-file clearing, draft retention, keyboard Find, copy and
minimum-size/Largest-text layout. They use temporary sources and a private Windows
desktop, not live archives, real agent writers or installed runtime validation.

Tests: `python -I -B tests/test_reference_views.py -v` and
[Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/QUEUE_BOARD.md#L226).

## Archive and restore

Done cards offer Archive with a named confirmation. Cards older than seven days
are suggested for archive, without writing anything. The Archive tab offers
Restore only for board-marked entries; legacy text remains read only. Both
actions require an explicitly selected session reference folder and take fresh
snapshots. Clashes and interrupted operations are reported and reloaded, never
merged; duplicates name the files to inspect. Demo mode cannot write.

The two saves are separate, so an interruption can leave a duplicate; see the
writer contract above. The first creation of a missing archive has no previous
file to back up.

## Not yet

There is no delete action or conflict merge, and the chosen reference folder
lasts only for the session.

Tests: `python -B -m unittest tests.test_queue_board tests.test_queue_archive_model -v`.

Archive suggestions use exactly one explicit `updated:` field on the card's
first line, outside its title. Title/history/detail timestamps, repeated fields
and malformed or trailing timestamp text are omitted, not guessed. Supported
values remain date-only or date/time with optional seconds and UTC, Z or numeric
offset; an omitted zone means UTC. Exactly seven days old is not older than
seven days. This affects suggestions only, never archives or saves a card.
