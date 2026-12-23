# Web UI performance audit: mobile and desktop

Audit of `web/index.html` and `web/assets/` at `0df1527`. Line numbers refer to that commit. This document changes no code.

## Summary

- An idle tab sends about **215–220 requests a minute**.
- With 4× CPU throttling, the idle main thread was busy **5.6–6.8 s of every 60 s**, mostly on style recalculation.
- Two causes account for most of it: CSS `:has()` rules that make each small DOM write expensive, and timers that write and fetch every one to four seconds.
- Under the mobile profile, loading takes about 5 s to `DOMContentLoaded`, with 2.3–2.6 s of total blocking time.

## Size of the page

`web/index.html` is 4,019,665 bytes and 88,245 lines (924 KB with gzip level 6).

| Part | Blocks | Bytes | Share | Lines |
| --- | ---: | ---: | ---: | ---: |
| Inline JavaScript | 61 | 3,035,018 | 75.5% | 63,866 |
| Inline CSS (`<style>`) | 37 | 566,094 | 14.1% | 18,377 |
| HTML markup | n/a | 389,799 | 9.7% | 5,888 |
| Inline SVG in markup | 34 | 12,754 | 0.3% | 88 |
| HTML comments | 129 | 11,060 | 0.3% | 16 |
| External `<script src>` tags | 73 | 4,606 | 0.1% | 0 |
| JSON-LD | 1 | 334 | <0.1% | 10 |

Line counts are newline counts inside each part. Embedded data is small: four `data:` URIs total about 7.9 KB (they sit inside the parts above), and 37 more SVGs inside JavaScript strings total 12.8 KB. Images are not why the file is large.

The largest blocks are the first `<style>` (lines 474–14966, 365 KB) and the first large inline script (lines 21696–45800, 1.09 MB).

The page also loads these local files:

| Files | Count | Raw bytes | gzip level 6 |
| --- | ---: | ---: | ---: |
| JavaScript | 73 | 920,900 | 279,952 |
| CSS | 49 | 394,953 | 95,984 |

48 of the external scripts have no `defer`, `async` or `type="module"`, so they block the parser.

## How it was measured

- Headless Chromium 141 (Playwright 1.56.1) on Linux, against a local static server that serves `web/` with gzip and `Connection: close`. `/v1/*` returns `{}`, except `/v1/threads`.
- **Desktop:** 1440×900, no throttling. **Mobile:** 390×844 touch viewport, 4× CPU throttling, 80 ms latency, 10 Mbit/s down.
- Idle figures start 8 s after `load` and cover 60 s (baseline) or 40 s (before/after experiments, two runs each, mobile only).
- Experiments patched the responses in the mock server. The repository was not modified.
- **Not measured:** a real phone, GPU compositing, battery, a real daemon with real data, a live prompt stream, Tailscale, the Android, iOS or Tauri shells.

### Baseline

| Profile | DOMContentLoaded | Total blocking time | Longest task | Requests at load | Idle requests / 60 s | Idle main-thread busy / 60 s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Desktop | 1.27 s | 300 ms | 158 ms | 233 | 214 | 1.3 s |
| Desktop, 1,000 threads | 1.25 s | 293 ms | 145 ms | 230 | 214 | 1.7 s |
| Mobile | 5.07 s | 2,594 ms | 666 ms | 234 | 221 | 5.6 s |
| Mobile, 1,000 threads | 4.81 s | 2,328 ms | 554 ms | 232 | 220 | 6.8 s |

About 8,300 DOM elements exist after load, including hidden tabs.

### Before and after (mobile, 40 s idle, run 1 / run 2)

| Variant | Requests | Main-thread busy | Style recalc | Total blocking time |
| --- | ---: | ---: | ---: | ---: |
| Baseline | 148 / 150 | 4.20 / 3.79 s | 2.80 / 2.56 s | 2,468 / 2,412 ms |
| No status call from the header tick | 102 / 103 | 2.96 / 2.78 s | 1.92 / 1.75 s | 2,374 / 2,548 ms |
| No `syncMirrorPills` timer | 150 / 149 | 3.44 / 3.41 s | 2.26 / 2.26 s | 2,480 / 2,381 ms |
| `:has()` rules removed | 146 / 147 | 1.26 / 1.19 s | 0.05 / 0.06 s | 2,163 / 2,215 ms |
| All three | 102 / 102 | 0.91 / 0.91 s | 0.04 / 0.03 s | 2,061 / 2,163 ms |

These are upper bounds, not finished fixes: removing rules or calls also removes behavior. The savings overlap, so do not add them together.

## Top 10 bottlenecks

Ranked by measured cost first, then by estimate from reading the code.

### 1. `:has()` rules make every DOM write expensive

