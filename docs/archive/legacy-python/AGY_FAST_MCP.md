# Antigravity fast tools

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](../../SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/AGY_FAST_MCP.md)

To opt in, add a stdio server named `fw-agy-fast` in your MCP client's registration UI. Set the command to the absolute path to your trusted Python 3.9+ executable. Supply each item below as a separate argument, replacing both example paths.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/AGY_FAST_MCP.md#L5)

Use absolute local paths on Windows too, for example `C:/work/project`. Keep the Fleet Watch checkout and its sibling [scripts](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/AGY_FAST_MCP.md#L9) directory available. Registration is manual. Remove that server entry to disable it. The server consumes newline-delimited JSON-RPC on stdin and writes replies to stdout. It uses memory for results and performs no installation, network requests, or update checks.

| Tool | Arguments and output |
| --- | --- |
| `fast_read` | Required workspace-relative file `path`. Optional inclusive `start` and `end` default to the first 100 lines starting at line 1 or the supplied start. Reads the first 256 KiB, returns up to 200 lines and 16 KiB of source text. |
| `fast_grep` | Required single-line `pattern` (up to 256 characters). Optional directory `path` defaults to the workspace root. Set `literal` to true for plain text. Returns file-grouped `line:text` strings, at most 256 characters of source per line. `limit` defaults to 30 and tops out at 100. |
| `fast_glob` | Matches a basename using shell wildcards, case-sensitively. `path` defaults to the workspace root, `pattern` to `*`, `depth` to 4 (maximum 16), and `limit` to 50 (maximum 200). Depth 1 lists immediate children. Directory entries end in a slash. |

Each result includes `truncated`. A scan stops after 2,048 directory entries. Grep examines up to 128 files, 1 MiB of source, and 16,384 lines, with a 256 KiB cap per file. It ignores files with a NUL byte in the inspected prefix and discards incomplete lines at the per-file byte boundary. Text uses UTF-8 with replacement. Partial results follow filesystem traversal order.

Grep runs a local `rg` found on the operator's trusted PATH against bounded stdin. Without it, an isolated Python process applies `re.search` once per line. Both engines have a three-second matching timeout. Use their common regex syntax for portable queries.

All tools require workspace-relative inputs. Every path component must be local and link-free. Windows requires a fixed drive. The server excludes symlinks, junctions, special files, multiply linked files, the directory names `.git`, `node_modules`, `__pycache__`, `.venv`, and any private folder name you configure, regardless of case. Repeat `--private-dir private-project` (or set `AGY_FAST_PRIVATE_DIRS` to names such as `private-project` and `restricted-folder` joined by the OS path separator) to exclude such names anywhere in the tree. Repeat `--deny-root /absolute/path` at startup to exclude additional canonical paths and their descendants. An inaccessible or changing file can fail the request. Choose a narrow root containing only material the client may read.
