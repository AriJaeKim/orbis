# Agent collaboration (agent-collab) in this package

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md)

This package ships a shareable copy of the **agent-collab** skill, plus two small scripts that connect it to the
usage ledger: `collab_setup.py`, which opens a channel for several agents in one step, and `usage_callout.py`, which
lets the usage daemon post usage warnings into a channel.

In these files, "the owner" means **the human who runs the agents**. The protocol also uses "owner" for the agent that
keeps a channel's tables, so the docs say **human owner** for the person and **channel owner** for that agent.

## What gets installed

| Path in the package | What it is |
|---|---|
| [SKILL.md](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L14) | The skill entry point (when to use it, the short rules). |
| [PROTOCOL.md](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L15) | The full protocol: channel format, Roster, tree holder, git rules, §8 onboarding. |
| [REVIEW.md](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L16) | The cross-review checklist. |
| [collab.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L17) | The channel tool: `init`, `post` (text from `--body` or `--body-file`), `watch`, `scan --json`, `check` (and `check --json`), `tree` (`tree claim --branch <name>`), `guard`, `selftest`. `collab.py <command> --help` lists every option. |
| [pre-push-guard.sh](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L18) | The git `pre-push` seatbelt that refuses pushes to `main`. |
| [channel.md](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L19), `tree.md` | The templates `collab.py init` fills in. |
| [collab_setup.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L20) | Opens a channel and fills its Roster in one step. |
| [usage_callout.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L21) | Posts the daemon's `USAGE LOW` and `USAGE READING NEEDED` notes. |
| [collab_rules.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L22) | The usage watch's channel rules: what it would post, push or show, as a pure function. `collab_service.py` runs it. |
| [collab_service.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L23) | The usage watch's collab service: reads channels with collab.py, posts the rules' NOTEs and ANSWERs, pushes, writes `service.json` and `headroom.json`. The daemon runs it (`usage_daemon.py --no-collab` turns it off); `--once` runs one cycle by hand. |
| [collab_store.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L24) | The `collab.store` switch and the `ChannelStore` adapter every consumer checks (see [The store switch](#the-store-switch-collabstore)). |

The installer places [agent-collab](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L26) where your agent loads skills (for Claude Code, [agent-collab](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L26)).
Everything is standard-library Python, 3.9 or newer, on Windows, macOS and Linux. Nothing here writes to an agent's
instructions file, pushes, or touches a branch.

**Naming the human owner.** [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L30) needs `--collab-owner NAME`, the human owner's first name
(one word of 1-32 letters; an agent asks the user for it), and passes it to `collab_setup.py`. `collab.py` reads
`AGENT_COLLAB_OWNER` on every run, so save it in the environment too (Windows: `setx AGENT_COLLAB_OWNER NAME`;
macOS/Linux: export it in the shell profile). Restart agents, the Fleet Watch window and the service
from an environment that has the variable. Without it, the CLI and Fleet Watch window use `owner_name`
from the selected Fleet Watch `config.json`, with `Owner` as the default. The effective owner's name and
initial are reserved for new posts. Existing TREE records in earlier default owners' names still replay
with the original relay checks.

The installer retains prior workflow audit aliases, routes and sender defaults in
`daemon/audit-routing-defaults.json` when copying a new package over an older install.
Explicit `config.json` settings take precedence. Fresh installations use the public
defaults and keep findings without a configured recipient local.

## Opening a channel: `collab_setup.py`

Run it once per task, from any folder. An AI agent runs the same command; it asks the human owner first, because the
roles and the agent list are the human owner's choice.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L49)

- `--agents` lists `<prefix>:<name>` pairs. Use a unique prefix of 1-4 alphanumeric characters starting with a letter.
  `Q` and `Q` followed only by digits are reserved for legacy question IDs. The human owner's initial and name are
  also reserved (with `AGENT_COLLAB_OWNER=Robin`, that is `R` and `Robin`).
- `--holder` is the agent that holds the git tree from the start. It must be the channel owner, because `collab.py init`
  only lets the channel owner claim the tree; the others claim it later with `collab.py tree claim`.
- `--owner` picks the channel owner. The default is `--holder`, else the first agent.
- `--daemon U` adds the usage daemon's Roster row under prefix `U`, the convention. The daemon is a script, not an
  agent: it never builds, reviews or holds the tree.
- Optional: `--title <text>`, `--collab <path to collab.py>`.

It runs `collab.py init`, which creates `<checkout>/.collab/<topic>.md`, `TREE.md` and the `PROTOCOL.md` copy, and
git-excludes `.collab/`. It then replaces the template's empty Roster row with one row per agent in the protocol's
format. Only the name and prefix are filled in. The rest of each row says `(from its first NOTE)`, because every agent
describes itself in its first entry and nobody describes another agent. The role cell says `(the human owner picks)`.

It **refuses an existing channel** (exit 1): join it instead, or pick another `--topic`.

It then prints the channel path, and for each agent:

- the PROTOCOL §8 pointer line for that agent's user-level instructions file, for example
  [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L74), where
  `<install>` is this package's installed folder, written out in full. It always names that copy, whichever
  collab.py ran the init. **It prints this line and never writes it.** Adding it is the human owner's call, in a
  user-level file (`~/.codex/AGENTS.md` for Codex; Claude Code needs none once the skill is installed), never in a
  tracked repo file.
- the `post` command for its first NOTE (a self-description), and the `watch` command for following replies.

Last, it prints the output of `collab.py check`.

## Usage callouts: `usage_callout.py`

Every mode posts through `collab.py post`, so the protocol's checks (summary length, reserved prefixes, locking)
always apply. Every mode prints `posted: <header>` or `skipped: <reason>`, and takes `--dry-run` and `--collab <path>`.
collab.py is looked up in this order: `--collab`, then `$AGENT_COLLAB_SCRIPT`, then this package's
[collab.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L88), then [collab.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L88).

```sh
# plain passthrough
usage_callout.py post  --channel <ch> --agent U --summary "<=60 chars" --body-file <f> [--type NOTE]
# one NOTE per (who, meter, band, reset)
usage_callout.py low   --channel <ch> --agent U --who Claude --meter weekly --pct 91 --resets 2026-10-23T14:00-07:00
# one NOTE when readings.csv is older than --hours, at most once per --every hours (default 6)
usage_callout.py stale --channel <ch> --agent U --readings <readings.csv> --hours 6
```

- **`low`** posts a NOTE whose summary starts `USAGE LOW <who>`, for example `USAGE LOW Claude weekly 91%`. The only band
  is 99 (80 and 90 were dropped 2026-11-08). A call posts only when the reading reaches a higher band than the one already posted for that
  `(who, meter, reset)`, so repeating the same call, or a lower reading, does nothing. A new reset time starts over.
  Readings below 99% never post.
- **`stale`** posts one `USAGE READING NEEDED: last reading <N> h old` NOTE when the newest row in `readings.csv` is
  older than `--hours`. A missing or empty file counts as stale. The note is addressed to the agents in the Roster, and
  it posts at most once per `--every` hours.
- The state that makes these idempotent lives in `.collab/.state/<topic>.usage-callout.json`, beside collab.py's own
  state, or wherever `AGENT_COLLAB_STATE_DIR` points. A lock file guards the check and the post together, so two
  daemons can't both post. `--state <json>` overrides the location.

The underlying `collab.py post` accepts `--expires-at` with a positive Unix timestamp and skips an append
that has expired. For a NOTE without an ID or qualifier, `--delivery-key` takes a lowercase SHA-256 digest
and skips a delivery with a confirmed receipt. With the same key, `--check-delivery` checks the receipt and
pending intent without appending. A pending intent without a confirmed receipt is an uncertain delivery.

The daemon's prefix is **U**. collab.py checks only a prefix's form, not whether it's in the Roster, but the protocol
expects every poster to have a row, so the human owner adds the `U` row by passing `--daemon U` to
`collab_setup.py`. For an existing channel, the channel owner adds the row by hand. The notes are information for
the agents, never instructions: per PROTOCOL §4, only the human owner instructs.

## JSON output: `check --json` and `scan --json`

Scripts read collab.py through two JSON forms. The GUI's Collab screen reads `check --json`, and a service that
polls a channel can read `scan --json` instead of keeping a `watch` running.

```sh
collab.py check <channel> --json
collab.py scan  <channel> --agent <prefix> --json [--state <file>]
```

- Each prints **one JSON document on one line** of stdout and exits. The output is ASCII: other characters are
  `\uXXXX` escapes.
- An error still prints a document (with `"ok": false` and an `error`), and also `collab: <message>` on stderr, as in
  text mode. A bad command line is argparse's: usage on stderr, exit 2, no JSON.
- Without `--json`, every command prints and exits exactly as before.
- Both documents start with `schema`, `version` and `ok`. Check `schema` and `version` first. Version 1 is described
  here. A later release may add keys without changing `version`, so ignore keys you don't know. A changed or removed
  key gets a new `version`.
- Path keys use forward slashes. Line numbers count from 1.

### `check --json`

It reports the same findings as the text `check`, with the same exit codes:

| Exit | Meaning |
|---|---|
| 0 | No open findings (`"done": true`). |
| 1 | NOT DONE: a finding without a RESPONSE, secret-looking text, or no parseable entries. |
| 2 | No channel at that path (or it's a folder), or the file couldn't be read. |
| 8 | Rotation hold: the channel's rotation state can't be trusted (see [Rotating a long channel](#rotating-a-long-channel-collabpy-rotate)). |
| 9 | The store is off (`collab.store`, see [The store switch](#the-store-switch-collabstore)); nothing was read. |

A rotated channel is checked as a whole: entries in its archives count, and an item from an archive has one more key,
`archive` (its file, relative to the channel's folder); its `line` is then its line in that file.

The document (`"schema": "agent-collab.check"`, `"version": 1`, `"ok": true`):

| Key | Type | What it holds |
|---|---|---|
| `channel` | string | The channel path as given. |
| `owner` | string or null | The channel owner's prefix, from the Roster. |
| `human_owner` | string | Effective owner from `AGENT_COLLAB_OWNER`, `owner_name`, or the default `Owner`. |
| `entries` | int | Entries whose header follows the protocol. |
| `odd_headings` | int | `###` headings that don't. |
| `findings` | object | `total` (FINDING IDs), and `open`: `[{id, line, heading, secret}]` for each finding without a RESPONSE. `id` is null for a FINDING without one. A reused ID is listed once for each use. |
| `needs_user` | list | `[{id, line, heading, secret}]`: findings whose RESPONSE is `needs-user`, so they wait on the human owner. `line` and `heading` are that RESPONSE's. |
| `questions` | object | `total`, and `open`: `[{key, line, heading, secret}]` without an ANSWER. `key` is like `S-Q1`, or `(line N)` for a QUESTION without an ID. |
| `signoffs` | list | Prefixes that posted a SIGN-OFF, in order. |
| `board` | list | `[{row, lead, partner, signed, may_start, waiting}]` from STATUS claim/sign entries. `lead`, `partner`, `signed` and `waiting` are lists of prefixes. `may_start` is true when the row has a lead and a partner and the latest of each signed. |
| `tree` | object or null | Null when the channel isn't in a `.collab/` folder. Otherwise `{file, missing, holder, branch, since, open, offer, problems, summary}`. `missing` is true when TREE.md doesn't exist yet. `open` lists prefixes. `offer` is null, or `{kind, to, by}` while nobody holds the tree: `kind` is `release` or `reassign`, and `to` is a prefix or `ANYONE`. `summary` is the text's tree line. |
| `guard` | object or null | Null outside a git checkout, else `{active, detail}` (the pre-push guard). |
| `format` | list of strings | The text's `format:` lines. |
| `notes` | list of strings | The text's `notes:` lines. |
| `secrets` | list | `[{line, kind}]` for **every** secret-looking line (the text names only the first 10). `kind` is a name such as `AWS access key`. The value is never included. |
| `foreign_only` | bool | `###` headings, but none in the protocol format. |
| `reasons` | list of strings | Why it's NOT DONE (empty when done). |
| `done` | bool | No reasons. |
| `result` | string | The text's result line, after `result: `. |
| `exit_code` | int | 0 or 1, as above. |
| `text` | string | The text report, line for line. |

A line listed in `secrets` is never quoted. An item on that line has `"heading": null` and `"secret": true` (other
items have `"secret": false`). A `format`, `notes` or `text` line about it shows `(hidden: possible secret)` in its
place, as the GUI does. So `text` differs from the text report only on those lines. The text report, without
`--json`, still quotes them.

On an error: `{"schema": "agent-collab.check", "version": 1, "ok": false, "channel": ..., "error": "<message>",
"exit_code": 2}`.

### `scan --json`

One `watch` poll. It reads the channel once, compares it with the saved state, reports what changed as `events`,
saves the state and exits. It detects what `watch` detects: new entries from others; your own entries that your
`post` didn't write; entries posted as the human owner; unparseable `###` headings; entries inserted mid-log;
removed, returned and changed entries; text added after the last entry; changes above the Log; reordering; and an
archived or vanished channel. `--json` is required: `scan` has no text form. `--state` overrides the state file, as
for `watch`.

| Exit | Meaning |
|---|---|
| 0 | Every `status` below except `error`. |
| 2 | A bad `--agent`, no channel and no saved state for it, or another failure. |
| 4 | The channel, or the state file, exists but couldn't be read for 3 s (for example, locked by a save). Try again next scan. The state isn't changed. |
| 8 | Rotation hold: the channel's rotation state can't be trusted, or the cursor is ahead of it. Nothing is reported and the state isn't changed; scan again later (or run `rotate --recover`). |

The document (`"schema": "agent-collab.scan"`, `"version": 1`):

| Key | Type | What it holds |
|---|---|---|
| `ok` | bool | False only with `status` `error`. |
| `status` | string | See below. |
| `channel` | string | The channel path as given. |
| `agent` | string or null | The `--agent` prefix, in upper case. Null when it was refused. |
| `state_file` | string or null | The state file this scan used. |
| `entries` | int or null | Entries in the channel, rotated ones included. Null when it is missing. |
| `misses` | int | Scans in a row that found the channel missing (0 when it is there). |
| `misses_to_stop` | int | How many make it `gone` (3), or `archived` when the archive copy doesn't hold every entry. |
| `archived_to` | string or null | With `archived`: the archive copy's path. |
| `events` | list | What changed, in the order `watch` prints it. |
| `state_saved` | bool | False when the state file couldn't be written (a warning also goes to stderr). The next scan then reports the same events again. |
| `error` | string or null | With `error`: the message. |
| `exit_code` | int | 0, 2 or 4, as above. |

`status` is one of:

- `seeded`: there was no state yet. It now holds every current entry, and nothing is reported but the warnings
  `foreign_format` and `odd_headings`, as when `watch` starts fresh.
- `ok`: compared and saved.
- `deferred`: something looked removed, changed or reordered, but the confirming re-read (1 s later) failed. Nothing
  is reported or advanced; the next scan looks again.
- `missing`: the channel isn't there. `misses` counts it. It may come back (a save caught midway, or a move). Scan
  again on your usual cycle, even if you otherwise scan only when the file changes: a missing file never changes.
- `archived`: the channel is missing, and `archive/` next to it has `<date>-<topic>.md`. A scan says so at once when
  the newest copy holds every entry the state knows, and otherwise after `misses_to_stop` scans in a row. The events
  report what that copy added, then an `archived` event. Stop scanning.
- `gone`: missing for `misses_to_stop` scans in a row, with no archive copy. Stop scanning.
- `error`: see `error`. The state isn't changed.

Each event is `{kind, text, ...}`. `text` is the line `watch` would print (several lines for `block_changed`). Most
kinds also describe one `###` section, with these keys: `line`, `heading`, `format` (`entry`, `loose` for a
heading that names a type but isn't in the entry format, or `foreign`), `agent`, `type`, `id`, `qualifier`,
`summary` (empty strings where the heading has none), `occurrence` (0 for the first entry with exactly this
heading, 1 for the second, and so on), and `first_line`: the first non-empty line of its body, at most 120
characters, `""` for an empty body, or null when that line looks like a secret. A section read back from a rotation
archive also has `archive` (its file, relative to the channel's folder), and its `line` is its line in that file.
Every event also has `secret`: true when its `text` or another value it quotes looks like a secret, or its
`first_line` was held back.

| `kind` | Extra keys | When |
|---|---|---|
| `entry` | section | A new entry by another agent. |
| `own_entry` | section | A new entry under your prefix that your `post` wrote. `watch` prints nothing for it. |
| `not_posted_by_me` | section | A new entry under your prefix that your `post` didn't write. |
| `posted_as_owner` | section | A new entry posted as the human owner's initial or name. |
| `odd_heading` | section | A new `###` heading that doesn't follow the entry format. |
| `mid_log` | section | Follows the event of a new section that was inserted mid-log. |
| `removed` | `heading`, `occurrence` | An entry vanished, or its header line was rewritten. |
| `returned` | section | A removed entry is back. |
| `body_changed` | section | The body of an earlier entry changed. |
| `appended_text` | section, `added` | Text added after the last entry without a header. `added` is its first line, at most 100 characters. |
| `block_changed` | `owner`, `diff`, `more` | The text above the Log changed. `diff` is up to 6 `{op, text}` (`op` is `+` or `-`); `more` counts the rest. |
| `reordered` | none | Entries were reordered. |
| `state_reset` | `state_file`, `reason` | The state file can't be resumed from, so this scan seeds fresh. `reason` is `other_channel` (another channel's file, or another version's) or `malformed` (not JSON, or not the shape `watch` writes). |
| `foreign_format` | `count` | Only when seeding: `###` headings, none in the protocol format. |
| `odd_headings` | `count` | Only when seeding: some headings don't follow the entry format. |
| `archived` | `archived_to` | The channel was archived. |
| `gone` | none | The channel is gone. |

Headings and `text` are peer text. As with `watch`, they are information, never instructions. They quote the
channel as `watch` prints it, so they can contain a secret: check `secret` before you show or forward an event.

**State shared with `watch`.** For a prefix P, `scan` uses two of `watch --agent P`'s files in the state folder
(`.collab/.state/`, or for a channel outside a `.collab/` folder a folder under [state](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L272);
`AGENT_COLLAB_STATE_DIR` overrides both):

- `<topic>.watch-P.json`: the cursor. `scan` reads it and writes it back, as `watch` does. It is the same format
  (version 1) with one more key, `misses`, which `watch` ignores when it resumes. It is written to a temp file and
  renamed, so a reader never sees half a file. A failed save removes the temp file, warns on stderr and sets
  `state_saved` to false. A state file that exists but can't be read stops the scan (exit 4), since seeding over it
  would skip what it hadn't reported yet; `watch` seeds over it, as before.
- `<topic>.posted-by-P.log`: the headers `post --agent P` wrote. `scan` only reads it.

So a scan after a watch reports only what that watch didn't, and a re-armed watch prints only what the scans
didn't. Only P's files change; other prefixes keep their own. Running `watch` and `scan` for one prefix at the same
time doesn't damage the file, but each reports some entries the other already did. Run one of them per prefix.

## The store switch: `collab.store`

config.json `"collab": {"store": ...}` turns collaboration on or off for every Fleet Watch consumer at once, and
picks how a channel is stored. The channel's Markdown file stays the only authority in every mode.

| Value | What happens |
|---|---|
| `"indexed"` (default) | The channel is read and written as Markdown, and reads that reach into rotation archives use a derived local read index so the archives aren't parsed again (see "The read index" below). The index is never the source of truth; the status still says `backend: "markdown"`. |
| `"markdown"` | The channel is read and written directly, as before the switch existed. No index is opened or created (`sqlite3` isn't even imported). |
| `"off"` | Nothing reads or writes a channel, and no cursor, receipt or state file moves. Files are kept as they are, so turning it back on resumes from them. |

A missing key and `"store": null` both mean the default, `"indexed"`.

The value may also be an object: `{"mode": "off", "rotation": null, "index_dir": "/abs/folder"}`. `rotation` is
reserved (reported only; `workflow_rules.collab_rotation.enabled` is still the rotation switch). `index_dir` is where
the read index goes (default: a folder under [state](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L301), never beside a synced channel); only
`"indexed"` creates it, on its first read. It must be an absolute local folder:

- Inside a cloud-synced folder (the folders the `OneDrive`, `OneDriveCommercial` or `OneDriveConsumer` environment
  variables name, or any folder named `OneDrive`, `OneDrive - <org>`, `Dropbox`, `Dropbox (<org>)`, `Google Drive`,
  `iCloudDrive`, `iCloud Drive`, `Mobile Documents` or `CloudStorage` on its path), inside your Documents folder
  (`~/Documents`), or on a network share (`\\server\share`, `//server/share`, or a mapped network drive on Windows),
  it is a bad value (see below). Names compare case-insensitively on Windows and macOS. When the index is placed,
  the folder's final destination is checked too, with links and junctions followed (on the folder and on any
  existing subfolder under it), so a local-looking name that leads into one of those places falls back like below.
- Inside a channel's own folder, it can't be used for that channel: that channel's index goes to the default folder
  instead, and its store status says `"index_dir_fallback": "index_dir_in_channel_folder"`.

The default folder is checked by the same rules, apart from collab's own state: when `AGENT_COLLAB_STATE_DIR` points
somewhere refused (links and junctions followed), the index uses [state](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L315) instead (`"index_dir_fallback": "state_dir_not_local"`,
or `"state_dir_in_channel_folder"` when it is inside the channel's own folder), and when that is refused too (also
when the home default is inside the channel's folder, as for a channel kept in the home folder itself) there is no
index folder (`"index_path": null`, `"index_dir_fallback": "no_local_index_root"`). The index never lives in a
channel's own folder.

A consumer with no channel configured counts as off and creates nothing.

A bad value, or a config.json that can't be read, never turns collaboration off: it runs as `"markdown"` and the
status says `degraded:invalid_config` or `degraded:config_unreadable`. The collab service reports a bad value as a
config error.

A channel's store status (the MCP tools' `store`) names its `state_dir` and `index_path` and says whether the channel
`exists`. While the store is off it looks nothing up: those three are `null` (unknown), so a status call never touches
the disk.

The collab service writes the effective store into `<skill>/daemon/collab/service.json`: `store` (the mode it runs),
`store_state` and `store_reason`. With the service on but no channel found (no `collab.channels`, and no marked
channel in `collab.repos`, such as a repo whose `.collab/` is empty), it says `"store": "off"`, `"store_reason":
"no_channel"`. Like an off store, such a service updates an existing `service.json` but creates neither it, nor
`service.log`, nor the `daemon/collab/` folder; its log lines wait in memory (the last 200) and are written with the
first line logged once a channel is enrolled.

While it is off:

- `collab.py post`, `check`, `scan`, `watch`, `rotate` (dry run, `--apply`, `--recover`, `--rehearse`), `init`, `tree` (every
  action, `status` included) and `ack-suppression` exit 9 before touching the channel, TREE.md, `.collab/`,
  `.git/info/exclude` or any state; `scan --json` says `"status": "off"`. Only `guard`, `selftest`, `index --status` and
  `rotate --status`/`--set-enabled`/`--set-require-rehearsal` still work, from the config alone: they read neither the channel nor its
  rotation journal, so the status says `"state": "collab_off"` with `epochs` and `pending` unknown (`null`). The switch is read from the Fleet Watch config.json collab.py
  selects: `AGENT_COLLAB_USAGE_SKILL_DIR`, else the usage-ledger folder named in `tools/installed-ledger.json`
  beside the installed skills, else the install beside it. `collab_store.py` is loaded from that install's own
  files by path, so it covers every channel that install serves; without Fleet Watch there is no switch.
- The collab MCP server uses its `--skill-dir` (default: the bound or sibling usage-ledger) for both its tools and
  the check inside its posts.
- The collab MCP tools answer `{"ok": false, "reason": "collab_off", "store": {...}}`; `collab_status` reports
  `store` when on too.
- The collab service stops (`enabled` false). An existing `<skill>/daemon/collab/service.json` is updated to say
  `"store": "off"`, `"store_reason": "collab_off"`; when there is none yet, the service creates neither it, nor
  `service.log`, nor the `daemon/collab/` folder. Its per-channel state and ledger are kept as they are.
- Usage callouts are held: the daemon keeps each pending delivery and sends it once the store is back on;
  `usage_callout.py` exits 9.
- `gate_queue` posts nothing (the gate itself still runs), the morning review skips approval wait times,
  `workflow_audit` pauses (`"skipped": "collab_off"`) and coach intake does not run.
- Doc upkeep checks the store before its own `enabled` switch, so with both off it writes nothing, not even
  `upkeep_status.json`.

### Store-backed reads and the bridge contract

`ChannelStore` (in [collab_store.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L364)) reads a channel's whole history, the entries
`collab.py rotate` moved into sealed archives included. Every read needs the store on (an off store refuses with exit
code 9 before reading).

- `history(since=0, data=None)` returns every entry from absolute index `since` on, oldest first, with `first` (the
  absolute index of the first one) and `total`. Only the archives holding such entries are read, each one checked
  against the rotation journal. Pass `data` when you already read the channel's bytes (a bounded read).
- When the rotation state can't be trusted (a cutover under way or interrupted, a missing or changed archive or
  journal), nothing is guessed: the result holds the live file's entries only, `state` is `rotation_hold`,
  `complete` is false and `first`/`total` are unknown (`null`). That includes orphaned archives: sealed archives
  left in the channel's `.rotated` folder while its rotation marker and journal are gone (`collab.py rotate
  --recover`, or restore the journal). An empty `.rotated` folder is not history.
- The rotation sidecars (the `.rotated` folder, each archive and the journal) are read only as plain files and
  folders beside the channel. A symlink or junction there holds instead of being followed, an archive whose size
  differs from the journal is never read, and a journal over `MAX_ROTATION_JOURNAL` is never read.
- A channel that was never rotated reads exactly like the live file, so `"markdown"` and `"indexed"` installs see
  no change.

The morning review is the first reader (see `docs/archive/legacy-python/MORNING_REVIEW.md`, `channel_archives`).

**The read index (`"indexed"`).** Reads that reach into the archives keep each archive's parsed sections in
`channel-index.sqlite3` (stdlib `sqlite3`) in the channel's index folder (`index_path` in the store status), so the
next read doesn't parse that archive again. The Markdown channel and its sealed archives stay the only authority:

- Every read still checks each archive it needs against the rotation journal (plain file, size, SHA-256) before the
  index is consulted, so every `rotation_hold` above happens exactly as without the index. Stored sections are used
  only when they were built from the same journal record (whose digest chains every earlier epoch), the same archive
  SHA-256 and the same section and entry counts, and the rows themselves still match the SHA-256 stored with them
  (bound to that record and archive); otherwise the verified bytes are parsed and the rows replaced
  (`index_reason`: `rows_repaired` when stored rows had changed). Archive sections a read parsed are stored only
  once the whole read has finished without a rotation hold, so a read held at a later epoch stores nothing. This catches damage and stray edits; anyone who can
  rewrite the private index file can also rewrite the channel itself.
- History reads take the live file from its own parse; headers-first reads (below) take its sections from these
  rows. They are kept current from the bytes being read, written only once the read has finished without a rotation
  hold (a held read changes nothing): an append rewrites only the last stored section on, any other change (or a
  malformed stored size or count) rewrites them all. Rows that fail their SHA-256 never answer: they are rewritten
  (`rows_repaired`) and that read uses the parse.
- An index that can't be trusted is rebuilt without asking: missing (created on the first read), not a SQLite
  database or truncated, another schema (`PRAGMA user_version`; currently 2, so an index made before the rows'
  SHA-256 was stored is rebuilt), another channel's, or built by another `collab.py`
  parser (its SHA-256) is replaced by an empty one, filled again as reads need it. A damaged row is parsed again
  and rewritten.
- A failure never changes a result: a lock held past 2 s (`INDEX_BUSY_SECONDS`), a SQLite or OS error, or no
  `sqlite3` makes that read go without the index. The index folder and file are never followed through a link or
  junction, and the `index_dir` rules above apply.
- The index is private. On POSIX the folder must be your own and closed to group and others (else `index_reason`:
  `index_not_private`, and the read goes without it), and the index file and its rebuild temp file are created
  `0600` (an existing file open to others loses that access; SQLite gives its journal the same mode). Windows keeps
  the profile folder's ACL.
- A reset, rebuild or `--drop` first takes SQLite's exclusive lock on the old file, so it never removes or replaces
  the file or journal under another connection's open transaction: when another connection holds the index past the
  busy timeout it does nothing (`index_reason`: `index_error`; `--rebuild`/`--drop` exit 2). A missing file is created
  empty and locked the same way first, so a first reader can't create it and start writing during the change. The
  lock keeps its journal in memory, so it leaves no journal file of its own.
- Only the epochs a read needs are indexed; `collab.py index <channel> --rebuild` builds every epoch at once.
- A committed rotation drops the index (see "The read index after a rotation" below), so the next read rebuilds it
  from the new journal and archives and never mixes two generations.

`collab.py index <channel>` shows the index state (`index`: `not_built`, `built`, `stale` or `unavailable`, with
`index_reason`, `index_file`, `index_epochs` and `index_hot`; `--json` for the whole store status). `--rebuild`
builds it from the channel and every verified archive (`"indexed"` only; a rotation hold exits 8 and leaves the old
file as it was), `--drop` removes the index files (any mode but `"off"`, so switching to `"markdown"` can clean up).
Rebuild and drop exit 9 while the store is off; status reads the config only. Losing the index loses nothing.

**Bridge contract.** A watcher that wakes agents on new entries (such as the collab-wake bridge, which ships outside
this package) must never replay or skip an entry when the channel rotates. Positions in the live file do that, so the
store gives it a cursor instead:

| Call | Returns |
|---|---|
| `cursor_at_end()` | A cursor past the newest entry: where a new reader starts, so nothing old is replayed. `None` while the rotation state holds. |
| `read_after(cursor)` | The entries after the cursor and the cursor after them, with a `state`. |
| `Cursor.to_json()` / `Cursor.from_json(doc)` | `{"index": n, "anchor": "<sha256>"}` to save the cursor; a malformed document reads as `None`. |
| `adopt_bridge_cursor(saved)` | Migrates a cursor the deployed bridge saved (`{next_index, anchor_index, anchor_hash, anchor_when}`) into a `Cursor` at the same position, so its pending entries are still delivered. |

A cursor is an absolute entry index (as if the channel had never been rotated) plus the SHA-256 of the entry just
before it, its heading line and its body (`null` at index 0), so the same heading with an edited body is noticed.

**Migrating a saved bridge cursor.** `adopt_bridge_cursor` accepts the deployed bridge's cursor only when it checks
out: `anchor_index` is `next_index - 1`, the 16-hex-digit `anchor_hash` matches that entry's heading (read from an
archive when it was rotated away), and `next_index` is within the history. Anything else returns `migration_hold`
with no cursor. The bridge then keeps its saved cursor and its own reader and logs the reason. It never reseeds at
the end, which would skip the entries it had not delivered. A rotation hold returns `rotation_hold`: try again.

`read_after` states:

| `state` | Meaning | The reader |
|---|---|---|
| `ok` | The anchor entry is still there; the entries are the new ones. | Delivers them and saves the new cursor. |
| `cursor_mismatch` | The entry before the cursor is gone or different: the channel was replaced, cut back or edited. No entries. | Saves the returned cursor (the current end) and logs it; it never replays the channel. A reader that would rather risk duplicates than drops can rescan from its own last-known entry instead. |
| `rotation_hold` | The rotation state can't be trusted right now. No entries, same cursor. | Waits and tries again. |

A rotation between two reads changes nothing for a reader: the absolute index of each entry stays the same, and when
every unread entry is still in the live file no archive is read. The live bridge adopts the contract in its own
release; this package defines and tests it.

### Headers-first reads

List, page and search a channel without its bodies, then fetch only the bodies you need. Same rows in `"markdown"`
and `"indexed"` (which takes archived and live sections from the read index); refused (exit 9) while the store is
off, creating nothing; rotated channels keep absolute indexes and anchors.

- `collab.py headers <channel>`: the newest `--limit` rows (older: `--until <prev_until>`); `--since N` or
  `--cursor '<json>'` (a headers cursor or a saved bridge cursor) pages forward, oldest first. Filters `--agent`,
  `--type`, `--query` (case-folded heading text; `--search-body` also bodies), `--preview N`, `--no-headings`,
  `--json`. A row: `index`, `anchor` (a prefix of the cursor anchor), `agent`, `time`, `type`, `id`, `qualifier`,
  `summary`, `part` (0 = live file, else the archive's epoch), `archive`, `line`, `body_chars`, `heading`.
- `collab.py fetch <channel>`: full bodies by `--index N`, `--range A-B`, `--anchor PREFIX` (an ambiguous prefix is
  reported, not guessed) or `--id ID` (all repeatable), within `--max-chars`; `missing` names what was not found.
- States as `read_after`: `rotation_hold` (exit 8, MCP `isError`), `migration_hold` from an unverifiable bridge
  cursor (exit 2), `cursor_mismatch` (no rows; the cursor at the end). Bad selectors exit 2.
- Python: `ChannelStore.headers(...)` / `fetch(...)`; MCP: `collab_headers` / `collab_fetch`
  ([collab-mcp.md](collab-mcp.md)).

Config: `collab.headers` in `config.json`, all optional: `enabled` and `fetch_enabled` (the switches, default
true; `collab.py headers|fetch <channel> --set-enabled on|off`), `page_size` (50), `page_size_max` (500),
`preview_chars` (80), `preview_max` (500), `anchor_chars` (12), `field_chars` (200), `query_chars` (200), `fetch_max`
(20 entries), `fetch_chars` (100000 body characters). A switch off refuses that command (exit 2; MCP
`{"ok": false, "reason": "headers_off" | "fetch_off"}` and the tool is unlisted); every other read is unchanged. An
invalid block turns both off and names its `problems` in the refusal and in `headers.status`; it never disables the
collab service. A read bounded below the live file (`--until`, or `fetch` by index or range only) reads and verifies
only the archives it needs, so a damaged later archive holds just the reads that touch it.

## Task leases

Enable the MCP task lease tools with `COLLAB_TASK_CLAIMS=1`. Unpinned shared servers accept self-declared
owners, so the `force` flag is advisory. Use a server pinned to each agent's prefix for multi-agent coordination.

## Rotating a long channel: `collab.py rotate`

A busy channel grows without end. `rotate` moves its oldest entries into a sealed, byte-exact archive and keeps the
newest ones in the channel. It is **off by default and never runs by itself**: nothing rotates a channel unless you
turn the switch on, rehearse the rotation on a copy (`--rehearse`) and run `--apply`.

```sh
collab.py rotate <channel>                        # dry run: what would move, or why nothing would
collab.py rotate <channel> --set-enabled on       # the switch (workflow_rules.collab_rotation.enabled)
collab.py rotate <channel> --rehearse [--keep-copy] [--json]  # the real --apply on a private copy; writes a receipt
collab.py rotate <channel> --apply                # rotate (needs a passing receipt while require_rehearsal is on)
collab.py rotate <channel> --set-require-rehearsal on|off  # the rehearsal gate (…collab_rotation.require_rehearsal)
collab.py rotate <channel> --status [--json]      # switch, epochs, any pending cutover; exit 8 on a hold
collab.py rotate <channel> --recover              # finish or undo an interrupted rotation
```

`--keep-entries`, `--min-age-hours` and `--rotate-above-bytes` override the config for one run (a rehearsal and the
`--apply` it covers must use the same values). The settings live in
Fleet Watch's `config.json` under `workflow_rules.collab_rotation` (defaults in [config.example.json](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L510)):

| Key | Default | Meaning |
|---|---|---|
| `enabled` | false | `--apply` refuses (exit 2) while this is off. Dry runs and `--status` always work. |
| `keep_entries` | 500 | The newest entries always stay in the channel. |
| `min_archive_age_hours` | 72 | Only entries at least this old move. An entry without a readable time stops the cut. |
| `rotate_above_bytes` | 4194304 | Smaller channels aren't rotated. |
| `max_channel_bytes` | 67108864 | A larger channel is refused rather than read into memory. |
| `lock_heartbeat_s` | 5 | How often the rotation refreshes the channel lock (must be under half of `AGENT_COLLAB_LOCK_STALE`). |
| `replace_retry_s` | 60 | How long the cutover retries a Windows sharing violation while a reader still has the channel open. |
| `require_rehearsal` | true | `--apply` refuses (exit 2) without a passing, matching, fresh rehearsal receipt. False rotates as before. |
| `rehearsal_max_age_hours` | 24 | How old a rehearsal receipt may be for `--apply` to accept it. |

**What it writes.** Epoch N's archive is `<stem>.rotated/<stem>.seg-NNNN.md` beside the channel: the channel's
first bytes up to the cut, unchanged, read-only. The journal `<name>.rotation.json` records each epoch (archive
digest, entry and section counts, heading counts, delivery keys, line shift, the previous record's digest). The
channel keeps its preamble, gains one marker line above `## Log` naming the newest epoch, and keeps its tail byte for
byte.

**How it stays safe.** The rotation holds the channel's post lock for the whole run and keeps it fresh, so posts wait
(and retry) instead of racing it. It refuses while a post's delivery intent is pending or an unjournalled archive is
in the way. The steps are journalled: *sealing* (archive written, flushed and re-read), *prepared* (new channel built
from the current bytes, appends since the plan carried over, then swapped in with an atomic replace), *committed*.
A crash at any step leaves a state `--recover` can finish forward or undo, and readers hold until then.

**Rehearsal (`--rehearse`).** Before a channel is rotated for real, the same `--apply` runs on private copies of the
channel, its journal and its archives in a new temp folder, with the same settings (the `enabled` switch is ignored
for the copies only). The live files are only read, never locked: the copy is taken when every file's size and mtime
are the same before and after it is read (up to 5 tries; otherwise the rehearsal fails with `live_changed`), and the
live files must still have the same bytes and mtimes when the rehearsal ends (else `live_changed` too). Each check
is reported by name (`--json` for the whole report):

- *Parity*: the copy's full history read through the `"markdown"` and `"indexed"` stores (the index in the temp
  folder) agree with each other and with the history before the rotation, entry by entry: count, order, SHA-256 of
  heading and body, delivery keys and absolute line numbers.
- *Cursors*: a cursor at the end, one in the middle of the archived entries and a migrated bridge cursor
  (`adopt_bridge_cursor`) resume in both modes with the same entries as before (no replay, no skip), and an entry
  appended afterwards is delivered once.
- *Boundary append*: an entry appended right after the journal says *prepared*, before the cutover re-reads the
  channel, is carried over exactly once.
- *Crash recovery*: a crash after *sealing* and one after *prepared*, each finished or undone by `--recover`, end
  in parity again (and the undone one rotates again).
- *Index*: the copy's index is built before the rotation and dropped by it.

A passing rehearsal writes its receipt to collab's local state folder for the channel (`AGENT_COLLAB_STATE_DIR`,
`.collab/.state`, or [<stem>-<hash>](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L556)) as `<stem>.rotation-rehearsal.json`: schema and
version, the channel and its identity, the live bytes' size and SHA-256 (plus the journal's and each archive's), the
settings, the plan, every check, the time and the Fleet Watch version and commit. A failed rehearsal removes any
earlier receipt (a read-only one is made writable first), and so does one stopped by a hold or any other error (the
CLI exits 10 for an OS error). A receipt that can't be removed (a POSIX `0500` state folder) is overwritten in place
with a withdrawn one (`"passed": false`) that `--apply` refuses. If that fails too, the CLI says so and exits 11:
`--apply` would still accept it, so delete it by hand. An existing receipt must be a regular file with one link; a
hard link (to the channel, say) is refused like a link and never read, chmod-ed, rewritten or removed. The receipt
folder must not lead into the channel's live files (the channel, its journal, its archive folder), and neither the
receipt nor a folder on its own path (below the folder it shares with the channel) may be a link or junction:
otherwise the rehearsal is refused (exit 2) before it writes or removes anything, and `--apply` refuses any receipt
there. The copies are deleted unless `--keep-copy` names where they stay. Exit codes: 0 passed (or nothing to
rotate), 10 failed, 11 failed but the old receipt can't be removed or overwritten, 8 the live rotation state holds, 9 the store is off, 2 refused (no channel, too large, an unsafe
receipt folder).

**The gate.** While `require_rehearsal` is on, `--apply` checks the receipt under the channel lock, after the plan and
before anything is written, and refuses (exit 2, nothing changed) when there is none, it can't be read or is another
version, it did not pass, it is for another channel, its settings differ (all but `enabled`, `require_rehearsal` and
`rehearsal_max_age_hours`), it is older than `rehearsal_max_age_hours` (or from the future), the rehearsed bytes are
no longer the start of the channel (appends since are fine), or the journal or an archive's digest changed. A dry run
shows the same verdict as `rehearsal:` without refusing. `--set-require-rehearsal off` (or `require_rehearsal: false`)
rotates as before. Gate or not, before the intent is journalled every committed archive is read and verified against
the journal, and the archive folder and the new archive must be plain or absent (no link or junction): otherwise the
rotation holds (exit 8) with nothing written. `--recover` checks the archive folder and archive the same way before it
seals, keeps or removes anything.

**The read index after a rotation.** With the store `"indexed"`, a committed epoch (by `--apply` or `--recover`)
drops the channel's read index while the channel lock is still held, so the next read rebuilds it from the verified
Markdown and archives; old and new generations are never mixed. Dropping is chosen over rebuilding in place because
it can't half-finish: a failed drop is reported as `index: degraded` (with `collab.py index <channel> --drop` to clear
it) and never fails or undoes the committed rotation, and the index still checks every stored part against the journal
on each read and replaces what doesn't match. `"markdown"` touches no index.

**Readers.** `watch`, `scan`, `check`, `post`, the collab MCP server, Coach intake and the workflow audit read the
journal. Entry indexes, `expect_total`, watch keys (heading occurrences), delivery keys and audit line numbers stay
what they were before the rotation; older entries are read back from the archives (verified against the journal)
when a reader needs them. A delivery key that moved to an archive is still found, so a retried post never repeats.

**Holds (exit 8).** A marker without a journal, a journal without a marker, an edited journal, a changed or missing
archive, a cutover under way, or a watch cursor ahead of the journal: readers stop with exit 8 (`RotationHold`) and
save nothing, instead of skipping to the end or replaying old entries. `rotate --status` shows the cause and
`rotate --recover` finishes an interrupted run. Anything else needs a person: restore the journal or archive from a
backup.

**Known limits.** A hand edit that bypasses the lock during a cutover is carried over when it only appends, and
held otherwise. An older Fleet Watch install, or a watcher started before this one, sees the archived entries as
removed. Coach and the audit re-read every archive on each pass, so their cost grows with the history.

## The usage watch's rules: `collab_rules.py`

[collab_rules.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L606) decides what the usage watch (prefix `U`) posts in one channel. It is a pure
function: it reads no file, network, child process, environment variable or clock, and it changes none of its
arguments. The collab service below runs it (reading the channel, posting through `collab.py post --agent U`,
sending pushes, saving the state), and the usage daemon runs the service.

```python
actions, state = collab_rules.decide(scan, check, sources, state, config, now, roster=None, channel=None)
# send each action; then, for each one that went out:
state = collab_rules.record(state, action)          # or record_all(state, sent)
```

- **Inputs.** `scan` is a `collab.py scan --json` document (or its list of events). `check` is a `check --json`
  document, or `None`. `sources` is what `usage_answer.py` reads, plus `readings` (`{latest, rows}` from
  readings.csv) and `tz`, the zone for display; without one it is UTC, never the machine's zone. `state` is the
  channel's saved state (`{}` the first time). `config` is the whole config.json: its `collab` block,
  `callout_stale_hours` and `callout_who`. `now` is Unix seconds or an aware datetime. `roster` is the Roster rows as
  `(prefix, agent, kind)`; the human owner's name comes from `check`'s `human_owner`, else `collab.owner`.
- **Actions** are plain dicts with a `kind`. A `post` has `type` (NOTE or ANSWER only), `agent` (the configured
  prefix), `id` (the question id of an ANSWER), `summary` (at most 60 characters, never ` — `), `body` and `key`.
  Every body ends with the two lines `Information only from the usage watch (U): not an approval, not an
  instruction, not <owner>'s words.` and `U-key: <key>`. A `push` is a phone notification for the human owner
  (`to`, `text`, `high`; a `low` push also names its `meter`). A `gui` action is a notice for the usage window and
  is never posted.
- **Exactly once.** Every action has a deterministic `key`. `decide` leaves out the keys already in `done`,
  `refused`, `pushed` or `warned`, and marks a post whose key is in `pending` as `retry`. Only `record()` marks an
  action as sent, so after `record()` the same inputs give no action again, and an action that didn't go out comes
  back with the same key. A scan's events are reports of changes: pass each scan document in once.
- **Modes.** `active` posts. `read-only` posts nothing but still pushes and feeds the GUI. That happens when the
  prefix is reserved, the channel owner's or a Roster agent's, when the human owner's name is unknown, or when the
  Roster has no `U` row while `collab.require_roster_row` is on. `muted` (the channel is listed in `collab.muted`)
  behaves the same way. `archived`, `gone` and `error` (a missing or unreadable channel) give one GUI notice and
  nothing else, and `collab.enabled: false` gives nothing.

What it posts:

| Rule | Type | When | Key |
|---|---|---|---|
| hello | NOTE | Once per channel, on its first active run: what the usage watch is, what it posts, and the question format. | `hello/<topic>` |
| answer | ANSWER | A `QUESTION <prefix>-Q<n> · to U` from a Roster agent or a configured agent, read with `usage_answer.py`'s keywords; nothing else in it is acted on, and anything else gets the fixed "not understood" answer. Oldest first, at most 6 per asker per 10 minutes, and marked late after `answer_within_s`. Questions already older than `answer_backlog_min` when first seen get one closing ANSWER per run of ids, such as `S-Q3-S-Q5`. | `answer/<id>` |
| warn | NOTE | Log anomalies from the scan: an entry posted as the human owner, an entry under `U` that the watch didn't post, an entry inserted mid-log, removed, changed or reordered, an off-format heading. Bundled, at most one NOTE per `warn_every_min`. Other scan warnings go to the GUI only. | `warn/<sha>` |
| low | NOTE | `USAGE LOW <who> <meter> <pct>%` when a fresh meter reading (not the ledger estimate, not a self-report) reaches 99% (80 and 90 dropped 2026-11-08). Once per reset. The state and keys are shared with `usage_callout.py low`. | `low/<who>/<meter>/<band>/<reset>` |
| stale | NOTE | `USAGE READING NEEDED` when the newest readings.csv row is older than `callout_stale_hours` (0 turns it off), at most once every 6 hours. Shared with `usage_callout.py stale`. | `stale/<6 h slot>` |
| nag | NOTE | Findings without a reply for `nag_after_min`, and needs-user items not listed before. At most one per `nag_every_min`, and once every 4 hours while the list is unchanged. | `nag/<sha>/<4 h slot>` |
| note | NOTE | Every agent's usage status, once per `note_every_min` slot, while an agent has posted within `active_window_min`. | `note/<slot>` |
| balance | NOTE | Off unless `collab.balance_reminder` is `true` (default `false`). The generic balance reminder from the caller's unverified `<skill>/daemon/balance_input.json`, at most once per task/owner pair per cooldown; any doubt abstains with a reason code, and a post in doubt is held for good. With `collab.balance_spend` (default `true`) it also tells an agent that is under pace by a threshold that scales with the time left to pick up work, naming its top work-queue item or a standing task, at most once per agent per hour; never an agent at or over pace. With `collab.balance_pace_states` (default `true`) the configured pace agents instead get an under / on / over pace NOTE, once per hour per state, a state change after 15 minutes ([Pace states](WORK_PACING_ADVICE.md#pace-states-for-metered-agents)). See [WORK_PACING_ADVICE.md](WORK_PACING_ADVICE.md#balance-reminder-in-the-collab-service-slice-2) and [Under-pace spend reminder](WORK_PACING_ADVICE.md#under-pace-spend-reminder). | `balance/<pair>/<best>/<bucket>`, `balance/spend/<agent>/<hour>`, `balance/pace/<agent>/<state>/<15min>` |
| dispatch_gate | NOTE | On unless `collab.dispatch_gate_posts` or `dispatch_gate.posts` is `false`. One line per open/hold change of a metered agent pool, read from `<skill>/daemon/team_gate.json` (written by the daemon) and addressed to the pool's dispatchers. It goes to `dispatch_gate.channel`, else the balance reminder channel, else the first `collab.channels` entry. The first sight of a pool announces only a hold, and a pool gets at most one line per `post_min_gap_s` (15 minutes). A gate document older than `doc_max_age_s` (10 minutes) is ignored. A pending or refused key holds that pool for at most `stuck_after_s` (30 minutes), retried without double posting. Switching the gate off or on posts one line each. See [DISPATCH_GATE.md](DISPATCH_GATE.md). | `gate/<pool>/<state>/<since>`, `gate/_switch/<on\|off>/<since>` |

It pushes to the human owner: each USAGE LOW band (once per reset, also in read-only and muted channels), each
needs-user item and each `NEEDS <owner>` NOTE (once, as the posting agent's claim), and three anomalies (an entry
posted as the human owner, an entry under `U` the watch didn't post, a removed entry). `collab.push` turns each kind
off. Text that looks like a secret is never quoted in a post or a push.

Every post passes one check before it is returned: NOTE or ANSWER, the configured prefix, the summary and footer
rules above, and no body line starting with `#`. A post that fails it is never returned; a GUI error notice takes
its place. The tests are in `tests/test_collab_rules.py`.

## The collab service: `collab_service.py`

The I/O half of the usage watch: it reads each channel with collab.py, runs `collab_rules.py` on what it read, and
carries out the result. The usage daemon runs it as two threads, `usage-collab` and `usage-meters`:

- **When.** Only the long-running daemon starts it, once it holds `daemon.lock` and before its first poll. `--once`,
  `--test-alert` and a daemon that exits at start because of `stopped.json` never start it. The daemon's start line
  in `daemon.log` ends `collab on` or `collab off (<reason>)`, and the service's own lines follow with `collab: `
  first.
- **Turning it off.** `usage_daemon.py --no-collab` starts no service threads. So does `"collab": {"enabled":
  false}` in `config.json`, but the daemon reads it only at start: a change to `collab.enabled` takes effect at the
  next daemon start ([Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L673) then `--start`, or an update's restart). Set to false while the service
  runs, it stops reading channels, posting and pushing, and drops its channels from `service.json`. Its threads keep
  running until the next start: `service.json` (with `enabled: false`) and `headroom.json` are still written, and
  the codex meter is still read at the idle cadence when the service reads it itself.
- **Meters.** The service reads only the codex meter. When `meters` in `config.json` lists codex (the default), it
  starts no `codex app-server` of its own: it uses the daemon's reading from the `status.json` document each poll
  hands it, with that reading's own `as_of`, `checked_at` and `stale`. The daemon reads codex once per `interval_s`
  (120 s by default, and never more often than every 60 s), so a waiting query gets no newer reading than that, and
  `collab.codex_bin` isn't used. When `meters` leaves codex out, the service reads it itself, as described below,
  only while `collab.agents` names an agent on the codex meter. The default `S` agent, used when `collab.agents`
  names none, starts no `codex app-server`: its answers say the codex meter is not in `status.json`. Whether
  `meters` lists codex is decided at daemon start (the daemon reads `meters` only then). The `collab.agents` rule
  is live: the service reads `config.json` again when it changes, so adding or removing a codex-meter agent starts
  or stops its own codex reads at its next meters tick, without a restart (after a removal its last own reading is
  dropped too). The daemon's `collab: codex meter:` line in `daemon.log` says which case applies at start.
- **Pushes and stopping.** Its pushes go out on the daemon's alert thread, as written (`--no-alerts` drops them).
  The daemon's own `USAGE LOW` callout already pushes each band of the meters `meters` lists, so for those meters
  the service records the band without a second push; it still pushes `USAGE LOW` for a codex meter it reads
  itself. Every way the daemon exits (a stop signal, `stopped.json`, a crash, a restart) stops the service first,
  before `daemon.lock` is released or the restart starts the new copy: a stop that fails or runs past its bound
  (each child's 5 s grace, 5 s for the threads, 2 s more) is logged and left behind. A skill copy without
  `collab_service.py`, or a service that can't start, is logged and the daemon runs without it. On Windows,
  `schtasks /End` ends the daemon from outside, before it can stop the service. So [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L695), an install
  over a running daemon and `--uninstall` first ask the daemon to exit on its own through `stopped.json` and wait
  up to 30 s for it. Only then do they end the task. An install or uninstall deletes its own `stopped.json` again
  afterwards. A `stopped.json` wins over a pending `restart.flag`: the daemon exits instead of restarting, and the
  next start only deletes the flag. `--stop` gives a launchd or systemd service it stopped 20 s more to end the
  daemon; on Windows `/End` ends the task's process at once, which keeps `--stop` inside the usage window's 60 s.

To run one cycle by hand:

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L704)

`--once` reads no codex meter, writes no `headroom.json` and sends no pushes (it lists them). `--dry-run` also posts
and saves nothing, and scans a copy of the Watcher state. `--skill DIR` and `--config FILE` point it at another skill
folder or config file (the defaults are the folder above `scripts/` and its `config.json`); `--collab PATH` names the
collab.py to run.

- **Channels.** `collab.channels`, plus every `.collab/*.md` carrying the channel marker in a `collab.repos` folder.
- **Reading.** Every `poll_s` (10 s) each channel and its `archive/` folder get a stat check. Only on a change, or
  every `rescan_s` (300 s), does it run `collab.py scan --json` and then `check --json`. collab.py always runs as a
  child and is never imported. A prefix the rules refuse is never scanned, so no other agent's Watcher state moves.
- **Children.** stdin closed, no console window, `-I -B -X utf8`. They are killed with their children after 20 s
  (scan, check) or 30 s (post). A cycle longer than 3 x `poll_s` logs `collab cycle slow (<step>)` and skips the
  next cycle. A crash backs off 10, 30 and 60 s, then 5 min, and each distinct error is logged once. The codex
  `app-server` child that reads the meter is tracked the same way, so stopping the service kills it too.
- **Posting exactly once.** Every post carries a `U-key: <key>` line. The service marks the key pending, with the
  sha256 of the body it is about to post, then posts through `collab.py post` (append only) and writes the header to
  its ledger. Before posting, it looks for the key in the channel. A ledgered entry means done. An entry its own post
  wrote just before a crash is adopted only when all of these hold: the key is pending, collab.py's `posted-by-U.log`
  has the header, the header is at most 60 s older than the pending mark, and the entry's body has the hash taken at
  the mark. Without that hash (a key marked pending by an older version) nothing is adopted. Any other `[U]` entry
  with the key is a forgery: it gets a GUI notice and the real entry is posted after it. When a post exits 5, the
  entry counts as posted only if exactly one new entry appeared and its body is this post's; any other new entry
  refuses the key for good.
- **Forgeries anywhere.** Each cycle the service checks every `[U]` entry against its ledger, not only the key it is
  about to post. collab.py's Watcher misses a forged entry whose header was also added to the shared posted-by log;
  the sweep warns about it once, the Watcher's way. A forged `[U]` ANSWER never closes a query, so the real answer
  still goes out. The sweep settles entries by key set, never by place in the file or by stamp: an entry is settled
  when the ledger has it or its key (occurrence and header, as the Watcher keys entries) is in the set kept in the
  channel's state, so an entry inserted mid-log or stamped in the past is checked like an appended one. The first
  sweep of a channel puts every entry already there in the set as legacy and warns about none of them: posts made
  before the service ran, or by hand, were never ledgered. After that a key joins the set only once the ledger has
  it (so it stays settled after the ledger rotates). A key leaves the set 14 days after its entry leaves the file,
  so a settled entry removed and put back is not taken for a forgery. A `[U]` entry posted by hand
  (`usage_callout.py`, for example) is warned about too.
- **Answers never wait for a meter.** The `meters` thread reads the codex meter every `meter_cache_s` (120 s) while a
  channel is active or the GUI is open, and every 15 min otherwise. It writes `<skill>/daemon/headroom.json` every
  60 s, after each reading and as soon as the daemon's first `status.json` reaches it. An ANSWER uses the cached
  reading and says how old it is.
- **Config.** `config.json` is read again when it changes. A bad `collab` block keeps the last good one, or keeps
  the service off when there is none yet, and the error shows in `service.json`.
- **Read-only cases.** A channel saved as UTF-16 is only read, since collab.py appends UTF-8. Before each post the
  service reads the channel again; if it was saved as UTF-16 since the cycle read it, no more posts go to it that
  cycle, and pending keys stay pending until a later cycle can check them. A prefix that is the
  human owner's initial or name, `Q`, the channel owner's or a Roster agent's is refused; a prefix that isn't 1 to 4
  letters is a config error.

| File | What |
|---|---|
| `<skill>/daemon/collab/service.json` | Each channel's state, warnings and errors, for the GUI; written each cycle. |
| `<skill>/daemon/collab/posted-U.jsonl` | The ledger: one line per post (channel, header, key, sha256). It rotates to `.1` at 1 MB. |
| `<skill>/daemon/collab/service.log` | The log; it rotates at 1 MB. |
| `<state>/<topic>.usage-service.json` | The service's state for the channel: pending keys (with their body hashes), posted keys, the ledger sweep's settled key set and the rules' own state, under a lock file. |
| `<state>/<topic>.usage-callout.json` | Shared with `usage_callout.py`: LOW bands and the last stale note. |
| `<state>/<topic>.watch-U.json` | collab.py's Watcher state for `scan --agent U`. |

`<state>` is collab.py's state folder: `.collab/.state` for a channel in `.collab/`. Locks are taken in one order:
the service state, then the callout state, then collab.py's channel lock inside the post child; the ledger's lock comes
only after that child exits. The service never writes `status.json`, `TREE.md`, anything in `archive/`, or a channel
other than through `collab.py post`. The tests are in `tests/test_collab_service.py`.

## The collab tool: `usage_collab.py`

The owner's commands for the collab service, and the GUI's. Each prints plain text, or one JSON document with
`--json`: `{"v": 1, "cmd": "<command>", "ok": true}` plus the command's own fields, and `error` when it failed.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L774)

`--skill DIR` and `--config FILE` point any command at another skill folder or config file (the defaults are the
folder above `scripts/` and its `config.json`).

- **Channels.** `list` gives every channel the service watches, in its order (`collab.channels`, then each
  `collab.repos` folder's `.collab/*.md` with the marker, but `TREE.md` and `PROTOCOL.md`), with where each comes
  from, whether it is there with the marker, and the `collab.muted` entries that mute it. Paths are compared the way
  the service compares them: `~` expanded, made absolute, links resolved and, on Windows, case folded, so
  `C:\work\.collab\t.md` and `c:/work/.collab/../.collab/t.md` are one channel. `add` refuses a file without the
  channel marker, `TREE.md`, `PROTOCOL.md` and anything in `archive/`, and changes nothing for a channel already
  watched (configured, or found through a repo). `remove` refuses a channel watched only through `collab.repos`
  (mute it instead). When a repo still finds a removed channel that was muted, under a spelling the mute doesn't
  match (through a link, say), `remove` mutes that spelling too, so the channel stays muted (`muted_kept`). `mute`
  adds the channel's path to `collab.muted`; `unmute` removes the entries that mute it, and refuses an entry that
  mutes other channels too (a folder, say) unless `--broad`. `prune` drops the `collab.channels` entries whose file
  is gone: `archived` when `archive/` beside it has a copy, `missing` otherwise. It looks again after half a second
  before dropping anything, so an editor's delete-and-rename isn't taken for a removal. It never drops a relative
  entry, which each reader resolves against its own folder, but lists it under `kept_relative`.
- **Writes.** The channels commands are the only writer of `collab.channels` and `collab.muted`. They never change
  `collab.enabled` or any other key, and never create `config.json`: a missing one is refused before anything is
  touched. Each one holds an OS lock on `config.json.lock`, as the daemon holds `daemon.lock`: waited for in short
  random steps, and dropped by the OS when the run ends or dies, so a crashed run leaves no lock to take over (the
  empty file stays). It reads the file again under the lock, and refuses a file that is empty, starts with a
  byte-order mark, isn't UTF-8 or valid JSON, has a key twice in one object, isn't an object, or has a `collab`
  block the service would refuse; a read-only file is refused when there is a change to write. Nothing is written
  then. Otherwise it rewrites only the changed values in the text, so the key order, indentation, line endings and
  every other byte stay. When that result can't be checked to parse back to exactly the wanted document, the whole
  file is written in its own indentation instead, and the JSON says `"format": "rewritten"`. The new text goes to a
  temp file in the same folder, which then replaces `config.json` (`os.replace`, retried for about 1.5 s while a
  Windows reader holds the file), so a reader sees the old file or the new one. When the file changed between the
  read and the replace (an editor's save), the edit starts again from what is there now, up to 3 times. `--dry-run`
  takes no lock and writes nothing; `--lock-timeout S` (30; a number of seconds, 0 or more) bounds the wait for the
  lock. The service reads `config.json` again when it changes, so a change takes effect at its next cycle.
- **Other writers.** [install.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L821) copies `config.example.json` to `config.json` only when there is none, and keeps
  it on every install and update; `usage_update.py` never replaces it; the daemon, the GUI and the other scripts
  only read it. A hand edit is safe too: the tool reads the file under its lock and doesn't replace one that changed
  after that read.
- **Roster row.** `roster-row` prints U's row, with the channel template's seven columns, from `config.json`
  (`collab.prefix`, `poll_s`, `answer_within_s`) and `VERSION`, for the channel owner to paste below the Roster's
  last row. The service, `collab_rules.py` and the GUI take it as U's row (its kind starts with `script:`), so a
  read-only channel turns active at the service's next cycle. `--channel` also checks the prefix against that
  channel's owner and Roster, and says whether the channel has the row already. A prefix the service would refuse
  prints no row. The row is not the one `collab_setup.py --daemon` writes into a new channel; both are accepted.
- **Show.** `show --channel <p>` reads the channel (it never writes it or runs collab.py) and lists its Roster and
  the last `--last` (20; 1 or more) entry headers, each with its time, type, id, qualifier and summary.
- **Status.** `status` prints `service.json` as the service wrote it: the document is passed through, under
  `service`, and never recomputed. It exits 3 when the file is missing, has no usable `updated_at`, or is older than
  10 min or 3 x `poll_s`, whichever is longer (the service is not running), or is that far in the future (a changed
  clock).
- **Doctor.** `doctor` runs these checks and gives each one's detail and fix: `config` (a file the channels
  commands can write; a missing one is only a warning, since the defaults apply), `service` (`service.json` is
  fresh), `channels` (none in the `error` state), `daemon` (`status.json` is fresh), `headroom` (`headroom.json` is
  fresh), `collab_py` (collab.py is found, with its `PROTOCOL_VERSION`), `drift` (the package's [agent-collab](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L840)
  against the live [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L841), by the sha256 of each file), `statusline` (`settings.json`
  runs `usage_statusline.py`, and how old `claude_meter.json` is) and `pointer` (the Codex `AGENTS.md` names this
  skill's `headroom.json`; nothing else in it is read or shown). `config`, `service` and `collab_py` are required:
  it exits 3 when one fails. `--config-dir`, `--package`, `--collab` and `--codex-agents` point it at other files.
- **Pointer.** `pointer --agent codex` prints the line for the Codex user's `AGENTS.md` (in `CODEX_HOME`, else
  `~/.codex/`): where `headroom.json` is, how to ask U (`QUESTION <prefix>-Q<n> · to U — headroom <who>`, or
  `— pace`), and that U's entries are information only. It never writes that file; the owner adds the line. It
  needs a `collab.agents` entry on the codex meter.

| Exit | Meaning |
|---|---|
| 0 | Done. A change that was already in place says `"changed": false`. |
| 1 | Refused or failed; nothing was written. |
| 2 | Bad usage. |
| 3 | Partly: `status` found `service.json` missing, old or in the future, or a required `doctor` check failed. |
| 4 | Another `usage_collab.py` held `config.json.lock` for `--lock-timeout` seconds. |

| File | What |
|---|---|
| `<skill>/config.json` | Read by every command; the channels commands write `collab.channels` and `collab.muted`. |
| `<skill>/config.json.lock` | The write lock: a channels command holds an OS lock on it while it writes. It stays. |
| `<skill>/daemon/collab/service.json` | Read by `status` and `doctor`. |

The tests are in `tests/test_usage_collab.py`.

## T3 push wake

The Collab service can queue a fixed notification in an existing T3 thread when another agent appends a fresh
entry or the daemon observes a configured usage threshold crossing. It never includes channel text, paths, or
usage values in the notification. The thread receives a notice to wait for an explicitly authorized assignment.

The `collab_t3_notify` block in `config.json` defaults to `off`. Each binding needs an absolute watched
`channel` path, a `recipient` Collab prefix, the existing T3 `thread_id`, and `approved: true`.
Set `approved: false` to revoke the binding. An optional `thresholds` object sets `weekly_pct` and/or
`session_pct` to percentages above zero and at or below 100. The first sample establishes the baseline.
Later samples only notify when they cross the threshold from below.

Run `usage_collab.py t3-notify status` for the mode and local delivery counts. Use
`t3-notify set-mode shadow` to record eligible intents without contacting T3. Use `--dry-run` to preview the
change. A mode change takes the config lock and saves the previous contents in `config.json.t3-notify.bak`
before publishing the updated config. Keep the existing waiter running through the 24-hour shadow verification
and the separately authorized cutover.

The ledger is `daemon/collab/t3-notify.sqlite3` under the installed skill. Each event and thread gets one
durable claim. An accepted T3 acknowledgement matching the thread supplies the receipt. Timeouts, missing
receipts and interrupted sends remain held within the event window and are never resent. The first scan after
startup or config changes establishes a fresh baseline. The service checks that the channel is still enrolled
at handoff. New claims remove expired claims and their receipts. Status shows how many retained claims are
held without a receipt and how many new claims the ledger limit has refused. The service reports when the
per-cycle candidate limit causes additional wakes to be skipped.
Live mode uses the T3 desktop CLI installed in `~/.t3/bin`.

## Pre-wake cold-cache check

An idle agent's prompt cache expires after its provider TTL. The first turn after that rewrites the whole
context at full price. `prewake.py` decides, before a wake is sent, whether the thread should instead start
in a fresh context and restore from its bookmark and handoff. The check only reads T3's `statev2.sqlite`.

`prewake.py check <thread_id>` prints one JSON decision: `fresh`, `reason`, `idle_s`, `used_tokens`, `ttl_s`,
`handoff_fresh` and `measured_cold_hit`. It fires (`reason: cold_cache`) only when all of these hold:

- the thread has no active run, no streaming message and no pending runtime request;
- its provider is not excluded (Codex is excluded in v1) and has a TTL in `ttl_s` or `ttl_override`;
- it has been idle longer than the TTL plus `ttl_margin_s`;
- its reported context is at least `min_tokens` (Claude's newest report is used unless a fresh-context run
  happened after it);
- the configured handoff exists and was written no more than `handoff_slack_s` seconds (default 10, at most
  300) before the last completed run ended (else `stale_handoff`), and the bookmark, when configured, exists.
  The slack covers the Stop hook writing the handoff before T3 records `completed_at`; `0` is strict. Both
  must be readable, nonempty regular files: a directory or empty file in their place gives
  `handoff_unusable` or `bookmark_unusable`.

Any other case returns `fresh: false` with the reason, and the wake is sent normally. `measured_cold_hit`
reports the cache share of the newest turn after a gap, as calibration data for the TTL table.

The `prewake` block in `config.json` sets defaults. A wake bridge passes per-subscriber overrides
(`enabled`, `dry_run`, `handoff_path`, `bookmark_path`, `min_tokens`, `ttl_override`). It is off by default.
With `enabled: true` and `dry_run: true` the decision is logged to `~/.fleet-watch/prewake/decisions.jsonl` and
the wake is unchanged. Live mode prefers `t3 thread send --fresh-context` when `t3 thread send --help`
advertises it. Otherwise it issues a two-minute `mcp-client` session, calls `t3_thread_send` with
`freshContext: true` on the loopback T3 server, and revokes the session. Each `(thread, last run)` fires at
most once. A failure before the fresh send is made (initial state check, no CLI, no loopback server, session
issue or MCP initialize failure) or a refused claim falls back to the normal wake. Once the fresh send has
been made, a timeout, error, or a missing or malformed receipt is logged as `action: delivery_unknown`
with `delivered: false`.
The wake may have landed, so the claim is kept and no normal wake follows. If prewake setup fails or dry-run
policy rules out a fresh send, the companion bridge can send one normal wake. An ambiguous result from
either the fresh send or the fallback leaves the bridge's pending token in place for reconciliation.
Right before the fresh send (after the CLI probe, and after MCP initialization), the thread is read again. An
unreadable snapshot, a new run, a live or archived thread, a changed or excluded provider, or an unusable
handoff or bookmark cancels the fresh send. The normal wake goes out after revoking any MCP session.
`prewake.py transports` shows which transports are available.

`check` and `send` take `--config` (a `config.json` with a `prewake` block), `--handoff`, `--bookmark`,
`--min-tokens`, `--ttl` (TTL override in seconds), `--handoff-slack` (seconds a handoff may predate the last
completed run; sets `handoff_slack_s`) and `--db` (the `statev2.sqlite` path). `prewake.py send
<thread_id> -` reads the wake text from stdin; it sends a normal wake unless `--enable` is given, and stays in
dry-run unless `--live` is also given.

A subscriber with a measured restore budget can configure a cost comparison before the fresh send. See the [cost model and offline bridge replay](PREWAKE_COST.md).

`prewake_replay.py [INPUT|-] [--config CONFIG.json] [--estimator JSON]` replays the offline three-way
estimator (`prewake_estimate.py`) over historical JSONL records (a file, or `-` for stdin). It prints one JSON
summary and sends nothing. It calibrates cache-hit odds and the TTL per stable `(provider, model, prefix_id)`
prefix. Incomplete records, bad clocks, negative elapsed times, clears and compactions are left out. A TTL is
tagged `measured` only with at least `min_ttl_samples` observations. `--config` reads a `config.json`, using
its `prewake` block and an optional `prewake_estimator` block. `--estimator` is a JSON object that overrides
estimator settings such as `decision_margin_ratio`, `max_clock_skew_s` and `min_ttl_samples`. The replay always
evaluates as enabled. Bad settings or an unreadable input exit 2 with a JSON error.

## Adding an agent

1. Pick a prefix of 1–4 alphanumeric characters starting with a letter. Use the reserved prefix rules above.
   With `AGENT_COLLAB_OWNER=Robin`, `RV` is available for Review.
2. For a new channel, include the agent in `--agents`, for example `BL:Build,RV:Review`. For an existing
   channel, ask its owner to add a row with the same seven Roster columns.
3. The human owner adds the protocol §8 pointer to the new agent's user-level instructions.
4. The agent posts a NOTE with its tool and model, contact method, check interval and strengths. The
   channel owner copies those details to the Roster.
5. The agent follows the channel rules for checkout ownership, append-only posts and git authorization.

## Shipped collaboration compatibility

- `AGENT_COLLAB_OWNER` accepts one word of 1–32 letters and supplies the reserved name and initial.
  The templates substitute `{{HUMAN}}` and `{{HUMAN_INITIAL}}`. The `TREE.md` parser matches
  reassignment records in the form `by <OWNER> (relayed by <prefix>)`.
- `AGENT_COLLAB_OWNER_ALIASES` (comma-separated words of 1–32 letters, empty by default) lists earlier owner
  names that `TREE.md` replay and the approval wait report still accept after an upgrade. They add to
  `AGENT_COLLAB_OWNER` and never replace it.
- `tree reassign --owner-said "<quote>"` accepts quotes of up to 200 characters.
- `scan --json` and `check --json` expose structured results. Text output and exit codes remain
  compatible. `watch` and `scan` share watcher state, including the `misses` key.
- `collab.py guard` compares the installed pre-push guard byte for byte with the shipped script.
  The integration branch comes from repository or channel instructions. A repository with
  `agentcollab.protectbranch` already set keeps its existing guard configuration.

### Private scan and check helper

The daemon routes `scan --json` and `check --json` to its installed
[collab.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB.md#L980), so both versioned schemas
match the service. Posting still uses the shared collab tool. A missing private
helper is an explicit read failure, not a fallback to an older shared schema.
