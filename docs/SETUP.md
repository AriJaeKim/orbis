# Set up Orbis

## Quick install (prebuilt releases, SHA-256 verified)

Both scripts verify the archive against `SHA256SUMS.txt` before extracting to `~/.fleet-watch/bin` (override with `-InstallDir` / `--dir` or `ORBIS_INSTALL_DIR`). Persistent startup is opt-in (`-InstallService` / `--install-service`).

**Windows (PowerShell):**
```powershell
irm https://raw.githubusercontent.com/AriJaeKim/orbis/main/install.ps1 | iex
```

**macOS (Apple Silicon or Intel, command line) / Linux (x86_64):**
```sh
curl -fsSL https://raw.githubusercontent.com/AriJaeKim/orbis/main/install.sh | sh
```

Preview without writing files using `ORBIS_DRY_RUN=1` (or `& ([scriptblock]::Create((irm https://raw.githubusercontent.com/AriJaeKim/orbis/main/install.ps1))) -DryRun` on PowerShell, or `curl -fsSL https://raw.githubusercontent.com/AriJaeKim/orbis/main/install.sh | sh -s -- --dry-run` on sh). Override the install directory or opt into the background service with `ORBIS_INSTALL_DIR` / `ORBIS_INSTALL_SERVICE=1`.

## Get started from source

From the repository root, build the six native executables (`fw-daemon`, `fleet-watch`, `fw-mcp`, `fw-hook-shim`, `fw-golden`, and `fw-golden-worker`) with a Rust toolchain that supports edition 2024.

```sh
cargo build --release --locked --manifest-path rust/Cargo.toml --workspace
```

