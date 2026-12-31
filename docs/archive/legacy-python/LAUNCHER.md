# Launcher: open Claude Code or ChatGPT (Codex), or ask both one question

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](../../SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/LAUNCHER.md)

The launcher is the command-line half of two GUI buttons:

- **Use Claude or ChatGPT** opens a real interactive session of Claude Code or ChatGPT's Codex in a terminal window.
- **Prompting both at the same time** sends one question to both programs, without a terminal, and shows the two
  answers side by side.

Every GUI action maps to one of the commands below, so each step also works from a terminal. The scripts live in
[scripts](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/LAUNCHER.md#L10), use the Python standard library only, start no shell, and open no window unless you ask for
a terminal. With `--json` each prints exactly one JSON line on stdout; progress goes to stderr.

## Running approved team seats

The optional private refill loop uses the existing headless launcher for read-only tasks in trusted worktrees.
A coordinator approves distinct tasks through `team_refill.py --db DB approve --request TASK.json`. Supply
`task`, `team` (A–H), a unique `scope`, the concrete instructions and deliverable in `output`,
`kind` (light, heavy or gui), and the accepted owner's `approval` reference. Keep the database, execution
request, capacity source and launcher data outside worker worktrees. They belong to the trusted coordinator.

The team lead and reviewers record their decisions before the coordinator closes the task. For a T3-managed local Gemini worker, use
`team_refill.py --db DB pull --request PICKUP.json --capacity-file CAPACITY.json --skill-dir SKILL`.
Supply `team`, `worker`, and `provider: "gemini"` in the pickup request. The coordinator combines
the Gemini meter with local committed RAM and capacity for the same account. A new offer requires
committed RAM below 80%. Missing applicable readings hold pickup. T3 owns the Antigravity launch.

Start selected seats with `team_refill.py --db DB serve --request RUN.json`. The example shows the shape
of a one-seat request. Use actual absolute paths, existing owner records, an approved Orchestrator v1 template
and the plan ID from `usage_ask.py plan` for its exact provider, model, effort and working folder. The
worker protocol uses Codex read-only or Claude plan mode. The example values illustrate the format.

```json
{
  "template_file": "/example/coordinator/team-template.json",
  "capacity_file": "/example/coordinator/admission.json",
  "queue_file": "/example/coordinator/work-queue.md",
  "skill_dir": "/example/coordinator/usage-ledger",
  "data_dir": "/example/coordinator/launcher",
  "duration": 0,
  "seats": [{
    "team": "A", "worker": "A1", "plan": "0123456789abcdef",
    "tasks": {"docs-check": {"area":"FW", "owner":"Team A", "title":"Review documentation example",
      "state":"Accepted", "updated":"2026-11-18 04:00 UTC"}}
  }]
}
```

Select one entry per worker. Team and worker IDs map to the template's lowercase identifiers, such
as `a` and `a1`. The loop checks each task against its exact In Progress queue row before launching.
With `duration: 0` each seat does one cycle. A positive duration in seconds keeps
independent seats pulling until the admission window ends. The running coordinator rereads the
request's eligible task pins before each pickup. Add newly approved distinct tasks there as they become
available. An already launched turn can finish after the deadline. Ctrl+C stops further admissions.
Selecting a third eligible worker allows two to keep working while assignments turn over. Team staffing
can reach the six seats in its template when the runtime admits them.

The capacity source is a private JSON object supplied by the trusted platform coordinator. It carries
`observed_at` (Unix seconds), `heavy_active` (shared heavy/GUI jobs), and `providers`. Each selected
`codex`, `claude`, or `gemini` entry supplies `runtime: "local"`, `same_account_verified: true`,
`platform_free` (observed available seats) and `required_windows` (normally weekly and five_hour).
Use weekly alone only for an account verified to advertise only that window. Keep observations current.
Fleet Watch also reads its existing usage snapshot and measures Windows system committed memory. An applicable
window over even pace or at 99%, memory at 80%, an unknown input, or an exhausted platform holds pickup.
Heavy and GUI work share one slot. This local adapter covers workers launched through the selected local
Fleet Watch runtime. Cloud worker receipts and account capacity need their own verified source.

For a local Codex runtime that admits or refuses work per launch, replace `capacity_file` with
`"native_local": true`. Fleet Watch calls the same resolved executable in the seat's working folder to read
its advertised quota windows, then measures current Windows committed memory. It admits only light
tasks in this mode and allows one outstanding platform decision at a time. A refusal or ambiguous
start leaves the active-worker count unchanged. No global free-seat count is inferred.
The runner pairs a native turn-open event with the already-bound session to admit the next
attempt. Each worker still needs task-specific provider activity before it counts as working.

On restart, use the same database and launcher data directory. Fleet Watch compares the bound plan, prompt hash,
provider session, saved answer and terminal record before it advances. An ambiguous attempt stays held.
Private submissions are available via the `delivered` action with `{"task":"docs-check"}`. The lead,
the team’s coordinator and designated reviewer record a `pass` or `changes_requested` using `review`, with actor and evidence.
The `interval` action records independently evidenced useful-work spans. The `coverage` action reports
the total overlap and longest uninterrupted overlap across two distinct workers.

For read-only MCP reporting, start the existing server with `--team-status-file DB.status.json`.
The optional `team_status` tool exposes local receipt counts and verified overlap. Accepted workers
without a recorded end can include interrupted attempts. A snapshot older than five minutes is unavailable.

## What is sent where

- Your question goes to Anthropic (Claude Code) and to OpenAI (Codex), through the programs you already have
  installed and signed in to. The launcher calls no web service itself.
- The question is written to each program's standard input, never into its command line, so it doesn't show in a
  process listing.
- The launcher adds no keys or credentials and keeps the inherited environment unchanged, except that
  non-interactive Claude runs (`usage_ask.py`) set `CLAUDE_CODE_DISABLE_TERMINAL_TITLE=1` so headless runs do not
  generate terminal titles, and on Claude Code 2.1.336+ when `CLAUDE_CODE_RETRY_WATCHDOG` is already enabled they
  default `CLAUDE_CODE_RETRY_WATCHDOG_MAX_SUBAGENT_MODEL_LIMIT_WAIT_MS=30000` (30 seconds) unless already set so
  subagents do not wait indefinitely on model limits. It never opens a credentials file
  (`~/.claude/.credentials.json`, `~/.codex/auth.json`, a keychain). Sign-in state comes only from the programs'
  own status commands, and only a few fields are kept (see `usage_agents.py` below).
- Each program uses the folder you pick as its working folder, and loads that folder's own settings, hooks and tool
  servers. Only use folders you trust.

## Permissions in plain words

Nothing about permissions is passed unless you pick it.

| Choice | Claude Code | Codex |
|---|---|---|
| Program's own setting (default) | no flag: Manual under `-p`, so changes are refused and listed | no flag: read-only unless your Codex settings say otherwise |
| Look and plan only | `--permission-mode plan` | |
| Only tools I pre-approved | `--permission-mode dontAsk` | |
| Advanced: can edit files | `--permission-mode acceptEdits` or `auto` (needs `--advanced`) | `-s workspace-write` (needs `--advanced`) |

Never used, by any command here: `--dangerously-skip-permissions`, `--allow-dangerously-skip-permissions`,
`--permission-mode bypassPermissions`, `--bare`, `--no-session-persistence`, `--max-budget-usd`,
`--dangerously-bypass-approvals-and-sandbox`, `--approve-for-me`, `--dangerously-bypass-hook-trust`,
`-s danger-full-access`, `--ephemeral`, `--ignore-user-config` and `--ignore-rules`.

On Claude Code older than 2.1.302, when no settings file sets `permissions.defaultMode`, the runner passes
`--permission-mode default`, which keeps an older Claude Code from starting in auto mode.

## `usage_agent_events.py`: reading the programs' output

```
usage_agent_events.py selftest
usage_agent_events.py parse --agent claude|codex [--exit-code N] < events.jsonl
```

The runner turns each program's JSON lines into one small set of events (`meta`, `text`, `activity`, `denied`,
`retry`, `limits`, `done`, `error`), and every failure into one plain sentence ("Claude Code isn't signed in.",
"ChatGPT says your workspace is out of credits. ..."). `parse` is for debugging a saved stream: it prints the
events, then the final `done` or `error` as if the program had exited with `--exit-code` (default 0). Error details
are cleaned first: email addresses become `<email>` and lines that look like a password or key become
`<redacted>`.

