# E2 Android synthetic phone meter preview

E2 uses the existing native Android companion, not a desktop preview. It adds no
permissions, network, transport, live source, account verification or saved setting.
The normal build still shows no sample readings. Only `--sample` enables this demo;
its warning and sample-specific APK name must remain visible. Do not distribute it
as live usage monitoring.

## Source contract and display

`PhoneMeterView` ports the E1 v1 rules at `046041ecce555ef7eead61e66004abe23d3fb37a`.
Its supplied normalized records are synthetic only. The pure Java class reads no
clock, path, account, credentials or network and retains no caller dictionaries.
Its returned snapshot and rows are immutable. Codex windows are selected by duration
(300 and 10080 minutes), not primary/secondary position. Percentages mean USED.

The fixed four rows are Claude 5-hour, Claude Weekly, Codex 5-hour and Codex Weekly.
Gemini is excluded. A genuine 0% stays labeled `0% used`; Unknown has an explanation,
no percentage and no bar. Current-only behavior fails closed; no last-known number
survives expiry or invalidation. Naive timestamps are refused rather than assigned
a timezone. Common offset ISO timestamps and numeric seconds/milliseconds are
accepted; this is not a general-purpose timestamp or JSON parser.

Preparation preserves observation/write/fetch/check/container times separately.
Codex fetch time is not proof of account observation. The source freshness limits,
clock ordering, exactly-one window match and reset rules follow E1. Source age is
inclusive; snapshot/reset expiry is exclusive at the earlier of next reset or 60s.
Keep the result of every `recheck`: invalidation on rollback/disconnect/expiry is
sticky, and an Unknown row never regains a number through rechecking.

`PhoneMeterCards` renders only that presentation. Basic and Forest use pinned compact
tokens as Android light/night resources, not images or a new theme dependency. Cards
wrap their text, use Android sp font scaling, have no fixed card height and remain
inside the existing vertical ScrollView. Unknown is not conveyed by color alone.
Known bars use a 0–10000 display scale, with the explicit numeric label authoritative.
Tiny percentages may retain scientific notation (the existing nonblocking E1 P3).

## Manual synthetic clock, not runtime acceptance

The fixture starts at a fixed artificial time with 0%, 64%, 22.5% and 100%, including
swapped Codex primary/secondary windows. Its first reset is after 30 seconds. Buttons
explicitly load a NEW sample, advance to expiry, disconnect, roll the clock back or
load missing data. Palette changes recheck the retained snapshot and cannot revive
numbers. These controls have no relation to the PC or the remote-launch buttons.

There is no background timer, polling, real-time clock or Android resume adapter in
this slice. A displayed synthetic fixture is deliberately frozen until a sample
button advances it. That does not prove live expiry, lifecycle or transport safety.
E3 must define secure data delivery and host scheduling/resume enforcement before
any real data is wired. Existing remote-link behavior and FLAG_SECURE are unchanged.

## Verification and remaining gates

Focused Java parity tests compare synthetic scenarios to the pinned E1 implementation.
Static checks cover sample gating, four rows, token parity/contrast, no new permissions
and isolation from the remote-launch path. Use only inspected focused tests. The
existing `build_apk.py` compiles/packages; it does not run the Python/Java test harness.
A JDK is required for Java tests, which skip honestly if unavailable. An Android SDK
is separately needed for an unsigned compile; no download or signing is needed.

After exact-head review, C owns merge and APK signing/installation within the existing
approval requirements. No APK installation is authorized by a test or source build.
Physical-device layout at 320/360/390/430 dp, Android maximum font sizes, rotation,
TalkBack, lifecycle/resume behavior and actual screenshot/privacy behavior require
separate retained evidence. Requested viewport size is not observed size. Never treat
static layout checks or a successful unsigned compile as those device checks passing.
