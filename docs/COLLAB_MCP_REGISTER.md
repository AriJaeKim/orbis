# Collab MCP registration

The registration helper plans changes by default. Close Claude, Codex, and
Gemini clients before applying a plan; a concurrent write to `.claude.json`
can otherwise produce a last-writer-wins race.

An identity pin belongs to a client configuration, not to an individual
agent. Shared client configurations can serve multiple agents, so leave them
unpinned and provide the agent argument with each call. For distinct fixed
identities use all three per-client options in the helper; a shared bare agent
option is refused for multi-client registration.

Each applied change retains a timestamped `.collab-*.bak` backup. These
backups are not automatically pruned; review and remove them separately only
when they are no longer needed.