- **Where:** `web/index.html:4723-4735` (13 selectors including `section:has(…)`), `:12906`, `:12935`, `:14187`, `:45859-45861`, `:79719` (`body:has(…)`), `:86055` (`.app-main:has(…)`); `web/assets/styles/polish-batch-10items.css:95-97` and `:268`; `settings-overhaul.css:196-197`; `chat-main-design-system-a.css:33`.
- **Cost (measured):** removing all rules that contain `:has(` cut idle style recalc by about 98% and idle busy time by about 70%. In a separate trace, recalcs were attributed to "Affected by `:has()`" on `.app-main`, `#orchPage` and `#tab-overview`.

### 2. The one-second header clock calls `/v1/status`

- **Where:** `web/index.html:44273` calls `refreshOrchLiveStatus()` from `updateLiveHeaderStatus`, scheduled every 1,000 ms at `:45788-45790` (`LIVE_HEADER_TICK_MS`, `:42162`). The request is at `:36353-36364`; its only throttle is "one at a time".
- **Cost (measured):** 72–74 requests a minute, a third of all idle traffic. Removing the call cut idle busy time by about 27%.

### 3. Many independent pollers

- **Where:** `/v1/adhoc` from `web/index.html:72072` (3 s), `:60386-60390` (8 s) and, when enabled, `:81200` (4.5 s); `/v1/ui/theme` from `web/assets/ui_theme_sync.js:280`; `/v1/threads` from `web/index.html:72074`; `/v1/integrations/t3` from `:68381` and `:60386`; `HEAD /` from `:87334`; live data from `:45754-45767`.
- **Cost (measured, per minute):** status 74, adhoc 27, live 22, theme 20, threads 15, pending secrets 14, delegates 11. Each response closes its connection (`rust/crates/fw-daemon/src/http/protocol.rs:148-165`).
- **With 1,000 threads:** idle transfer rose from 32 KB to 340 KB a minute, because the list is fetched again in full. The mock sends no `304` for `/v1/*`, so check the real daemon before relying on this figure.

### 4. `syncMirrorPills` rewrites text every 3.5 s

- **Where:** `web/index.html:79754-79785`, scheduled at `:79791-79792`.
- **Cost (measured):** it assigns `textContent` on up to ten pills even when nothing changed. Removing the timer cut idle busy time by 10–18%.

### 5. The pipeline tracker writes unchanged values

- **Where:** `web/assets/orch_thinking_pipeline.js:336-346` and `:354-359`; called after status reads at `web/index.html:36371-36372`.
- **Cost (traced, not isolated):** these lines were among the most frequent sources of style invalidation. Only the stage cards have a change check (`:361-363`).

### 6. Startup parses and runs 3 MB of inline JavaScript and 73 scripts

- **Where:** `web/index.html:21696-45800` (1.09 MB), `:66886-72079` (262 KB), `:73640-76922` (155 KB), `:79804-83420` (147 KB).
- **Cost (measured, mobile):** 5 s to `DOMContentLoaded`, 2.3–2.6 s of blocking time, longest task 550–670 ms.

### 7. 943 KB of CSS applies to the whole page

- **Where:** `web/index.html:474-14966` (365 KB), 36 further `<style>` blocks, 49 stylesheets.
- **Cost:** 1.7 s of style recalc during mobile load (measured). How much of the CSS is unused was not measured.

### 8. Unhashed assets are revalidated on every reload

- **Where:** `rust/crates/fw-daemon/src/web_host_routes/web_ui.rs:620-634` gives `no-cache` to any file without a hash in its name.
- **Cost (measured, mobile reload, median of three):** 124 CSS and JS requests went to the network. With immutable caching, none did, and `DOMContentLoaded` fell from 4.19 s to 3.79 s.

### 9. The Request Orbit view redraws once per trace event

- **Where:** `web/index.html:82061-82072` (SSE handler) → `ingestEvent` `:81873-81890` (copies the event array) → `_recomputeModel` `:82095` → `_renderAllViews` `:82238-82249` → `_renderConsole` clears and rebuilds its list at `:82426`. A 250 ms tick re-renders the header at `:81209-81216`.
- **Cost (read from code, not measured):** one full redraw per event. The console list is capped at 120 events (`:80100`).

### 10. Blur and continuous animation on mobile GPUs

- **Where:** `backdrop-filter` at `web/index.html:13896`, `:15131`, `:52627`, `:64821` among others; continuous wallpaper animations at `:86351-86436`; others at `:7945`, `:13845-13861`.
- **Cost:** 14 visible blurred elements in the desktop view and 2 in the mobile view (counted). GPU cost was not measured, and the wallpaper animations only run when that option is on.

## Checked and ranked lower

