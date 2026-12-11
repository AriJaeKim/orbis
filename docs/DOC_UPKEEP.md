# Doc upkeep (slice 1): experimental foundation

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DOC_UPKEEP.md)

Stage: **experimental foundation**. It is off by default, report-only and wired into
nothing. [doc_upkeep.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DOC_UPKEEP.md#L4) implements slice 1 of the
FW-DOC-UPKEEP spec v4. Nothing in the daemon, the collab service, the MCP server
or the watcher imports it, and it has no CLI. It does nothing unless a caller
builds `Upkeep(...)` with `config['enabled'] is True`, a valid registry and an
injected `post` callable. Slice 1 is not the upkeep reminder feature and must not
be described as complete.

For v0.1.0, see [native setup](SETUP.md) and the [runtime architecture](ARCHITECTURE.md).