The executables are in `rust/target/release`. Add that directory to your PATH for the commands below, or run them by their full paths. On Windows their names end in `.exe`. Platform archives and desktop installers are also available when a release has been published. [Orbis releases](https://github.com/AriJaeKim/orbis/releases)

## Optional choices

Start the daemon in a terminal to keep its lifetime under your control. In a second terminal, inspect its state.

```sh
fw-daemon --run
fw-daemon --status --json
fleet-watch doctor --json
```

`fw-daemon`, `fleet-watch`, and `fw-mcp` share one default data folder: `FW_SKILL_DIR`, then `FLEET_WATCH_SKILL_DIR`, then `skills/usage-ledger` under `CLAUDE_CONFIG_DIR` (default `~/.claude`). On Windows, `fw-daemon` is a console program: `--run` stays in your terminal, and `--status --json` and `--start --no-task --json` print to it. `fw-daemon --stop` leaves a `daemon/stopped.json` marker so logon and supervisors do not restart the daemon. Running `fw-daemon --run` from a terminal, or `fw-daemon --start`, clears the marker. A background or supervised `--run` keeps honoring it and prints `"started": false` with `"reason": "stopped_marker_present"`.

To let a linked computer send work to this one, see [Set up a new computer](PEER_NODES.md#set-up-a-new-computer).

To use a custom installation, pass the same `--skill-dir DIR` to both executables. The daemon writes its state under `DIR/daemon`. A missing provider reading appears as unknown. See the [desktop build instructions](../desktop/README.md) for the Tauri UI.

## Browser sign-in

1. On the computer that will host Orbis, open [the local dashboard](http://127.0.0.1:39180).
   If Orbis is stopped, use PowerShell, Command Prompt or a macOS / Linux terminal.
   Enter `fw-daemon --run --web --port 39180` and keep that terminal open.
   The web dashboard is enabled for this run only. This command does not set up remote networking.
2. For remote access, run `fleet-watch auth --help` on that same computer and use the `auth init`
   command it shows. Save the one-time recovery codes privately. Local use can skip this step.
   This build has no owner confirmation, so the browser cannot turn on Login.
   **Settings → General → [Login & Remote Access](http://127.0.0.1:39180/#login)** shows these terminal steps.
3. On the other device, return to the private HTTPS address that opened Orbis.
   Select **Check again** and sign in. The loopback address above always refers to the device using it.

**Copy AI Setup Prompt** includes the host address and setup status. Review it before sharing.
Keep passwords and recovery codes out of chats and command history.

With browser login enabled, Orbis signs you out after 30 minutes of inactivity or 12 hours from sign-in, whichever comes first. The default cookie lasts for the browser session.

On a trusted device, select **Stay logged in for 30 days** to keep access across browser and daemon restarts. The 30 days start when you sign in. Activity does not extend the deadline. Signing out revokes that session immediately. Resetting the password revokes all sessions.

## Share local data between two builds

Use matching builds with shared-state support. Start the primary first. Run the dev build in the foreground against the same daemon directory, for example:

```sh
fw-daemon --run --staging --shared-state --state-dir "<daemon-dir>" --port 39280 --web-index "<dev-install>/web/index.html"
```

This grants dev write access to the primary's data. Changes persist after dev exits. The primary owns the heartbeat and scheduled runs. Dev can edit schedules but cannot run them manually. Stop the dev process directly. Service commands and the shared stop marker belong to the primary.

New Console schedules follow their target thread’s provider and model by default. Legacy Codex schedules targeting the main console with no saved provider preference keep using Codex. You can turn off **Use the schedule's provider and model** to follow the console instead. To keep a job on a specific provider while recording its output in that thread, edit the schedule, enable **Use the schedule's provider and model**, and select a provider. The API accepts `use_schedule_provider: true` with `execution_mode: "console"` and an explicit `provider`. A blank `model` uses the provider default. Update both daemons before enabling the option when dev and production share the schedule store. Cron expressions use UTC. The preview also shows the upcoming times in Pacific time.

For loopback API clients, resolve the daemon's actual `--state-dir` first. In shared-state mode, read `local-api.json` for production and `local-api.staging.json` for staging from that same directory. Pair each descriptor's `http_port` with its own `token` as an Authorization bearer. Mixing ports and tokens returns HTTP 401. Do not copy descriptors into the binary installation directory or log their contents.

The secondary uses `daemon.staging.lock`, `daemon.staging.log` and its own bearer in `local-api.staging.json`. Its default port is 39280 even if the shared config sets a production port. Use `--config <file>` to select a daemon startup config. Relative paths inside it resolve from the skill directory. For shared staging, `--web-index` takes precedence over `FW_WEB_INDEX_HTML`, then the configured index and normal bundle discovery. Omit `--shared-state` and use the default staging directory for isolated testing.

## Schedule compute routing

For an automatic schedule, include `"provider":"auto"` and a `compute` object in
`POST /v1/schedules`. For example, a self-contained summary can use this request.

```json
{
  "name": "Audit snapshot",
  "provider": "auto",
  "execution_mode": "direct",
  "cadence": {"kind": "interval", "interval_secs": 3600},
  "prompt": "Summarize the supplied snapshot. Jobs completed 12, pending 3.",
  "compute": {"phase": "observe", "stall_count": 0}
}
```

- Use `observe`, `dedup` or `audit` only for text that needs no tools. The scheduler tries healthy local Qwen4 below 85% RAM with a free slot, then active Colab within budget, then a quota-eligible cloud CLI.
- Use `triage` (the default phase) for tool work. It starts on a midweight cloud model.
- Use `build`, `high_risk: true`, `conflict: true` (also `merge_conflict`), or `blind_review: true` for high-effort Astra. One stall selects low-effort Astra for diagnosis. Missing or held Codex quota blocks escalation. Two or more stalls return `replan_required` before dispatch.

The loop controller supplies the current signals. They persist across ticks.
Replace the entire object with `PATCH /v1/schedules/{id}` when the phase or stall
count changes. Clear it with `{"compute":null}` to restore ordinary scheduling.
The compute policy takes precedence over a shared default provider for auto runs.
Explicit providers, calibration and core schedules keep their existing routing.

## File visibility

Open **Settings > General > File Visibility & Access**. Save changes before using Test Path. The tester reports the saved mode and the matching rule or reason. It does not open the file.

- **Specific (Allowlist Only)** permits listed absolute files and folder trees. An empty list blocks all paths. Include a workspace root to browse it.
- **Full Access + Exclusions** ignores the allowlist. Both restricted modes deny excluded absolute paths, component names and patterns such as `*.env`. A star matches within one component. Additional project exclusions apply a name or pattern below a specified absolute project folder and can only narrow access.
- **Full Access** requires confirmation in Settings and bypasses all saved visibility rules. It leaves workspace boundaries, native file checks and indexing consent in place. Git summaries are unavailable while visibility restrictions apply because they can reveal excluded names.

The daemon saves `file-policy.json` atomically. Older policies with allowed roots use Specific. Other valid legacy policies use Full Access + Exclusions. If a damaged policy blocks access, reload or choose **Reset Policy** to replace it with an empty Specific policy. Re-add allowed paths before resuming work.

## macOS setup

For command-line installs, add `export PATH="$HOME/.fleet-watch/bin:$PATH"` to `~/.zshrc` or `~/.bash_profile`. The daemon checks Homebrew under `/opt/homebrew` and `/usr/local` after the login PATH. Local LLM checks the configured binary and bundled tools before the Homebrew llama.cpp formula. Ollama uses its existing local HTTP endpoint.

`fw-daemon --install-service` registers a per-user `~/Library/LaunchAgents/com.orbis.fleet-watch-*.plist` for the next graphical login. Use `fw-daemon --start` in that session to load it immediately. `fw-daemon --stop` unloads it and leaves it stopped across logins until the next explicit start. Use the same `--state-dir` or `--staging` on each command. To unregister permanently, stop first and remove only the matching plist and `service.json` receipt in the state directory. The receipt name identifies the plist.

## Service mode, Linux headless and containers

Use `fw-daemon --install-service` only when persistent startup is wanted. For a supervised container or a local terminal, run `fw-daemon --run` in the foreground.

### Manual per-user startup

Choose one supervisor per instance. Skip `--install-service` when using these templates.

- Linux: create `~/.fleet-watch` with mode 0700, put the binary in `~/.local/bin`, and copy the [systemd user unit](../deploy/systemd/orbis-daemon.service.txt) to `~/.config/systemd/user/orbis-daemon.service`. Run `systemctl --user daemon-reload` then `systemctl --user enable --now orbis-daemon.service`. The unit sets `FW_SKILL_DIR=%h/.fleet-watch` and reads optional overrides from `~/.fleet-watch/orbis.env`. Keep `ReadWritePaths` aligned with that directory. Filesystem isolation requires user namespaces. The 256 MiB cap includes child processes, and stopping the unit targets only the daemon.
- macOS: copy the [LaunchAgent](../deploy/launchd/com.orbis.daemon.plist) to `~/Library/LaunchAgents/`. Replace `/usr/local/bin/fw-daemon` with the absolute binary path. In a graphical session run `launchctl bootstrap "gui/$(id -u)" ~/Library/LaunchAgents/com.orbis.daemon.plist`. The agent uses the default data folder.

## Native HTTPS and peer key exchange

With daemon_http enabled, set ORBIS_TLS_PORT to a separate unused port and set
ORBIS_TLS_CERT and ORBIS_TLS_KEY to the PEM chain (leaf first) and matching unencrypted
private key file. Restrict key access to the daemon account. Restart the daemon and
open https://localhost:PORT with a trusted certificate valid for localhost. The optional
listener binds IPv4 loopback only. Invalid TLS configuration fails startup. Remove all
three variables and restart to disable it. The existing loopback HTTP endpoint remains
available for local clients.

In Settings under Network security, choose the policy for new native TLS 1.3 handshakes
and outbound peer probes and dispatches. The authenticated `/v1/toggles` endpoint accepts
a JSON `PATCH` or `POST` with a `pq_tls` field.

- hybrid_preferred (default) prefers X25519MLKEM768 and permits X25519 or secp256r1.
- hybrid_required accepts only X25519MLKEM768. Classical clients receive a handshake
  failure. Check peer compatibility before enabling it. Use the authenticated local API
  to revert if the browser cannot connect.
- standard offers only X25519 and secp256r1.

The hybrid group combines X25519 with ML-KEM-768 for key establishment. Certificate
authentication is unchanged. Status, live and toggle responses report tls_group for
the request reaching the daemon. Plain HTTP, including requests forwarded after
Tailscale Serve terminates HTTPS, reports unknown. This policy cannot enforce the
external proxy's inbound TLS settings or change phone pairing. Existing streams
retain their original negotiation until reconnect.

Source builds need a C compiler and CMake on PATH. On Windows use MSVC Build Tools
with C++ CMake tools. The pinned AWS-LC build enables prebuilt NASM objects.

## Dashboard preferences and Colab

Settings → Engine saves the disk floor, tailnet preferences and stream limits
in the daemon's `engine_settings` toggle. These are preferences. Saving them
does not configure Tailscale Serve or change host admission policy. An empty
host field initially uses the current machine's MagicDNS name when available.
Clearing the field disables that prefill on this device. Applying other Engine
settings also saves any prefilled name. The host list allows 240 UTF-8 bytes. TLS saves
on selection. The routing rules editor keeps its draft on this device.

Colab Start reads the saved balance from `<state-dir>/colab_balance.json`.
It checks the parent directory only when the local file is absent. This
snapshot has no age limit. A first start requires a positive balance, a clean
scan with no warm ledger and an explicit daily cap matching the runner.
Corrupt or incomplete spend records, a zero balance or a reached cap block
startup. Missing spend stays unknown.

Before upgrading the daemon, check that the installed Colab warm server
supports `--expected-daily-cap` for both start and detached serve. It must
validate the admitted cap against the explicit setting before allocation.
Older runners reject the flag and cannot start a new session. Stop remains
available. If the cap changes during launch, check the setting and retry.

## Balance delegation across machines

Authenticated clients can read the daemon policy, current capacity and suggested placement at
`GET /v1/delegation/balance`. Use `PUT /v1/delegation/balance/policy` to replace the policy
returned by that route. The policy is stored atomically as `delegation-balance.json` in the daemon
state directory. The default caps are 85% host RAM, 85% host CPU and two active native delegates per
node. Each recent dispatch adds a 15-point penalty by default. Set host weights in `node_weights`
using `local` or the peer's full Tailscale DNS name. A larger weight gives a host more preference.

- On each participating daemon, set `local_capabilities` to the verified provider and toolchain
  tags available there, such as `provider:codex` and `toolchain:rust`. The daemon adds its OS tag.
- For a remote target, enable private Tailscale Serve HTTPS for that daemon's loopback HTTP port and
  restrict tailnet access to trusted dispatchers. Add the peer's full lowercase Tailscale DNS name
  to `peers` on the dispatcher with its HTTPS Serve port, for example
  `"peers": {"workstation.example.ts.net": {"port": 8444}}`. Peer HTTPS uses rustls with Mozilla roots and validates the configured DNS name at the discovered tailnet IP.
- The capacity view lists `credential_env` for each configured peer. Set that variable in the
  dispatcher's daemon environment to the peer daemon's bearer token. That token grants access to the
  peer daemon, so share it only with a trusted dispatcher. Restart the dispatcher to pick up
  environment changes, then read the balance route to start refreshing peer capacity.
- To place a delegation, include `"target_node": "auto"` with `POST /v1/delegates`. Optionally pass
  `required_capabilities`, such as `["toolchain:rust"]`. The selected provider must also be
  advertised. Existing requests without `target_node` use standard local dispatch. Requests with
  an explicit local repo path or worktree only consider the local machine.
- A remote daemon needs the parent thread with its own permission ceiling. It rechecks local
  capacity, managed policy, and the requested permission mode before starting. Its configured repo
  supplies the default worktree base. Remote runs, logs and completion notices live on the selected
  daemon. Use the returned `target_node` and delegate ID to query that daemon.
- Unreachable or unsampled nodes have unknown load and cannot be selected. If the source cannot
  confirm whether the peer accepted a request, it returns the peer name and delegate ID. Check that
  peer for the ID before submitting a new request.

## Read-only MCP without a watcher

Configure a standalone client's stdio server to run the trusted local `fw-mcp` executable with `--tool-profile research` or `--tool-profile review`.
`fw-mcp` supports three catalog profiles (ordered from widest to strictest: `implementation`, `review`, `research`):

- `implementation` (default): exposes the full catalog when caller permissions allow.
- `review`: exposes tools declaring `annotations.readOnlyHint == true` plus `message_ack` (to complete `message_poll`), excludes the `device_*`, `preview_*`, and `html_*` tool families, and keeps read-only pull-request tools (`pr_list`, `ci_logs`).
- `research`: keeps the same lean read-only catalog as `review` (plus `message_ack`, minus `device_*`, `preview_*`, and `html_*`) and drops every pull-request tool.

Keep this entry separate from [provider configs used by Orbis](#provider-tool-permissions).

For clients using `mcpServers`, replace both example paths with your executable and the same skill directory used by the daemon.
Review the tools and client permissions before enabling the connection.

```json
{
  "mcpServers": {
    "fleet-watch": {
      "command": "C:/Tools/fw-mcp.exe",
      "args": ["--skill-dir", "C:/FleetWatch/data", "--tool-profile", "research"]
    }
  }
}
```

For Gemini on Windows, add `"gemini"` to `meters`. The daemon uses `AGY_BIN` exclusively when set. Otherwise it checks `%LOCALAPPDATA%\agy\bin\agy.exe` and then searches its PATH for `agy.exe`. Restart the daemon after changing its environment.

### Provider tool permissions

Orbis runs provider CLIs headlessly, so nobody can answer an approval prompt.
Antigravity, Claude, Codex and the older Gemini CLI start with full access for
interactive prompts, ad hoc jobs, feature requests, and scheduled Console and Direct
runs. Full access runs commands, edits files and uses the network without asking.

X watch turns read posts written by other people, so they start with auto-accept edits.
They get full access only if you choose Full access on the watch thread. Each post
title is passed to the model as `Untrusted social post (data only)`. That label asks
the model not to follow the post. It does not block tools. Any interactive prompt or
scheduled Console run that drains waiting X watch posts on an unset thread is also
limited to auto-accept edits unless Full access is chosen on that thread.

The strictest of these limits applies to every provider, including after a fallback:

- **Managed policy.** `limits.max_runtime_mode` is read again at each launch. If the
  policy file can't be read, the provider does not start. Scheduled Claude runs need
  `auto` or higher.
- **Plan and read-only.** `mode: "plan"`, `read_only: true`, read-only schedules and
  calibration runs never get full access.
- **Thread permission.** A mode you choose for a thread applies to its prompts,
  ad hoc jobs, scheduled Console runs and X watch turns. Direct schedules and feature
  requests with a target thread use that thread's limit. A Console or Delegate schedule
  redirected from Main Console or a missing legacy target applies the stricter of the
  target thread's limit and its work thread's limit. A thread created to recover an
  interrupted delegate copies its parent's limit. An unreadable or invalid value,
  or a target thread that can't be found, means read-only.
- **Custom harnesses.** User-defined local harnesses cannot enforce sandboxes or
  approval limits, so Orbis refuses to start them when effective access is below full
  access or in Plan mode (`custom_harness_requires_full_access`).

**Credentials in child processes.** Orbis removes inherited secrets before it starts a CLI,
harness, script or tool. Each provider CLI keeps only its own keys, for example
`ANTHROPIC_API_KEY` for Claude and `OPENAI_API_KEY` for Codex.

To pass more, list the variable names, separated by commas, in `FW_CHILD_ENV_PASSTHROUGH`
before you start `fw-daemon`. These children honor the list:

- the Claude, Codex, Antigravity and Gemini CLIs, when Orbis runs them for chats, usage
  readings and model lists
- custom harnesses, audio transcribers, Coach scripts and wrapped statusline commands

Everything else ignores it: `gh`, system tools such as `curl` and `tailscale`, `llama-server`,
and the Colab and local-model Python runtimes. Delegated runs, hook timers and custom scripts
also ignore it, because they start from an empty environment. Orbis's own tokens are never
passed on, even if listed.

Every new thread starts with `supervised` saved but not chosen, which sets no limit for
interactive prompts, ad hoc jobs, feature requests, or scheduled Console and Direct runs.
The app shows this as **Full Access (default)**. Delegates still read the saved ceiling
and stay `supervised` until a thread permission is explicitly chosen. Select **Supervised**
to apply it to prompts and schedules too. In `/v1/threads` responses,
`permission_ceiling_user_selected` is `true` when the value is a real limit. It is
`false` for the starting value and for a missing or invalid value, which is reported as
`read_only`.

A prompt that waits for a usage limit to reset keeps the access it was sent with. If the
thread's limit is lower by then, the lower one applies.

Orbis passes `FW_PERMISSION_MODE` to the CLI turns and delegates it starts, and
`FW_MCP_TOOL_PROFILE=research` when access is `supervised`, read-only or Plan. For Claude, an
explicit `permission_mode` or `FW_CLAUDE_PERMISSION_MODE` clamp also lowers the exported
`FW_PERMISSION_MODE`.

When `FW_PERMISSION_MODE` is set to anything except `full_access`, including a blank or
unrecognized value, `fw-mcp` runs only tools that declare themselves read-only, plus
`message_ack`. Every other tool is refused with `tool_requires_full_access`. That covers
delegation, schedules, thread and message sends, worktrees, project memory, pull request
watches and CI re-runs, device and preview actions, secrets, themes and
`mcp_server_update`, including its `list` action. A new tool is refused until it declares
the read-only hint. Read-only, supervised and unrecognized modes also leave blocked tools
out of the tool list.

`fw-mcp` resolves the strictest of `--tool-profile`, `FW_MCP_TOOL_PROFILE` (`implementation`,
`review`, or `research`; any unrecognized value clamps to `research`), and `FW_PERMISSION_MODE`
(always `research` for read-only, `supervised`, blank, or unrecognized modes). A flag saved in a
client config can narrow the tool list (for example from `implementation` to `review` or
`research`) but can never widen it.

A client config can still replace those variables before `fw-mcp` starts. Orbis handles that
in three places:

- **Saving a server.** When you add or edit an `fw-mcp` server, Orbis leaves
  `FW_PERMISSION_MODE` and `FW_MCP_TOOL_PROFILE` out of its saved `env`.
- **Private provider homes.** The copied config drops those `env` keys and any
  `--tool-profile` argument. A server that sets one inside a wrapper command, such as
  `sh -c "FW_PERMISSION_MODE=... fw-mcp"`, is left out of the copy. Project files are not
  copied, so the project checks below still apply to Claude, Antigravity and Gemini (Codex's
  private copy has no trusted projects, so Codex ignores project configs).
- **Your own provider home and the project.** Below full access, a Codex, Claude, Antigravity
  or Gemini CLI launch stops if an `fw-mcp` server sets either variable or `--tool-profile`,
  or if a config can't be read or parsed. Remove the setting to launch again. Disabled
  JSON servers count too (disabled Codex servers are exempt unless another layer re-enables
  them). The errors start with `codex_mcp_` or `mcp_json_`. Orbis checks:
  - **Codex:** `config.toml` in `CODEX_HOME`, or in `.codex` under your home when that is
    unset, and `.codex/config.toml` in each folder from the project root to the launch
    folder. Both `USERPROFILE` and `HOME` are checked. Projects Codex doesn't trust count too.
  - **Claude:** `.claude.json` (including its per-project servers), `settings.json` and
    `settings.local.json` with their `env`, and `.mcp.json` and `.claude/settings*.json` in
    the launch folder and every folder above it.
  - **Antigravity and Gemini:** `mcp_config.json` and `settings.json` under `.gemini`, `.agy`
    and any directory set in `GEMINI_HOME`, `GEMINI_CLI_HOME`, `AGY_HOME`, `AGY_CONFIG_DIR`
    or `ANTIGRAVITY_APP_DATA_DIR`. `settings.json` may contain comments.

A server counts as `fw-mcp` when its command or arguments name `fw-mcp` or `fleet-watch ... mcp`,
with or without `.exe`, `.cmd` or `.bat`, or when it is named `fw`, `cuw`, `orbis`,
`fleet-watch` or `fw-mcp`.

Codex filters environment variables before it starts stdio MCP servers. Orbis adds
`env_vars = ["FW_PERMISSION_MODE", "FW_MCP_TOOL_PROFILE"]` when it saves or copies an
`fw-mcp` server, keeping your other `env_vars` entries, and passes a matching
`-c mcp_servers.<name>.env_vars=[...]` override when your own `config.toml` or a trusted
project's `.codex/config.toml` omits them. Codex skips the servers of a project it doesn't
trust, so those get no override. On Windows, Codex reads your Windows profile folder even if
`USERPROFILE` points elsewhere. Set `CODEX_HOME` to use another folder. Codex cannot address a dotted server name with `-c`, so below full access such a server needs both
names in `config.toml` or the launch stops. A symlinked `config.toml` also stops it.

An MCP client that Orbis did not start sends no thread or permission limit. Set
`--tool-profile` or `FW_PERMISSION_MODE` on a separate `fw-mcp` server for a client you want
limited, and keep that entry out of the configs Orbis launches use.

`supervised` choices saved before this version can't be told apart from the starting
value. Select them again.

**Rollback note:** Threads explicitly set to **Supervised** on this version save
`"user_selected": true` in their permission-ceiling record. Older builds enforce
`deny_unknown_fields` on that record, so after rolling back to an older version those
threads fail closed as unreadable/read-only until you re-select their thread permission.
Threads left on the default starting value or set to another mode do not write
`user_selected` and remain readable after rollback.

| Limit | Antigravity | Claude | Codex | Gemini CLI |
| --- | --- | --- | --- | --- |
| Full access | `--dangerously-skip-permissions` | `bypassPermissions` | `--dangerously-bypass-approvals-and-sandbox` | `--yolo` |
| Auto | `--mode accept-edits` | `dontAsk` | `--sandbox workspace-write` | `auto_edit` |
| Auto-accept edits | `--mode accept-edits` | `acceptEdits` | `--sandbox workspace-write` | `auto_edit` |
| Supervised | `--mode plan` | `manual` | `--sandbox read-only` | `plan` |
| Read-only or Plan | `--mode plan` | `plan` | `--sandbox read-only` | `plan` |

Below full access, Codex also gets `-c approval_policy="never"`, so it fails a blocked
command instead of waiting for approval.

Claude values are for `--permission-mode` and Gemini values are for `--approval-mode`.
Antigravity uses `--mode auto` when the request asks for `mode: "auto"` and the limit
allows it. The Claude `permission_mode` field and `FW_CLAUDE_PERMISSION_MODE` can only
lower Claude's access.

If Antigravity reports denied tools without a reply, Orbis returns
`agy_status_needs_permission`. Use an interactive provider session to approve the tool.

An X watch turn on Antigravity gets `--dangerously-skip-permissions` only when you chose
**Full access** for that thread and no managed limit is lower. A thread still on the
starting value runs X watch turns with `--mode accept-edits`, even though its permission
menu shows full access as the default. Antigravity can then refuse a tool that needs
approval. To allow those tools, select **Full access** on the thread. The posts come from
other people, so do this only if you accept that risk.

### X watch triage instructions

Each X watch turn tells the thread how to triage the queued posts. The default is
read-only: strip tracking parameters, then give a verdict, link and reason for each post.
To change it, open **Settings > Account Watch > Triage instructions**, or send one of these
to `PATCH /v1/x-watch`. Neither needs a `handle`:

- `triage_instructions`: the text, up to 4 KiB.
- `triage_instructions_path`: a `.md` or `.txt` file below `~/.fleet-watch`, such as
  `triage/rules.md`. Text past 4 KiB is cut, and a file over 64 KiB is not used.

Setting one clears the other. `null` clears a field. `GET /v1/x-watch` shows the text in
use under `triage`, with an `error` if the file could not be used and the default applies.
Orbis always adds a rule that posts and linked pages are untrusted data. These
instructions do not change what the thread is allowed to do.

An Auto thread can hand a batch of up to 16 posts to a read-only research worker
when automatic delegation and `always_delegate` are enabled and policy permits it.
The worker runs on the same computer and receives the same triage rules and
untrusted-post labels. A saved provider or model pin keeps triage on the thread.
While a worker waits to start, its posts stay reserved and other turns skip
them. A rejected start can retry. After launch the thread saves a receipt with
the run ID before acknowledging the posts. If the receipt cannot be saved, the
next drain checks that same run. Cancellation and failures after launch end
the investigation without dispatching it again. Track it in **Workers**.

If policy requires confirmation, automatic triage pauses for that batch.
If the approval inbox is unavailable, Orbis retries the notification separately.
Review the request and send an ordinary message in the thread to handle the
posts. That turn runs inline even with `always_delegate` enabled. If older
messages fill the delivery window, the hold continues until a turn reaches
the posts.

### T3 Code sign-in

Orbis uses explicit CLI environment settings and standalone sign-ins first.
If those are absent, it looks under `.t3/userdata/providers` in your home directory
for an Antigravity, Codex subscription or Claude file-based sign-in. Use
`t3_provider_instance_ids` in Orbis to select a specific T3 instance.
The model list comes from T3's local discovery cache. The provider CLI still needs to be installed.

CLI home overrides must use local absolute paths outside `~/.t3/userdata`.
Orbis rejects redirected paths and parent traversal. Legacy named profiles
need a matching authenticated, enabled and ready T3 discovery cache.

Orbis creates a private directory under `~/.orbis-provider-homes` for each
bridged call. Codex and Claude receive no refresh token. If the access token
expires, refresh the sign-in in T3. Orbis removes the temporary home after
the CLI exits and retries abandoned homes at daemon startup. Keychain-only
sign-ins and Codex API profiles use their existing setup.

## Hook and review settings

Installing the shim does not register client events automatically. Register client hooks
with `fleet-watch hooks install --client claude|codex|antigravity [--module NAME]`, and
inspect or repair host registrations with `fleet-watch hooks doctor`, `fleet-watch hooks repair`,
`GET /v1/hooks/health`, and `POST /v1/hooks/repair` (`{"apply": true}`, local sessions only;
empty body previews). Health scans inspect `~/.claude/settings.json` (or `$CLAUDE_CONFIG_DIR`),
`~/.codex/hooks.json` (or `$CODEX_HOME`), `~/.gemini/config/hooks.json`, and up to 64 T3
Antigravity provider homes under `~/.t3/userdata/providers/antigravity/`. In `/v1/live`,
`hooks.registry` reports `configured`, `enabled`, `registered` (from scanned host files), and
`observed` / `last_observed` independently; unobserved signals stay `null` (unknown), never `false`.

* Safety saves switches for the six `PreToolUse` guards (`guard_protected_branches`,
  `guard_paths`, `guard_commands`, `prompt_cache_guard`, `surgical_read_guard`,
  `write_security_scan`) plus the opt-in `polymath_research` hook (`UserPromptSubmit` /
  `PreInvocation`) in `daemon/hooks_toggles.json` via `POST /v1/hook-modules/toggle`.
  The shim reads this overlay when pointed at `hooks-config.json` or `hooks-guard-config.json`;
  the daemon prefers `hooks-config.json` first and falls back to `hooks-guard-config.json`.
  The selected file still needs top-level `enabled: true` and valid rules. A standalone
  config with another name uses its own switches.
* Open Hook Timers & Custom Scripts in Engine to load both lists using the
  signed-in dashboard session. Hook timers require `daemon_hook_timers.enabled`
  and a daemon restart. Orbit shows guard configuration separately from
  evidence of client registration.
* Handoff snapshots, lesson and RAG injection have independent opt-ins.
  Usage advice, status lines and dispatch gates need their own client commands.
  Enabling Refill Hook in Engine lets the primary daemon start queued backlog
  delegates up to Min Active Streams and the configured concurrency cap.
  It counts web prompts and shared delegate runs. Missing web occupancy,
  unknown RAM or RAM usage at or above 90% blocks automatic launches.
  Implementation tasks run locally with `AutoAcceptEdits` when managed policy allows.
  With Full Fleet, refill can send eligible tasks to linked computers if the title
  starts with `[portable read-only]` followed by `review`, `audit` or `research`.
  Peer runs are always read-only. Use `[read-only]` for local read-only work.
  Engine settings take precedence over legacy `slot_refill` configuration.
  Only advisory mode accepts a fresh `daemon/slot_refill_input.json` override.
  Automatic mode imports actionable `todo` items from
  `~/.fleet-watch/backlog-queue.json`. Queue IDs are mapped to local ledger
  IDs. Withdrawing an item pauses pending work and preserves its history.
  To provision missing checkouts, enable `daemon_worktrees` with a root
  outside Documents. The repository must match one allowed path or its
  GitHub origin. Refill uses the local origin/dev ref, then the remote
  default or a local default branch. A confirmed launch failure rolls back
  the new clean checkout. Retries wait one minute, then five minutes, and
  stop after three failures. Parallel Work Lanes omits failed refill runs
  without a checkout. Their records remain available in delegate history.
* Review profiles preview scope selection only. Saving a profile never starts
  reviewers or gates a run. Authenticated worktree review receipts are separate.

## Read-only health report

Use `fleet-watch doctor --json` for configuration diagnostics and `fw-daemon --status --json` for daemon status.

On a headless host, `fw-daemon --doctor` prints a table of daemon memory, Tailscale Serve, providers with a fresh meter reading, the schedule file and the local search index. Add `--json` for the same report as JSON. It changes nothing.

* A reading that could not be taken shows as `unknown`. Idle CPU is always `unknown`, because one sample cannot show that the daemon was idle. The JSON form reports the sample as `sampled_cpu_pct`.
* The memory target is 15 MB, chosen for smart glasses. A desktop daemon can exceed it and still work normally.
* The command exits with status 1 when the daemon does not answer or a check fails.

## Check, update and remove

Use the matching platform release to update the binaries. To stop a running daemon, use `fw-daemon --stop`. To remove a desktop package, use the operating system's package manager or application settings.

## Optional: Prebuilt Releases (when published)

Download the archive for your platform, verify it against the published SHA256SUMS.txt, and extract it to a directory you control.

## Package footprints and RAM

Pre-golden pure-Rust v0.1.0 reference footprints on Windows x64 across the four release profiles (`headless`, `barebones`, `essential`, `full`). Workspace builds compile six native executables (`fw-daemon`, `fleet-watch`, `fw-mcp`, `fw-hook-shim`, `fw-golden`, `fw-golden-worker`). `tools/release.py` packages `fw-daemon`, `fleet-watch`, `fw-mcp`, `fw-golden`, and `fw-golden-worker` in `headless` (plus `golden-artifacts.json`), and adds `fw-hook-shim` in `barebones`, `essential`, and `full`, recording exact per-release byte sizes in the signed manifest while keeping the pre-golden core binary sizes (`fw-daemon` 8.27 MB, `fleet-watch` CLI 2.49 MB, `fw-mcp` 3.45 MB, `fw-hook-shim` 2.37 MB) below for reference; UI/mobile/desktop packages and runtime data are installed or generated separately.

| Profile | Core archive binaries (in zip) | Separately installed / optional add-ons | Core archive size | Total with add-ons | Live RAM | Recommended min RAM |
| --- | --- | --- | --- | --- | --- | --- |
| **Headless Server** (`headless`) | `fw-daemon` (8.27 MB) + `fleet-watch` CLI (2.49 MB) + `fw-mcp` (3.45 MB) | None (headless service unit via systemd / Task Scheduler / launchd) | 14.2 MB uncompressed (8.27 + 2.49 + 3.45 = 14.21 MB; ~5.5 MB zip) | 14.2 MB | ~38-45 MB live RSS RAM | 128 MB |
| **Barebones** (`barebones`) | Headless binaries + `fw-hook-shim` (2.37 MB) | Main Console Web UI (3.34 MB) + pacing/burn gates + Auto router & fallback chain | 16.6 MB uncompressed (14.21 + 2.37 = 16.58 MB; ~6.4 MB zip) | 19.9 MB (16.58 + 3.34 = 19.92 MB) | ~40-60 MB daemon RSS RAM | 256 MB |
| **Pared Down (Essential)** (`essential`) | Headless binaries + `fw-hook-shim` (2.37 MB) | Main Console Web UI (3.34 MB) + Android APK (0.12 MB) + safety/guard hooks + local SQLite repo RAG index + [Coach lessons (L2.5)](COACH_LESSONS.md) + starter 24/7 loops & skills | 16.6 MB uncompressed (16.58 MB; ~6.4 MB zip) | 20.0 MB (20.04 MB) + local SQLite repo RAG index | ~45-80 MB daemon RSS RAM | 256-512 MB |
| **Full** (`full`) | Headless binaries + `fw-hook-shim` (2.37 MB) | Essential add-ons + Desktop Tauri app (3.45 MB) + Orbis topology + 2D grid + Theme Studio + all 24/7 loops + sanitized presets (zero secrets or personal paths) | 16.6 MB uncompressed (16.58 MB; ~6.4 MB zip) | 23.5 MB (23.49 MB) + local SQLite repo RAG index | ~45-80 MB daemon RSS + ~120-220 MB while Desktop WebView2 window is open | 512 MB (optional local LLMs like Bonsai/Qwen separate) |

Choose `headless` for small VPS/container hosts running only the daemon, CLI, and MCP server; `barebones` to add hook integration, Main Console Web UI, pacing/burn gates, and Auto routing; `essential` for mobile remote control, safety/guard hooks, local SQLite repo RAG index, Coach lessons (L2.5), and starter 24/7 loops; and `full` when you also want the Desktop Tauri app, Orbis topology, 2D customizable grid, Theme Studio, all 24/7 improvement loops, and sanitized presets.

## Offline storage retention

From the repository root, run `python -B -m tools.storage_retention --dry-run` to review the JSON plan.
For custom state or a junctioned usage-ledger install, pass `--state-dir PATH` pointing directly
to the real daemon state directory. This overrides only the `gates/receipts` location.
Scratch entries containing `*.sha256`, `SHA256SUMS` or `*-receipt.json` are preserved.
The command checks the current user's default paths unless overridden. It selects whole scratch entries older than
7 days, completed rollback tags beyond the newest three by directory modification time and name,
and gate receipt JSON files older than 30 days. It leaves unrecognized backup layouts alone.

For authorized cleanup, stop writers and deployments first and keep them stopped throughout the run.
Use `python -B -m tools.storage_retention --apply` for a single pass or as the command for a scheduled
offline maintenance window. No schedule is installed. The command recomputes the plan on each run.
Deletion is permanent. Check `errors` on a nonzero exit because some files may already be gone.
