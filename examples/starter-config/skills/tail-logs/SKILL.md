---
name: tail-logs
description: Stream live Cloudflare Worker logs in pretty format. Use when debugging a live request — "tail logs", "watch the worker", or inspecting full error bodies truncated by client UIs.
argument-hint: "[staging|prod]"
---

# Tail Cloudflare Worker Logs

Stream live Cloudflare Worker logs for `<YOUR_WORKER_PACKAGE>`. Useful for debugging live requests and inspecting full error bodies that client UIs truncate.

## Step 1 — Pick environment + stream

Default to `staging` unless the operator explicitly requests `prod`. Run from `<YOUR_WORKER_PACKAGE>` so project-scoped CLI and secret-manager configs resolve cleanly:

```sh
# staging (default)
cd <YOUR_WORKER_PACKAGE> && npx wrangler tail --format pretty --env staging

# prod
cd <YOUR_WORKER_PACKAGE> && npx wrangler tail --format pretty
```

If Wrangler relies on a secret manager for auth, prefix with your secret-manager wrapper (for example `doppler run --config <DEV_CONFIG> -- npx wrangler tail --format pretty --env staging`). Add `--env staging` for the staging worker; omit `--env` (or pass `--env production`) according to your `wrangler.toml`.

## Step 2 — Watch + interpret

While streaming, reproduce the failing request and watch the output. Common symptoms:

- **`401` / `invalid_client`** -> missing or mismatched OAuth/API client credentials for the targeted environment.
- **`403` / proxy or CSP rejections** -> check your Worker proxy allowlist, CORS headers, and Content-Security-Policy rules.
- **`500` / uncaught exceptions** -> capture the stack trace and upstream error body before modifying code.

## Step 3 — Report

Summarize the relevant log lines (redacting any tokens, cookies, or secrets) and the likely root cause.

## Constraints

- `wrangler tail` runs continuously until interrupted — treat it as a live stream, not a one-shot command.
- Always confirm `--env` targets the right worker; staging and production workers emit separate log streams.
