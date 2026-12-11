import "./ragCorpusStrip.css";

export interface RagLanguageEntry {
  language: string;
  count: number;
}

export type RagLanguagesInput =
  | Readonly<Record<string, number | null | undefined>>
  | readonly RagLanguageEntry[]
  | null
  | undefined;

export interface RagVectorCollection {
  name: string;
  vectors?: number | null;
  mb?: number | null;
}

export interface RagCorpusStripProps {
  repoCount?: number | null;
  files?: number | null;
  chunks?: number | null;
  vectors?: number | null;
  vectorCollections?: readonly (RagVectorCollection | string)[] | null;
  diskMb?: number | null;
  freshnessAgeSeconds?: number | null;
  languages?: RagLanguagesInput;
  reindexing?: boolean;
  onReindex?: () => void;
  label?: string;
  className?: string;
}

const SEGMENT_PALETTE = [
  "var(--fw-accent, #5aa9ff)",
  "var(--fw-ok, #38d39f)",
  "var(--fw-warn, #f5b84b)",
  "#8fa3bf",
  "#6c7a91",
  "#526075",
];

function isFiniteNonNegative(value: number | null | undefined): value is number {
  return typeof value === "number" && Number.isFinite(value) && value >= 0;
}

function normalizeLanguages(input: RagLanguagesInput): RagLanguageEntry[] {
  if (!input) return [];

  const entries: RagLanguageEntry[] = [];
  if (Array.isArray(input)) {
    for (const item of input) {
      if (
        item &&
        typeof item.language === "string" &&
        item.language.trim().length > 0 &&
        typeof item.count === "number" &&
        Number.isFinite(item.count) &&
        item.count > 0
      ) {
        entries.push({ language: item.language.trim(), count: item.count });
      }
    }
  } else if (typeof input === "object") {
    for (const [language, count] of Object.entries(input)) {
      if (
        language.trim().length > 0 &&
        typeof count === "number" &&
        Number.isFinite(count) &&
        count > 0
      ) {
        entries.push({ language: language.trim(), count });
      }
    }
  }

  return entries.sort((a, b) => b.count - a.count || a.language.localeCompare(b.language));
}

function formatInt(value: number | null | undefined): string | null {
  if (!isFiniteNonNegative(value)) return null;
  return Math.round(value).toLocaleString("en-US");
}

function formatDiskMb(value: number | null | undefined): string | null {
  if (!isFiniteNonNegative(value)) return null;
  return `${value.toFixed(1)} MB`;
}

function formatAgeSeconds(seconds: number | null | undefined): string | null {
  if (!isFiniteNonNegative(seconds)) return null;
  if (seconds < 60) return `${Math.round(seconds)}s ago`;
  if (seconds < 3600) return `${Math.round(seconds / 60)}m ago`;
  return `${Math.round(seconds / 3600)}h ago`;
}

function formatCollections(
  collections: readonly (RagVectorCollection | string)[] | null | undefined,
): string | null {
  if (!collections || collections.length === 0) return null;
  const parts = collections
    .map((col) => {
      if (typeof col === "string") return col.trim();
      const name = col.name?.trim();
      if (!name) return "";
      if (isFiniteNonNegative(col.vectors)) {
        return `${name}: ${Math.round(col.vectors).toLocaleString("en-US")}`;
      }
      return name;
    })
    .filter((s) => s.length > 0);
  if (parts.length === 0) return null;
  return `${parts.length} (${parts.join(", ")})`;
}

function UnknownDash({ reason }: { reason: string }) {
  return (
    <span className="fw-rag-unknown" title={reason}>
      —
    </span>
  );
}

/**
 * Tufte-grade RAG corpus breakdown strip: single-row proportional language bar +
 * compact tabular summary (files, chunks, vectors, collections, disk MB, freshness age)
 * with optional Re-index action and honest `—` for absent telemetry.
 */
