# Setup doctor

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](../../SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/setup-doctor.md)

[setup_doctor.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/setup-doctor.md#L3) is a read-only source-prerequisite check,
not an installer or an installed-health check. It prints one JSON report and
never writes settings, creates folders, repairs permissions or starts services.

From the extracted package folder, for example on Windows:

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/setup-doctor.md#L9)

Both flags are required:

- `--source`: absolute path to the extracted source package directory containing
  [install.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/setup-doctor.md#L16) and [scripts](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/setup-doctor.md#L16).
- `--target`: absolute path to the proposed installation directory. It may be a
  regular directory or absent. Source and target must not overlap.

Use the optional `--config` flag with the absolute path to an existing Fleet
Watch config. The report shows `mode: t3_integrated` when
`integrations.t3.enabled` is true and `mode: standalone` when it is false,
omitted, or no config is supplied. The check does not probe T3 Code.

Use native absolute paths on other platforms. Redirected or unreadable leaves
are blocked; redirected ancestors produce an advisory requiring confirmation of
the actual location. The check does not read client settings or verify installed
ownership, free space, write access, optional features or installed health.

Exit codes: 1 means degraded (prerequisites inspected, install state still
unknown); 2 means invalid paths or a command-line parsing error; 3 means blocked
prerequisites. No successful-install exit code is emitted by this preflight.
The JSON report distinguishes checks and suggested next steps; argparse usage
errors are printed as usage text instead of a JSON report.
