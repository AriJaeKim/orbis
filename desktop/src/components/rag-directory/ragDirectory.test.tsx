import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import { RagDirectoryPanel, RagDirectoryPanelView } from "./RagDirectoryPanel";
import {
  buildRagDirectoryTree,
  containsAbsoluteHostPath,
  containsSecretPattern,
  createInitialRagDirectoryState,
  filterRagDirectoryTree,
  formatByteSize,
  formatCount,
  formatStatusLabel,
  isFolderExpanded,
  ragDirectoryReducer,
  sanitizeDisplayText,
  sanitizeRelativePath,
  UNAVAILABLE_TEXT,
  UNKNOWN_COUNT_DISPLAY,
  type RagDocumentInput,
} from "./ragDirectoryModel";

const SAMPLE_DOCS: RagDocumentInput[] = [
  {
    path: "desktop/src/App.tsx",
    chunkCount: 12,
    byteSize: 8420,
    language: "TSX",
    lastIndexedAt: "2026-12-07 02:30 UTC",
    status: "ready",
    chunks: [
      {
        id: "app-1",
        heading: "Shell navigation",
        lineRange: "L1-L48",
        tokenCount: 310,
        snippet: "Renders the top-level Fleet Watch navigation bar and active route.",
      },
    ],
  },
  {
    path: "desktop/src/components/job-runner.ts",
    chunkCount: 6,
    byteSize: 2048,
    status: "ready",
  },
  {
    path: "docs/architecture/rag-index.md",
    chunkCount: 18,
    byteSize: 14336,
    status: "ready",
  },
  {
    path: "README.md",
    chunkCount: 4,
    byteSize: 1536,
    status: "ready",
  },
];