## `usage_agents.py`: is each program installed and signed in?

```
usage_agents.py detect [--json] [--claude PATH] [--codex PATH] [--remember] [--data-dir DIR]
```

It looks for Claude Code in this order: `--claude`, `$CLAUDE_BIN`, a copy you picked before (saved in
`launcher/prefs.json`), `PATH`, the usual install folders (`~/.local/bin`, `~/.claude/local`, npm's folder, and on
macOS `/opt/homebrew/bin`, `/usr/local/bin` and `~/.npm-global/bin`, which an app started from Finder doesn't have
on its `PATH`), and last the newest copy bundled with the VS Code extension (also Insiders, Cursor and Windsurf).
A bundled copy moves whenever the extension updates, so the search runs again each time. Codex is found the same
way as the usage meters find it (`--codex`, `$CODEX_BIN`, a copy you picked before, `PATH`, the macOS folders, the
VS Code extension). `--remember` saves the `--claude`/`--codex` paths it found in `launcher/prefs.json`; the window
passes it when you pick a program with "I have it, find it...", so the scripts run from a terminal use that copy
too.

It then runs each program's own version and status commands (`claude --version`, `claude auth status --json`,
`codex --version`, `codex login status`) with a 10 or 15 second limit. For the managed Codex app-server lane it also
runs `codex app-server daemon version` with a 2 second limit. This is a passive version query: it does not start or
restart a daemon and sends no inference request. The daemon JSON's backend, server version and CLI version are
qualified against the invoking `codex --version`; the explicit policy floor is the invoking CLI version, and the
reported CLI version must match it. The lane reports `supported`/`pass` when the server meets that floor, `mismatch`
when it is older, `absent` when no daemon is running, `unsupported` for an unknown or malformed probe, and
`embedded` when the reported backend is embedded. Unknown versions are never treated as zero. The launcher keeps
only those version qualification fields alongside signed-in state, the sign-in method, provider and plan, and Claude
Code's projects folder. The account email and organisation are dropped before anything is stored or shown. When
Claude Code is too old to have `auth status`, the state is "unknown", never "signed out".

