
import {
  formatByteSize,
  formatCount,
  formatStatusLabel,
  isFileExpanded,
  isFolderExpanded,
  UNAVAILABLE_TEXT,
  UNKNOWN_COUNT_DISPLAY,
  type RagDirectoryState,
  type RagFileEntry,
  type RagFolderNode,
} from "./ragDirectoryModel";

function FolderGlyph({ open }: { open: boolean }) {
  return (
    <svg
      className="rd-icon rd-icon-folder"
      viewBox="0 0 16 16"
      width="15"
      height="15"
      aria-hidden="true"
      focusable="false"
    >
      {open ? (
        <path
          fill="currentColor"
          d={
            "M1.5 3.25A1.25 1.25 0 0 1 2.75 2h3.1c.41 0 .8.2 1.03.54l.62.96h5.75c.69 0 1.25.56 1.25 1.25v1.25H2.85a.75.75 0 0 0-.72.54L1.5 " +
            "9V3.25Zm1.7 3.75h11.05a.75.75 0 0 1 .72.96l-1.35 4.75a1.25 1.25 0 0 1-1.2.91H2.75a1.25 1.25 0 0 1-1.21-1.56l1.06-4.18A1.25 1.25 0 0 1 3.2 7Z"
          }
        />
      ) : (
        <path
          fill="currentColor"
          d="M2.75 2A1.25 1.25 0 0 0 1.5 3.25v9.5c0 .69.56 1.25 1.25 1.25h10.5c.69 0 1.25-.56 1.25-1.25V5.25c0-.69-.56-1.25-1.25-1.25H7.5l-.62-.96A1.25 1.25 0 0 0 5.85 2h-3.1Z"
        />
      )}
    </svg>
  );
}

function FileGlyph() {
  return (
    <svg
      className="rd-icon rd-icon-file"
      viewBox="0 0 16 16"
      width="14"
      height="14"
      aria-hidden="true"
      focusable="false"
    >
      <path
        fill="currentColor"
        d={
          "M3.75 1.5A1.25 1.25 0 0 0 2.5 2.75v10.5c0 .69.56 1.25 1.25 1.25h8.5c.69 0 1.25-.56 1.25-1.25V5.62c0-.33-.13-.65-.37-.88L9.76 " +
          "1.87a1.25 1.25 0 0 0-.88-.37H3.75ZM9 2.75 12.25 6H9.5a.5.5 0 0 1-.5-.5V2.75Z"
        }
      />
    </svg>
  );
}

function formatPluralLabel(count: number | null, singular: string, plural: string): string {
  if (count === null) return `${UNKNOWN_COUNT_DISPLAY} ${plural}`;
  return `${formatCount(count)} ${count === 1 ? singular : plural}`;
}

interface FileRowProps {
  file: RagFileEntry;
  depth: number;
  expanded: boolean;
  selected: boolean;
  onToggle: () => void;
}

