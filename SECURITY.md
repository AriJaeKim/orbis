# Security policy

## Supported versions

Security fixes target the latest release and the latest commit on `main`.

| Version | Supported |
| --- | --- |
| `0.9.x` | Yes (current release series) |
| `0.8.x` | Yes |
| `0.7.x` | Yes |
| `0.6.x` | Yes |
| `main` | Yes |
| Older than `0.6` | No |

## Reporting a vulnerability

Please report suspected vulnerabilities confidentially using
[GitHub Private Vulnerability Reporting](https://github.com/AriJaeKim/orbis/security/advisories/new).
Keep suspected vulnerabilities out of public issues, pull requests, and discussions.

Include the Orbis version or commit, your OS and architecture, the install mode (release archive,
Tauri desktop installer, source checkout, or Android APK), and the smallest steps that reproduce
the problem.

Orbis reads local agent transcripts and settings. Before you attach anything to any report, public or
private, remove:

- transcripts, prompts and session logs;
- tokens, API keys, ntfy topics and other credentials;
- your `config.json`, `readings.csv` and other per-install settings or state;
- user names, host names and paths that identify you.

A redacted excerpt or a synthetic reproduction is enough.

## Response targets

Times count from when the report arrives. These are targets for a small project, not a contract.

| Step | Target |
| --- | --- |
| Acknowledge the report | 3 business days |
| Triage: confirm or reject, assign severity | 7 calendar days |
| Status update while the report is open | every 14 calendar days |
| Fix or mitigation, critical or high severity | 30 calendar days |
| Fix or mitigation, medium or low severity | 90 calendar days |

## Coordinated disclosure

We follow coordinated vulnerability disclosure with a 90-day window.

- Keep the details private until a fix is released or 90 days have passed, whichever comes first.
- We publish a GitHub Security Advisory when the fix is released and credit you unless you ask us not to.
- If a fix needs more than 90 days, we ask you to agree to a new date and tell you why.
- If the issue is being exploited, we may publish a mitigation before the fix is ready.

## Safe harbor

We consider security research that follows this policy to be authorized. We will not start or
support legal action against you for good-faith research, and if a third party does, we will state
that your research was authorized under this policy.

Good faith means that you:

- test only installs, accounts and data that you own or have explicit permission to use;
- avoid privacy violations, data destruction and service disruption;
- stop and report if you reach someone else's data, and do not keep or share it;
- report through the private route above and follow the disclosure window.

This policy cannot authorize testing of third-party services that Orbis connects to. Their own
policies apply.