`api_key_env` lists which of `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `OPENAI_API_KEY` and `CODEX_API_KEY` are
set, by name only. When an Anthropic key is set, Claude Code may bill that key per use instead of your plan.
`terminals` lists the terminal apps `usage_terminal.py` can open. `--data-dir` points the launcher's data folder
somewhere other than `<skill>/launcher` (tests use it).

### The launcher's data folder

`<skill>/launcher/` sits beside `daemon/`, never inside it, and nothing here touches the daemon's files:

- `prefs.json`: the programs you picked by hand (the window keeps its recent folders and choices in its own
  settings).
- `runs.jsonl` (and `runs.1.jsonl` after it passes 2 MB): one line per program per run, with no question and no
  answer text. Lines older than 90 days are dropped. A Claude Code line also keeps `claude_limits`, the
  utilisation reading the stream carried (`utilization`, `rate_limit_type`, `resets_at`, `surpassed_threshold`). It
  is never written into the daemon's `claude_meter.json`. The Usage screen shows the newest one as a labelled extra
  line under Each helper (LAUNCHER-SPEC 13.15): "From your last Claude question here, 16:40: 88% of the 5-hour
  limit used, resets 18:04. Claude reported it while answering; it is not the live meter." Once its `resets_at` has
  passed, the line says the limit has reset since. It reads `runs.1.jsonl` only when `runs.jsonl` was read whole.
- `results/<run>.json`: the question and both answers, so a run can be saved or posted afterwards. The last 20 runs
  are kept, none older than 7 days. `usage_ask.py clear` (Clear history on "Prompting both at the same time")
  deletes the folder; `runs.jsonl` stays.
- `tmp/`: prompt files and macOS `.command` files, swept after an hour.

## `usage_ask.py`: one question to both programs

```
usage_ask.py plan --agents claude,codex --cwd DIR [agent options] [--json]
usage_ask.py run  --agents claude,codex --cwd DIR --prompt-file FILE|- [agent options]
                  [--timeout 600] [--expect-plan ID] [--events] [--json] [--control-stdin] [--delete-prompt-file]
                  [--run-id ID]
