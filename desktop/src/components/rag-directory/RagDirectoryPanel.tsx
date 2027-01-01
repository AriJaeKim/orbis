import { FileRow, FolderBranch } from "./RagDirectoryRows";
import { RagCorpusStrip } from "../RagCorpusStrip";
import { useId, useMemo, useReducer } from "react";

import "./ragDirectory.css";
import {
  buildRagDirectoryTree,
  createInitialRagDirectoryState,
  filterRagDirectoryTree,
  formatCount,
  formatOptionalText,
  formatStatusLabel,
  isFileExpanded,
  ragDirectoryReducer,
  type RagDirectoryAction,
  type RagDirectoryState,
  type RagDirectorySummaryInput,
  type RagDirectoryTree,
  type RagDocumentInput,
  type RagFileEntry,
  type RagIndexStatus,
} from "./ragDirectoryModel";

export interface RagDirectoryPanelProps {
  documents: readonly RagDocumentInput[] | null;
  summary?: RagDirectorySummaryInput | null;
  title?: string;
  initialExpandedFolders?: readonly string[];
  initialSearchQuery?: string;
  onSelectFile?: (file: RagFileEntry) => void;
}

export interface RagDirectoryPanelViewProps {
  tree: RagDirectoryTree;
  state: RagDirectoryState;
  title?: string;
  dispatch: (action: RagDirectoryAction) => void;
  onSelectFile?: (file: RagFileEntry) => void;
}

function statusToneClass(status: RagIndexStatus | null): string {
  switch (status) {
    case "ready":
      return "rd-status-ready";
    case "indexing":
      return "rd-status-indexing";
    case "stale":
      return "rd-status-stale";
    case "error":
      return "rd-status-error";
    case "unavailable":
    default:
      return "rd-status-unavailable";
  }
}