- **Thread sidebar:** capped at 60 rows (`web/index.html:66992`, applied at `:68629`) and skips unchanged markup (`:68686`). It is not an unbounded render.
- **Main transcript:** unchanged rows are reused (`web/assets/thread_transcript.js:147-170`). It does render every message without virtualization and serializes each one to compare versions (`web/index.html:71233-71241`). Long threads were not measured.
- **Prompt trace rows:** updated one at a time, with scrolling batched in `requestAnimationFrame` (`web/index.html:35461-35501`).
- **Live activity feed:** skips unchanged data and patches text in place (`web/index.html:69875-69912`).
- **Hidden tabs:** timers made with `fwVisibleInterval` pause (`web/index.html:206-251`).

## Implementation checklist

Do items 1–4 first. "Measured" means a before/after run above; "estimate" has not been tested.

| Done | # | File and line | Size or cost | Fix | Expected speedup |
| --- | --- | --- | --- | --- | --- |
| [ ] | 1 | `index.html:44273` | 72 requests/min | Remove the call from the 1 s tick. Give status its own `fwVisibleInterval` of 10 s or more; keep the reconnect call at `:36381`. | Measured with no replacement poll: −32% requests, about −27% idle busy time. A 10 s poll adds back 6 requests/min. |
| [ ] | 2 | `index.html:4723-4735`, `:79719`, `:86055`; `polish-batch-10items.css:95-97,268`; `settings-overhaul.css:196-197`; `chat-main-design-system-a.css:33` | Most of 2.6–2.8 s style recalc per 40 s | Replace each `:has()` with a state class set by the code that changes the state. Start with `body`, `.app-main` and bare `section` subjects, and re-measure after each group. | Measured upper bound with all rules removed: −98% style recalc, −70% idle busy time, about −250 ms blocking time. |
| [ ] | 3 | `index.html:79754-79785` | Up to 10 writes every 3.5 s | Write only when the value differs, or update from the code that changes the source. | Measured with the timer removed: up to −10–18% idle busy time. Smaller after item 2. |
| [ ] | 4 | `orch_thinking_pipeline.js:336-359` | Writes on each status read | Compare before assigning `textContent`, `title`, `className`. | Estimate: fewer recalcs; small after items 1–2. |
| [ ] | 5 | `index.html:72072`, `:60386`, `ui_theme_sync.js:280` | 47 requests/min for adhoc and theme | Share one adhoc reader. Refresh theme on focus or a change event, with a slow fallback poll. | Estimate: about 30 fewer requests/min. |
| [ ] | 6 | `index.html:72074`, `web_host_routes` | 340 KB/min at 1,000 synthetic threads | Add `ETag` or a changed-since cursor and a page limit to the thread list, after checking what the daemon already does. | Estimate: idle transfer near zero when nothing changes. |
| [ ] | 7 | `web_ui.rs:620-634` | 124 requests per reload | Put a content hash in asset URLs and serve them as immutable. The current rule reads the file name, so a query string is not enough. | Measured: about −0.4 s on mobile reload at 80 ms latency. |
| [ ] | 8 | `index.html:21696-45800` and other large scripts | 3.0 MB inline JavaScript; 48 blocking scripts | Move inline code to deferred files. Load Orbit, fleet visualizer, tour and settings code when first opened. Check ordering dependencies. | Estimate: the main lever on the 2.3–2.6 s blocking time; amount unknown. |
| [ ] | 9 | `index.html:474-14966` and 36 other blocks | 943 KB CSS | Measure unused rules with Chrome coverage, delete superseded override layers, and split per tab. Try `content-visibility: auto` on long hidden or off-screen sections. | Estimate: less of the 1.7 s load-time style recalc. |
| [ ] | 10 | `index.html:81873-81890`, `:82238-82249`, `:82426` | One redraw per event | Queue events and render at most once per animation frame; append console rows instead of rebuilding. | Estimate: redraws bounded by the frame rate during bursts. |
| [ ] | 11 | `index.html:13896`, `:15131`, `:52627`, `:64821`, `:86351-86436` | 2 visible blurs on mobile | On narrow or coarse-pointer screens use opaque surfaces or a smaller blur; stop wallpaper animation there. Profile on a phone first. | Estimate: smoother scrolling on low-end GPUs; not measured. |

Connection reuse is left off the list on purpose. The daemon closes connections so that reverse proxies do not reuse them (`protocol.rs:148-150`). Changing that needs a server design check.

## Verifying a fix

Re-run the same two profiles on the commit before and after. Record idle requests per minute, `TaskDuration` and `RecalcStyleDuration` from the Chrome DevTools `Performance.getMetrics` call, and total blocking time. Then confirm on a real mid-range phone, which this audit did not do.