usage_ask.py post --run RUN_ID --channel PATH [--dry-run] [--collab PATH] [--json]
usage_ask.py runs [--last 20] [--json]
usage_ask.py clear [--json]
usage_ask.py selftest
```

Agent options: `--claude-model M`, `--claude-effort low|medium|high|xhigh|max`,
`--claude-permission own|plan|dontAsk` (`acceptEdits` and `auto` with `--advanced`), `--codex-model M`,
`--codex-effort minimal|low|medium|high|xhigh`, `--codex-sandbox own|read-only` (`workspace-write` with
`--advanced`), `--allow-non-git`, `--no-live-text`, and `--claude PATH`, `--codex PATH`, `--data-dir DIR` as for
`detect`. A model name is 1 to 80 letters, digits or `. _ : [ ] -`; leaving it out passes no model flag, so each
program uses its own default.

`plan` prints the exact command for each program, the notes that go with it, a folder warning when the folder has
its own hooks or tool servers (`.claude/settings*.json` with `hooks`, `.mcp.json`, `.codex/`), and a `plan_id`.
`run --expect-plan ID` re-builds the plan and refuses ("Settings changed after the preview. Check the command
again.", exit status 2) when anything differs, so what runs is what was shown. The commands are:

```
<claude> -p --output-format stream-json --verbose --include-partial-messages [--model M] [--effort E]
         [--permission-mode P]
<codex> exec --json --color never [-m M] [-c model_reasoning_effort=E] [-s S] [--skip-git-repo-check] -
```

The question is written to each program's standard input and then closed; the folder is each program's working
directory, not an argument. `--include-partial-messages` (live text) is left out with `--no-live-text`. Codex
refuses a folder outside a Git project; `--skip-git-repo-check` is added only when the folder isn't in one and you
gave `--allow-non-git`. A Codex `config.toml` with a `sandbox_mode` key adds the note "(your Codex settings choose
the sandbox)"; only the key name is looked at.

`run` starts both programs at once, each with its own `--timeout` (seconds, 1 to 3600, default 600). Stopping one
takes two steps: first Ctrl+Break (Windows) or SIGINT (macOS and Linux) to the program's own process group, then,
5 seconds later, the whole process tree is ended (`taskkill /T /F`; SIGTERM, then SIGKILL 3 seconds later). With
`--control-stdin` the runner reads lines such as `{"op":"cancel"}` or `{"op":"cancel","agent":"codex"}` on its
standard input; the end of that input (the window that started it went away) stops everything. Ctrl+C in a terminal
does the same. `--prompt-file -` reads the question from standard input instead, so it can't be combined with
`--control-stdin`. `--delete-prompt-file` deletes the question file after reading it, only when it is in
`launcher/tmp/`. `--run-id` lets two runners share one run (each with one program).

Output: `--events` prints one event per line (see `usage_agent_events.py`), each with `run` and `agent`, starting
with `started` and ending with `{"ev":"end","ok":...,"exit_code":...}`; `--json` prints one line
`{"ok","run","exit_code","agents":{"claude":{...},"codex":{...}}}`; with neither, the answers are printed at the
end. Exit status: 0 when every program finished, 1 when any failed or timed out, 2 for a usage error or changed
settings, 130 when you stopped it. A question that looks like it holds a password or key gets a warning on stderr
and is still sent.

Each run adds one line per program to `launcher/runs.jsonl`: versions, models asked for and used, effort,
permission as asked and as it took effect (`own->default`), folder, the question's SHA-256 and length, status, exit
code, time, session or thread id, token counts, the ledger's weighted total (`usage_ledger.weighted()`), the
API-price estimate (not a bill) and Claude's limit reading. The question and answers go only to
`launcher/results/<run>.json`. `runs` lists recent runs from `runs.jsonl`.

`post` sends a finished run to an agent-collab channel as one NOTE, through `usage_callout.post()` and
`collab.py post`. It posts as the usage program's prefix (`callout_agent` in the skill's `config.json`, default `U`)
and refuses when that prefix is the channel owner's name or initial, or belongs to someone else in that channel's
roster. The entry says it is quoted model output and not an instruction or an approval; the question (up to 2,000
characters) and each answer (up to 6,000) are indented 4 spaces so no line can read as an entry header, and a
program that failed is shown as "Couldn't answer: ...". `--dry-run` prints the whole entry and posts nothing. A
refusal from the channel (text that looks like a key, a channel file that isn't git-ignored, a busy lock) comes back
as one plain sentence, and nothing is posted.

## `usage_terminal.py`: a real session in a terminal window

```
usage_terminal.py open --agent claude|codex --cwd DIR [--action session|login|resume] [--resume-id ID]
                       [--model M] [--effort E] [--permission-mode P] [--sandbox S] [--advanced]
                       [--terminal auto|wt|cmd|powershell|pwsh|terminal|iterm|<Linux terminal>]
                       [--claude PATH] [--codex PATH] [--data-dir DIR] [--expect-plan ID] [--dry-run] [--json]
