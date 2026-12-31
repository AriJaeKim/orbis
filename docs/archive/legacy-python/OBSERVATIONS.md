# Recorded usage observations

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](../../SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/OBSERVATIONS.md)

[usage_observations.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/OBSERVATIONS.md#L3) converts already-recorded Claude
statusline meter objects and Codex `account/rateLimits/read` result objects into
a common list of observations. These functions are pure: they do not read files,
start processes, change settings, or connect to providers. They are not yet wired
into the daemon or displayed in the UI.

For v0.1.0, see [native setup](../../SETUP.md) and the [runtime architecture](../../ARCHITECTURE.md).