export function RagDirectoryPanelView({
  tree,
  state,
  title = "RAG Directory Explorer",
  dispatch,
  onSelectFile,
}: RagDirectoryPanelViewProps) {
  const searchInputId = useId();

  const filtered = useMemo(
    () => filterRagDirectoryTree(tree, state.searchQuery),
    [tree, state.searchQuery],
  );

  const autoExpandedSet = useMemo(
    () => new Set(filtered.autoExpandedFolders),
    [filtered.autoExpandedFolders],
  );

  const languages = useMemo(() => {
    const counts = new Map<string, number>();
    for (const { language } of tree.sanitizedDocs) {
      if (language) counts.set(language, (counts.get(language) ?? 0) + 1);
    }
    return Array.from(counts, ([language, count]) => ({ language, count }));
  }, [tree.sanitizedDocs]);

  function handleToggleFolder(path: string) {
    dispatch({
      type: "toggle_folder",
      path,
      isAutoExpanded: autoExpandedSet.has(path),
    });
  }

  function handleToggleFile(file: RagFileEntry) {
    dispatch({ type: "toggle_file", path: file.path });
    onSelectFile?.(file);
  }

  const { summary } = tree;
  const hasVisibleNodes = filtered.rootFolders.length > 0 || filtered.rootFiles.length > 0;
  const indexedAtMs = Date.parse(summary.lastIndexedAt ?? "");

  return (
    <section className="rd-root" aria-label={title}>
      <header className="rd-summary-card">
        <div className="rd-header-top">
          <div className="rd-title-group">
            <h2 className="rd-title">{title}</h2>
            <p className="rd-subtitle">
              Repo: <span className="rd-mono">{formatOptionalText(summary.repoLabel)}</span>
            </p>
          </div>
          <span
            className={`rd-status-badge ${statusToneClass(summary.indexStatus)}`}
            data-index-status={summary.indexStatus ?? "unavailable"}
          >
            {formatStatusLabel(summary.indexStatus)}
          </span>
        </div>

        <div className="rd-stats" role="list" aria-label="RAG index summary">
          <div className="rd-stat" role="listitem" data-stat="folders">
            <span className="rd-stat-label">Folders</span>
            <span className="rd-stat-value">{formatCount(summary.totalFolders)}</span>
          </div>
          <div className="rd-stat" role="listitem" data-stat="docs">
            <span className="rd-stat-label">Indexed Docs</span>
            <span className="rd-stat-value">{formatCount(summary.totalDocs)}</span>
          </div>
          <div className="rd-stat" role="listitem" data-stat="chunks">
            <span className="rd-stat-label">Total Chunks</span>
            <span className="rd-stat-value">{formatCount(summary.totalChunks)}</span>
          </div>
          <div className="rd-stat" role="listitem" data-stat="last-indexed">
            <span className="rd-stat-label">Last Indexed</span>
            <span className="rd-stat-value rd-stat-text">
              {formatOptionalText(summary.lastIndexedAt)}
            </span>
          </div>
        </div>

        {summary.rejectedCount > 0 ? (
          <div className="rd-sanitized-notice" role="status">
            {formatCount(summary.rejectedCount)}{" "}
            {summary.rejectedCount === 1 ? "unsafe entry" : "unsafe entries"} excluded by
            path and secret sanitization.
          </div>
        ) : null}
      </header>

      <RagCorpusStrip
        files={summary.totalDocs}
        chunks={summary.totalChunks}
        languages={languages}
        freshnessAgeSeconds={Number.isNaN(indexedAtMs) ? null : Math.max(0, (Date.now() - indexedAtMs) / 1000)}
      />

      <div className="rd-toolbar">
        <div className="rd-search-wrap">
          <label className="rd-sr-only" htmlFor={searchInputId}>
            Filter indexed folders and files
          </label>
          <input
            id={searchInputId}
            type="search"
            className="rd-search-input"
            placeholder="Filter by folder, filename, or language…"
            value={state.searchQuery}
            onChange={(event) =>
              dispatch({ type: "set_search", query: event.target.value })
            }
          />
          {state.searchQuery ? (
            <button
              type="button"
              className="rd-clear-btn"
              onClick={() => dispatch({ type: "set_search", query: "" })}
            >
              Clear
            </button>
          ) : null}
        </div>

        <div className="rd-toolbar-actions">
          <button
            type="button"
            className="rd-btn"
            disabled={tree.allFolderPaths.length === 0}
            onClick={() =>
              dispatch({ type: "expand_all", folderPaths: tree.allFolderPaths })
            }
          >
            Expand all
          </button>
          <button
            type="button"
            className="rd-btn"
            disabled={tree.allFolderPaths.length === 0 && tree.allFilePaths.length === 0}
            onClick={() => dispatch({ type: "collapse_all" })}
          >
            Collapse all
          </button>
        </div>
      </div>

      {filtered.hasActiveQuery && !tree.isUnavailable ? (
        <div className="rd-filter-meta" role="status">
          Showing {formatCount(filtered.matchedDocs)} of{" "}
          {formatCount(tree.sanitizedDocs.length)} docs across{" "}
          {formatCount(filtered.matchedFolders)}{" "}
          {filtered.matchedFolders === 1 ? "folder" : "folders"}
        </div>
      ) : null}

      <div className="rd-tree-shell">
        {tree.isUnavailable ? (
          <div className="rd-empty" role="status">
            <strong>Index directory unavailable</strong>
            <p>Connect a local index snapshot to browse indexed folders and chunks.</p>
          </div>
        ) : !hasVisibleNodes ? (
          <div className="rd-empty" role="status">
            {filtered.hasActiveQuery ? (
              <>
                <strong>No matching files</strong>
                <p>No indexed folders or files match &ldquo;{state.searchQuery.trim()}&rdquo;.</p>
              </>
            ) : (
              <>
                <strong>No indexed files</strong>
                <p>No safe relative repository documents are present in this snapshot.</p>
              </>
            )}
          </div>
        ) : (
          <ul role="tree" className="rd-tree" aria-label="Indexed repository directory tree">
            {filtered.rootFolders.map((folder) => (
              <FolderBranch
                key={folder.id}
                folder={folder}
                state={state}
                autoExpandedSet={autoExpandedSet}
                expandedFiles={state.expandedFiles}
                selectedFilePath={state.selectedFilePath}
                onToggleFolder={handleToggleFolder}
                onToggleFile={handleToggleFile}
              />
            ))}
            {filtered.rootFiles.map((file) => (
              <FileRow
                key={file.id}
                file={file}
                depth={0}
                expanded={isFileExpanded(state.expandedFiles, file.path)}
                selected={state.selectedFilePath === file.path}
                onToggle={() => handleToggleFile(file)}
              />
            ))}
          </ul>
        )}
      </div>
    </section>
  );
}

export function RagDirectoryPanel({
  documents,
  summary,
  title,
  initialExpandedFolders = [],
  initialSearchQuery = "",
  onSelectFile,
}: RagDirectoryPanelProps) {
  const tree = useMemo(
    () => buildRagDirectoryTree(documents, summary),
    [documents, summary],
  );

  const [state, dispatch] = useReducer(
    ragDirectoryReducer,
    { initialExpandedFolders, initialSearchQuery },
    ({ initialExpandedFolders: folders, initialSearchQuery: query }) =>
      createInitialRagDirectoryState(folders, query),
  );

  return (
    <RagDirectoryPanelView
      tree={tree}
      state={state}
      title={title}
      dispatch={dispatch}
      onSelectFile={onSelectFile}
    />
  );
}