export function RagCorpusStrip({
  repoCount,
  files,
  chunks,
  vectors,
  vectorCollections,
  diskMb,
  freshnessAgeSeconds,
  languages,
  reindexing = false,
  onReindex,
  label = "RAG Corpus",
  className,
}: RagCorpusStripProps) {
  const langEntries = normalizeLanguages(languages);
  const totalLangCount = langEntries.reduce((sum, e) => sum + e.count, 0);

  const filesText = formatInt(files);
  const chunksText = formatInt(chunks);
  const vectorsText = formatInt(vectors);
  const collectionsText = formatCollections(vectorCollections);
  const diskText = formatDiskMb(diskMb);
  const ageText = formatAgeSeconds(freshnessAgeSeconds);
  const reposText = formatInt(repoCount);

  return (
    <section
      className={`fw-rag-strip${className ? ` ${className}` : ""}`}
      aria-label={label}
    >
      <div className="fw-rag-head">
        <div className="fw-rag-title-group">
          <span className="fw-rag-title">{label}</span>
          {reposText !== null && (
            <span className="fw-rag-repos">{reposText} repos</span>
          )}
        </div>
        {onReindex && (
          <button
            type="button"
            className="fw-rag-reindex-btn"
            onClick={onReindex}
            disabled={reindexing}
          >
            {reindexing ? "Re-indexing…" : "Re-index"}
          </button>
        )}
      </div>

      {langEntries.length > 0 && totalLangCount > 0 ? (
        <>
          <div
            className="fw-rag-bar"
            role="img"
            aria-label="Indexed languages breakdown"
            data-baseline="0"
          >
            {langEntries.map((entry, idx) => {
              const pct = (entry.count / totalLangCount) * 100;
              const color = SEGMENT_PALETTE[idx % SEGMENT_PALETTE.length];
              return (
                <div
                  key={entry.language}
                  className="fw-rag-bar-seg"
                  data-language={entry.language}
                  data-count={entry.count}
                  style={{ width: `${pct.toFixed(2)}%`, backgroundColor: color }}
                  title={`${entry.language}: ${entry.count.toLocaleString("en-US")} (${pct.toFixed(1)}%)`}
                />
              );
            })}
          </div>
          <div className="fw-rag-langs">
            {langEntries.map((entry, idx) => {
              const pct = (entry.count / totalLangCount) * 100;
              const color = SEGMENT_PALETTE[idx % SEGMENT_PALETTE.length];
              return (
                <span key={entry.language} className="fw-rag-lang-item">
                  <span
                    className="fw-rag-lang-swatch"
                    style={{ backgroundColor: color }}
                    aria-hidden="true"
                  />
                  <span>
                    {entry.language} {entry.count.toLocaleString("en-US")} ({pct.toFixed(1)}%)
                  </span>
                </span>
              );
            })}
          </div>
        </>
      ) : (
        <UnknownDash reason="Language breakdown unavailable" />
      )}

      <div className="fw-rag-metrics">
        <div className="fw-rag-metric">
          <span className="fw-rag-metric-label">Files</span>
          <span className="fw-rag-metric-value">
            {filesText ?? <UnknownDash reason="File count unavailable" />}
          </span>
        </div>
        <div className="fw-rag-metric">
          <span className="fw-rag-metric-label">Chunks</span>
          <span className="fw-rag-metric-value">
            {chunksText ?? <UnknownDash reason="Chunk count unavailable" />}
          </span>
        </div>
        <div className="fw-rag-metric">
          <span className="fw-rag-metric-label">Vectors</span>
          <span className="fw-rag-metric-value">
            {vectorsText ?? <UnknownDash reason="Vector count unavailable" />}
          </span>
        </div>
        <div className="fw-rag-metric">
          <span className="fw-rag-metric-label">Collections</span>
          <span className="fw-rag-metric-value" title={collectionsText ?? undefined}>
            {collectionsText ?? <UnknownDash reason="Vector collections unavailable" />}
          </span>
        </div>
        <div className="fw-rag-metric">
          <span className="fw-rag-metric-label">Disk</span>
          <span className="fw-rag-metric-value">
            {diskText ?? <UnknownDash reason="Disk size unavailable" />}
          </span>
        </div>
        <div className="fw-rag-metric">
          <span className="fw-rag-metric-label">Freshness</span>
          <span className="fw-rag-metric-value">
            {ageText ?? <UnknownDash reason="Freshness age unavailable" />}
          </span>
        </div>
      </div>
    </section>
  );
}