describe("ragDirectoryModel sanitization", () => {
  it("accepts clean relative repo paths and normalizes safe relative backslashes", () => {
    expect(sanitizeRelativePath("desktop/src/App.tsx")).toEqual({
      ok: true,
      normalizedPath: "desktop/src/App.tsx",
      segments: ["desktop", "src", "App.tsx"],
    });
    expect(sanitizeRelativePath("docs\\guides\\job-runner.md")).toEqual({
      ok: true,
      normalizedPath: "docs/guides/job-runner.md",
      segments: ["docs", "guides", "job-runner.md"],
    });
    expect(sanitizeRelativePath("docs/asia/overview.md").ok).toBe(true);
  });

  it("rejects absolute Windows paths, POSIX paths, UNC paths, and path traversal", () => {
    expect(sanitizeRelativePath(["C:\\Use", "rs\\alice\\repo\\secret.ts"].join(""))).toEqual({
      ok: false,
      reason: "absolute_windows_path",
    });
    expect(sanitizeRelativePath("D:/work/app.ts")).toEqual({
      ok: false,
      reason: "absolute_windows_path",
    });
    expect(sanitizeRelativePath(["/Use", "rs/alice/Documents/notes.md"].join(""))).toEqual({
      ok: false,
      reason: "absolute_posix_path",
    });
    expect(sanitizeRelativePath("/etc/passwd")).toEqual({
      ok: false,
      reason: "absolute_posix_path",
    });
    expect(sanitizeRelativePath("\\\\server\\share\\file.txt")).toEqual({
      ok: false,
      reason: "unc_path",
    });
    expect(sanitizeRelativePath("../secrets/keys.txt")).toEqual({
      ok: false,
      reason: "path_traversal",
    });
    expect(sanitizeRelativePath("src/../../etc/hosts")).toEqual({
      ok: false,
      reason: "path_traversal",
    });
  });

  it("rejects dotfiles and dot-directories including .git and .env", () => {
    expect(sanitizeRelativePath(".git/config")).toEqual({
      ok: false,
      reason: "dotfile_or_dotdir",
    });
    expect(sanitizeRelativePath("repo/.git/HEAD")).toEqual({
      ok: false,
      reason: "dotfile_or_dotdir",
    });
    expect(sanitizeRelativePath(".env")).toEqual({
      ok: false,
      reason: "dotfile_or_dotdir",
    });
    expect(sanitizeRelativePath("desktop/.env.local")).toEqual({
      ok: false,
      reason: "dotfile_or_dotdir",
    });
    expect(sanitizeRelativePath(".ssh/id_rsa")).toEqual({
      ok: false,
      reason: "dotfile_or_dotdir",
    });
  });

  it("rejects secret token patterns (AKIA, ASIA, sk-, ghp_) even with alphanumeric prefixes", () => {
    const secretPaths = [
      ["config/", "AKIA", "IOSFODNN7EXAMPLE.txt"].join(""),
      ["keys/", "ASIA", "1234567890ABCDEF.json"].join(""),
      ["notes/", "sk-", "proj-abc123456789.md"].join(""),
      ["scripts/", "ghp_", "1234567890abcdef123456.sh"].join(""),
      ["notes/prefix", "sk-", "proj-FIXTURE123.md"].join(""),
      ["scripts/prefix", "ghp_", "FIXTURE123.sh"].join(""),
    ];
    for (const bad of secretPaths) {
      expect(sanitizeRelativePath(bad)).toEqual({ ok: false, reason: "secret_pattern" });
      expect(containsSecretPattern(bad)).toBe(true);
      expect(sanitizeDisplayText(bad)).toBeNull();
    }

    expect(sanitizeDisplayText(["Token prefix", "sk-", "proj-FIXTURE123 leaked"].join(""))).toBeNull();
    expect(sanitizeDisplayText(["Token prefix", "ghp_", "FIXTURE123 leaked"].join(""))).toBeNull();
    expect(sanitizeDisplayText(["C:\\Use", "rs\\alice\\project"].join(""))).toBeNull();
    expect(sanitizeDisplayText(["/Use", "rs/alice/project"].join(""))).toBeNull();
    expect(sanitizeDisplayText("fleet-watch")).toBe("fleet-watch");
  });

  it("rejects embedded Windows drive paths and UNC paths in display text and snippets", () => {
    const embeddedHostPaths = [
      "Loaded index from C:/Users/example/project during startup",
      "See C:\\Users\\example\\project\\config.toml for details",
      "Mounted network share //server/share/file in workspace",
      "Backup stored at \\\\server\\share\\file.txt yesterday",
    ];
    for (const prose of embeddedHostPaths) {
      expect(containsAbsoluteHostPath(prose)).toBe(true);
      expect(sanitizeDisplayText(prose)).toBeNull();
    }

    // Normal prose, relative paths, and comments without host paths remain allowed.
    expect(sanitizeDisplayText("See docs/architecture/rag-index.md for details")).toBe(
      "See docs/architecture/rag-index.md for details",
    );
    expect(sanitizeDisplayText("Updated at 2026-12-07 02:30 UTC")).toBe(
      "Updated at 2026-12-07 02:30 UTC",
    );
    expect(sanitizeDisplayText("// comment about relative src/App.tsx")).toBe(
      "// comment about relative src/App.tsx",
    );
  });
});

