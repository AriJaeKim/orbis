# Saved usage view

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](../../SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/SAVED_USAGE_VIEW.md)

Run [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/SAVED_USAGE_VIEW.md#L3) to print
an advisory JSON view of existing saved Claude statusline and host Codex meter
files. It reads only those two files and never starts a collector or changes
settings. The supplied path should be a usage-ledger skill folder. Missing,
stale, future, malformed, ambiguous, or expired data is unknown. The command
does not create a missing skill directory: if the supplied directory does not
exist, it exits successfully (status 0) and all four window readings are unknown.
It does not use `last_ok` as a current reading. Current readings require a live-enough
saved daemon status, `ok: true`, `stale: false`, and a recent meter. Claude's
age limit is 1800 seconds; Codex's is three times the greater of the polling
interval and 60 seconds; the status container's is the greater of 600 seconds
and three polling intervals. This is stricter than `usage_answer` for the
independent Claude statusline file: a current `meters.claude` daemon entry is
required, so Claude is unknown if that meter is disabled. It is also stricter
for Codex, using its own age limit and never using `last_ok`. Missing interval
uses 120 seconds. The window's meter table ([readers.meter_rows](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/SAVED_USAGE_VIEW.md#L18)) uses
the same rule, so a stopped daemon's last `stale: false` or a missing `stale` is
not shown as current there either; any other meter uses Codex's limit. The table
also judges each window as this view does (an invalid percentage, or a malformed
or passed reset, makes that window unknown) and shows no number for an unknown
window while the other window keeps its own; see METERS.md for what a live row
means there. Its Claude row is judged from `claude_meter.json`, as this view
does, so a naive, missing or late `observed_at` makes that row not current.

[Usage meters](../../METERS.md)
