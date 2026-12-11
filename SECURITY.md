# Security policy

## Supported versions

Orbis is available as source; release archives and Windows binaries are not currently published. Security fixes target the latest commit on `main`.

| Version | Supported |
| --- | --- |
| `main` | Yes |
| Older | No |

## Reporting a vulnerability

During the private beta, report suspected vulnerabilities by direct message or email to the repository
maintainer listed in the repository owner's GitHub profile or in your invitation thread. Keep suspected
vulnerabilities out of issues, pull requests and discussions.

If a public issue or advisory tracker is opened, we will enable GitHub Private Vulnerability Reporting
for confidential submissions.

Include the Orbis version or commit, your OS and Python version, the install mode (source checkout,
`install.py`, Windows build) and the smallest steps that reproduce the problem.

Orbis reads local agent transcripts and settings. Before you attach anything to any report, public or
private, remove:

- transcripts, prompts and session logs;
- tokens, API keys, ntfy topics and other credentials;
- your `config.json`, `readings.csv` and other per-install settings or state;
- user names, host names and paths that identify you.

A redacted excerpt or a synthetic reproduction is enough. We acknowledge reports as soon as we can and
coordinate disclosure with the reporter once a fix is available.