describe("buildRagDirectoryTree & null/unavailable semantics", () => {
  it("builds nested folder hierarchy with accurate doc and chunk counts and excludes unsafe entries", () => {
    const tree = buildRagDirectoryTree(
      [
        ...SAMPLE_DOCS,
        { path: ["C:\\Use", "rs\\alice\\secret.txt"].join(""), chunkCount: 99 },
        { path: ["/Use", "rs/alice/.env"].join(""), chunkCount: 5 },
        { path: ".git/config", chunkCount: 3 },
        { path: "../outside.md", chunkCount: 2 },
        { path: ["keys/", "ghp_", "abcdefghijklmnop.txt"].join(""), chunkCount: 1 },
      ],
      { repoLabel: "fleet-watch", lastIndexedAt: "2026-12-07 02:35 UTC" },
    );

    expect(tree.isUnavailable).toBe(false);
    expect(tree.rejectedCount).toBe(5);
    expect(tree.sanitizedDocs).toHaveLength(4);
    expect(tree.summary.totalDocs).toBe(4);
    expect(tree.summary.totalChunks).toBe(40);
    expect(tree.summary.totalFolders).toBe(5); // desktop, desktop/src, desktop/src/components, docs, docs/architecture
    expect(tree.rootFolders.map((f) => f.name)).toEqual(["desktop", "docs"]);
    expect(tree.rootFiles.map((f) => f.name)).toEqual(["README.md"]);

    const desktopFolder = tree.rootFolders[0];
    expect(desktopFolder.docCount).toBe(2);
    expect(desktopFolder.chunkCount).toBe(18);
  });

  it("never reports 0 for null/unknown counts or unavailable snapshots", () => {
    expect(formatCount(null)).toBe(UNKNOWN_COUNT_DISPLAY);
    expect(formatCount(undefined)).toBe(UNKNOWN_COUNT_DISPLAY);
    expect(formatCount(-3)).toBe(UNKNOWN_COUNT_DISPLAY);
    expect(formatByteSize(null)).toBe(UNKNOWN_COUNT_DISPLAY);
    expect(formatStatusLabel(null)).toBe(UNAVAILABLE_TEXT);

    const unavailableTree = buildRagDirectoryTree(null, {
      repoLabel: null,
      totalDocs: null,
      totalChunks: null,
      totalFolders: null,
      lastIndexedAt: null,
    });
    expect(unavailableTree.isUnavailable).toBe(true);
    expect(unavailableTree.summary.totalDocs).toBeNull();
    expect(unavailableTree.summary.totalChunks).toBeNull();
    expect(unavailableTree.summary.totalFolders).toBeNull();

    const html = renderToStaticMarkup(
      <RagDirectoryPanel
        documents={null}
        summary={{
          repoLabel: null,
          totalDocs: null,
          totalChunks: null,
          totalFolders: null,
          lastIndexedAt: null,
        }}
      />,
    );
    expect(html).toContain("Index directory unavailable");
    expect(html).toContain(UNAVAILABLE_TEXT);
    expect(html).toContain(`<span class="rd-stat-value">${UNKNOWN_COUNT_DISPLAY}</span>`);
    expect(html).not.toContain(`<span class="rd-stat-value">0</span>`);
  });

  it("propagates null chunkCount up to parent folders instead of reporting 0", () => {
    const tree = buildRagDirectoryTree([
      { path: "src/unknown-chunks.ts", chunkCount: null },
    ]);
    expect(tree.rootFolders[0].docCount).toBe(1);
    expect(tree.rootFolders[0].chunkCount).toBeNull();
    expect(tree.summary.totalChunks).toBeNull();
  });

  it("preserves explicit indexStatus: null as Unavailable even when safe documents exist", () => {
    const tree = buildRagDirectoryTree(SAMPLE_DOCS, {
      repoLabel: "fleet-watch",
      indexStatus: null,
    });
    expect(tree.isUnavailable).toBe(false);
    expect(tree.sanitizedDocs).toHaveLength(4);
    expect(tree.summary.indexStatus).toBeNull();
    expect(formatStatusLabel(tree.summary.indexStatus)).toBe(UNAVAILABLE_TEXT);

    const html = renderToStaticMarkup(
      <RagDirectoryPanel
        documents={SAMPLE_DOCS}
        summary={{ repoLabel: "fleet-watch", indexStatus: null }}
      />,
    );
    expect(html).toContain('data-index-status="unavailable"');
    expect(html).toContain(`>${UNAVAILABLE_TEXT}</span>`);
    expect(html).not.toContain('data-index-status="ready"');
  });
});

