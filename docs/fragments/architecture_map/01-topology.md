## System Topology Diagram

```mermaid
flowchart TD
    Clients["Web UI / Android / iOS / Expo / Tauri"] --> Proxy["Local / Tailscale reverse proxy"]
    Proxy --> Daemon["fw-daemon · HTTP / IPC"]
    CLI["fleet-watch CLI"] --> Daemon
    MCP["fw-mcp · stdio"] --> Daemon
    Daemon --> Host["Web Host"]
    Daemon --> Router["Prompt Router"]
    Daemon --> Delegates["Delegates"]
    Daemon --> Schedules["Schedules"]
    Daemon --> RAG["RAG Engine"]
    Daemon --> Meters["Meters / Pacing"]
    Daemon --> Bridge["T3 bridge · SQLite reads / CLI delivery"]
    Schedules --> Router
    Delegates --> Router
    RAG --> Router
    Meters --> Router
    Router --> Pacing["Never hold / slow / auto - slow admits one worker on an idle host, auto follows pace and host load"]
    Router --> Providers["External / local providers · Claude / Codex / Gemini (AGY) / Qwen4 / Bonsai / Colab"]
    Bridge --> ClientCLI["T3 Code"]
```

The proxy is optional. Local clients can connect directly. The CLI and MCP server also read local state.
