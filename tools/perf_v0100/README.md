# Performance evidence

Run `python -I -B -X utf8 tools/perf_v0100/cli.py COMMAND --out NEW.json`.
The command creates a UTF-8 receipt without a BOM. Its `sha256` covers the
canonical JSON result. Use the SHA-256 of the **whole file** for a matrix.
Each command also prints JSON. Exit 1 means an error or failed gate.
`MEASURED` and `UNTESTED` never certify a release.

## Windows primary

1. Run `load-fixture`. Optional `--target` must name a new absolute
   `orbis-perf-*` directory immediately under the system temp directory.
   Keep the returned state and config paths together. Use a fresh copy per run.
2. On an isolated test host start the approved binary with
   `--run --state-dir STATE --config CONFIG --port PORT` on a free high port.
   Use neither staging nor shared state. The loader creates files only.
3. Use `--state-dir STATE` or set `ORBIS_PERF_STATE_DIR` for isolated probes.
   The listener must match the descriptor, primary PID and production-mode
   health response. The installed shared state is reserved for read probes.
   `--role dev` selects staging on 39280. `--role prod` selects production
   on 39180. For these protected reads supply `--use-token-env` with the
   corresponding approved `ORBIS_PROBE_TOKEN`. Never archive the state directory.
4. Run `probe-daemon --role iso --port PORT --count 50 --warmup 5 --keep-alive`.
   Warm-up samples are excluded. The server can close persistent connections.
5. Run `sample-daemon --port PORT --interval-s 10 --duration-s 86400`.
   A PID alone gives diagnostic samples. RSS is working set and private bytes
   come from PagefileUsage. CPU is time-weighted over one core. The growth
   slope fits samples after hour two and percent growth uses their peak.
6. Run `estop-saturate --port PORT --count 100` only on disposable state.
   Each delivery needs an ordinary connection limit rejection before and after
   it, a unique acknowledged stop and a matching readback. Time to HTTP
   response headers is a conservative upper bound on admission. The harness
   leaves ESTOP active.
7. Run `shutdown-latency --exe EXE --port PORT` against the same fixture.
   The timer includes the stop subprocess and waiting for primary exit.

## Android and web

Use an already running app on a dedicated device. `measure-control-apk --serial SERIAL`
records the empty control. `measure-apk --package PKG --serial SERIAL --control CONTROL.json
--idle-s 3600` locks the same-device memory metric and measures wakeup deltas.
Arrange background idle externally. Without a control, RSS governs. Without a full
hour, wakeup certification is incomplete. Unknown counters remain null. Any
WebView or sandbox process on the device fails the zero-process check. The harness
does not install, launch or sign apps.

`web-boot-measure --url URL --driver-port 9515 --settle-s 1` needs a dedicated
local ChromeDriver with compatible Chrome. It creates a fresh headless session,
disables cache and counts static HTTP requests through the settle window, including
the document. API and dynamic data requests are excluded. Raw bytes come from
decoded response bodies. Gzip is computed per body locally for comparison.
Redirects, failed loads and incomplete traces fail the measurement.

## Paired evidence

Give `paired-run` two trusted argv arrays in JSON with `--baseline` and
`--candidate`, plus `--cell phone/cold/wifi --metric web_cold_ms --count 50`.
Each adapter must perform one measurement on the same fixture and emit only
`{"value":123.4,"throttled":false}`. Adapters own device setup, cold/warm
state, timing windows and throttling checks. Use five 30-minute pairs for CPU,
100 pairs for delivery metrics, and separate cells for each device, path,
network and cold/warm condition. Use `--timeout-s` for long observations.
The runner records completed BC/CB order and hashes each adapter result.

Run `stats MATRIX.json` with file references relative to the matrix.

```json
{
  "required": ["phone/cold/wifi"],
  "cells": {
    "phone/cold/wifi": {
      "file": "cold.json",
      "sha256": "replace with file digest",
      "metric": "web_cold_ms",
      "throttled": false
    }
  }
}
```

Files may contain a paired-run receipt or its raw samples object with
`cell`, `metric`, `throttled`, `baseline`, `candidate` and `order`.
The evaluator recomputes verdicts using the gate table in paired_stats.py.
It reports paired bootstrap intervals with 10,000 draws. A zero denominator
leaves the ratio interval unknown. Include all required cells in the manifest.
Extra diagnostic cells are ignored. A pass covers only the declared measurements.