describe("filterRagDirectoryTree & ragDirectoryReducer", () => {
  it("filters folders and files by query and auto-expands matching ancestor folders", () => {
    const tree = buildRagDirectoryTree(SAMPLE_DOCS, { repoLabel: "fleet-watch" });
    const filtered = filterRagDirectoryTree(tree, "App.tsx");

    expect(filtered.hasActiveQuery).toBe(true);
    expect(filtered.matchedDocs).toBe(1);
    expect(filtered.rootFolders).toHaveLength(1);
    expect(filtered.rootFolders[0].name).toBe("desktop");
    expect(filtered.rootFiles).toHaveLength(0);
    expect(filtered.autoExpandedFolders).toContain("desktop");
    expect(filtered.autoExpandedFolders).toContain("desktop/src");
  });

  it("handles expand/collapse folder, expand file, expand all, collapse all, and search", () => {
    const tree = buildRagDirectoryTree(SAMPLE_DOCS);
    let state = createInitialRagDirectoryState();

    state = ragDirectoryReducer(state, { type: "toggle_folder", path: "desktop" });
    expect(state.expandedFolders["desktop"]).toBe(true);

    state = ragDirectoryReducer(state, { type: "toggle_file", path: "desktop/src/App.tsx" });
    expect(state.expandedFiles["desktop/src/App.tsx"]).toBe(true);
    expect(state.selectedFilePath).toBe("desktop/src/App.tsx");

    state = ragDirectoryReducer(state, { type: "expand_all", folderPaths: tree.allFolderPaths });
    for (const folderPath of tree.allFolderPaths) {
      expect(state.expandedFolders[folderPath]).toBe(true);
    }

    state = ragDirectoryReducer(state, { type: "collapse_all" });
    expect(Object.keys(state.expandedFolders)).toHaveLength(0);
    expect(Object.keys(state.expandedFiles)).toHaveLength(0);

    state = ragDirectoryReducer(state, { type: "set_search", query: "rag-index" });
    expect(state.searchQuery).toBe("rag-index");
  });

  it("allows manually collapsing auto-expanded folders and Collapse all during active search, resetting on query change", () => {
    const tree = buildRagDirectoryTree(SAMPLE_DOCS, { repoLabel: "fleet-watch" });
    let state = createInitialRagDirectoryState([], "App.tsx");
    const filtered = filterRagDirectoryTree(tree, state.searchQuery);
    const autoExpanded = new Set(filtered.autoExpandedFolders);

    // Initially auto-expanded by active query.
    expect(isFolderExpanded(state, "desktop", autoExpanded)).toBe(true);
    expect(isFolderExpanded(state, "desktop/src", autoExpanded)).toBe(true);

    // Clicking an auto-expanded folder collapses it despite active query.
    state = ragDirectoryReducer(state, {
      type: "toggle_folder",
      path: "desktop",
      isAutoExpanded: true,
    });
    expect(isFolderExpanded(state, "desktop", autoExpanded)).toBe(false);

    const collapsedSingleHtml = renderToStaticMarkup(
      <RagDirectoryPanelView tree={tree} state={state} dispatch={() => undefined} />,
    );
    expect(collapsedSingleHtml).toContain('aria-expanded="false" class="rd-tree-item rd-folder-item" data-folder-path="desktop"');
    expect(collapsedSingleHtml).not.toContain('data-file-path="desktop/src/App.tsx"');

    // Clicking it again re-expands it.
    state = ragDirectoryReducer(state, {
      type: "toggle_folder",
      path: "desktop",
      isAutoExpanded: true,
    });
    expect(isFolderExpanded(state, "desktop", autoExpanded)).toBe(true);

    // Collapse all collapses every auto-expanded folder while the query is active.
    state = ragDirectoryReducer(state, { type: "collapse_all" });
    expect(isFolderExpanded(state, "desktop", autoExpanded)).toBe(false);
    expect(isFolderExpanded(state, "desktop/src", autoExpanded)).toBe(false);

    const collapsedAllHtml = renderToStaticMarkup(
      <RagDirectoryPanelView tree={tree} state={state} dispatch={() => undefined} />,
    );
    expect(collapsedAllHtml).toContain('aria-expanded="false" class="rd-tree-item rd-folder-item" data-folder-path="desktop"');
    expect(collapsedAllHtml).not.toContain('data-file-path="desktop/src/App.tsx"');

    // Changing the query resets collapse overrides so matching folders auto-expand again.
    state = ragDirectoryReducer(state, { type: "set_search", query: "rag-index" });
    const nextFiltered = filterRagDirectoryTree(tree, state.searchQuery);
    const nextAutoExpanded = new Set(nextFiltered.autoExpandedFolders);
    expect(isFolderExpanded(state, "docs", nextAutoExpanded)).toBe(true);
    expect(isFolderExpanded(state, "docs/architecture", nextAutoExpanded)).toBe(true);
  });

  it("collapses folders named after Object.prototype keys (constructor, toString, __proto__) cleanly under Collapse all during search", () => {
    const protoDocs: RagDocumentInput[] = [
      { path: "constructor/widget.ts", chunkCount: 3, status: "ready" },
      { path: "toString/helper.ts", chunkCount: 2, status: "ready" },
      { path: "__proto__/meta.ts", chunkCount: 1, status: "ready" },
    ];
    const tree = buildRagDirectoryTree(protoDocs, { repoLabel: "fleet-watch" });
    let state = createInitialRagDirectoryState([], "ts");
    const filtered = filterRagDirectoryTree(tree, state.searchQuery);
    const autoExpanded = new Set(filtered.autoExpandedFolders);

    // Without explicit expansion, folders named after Object.prototype keys must not inherit truthy prototype properties.
    const idleState = createInitialRagDirectoryState();
    expect(isFolderExpanded(idleState, "constructor", new Set())).toBe(false);
    expect(isFolderExpanded(idleState, "toString", new Set())).toBe(false);
    expect(isFolderExpanded(idleState, "__proto__", new Set())).toBe(false);

    // During active search, matching folders auto-expand.
    expect(isFolderExpanded(state, "constructor", autoExpanded)).toBe(true);
    expect(isFolderExpanded(state, "toString", autoExpanded)).toBe(true);
    expect(isFolderExpanded(state, "__proto__", autoExpanded)).toBe(true);

    // Collapse all during search collapses constructor, toString, and __proto__ cleanly.
    state = ragDirectoryReducer(state, { type: "collapse_all" });
    expect(isFolderExpanded(state, "constructor", autoExpanded)).toBe(false);
    expect(isFolderExpanded(state, "toString", autoExpanded)).toBe(false);
    expect(isFolderExpanded(state, "__proto__", autoExpanded)).toBe(false);

    const collapsedHtml = renderToStaticMarkup(
      <RagDirectoryPanelView tree={tree} state={state} dispatch={() => undefined} />,
    );
    expect(collapsedHtml).toContain(
      'aria-expanded="false" class="rd-tree-item rd-folder-item" data-folder-path="constructor"',
    );
    expect(collapsedHtml).not.toContain('data-file-path="constructor/widget.ts"');

    // Manual toggle re-expands and collapses constructor cleanly.
    state = ragDirectoryReducer(state, {
      type: "toggle_folder",
      path: "constructor",
      isAutoExpanded: true,
    });
    expect(isFolderExpanded(state, "constructor", autoExpanded)).toBe(true);
    state = ragDirectoryReducer(state, {
      type: "toggle_folder",
      path: "constructor",
      isAutoExpanded: true,
    });
    expect(isFolderExpanded(state, "constructor", autoExpanded)).toBe(false);
  });
});

