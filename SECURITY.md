# Security policy

## Supported versions

Security fixes target the latest release (`v0.1.0`) and the latest commit on `main`.

| Version | Supported |
| --- | --- |
| `0.1.x` / `main` | Yes |
| Older | No |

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

A redacted excerpt or a synthetic reproduction is enough. We acknowledge reports as soon as we can and
coordinate disclosure with the reporter once a fix is available.
