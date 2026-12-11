---
name: deploy
description: Build and deploy a Cloudflare Worker package to staging or production. Defaults to STAGING; production requires explicit operator sign-off. Use when asked to "deploy", "ship it", or "push to staging/prod".
argument-hint: "[<package>] [staging|prod]"
---

# Deploy a Cloudflare Worker

Build and deploy a Cloudflare Worker package (`<YOUR_WORKER_PACKAGE>`). Package `deploy*` scripts normally run the matching build step first, so avoid running a separate mismatched build manually.

## Rules (read first)

- **Respect any active deployment hold.** Check newer operator instructions before acting and deploy only when authorized.
- **Staging is the default.** If the request does not explicitly say "prod" / "production" / "ship to prod", deploy to `staging`.
- **Production requires explicit sign-off.** Never deploy to production autonomously or from an ambiguous request. If unsure, ask.
- **Never run a production build command before a staging deploy.** Use the environment-specific script (for example `deploy:staging`) so staging builds receive the staging client ID and environment variables rather than production values.
- **Verify the Cloudflare account before proceeding.** Confirm Wrangler output matches your expected account (`<EXPECTED_CLOUDFLARE_ACCOUNT_ID>`). If Wrangler targets any other account, STOP immediately.
- Run `npm run typecheck` (and affected tests) first for non-trivial changes.

## Step 1 — Resolve target + environment

From the arguments:

- Target package: `<YOUR_WORKER_PACKAGE>` (confirm if multiple packages exist).
- Environment: `staging` (default) or `prod`.

Confirm a `prod` target with the operator if they did not clearly authorize production.

## Step 2 — Run the matching deploy script

Run from `<YOUR_WORKER_PACKAGE>` so environment-scoped config and build scripts resolve cleanly:

```sh
cd <YOUR_WORKER_PACKAGE> && npm run deploy:staging   # staging (default)
cd <YOUR_WORKER_PACKAGE> && npm run deploy           # prod — explicit sign-off only
```

If Wrangler authentication requires your secret manager (for example Doppler), wrap the command and unset any dev-only frontend variable that could shadow `.env.staging`:

```sh
cd <YOUR_WORKER_PACKAGE> && doppler run -p <YOUR_PROJECT> -c <DEV_CONFIG> -- env -u <PUBLIC_CLIENT_ID_VAR> npm run deploy:staging
```

## Step 3 — Verify success

- Confirm the deploy succeeded and record the deployed Worker URL from Wrangler output:
  - Staging: `https://<WORKER_NAME>-staging.<SUBDOMAIN>.workers.dev`
  - Production: `https://<WORKER_NAME>.<SUBDOMAIN>.workers.dev`
- Offer to run your post-deploy smoke test or health check against the deployed environment.

## Edge cases

- **Wrong Cloudflare account in output** (anything other than `<EXPECTED_CLOUDFLARE_ACCOUNT_ID>`) -> STOP and report; do not continue.
- **Ambiguous package or environment** -> confirm before deploying.
- **Production requested without clear sign-off** -> ask for explicit confirmation first.
- **Typecheck or test failure on non-trivial changes** -> fix or report before deploying.
