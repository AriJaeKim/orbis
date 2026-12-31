# One-shot MCP diagnostic helper (source-only)

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](../../SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/mcp-diagnostic.md)

[mcp_diagnostic.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/mcp-diagnostic.md#L3) provides a Tk-free, explicit one-shot helper. The window
runs it only from the server check button on its MCP access page (Alt+M), after
a yes. It does not inspect client configuration, and cannot say
whether Claude Code or Codex connected. A passed exchange describes this
package's server response and saved data at that instant, not a live allowance,
verified identity, or process heartbeat. The package and interpreter are trusted
same-user code; neither the audit hook nor path matching authenticates them.

For v0.1.0, see [native setup](../../SETUP.md) and the [runtime architecture](../../ARCHITECTURE.md).