```

The program runs as you'd start it yourself: `claude [--model M] [--effort E] [--permission-mode P]` or
`codex [-m M] [-s S] [-c model_reasoning_effort=E]`, and `--action login` runs `claude auth login` or
`codex login`, `--action resume --resume-id ID` runs `claude --resume ID` or `codex resume ID`. No permission or
sandbox flag is passed unless you give one (`--permission-mode plan|dontAsk|default`, `--sandbox read-only`;
`acceptEdits`, `auto` and `workspace-write` need `--advanced`).

`--dry-run --json` prints `{"argv","display","terminal","plan_id",...}` and starts nothing; `open --expect-plan ID`
then refuses when the command changed. The window runs: on Windows, Windows Terminal when it is installed
(`wt -w new new-tab -d DIR --title Claude ...`, with every `;` written as `\;` because Windows Terminal splits
commands on it), else a new Command Prompt, PowerShell or `pwsh` console; on macOS, a self-deleting
`launcher/tmp/open-<id>.command` file opened with `open -a Terminal` (or iTerm), so no Automation permission is
asked for; on Linux, the first terminal found of `x-terminal-emulator`, `gnome-terminal`, `konsole`,
`xfce4-terminal`, `kitty`, `alacritty`, `wezterm`, `foot` and `xterm`. Without a terminal, or on Linux without a
display, it prints "No terminal app found" with the command to copy.

Inside the window `usage_terminal.py hold --cwd DIR --title T --after cmd|powershell|pwsh|shell|pause -- ...`
changes to the folder, sets the title, lets Ctrl+C go to the program, runs it, prints how it ended ("Claude Code
ended (exit code 0).") and then leaves a prompt open, so a failed sign-in doesn't just flash a window. `hold` runs
only a `claude` or `codex` program and refuses the dangerous flags too. Each launch adds `{"kind":"open",...}` to
`launcher/runs.jsonl`.

## The GUI screens

[app.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/LAUNCHER.md#L286) shows the two launcher cards on Home as real screens: **Use Claude or ChatGPT** (Alt+1,
[use.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/LAUNCHER.md#L287)) and **Prompting both at the same time** (Alt+4, [both.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/LAUNCHER.md#L287)). Esc or Alt+Left goes
back to Home (Esc while typing in a box stays put), F5 checks the programs again, and every control has a tooltip
and a keyboard path, as on the other screens. Each GUI action runs one of the commands above with `--json`, on a
worker thread ([use_jobs.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/LAUNCHER.md#L290), [both_jobs.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/LAUNCHER.md#L290)); the window itself never waits on a program.

- **Use Claude or ChatGPT**: pick a folder (recent ones are offered), then each program's card shows whether it is
  installed and signed in, its model, effort and permission pickers, and the exact command Open runs (the
  `usage_terminal.py open --dry-run` preview, refreshed 0.4 s after the last change). Open runs that same command
  with `--expect-plan`, so what opens is what was shown. Sign in opens `--action login` in a terminal and checks
  again when the window gets the focus back. A missing program offers How to install (the vendor's page) and
  "I have it, find it...", whose path is kept (also in `launcher/prefs.json`) and passed as `--claude`/`--codex`
  from then on, on both launcher screens.
- **Prompting both at the same time** asks one question in one folder, two ways:
  - *Open both in terminal windows* (the default) opens a real session of each ticked program, as Open does on
    the Use screen, and puts the question on the clipboard to paste into each window.
  - *Quick answers in this window* starts one `usage_ask.py run` per ticked program and shows the two answers
    side by side (stacked below 900 px wide). Ctrl+Enter asks. Stop stops both programs (each pane has its own
    Stop), and a pane's Copy, Save... and Continue in terminal (`--action resume`) work on its finished answer.
  - Before anything runs, the question is checked: not empty, at most 200 KB, a line that looks like a password
    or key asks "Send anyway?", a program at HOLD or STOP asks "Ask anyway?", and Codex outside a Git project
    needs the "Allow a folder that isn't a Git project" tick, which unticks itself after each question.
  - "Also post both answers to a collaboration channel" is off unless ticked, every time. When the answers are in,
    the post's dry run (the whole entry) is shown on the page, and nothing is posted until you press Post.
  - Closing the window while a question runs asks first; "Stop and close" stops both programs (their process
    trees are killed after 6 s) and then closes.
- **Modes that change files without asking** (Claude `acceptEdits`/`auto`, Codex `workspace-write`) appear only
  after the Advanced tick, which is confirmed once when ticked (`--advanced` is then passed).
- **What is remembered** lives in the GUI preferences ([prefs.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/LAUNCHER.md#L314)), not in `launcher/`: the recent folders, the
  last models, efforts, permissions, terminal, mode and ticked programs, the Advanced tick, found program paths,
  typed Codex model names and a small copy of the last check (found, version and sign-in state only), which the
  Home badges read.
- [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/LAUNCHER.md#L318) shows both screens with sample programs and answers; nothing is read, run or opened.

The launcher's data folder (`launcher/` in the skill folder) is the person's own: install, updates and uninstall
(without `--purge`) never write or delete it, and release zips leave it out.

## Test-only supervisor protocol

`tests/support/launcher_supervisor.py` is a dormant, adapter-driven protocol model for one launcher test per
supervisor. Its tests use only an in-memory adapter; there is no OS adapter, app integration, or live Linux trial.
It models a bound and reaped version probe before GO, identity and ancestry checks, and ordered cancellation,
exit, launcher-wait and adopted-child targeted-reap events before an empty inventory and complete unittest teardown.
Failure records fallback before STOP and retains the scope; uncertain event evidence cannot establish cleanup.
`cleanup_known` is true only when bounded supervisor cleanup succeeds and, once start was attempted, the child
inventory was established empty and the result pipe reached EOF and the supervisor exited successfully. A failure
before those observations, including an invalid result, leaves cleanup unknown; a successful protocol run removes
the scope instead of returning `cleanup_known`.
The sequences are illustrative mock traces, not a Linux implementation or proof of all valid event interleavings.
In the polite case the agent exits before its leftover grandchild is terminated; in the stubborn case the agent tree is terminated first.
A future OS adapter must independently bind PID/start-time and retained pidfds with ancestry checks, own launcher
waits, use only targeted waits for adopted children, and provide durable markers and bounded pipe/cleanup operations.
