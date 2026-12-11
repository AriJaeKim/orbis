---
name: sync-memory
description: Keep two project memory stores byte-identical — a canonical repo memory folder and the agent's auto-loaded local context mirror. Use after any memory edit, or when asked to "sync memory" / "update memory".
argument-hint: ""
---

# Sync the Two Memory Stores

Project memory lives in **two places that must stay byte-identical**:

- **Canonical (edit here first):** `<YOUR_PROJECT>/.agent/memory/` — committed or tracked in your project workspace.
- **Mirror:** the tool's auto-loaded context store at `$HOME/<AGENT_CONFIG_DIR>/projects/<PROJECT_SLUG>/memory/`.

The mirror directory slug is derived from the project's working directory path. **Verify the slug exists before assuming it** — if the repo moved, the slug changes.

## Rule

Always edit the **repo copy first** (canonical), then mirror it. Keep `MEMORY.md` identical in both. Confirm with a diff.

## Procedure

```sh
SRC="<YOUR_PROJECT>/.agent/memory"
DST="$HOME/<AGENT_CONFIG_DIR>/projects/<PROJECT_SLUG>/memory"
mkdir -p "$DST"
rm -f "$DST"/*.md
cp "$SRC"/*.md "$DST/"
diff -rq "$SRC" "$DST" && echo IDENTICAL
```

## Step-by-step

1. Make all content edits in the canonical `<YOUR_PROJECT>/.agent/memory/` directory.
2. Confirm the mirror slug exists (`ls "$HOME/<AGENT_CONFIG_DIR>/projects/"` if unsure).
3. Run the procedure above to overwrite the mirror with the canonical files.
4. The final `diff -rq ... && echo IDENTICAL` must print `IDENTICAL`.

## Report

State which files were synced and confirm the diff printed `IDENTICAL`.

## Edge cases

- **Diff is not empty / no `IDENTICAL`** -> the copy did not take; re-run and investigate permissions or the mirror slug.
- **Mirror slug missing** -> the repo path may have changed; locate the active `projects/<PROJECT_SLUG>/memory` directory before copying.
- Never edit the mirror directly as the source of truth — it gets overwritten on the next sync.