describe("RagDirectoryPanel rendering", () => {
  it("renders summary header, collapsible folders, expandable file details, and sanitized chunks", () => {
    const leakedAccessKey = ["AKIA", "IOSFODNN7EXAMPLE"].join("");
    const leakedApiToken = ["sk-", "secret-token-value"].join("");
    const tree = buildRagDirectoryTree(
      [
        ...SAMPLE_DOCS,
        {
          path: "docs/safe-with-secret-chunk.md",
          chunkCount: 1,
          chunks: [
            {
              id: "c1",
              heading: `Leaked key ${leakedAccessKey}`,
              snippet: `Should not appear: ${leakedApiToken}`,
              tokenCount: null,
            },
          ],
        },
        { path: ".env", chunkCount: 1 },
      ],
      { repoLabel: "fleet-watch", lastIndexedAt: "2026-12-07 02:35 UTC" },
    );

    let state = createInitialRagDirectoryState(["desktop", "desktop/src", "docs"]);
    state = ragDirectoryReducer(state, { type: "toggle_file", path: "desktop/src/App.tsx" });
    state = ragDirectoryReducer(state, {
      type: "toggle_file",
      path: "docs/safe-with-secret-chunk.md",
    });

    const html = renderToStaticMarkup(
      <RagDirectoryPanelView tree={tree} state={state} dispatch={() => undefined} />,
    );

    expect(html).toContain('role="tree"');
    expect(html).toContain("RAG Directory Explorer");
    expect(html).toContain("fleet-watch");
    expect(html).toContain("desktop");
    expect(html).toContain("App.tsx");
    expect(html).toContain("Shell navigation");
    expect(html).toContain("L1-L48");
    expect(html).toContain("310 tok");
    expect(html).toContain("1 unsafe entry excluded by path and secret sanitization.");

    // Secret values in chunk heading/snippet must never render in HTML.
    expect(html).not.toContain(leakedAccessKey);
    expect(html).not.toContain(leakedApiToken);
    expect(html).not.toContain(".env");
  });

  it("renders live search match summary and empty search state cleanly", () => {
    const tree = buildRagDirectoryTree(SAMPLE_DOCS, { repoLabel: "fleet-watch" });
    const matchedState = createInitialRagDirectoryState([], "architecture");
    const matchedHtml = renderToStaticMarkup(
      <RagDirectoryPanelView tree={tree} state={matchedState} dispatch={() => undefined} />,
    );
    expect(matchedHtml).toContain("Showing 1 of 4 docs");
    expect(matchedHtml).toContain("rag-index.md");

    const emptyState = createInitialRagDirectoryState([], "nonexistent-xyz");
    const emptyHtml = renderToStaticMarkup(
      <RagDirectoryPanelView tree={tree} state={emptyState} dispatch={() => undefined} />,
    );
    expect(emptyHtml).toContain("No matching files");
    expect(emptyHtml).toContain("nonexistent-xyz");
  });
});