export function FileRow({ file, depth, expanded, selected, onToggle }: FileRowProps) {
  const indentPx = depth * 18;
  return (
    <li
      role="treeitem"
      aria-level={depth + 1}
      aria-expanded={expanded}
      aria-selected={selected}
      className={`rd-tree-item rd-file-item${selected ? " is-selected" : ""}${expanded ? " is-expanded" : ""}`}
      data-file-path={file.path}
    >
      <button
        type="button"
        className="rd-row rd-file-row"
        style={{ paddingLeft: `${12 + indentPx}px` }}
        onClick={onToggle}
      >
        <span className="rd-chevron" aria-hidden="true">
          {expanded ? "▾" : "▸"}
        </span>
        <FileGlyph />
        <span className="rd-row-name">{file.name}</span>
        <span className="rd-row-meta">
          {file.language ? <span className="rd-pill rd-pill-lang">{file.language}</span> : null}
          <span className="rd-pill rd-pill-chunks" title="Indexed chunks">
            {formatPluralLabel(file.chunkCount, "chunk", "chunks")}
          </span>
        </span>
      </button>

      {expanded ? (
        <div
          className="rd-file-details"
          style={{ marginLeft: `${26 + indentPx}px` }}
          data-file-details={file.path}
        >
          <dl className="rd-detail-grid">
            <div>
              <dt>Relative path</dt>
              <dd className="rd-mono">{file.path}</dd>
            </div>
            <div>
              <dt>Chunks</dt>
              <dd>{formatCount(file.chunkCount)}</dd>
            </div>
            <div>
              <dt>Size</dt>
              <dd>{formatByteSize(file.byteSize)}</dd>
            </div>
            <div>
              <dt>Language</dt>
              <dd>{file.language ?? UNKNOWN_COUNT_DISPLAY}</dd>
            </div>
            <div>
              <dt>Status</dt>
              <dd>{formatStatusLabel(file.status)}</dd>
            </div>
            <div>
              <dt>Last indexed</dt>
              <dd>{file.lastIndexedAt ?? UNAVAILABLE_TEXT}</dd>
            </div>
          </dl>

          {file.chunks.length > 0 ? (
            <div className="rd-chunk-list">
              <div className="rd-chunk-list-title">
                Chunk breakdown ({formatCount(file.chunks.length)})
              </div>
              <ul className="rd-chunks">
                {file.chunks.map((chunk) => (
                  <li key={chunk.id} className="rd-chunk-card">
                    <div className="rd-chunk-head">
                      <span className="rd-chunk-heading">
                        {chunk.heading ?? chunk.id}
                      </span>
                      <span className="rd-chunk-badges">
                        {chunk.lineRange ? (
                          <span className="rd-pill rd-pill-muted">{chunk.lineRange}</span>
                        ) : null}
                        <span className="rd-pill rd-pill-muted">
                          {chunk.tokenCount !== null
                            ? `${formatCount(chunk.tokenCount)} tok`
                            : `${UNKNOWN_COUNT_DISPLAY} tok`}
                        </span>
                      </span>
                    </div>
                    {chunk.snippet ? (
                      <p className="rd-chunk-snippet">{chunk.snippet}</p>
                    ) : null}
                  </li>
                ))}
              </ul>
            </div>
          ) : null}
        </div>
      ) : null}
    </li>
  );
}

interface FolderBranchProps {
  folder: RagFolderNode;
  state: Pick<RagDirectoryState, "expandedFolders" | "collapsedDuringSearch" | "allCollapsedDuringSearch">;
  autoExpandedSet: ReadonlySet<string>;
  expandedFiles: Record<string, boolean>;
  selectedFilePath: string | null;
  onToggleFolder: (path: string) => void;
  onToggleFile: (file: RagFileEntry) => void;
}

export function FolderBranch({
  folder,
  state,
  autoExpandedSet,
  expandedFiles,
  selectedFilePath,
  onToggleFolder,
  onToggleFile,
}: FolderBranchProps) {
  const isExpanded = isFolderExpanded(state, folder.path, autoExpandedSet);
  const indentPx = folder.depth * 18;

  return (
    <li
      role="treeitem"
      aria-level={folder.depth + 1}
      aria-expanded={isExpanded}
      className={`rd-tree-item rd-folder-item${isExpanded ? " is-expanded" : ""}`}
      data-folder-path={folder.path}
    >
      <button
        type="button"
        className="rd-row rd-folder-row"
        style={{ paddingLeft: `${12 + indentPx}px` }}
        onClick={() => onToggleFolder(folder.path)}
      >
        <span className="rd-chevron" aria-hidden="true">
          {isExpanded ? "▾" : "▸"}
        </span>
        <FolderGlyph open={isExpanded} />
        <span className="rd-row-name rd-folder-name">{folder.name}</span>
        <span className="rd-row-meta">
          <span className="rd-pill rd-pill-docs" title="Indexed documents in folder">
            {formatPluralLabel(folder.docCount, "doc", "docs")}
          </span>
          <span className="rd-pill rd-pill-chunks" title="Indexed chunks in folder">
            {formatPluralLabel(folder.chunkCount, "chunk", "chunks")}
          </span>
        </span>
      </button>

      {isExpanded ? (
        <ul role="group" className="rd-tree-group">
          {folder.folders.map((child) => (
            <FolderBranch
              key={child.id}
              folder={child}
              state={state}
              autoExpandedSet={autoExpandedSet}
              expandedFiles={expandedFiles}
              selectedFilePath={selectedFilePath}
              onToggleFolder={onToggleFolder}
              onToggleFile={onToggleFile}
            />
          ))}
          {folder.files.map((file) => (
            <FileRow
              key={file.id}
              file={file}
              depth={folder.depth + 1}
              expanded={isFileExpanded(expandedFiles, file.path)}
              selected={selectedFilePath === file.path}
              onToggle={() => onToggleFile(file)}
            />
          ))}
        </ul>
      ) : null}
    </li>
  );
}