describe("formatByteSize 1024-based KB/MB contract & boundary values", () => {
  it("formats exact 1024-based binary boundaries with KB and MB labels", () => {
    expect(formatByteSize(0)).toBe("0 B");
    expect(formatByteSize(999)).toBe("999 B");
    expect(formatByteSize(1000)).toBe("1000 B");
    expect(formatByteSize(1023)).toBe("1023 B");
    expect(formatByteSize(1024)).toBe("1.0 KB");
    expect(formatByteSize(1048575)).toBe("1024.0 KB");
    expect(formatByteSize(1048576)).toBe("1.0 MB");
  });

  it("normalizes fractional inputs via sanitizeNonNegativeInt and returns UNKNOWN_COUNT_DISPLAY for invalid inputs", () => {
    expect(formatByteSize(1.5)).toBe("1 B");
    expect(formatByteSize(-1)).toBe(UNKNOWN_COUNT_DISPLAY);
    expect(formatByteSize(Number.NaN)).toBe(UNKNOWN_COUNT_DISPLAY);
    expect(formatByteSize(Number.POSITIVE_INFINITY)).toBe(UNKNOWN_COUNT_DISPLAY);
    expect(formatByteSize(Number.NEGATIVE_INFINITY)).toBe(UNKNOWN_COUNT_DISPLAY);
    expect(formatByteSize(null)).toBe(UNKNOWN_COUNT_DISPLAY);
    expect(formatByteSize(undefined)).toBe(UNKNOWN_COUNT_DISPLAY);
  });
});
