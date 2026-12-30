import { useEffect, useMemo, useState, type ReactNode } from "react";
import {
  canOpenMedia, isSvgMarkup, openDaemonPdf, probeDaemonMedia, readWorkspaceFile, saveTextFile,
  type MediaProbe, type WorkspaceFile,
} from "../daemonMedia";
import { RichText } from "../RichText";
import { mediaRefs, transcriptSegments, type BlockKind, type MediaRef } from "../transcriptMediaPaths";
import { HtmlPreviewCard } from "./HtmlPreviewCard";
import { MediaLightbox } from "./MediaLightbox";
import { DownloadButton, fileName, formatSize, MediaPlayers } from "./MediaPlayers";
import { SourceLines } from "./SourceLines";
import "./richMedia.css";

export const CSV_MAX_ROWS = 200;
export const CSV_MAX_COLUMNS = 24;
const MAX_VIEW_CHARS = 200_000;
/** Longer blocks start closed. */
const OPEN_LINES = 30;

type ArtifactKind = Exclude<BlockKind, "html" | "svg">;

const TITLES: Record<ArtifactKind, string> = {
  markdown: "Markdown", csv: "CSV", tsv: "TSV", json: "JSON", diff: "Diff",
};
/** Kinds whose rendered view differs enough from the text to offer both. */
const RENDERED: ReadonlySet<ArtifactKind> = new Set(["markdown", "csv", "tsv", "json"]);

/** RFC 4180 quoting, bounded to the table we will actually draw. */
export function parseCsv(text: string, delimiter = ","): { rows: string[][]; clipped: boolean } {
  const rows: string[][] = [];
  let row: string[] = [];
  let cell = "";
  let quoted = false;
  let clipped = false;
  const endCell = () => {
    if (row.length < CSV_MAX_COLUMNS) row.push(cell);
    else clipped = true;
    cell = "";
  };
  const endRow = () => {
    endCell();
    rows.push(row);
    row = [];
  };
  let i = 0;
  for (; i < text.length && rows.length < CSV_MAX_ROWS; i++) {
    const c = text[i];
    if (quoted) {
      if (c !== '"') cell += c;
      else if (text[i + 1] === '"') cell += text[++i];
      else quoted = false;
    } else if (c === '"' && !cell) quoted = true;
    else if (c === delimiter) endCell();
    else if (c === "\n") endRow();
    else if (c !== "\r") cell += c;
  }
  if (i < text.length) clipped = true;
  else if (cell || row.length) endRow();
  return { rows, clipped };
}

function CsvTable({ text, delimiter }: { text: string; delimiter: string }) {
  const { rows, clipped } = useMemo(() => parseCsv(text, delimiter), [text, delimiter]);
  const [head = [], ...body] = rows;
  return (
    <div className="fw-artifact-scroll" tabIndex={0}>
      <table className="fw-artifact-table">
        <thead><tr>{head.map((cell, i) => <th key={i} scope="col">{cell}</th>)}</tr></thead>
        <tbody>{body.map((row, r) => <tr key={r}>{row.map((cell, i) => <td key={i}>{cell}</td>)}</tr>)}</tbody>
      </table>
      {clipped && <p role="note">Showing the first {CSV_MAX_ROWS} rows and {CSV_MAX_COLUMNS} columns.</p>}
    </div>
  );
}

function diffLineClass(line: string): string {
  if (line.startsWith("@@")) return "fw-diff-hunk";
  if (line.startsWith("+++") || line.startsWith("---")) return "fw-diff-file";
  if (line.startsWith("+")) return "fw-diff-add";
  if (line.startsWith("-")) return "fw-diff-del";
  return "fw-diff-context";
}

function prettyJson(text: string): string {
  try {
    return JSON.stringify(JSON.parse(text), null, 2);
  } catch {
    return text;
  }
}

function ArtifactBody({ kind, content }: { kind: ArtifactKind; content: string }) {
  const [raw, setRaw] = useState(false);
  const view = content.length > MAX_VIEW_CHARS ? content.slice(0, MAX_VIEW_CHARS) + "\n…" : content;
  function body() {
    if (!raw) {
      if (kind === "markdown") return <RichText text={view} />;
      if (kind === "csv" || kind === "tsv") return <CsvTable text={view} delimiter={kind === "tsv" ? "\t" : ","} />;
    }
    return (
      <pre className="fw-artifact-scroll" tabIndex={0}>
        <code>
          {raw ? view : kind === "json" ? prettyJson(view)
            : view.split("\n").map((line, i) => <span key={i} className={diffLineClass(line)}>{line + "\n"}</span>)}
        </code>
      </pre>
    );
  }
  return (
    <>
      {RENDERED.has(kind) && (
        <div className="fw-media-bar" role="group" aria-label="View">
          <button type="button" aria-pressed={!raw} onClick={() => setRaw(false)}>Rendered</button>
          <button type="button" aria-pressed={raw} onClick={() => setRaw(true)}>Raw</button>
        </div>
      )}
      {body()}
    </>
  );
}

function Collapsible({ title, open: initial, actions, children }: {
  title: string; open: boolean; actions?: ReactNode; children: ReactNode;
}) {
  const [open, setOpen] = useState(initial);
  return (
    <section className="fw-card" aria-label={title}>
      <div className="fw-media-bar">
        <button type="button" className="fw-card-toggle" aria-expanded={open} onClick={() => setOpen(!open)}>
          {title}
        </button>
        {actions}
      </div>
      {open && children}
    </section>
  );
}

function CopyButton({ text, label }: { text: string; label: string }) {
  const [status, setStatus] = useState("");
  async function copy() {
    try {
      await navigator.clipboard.writeText(text);
      setStatus("Copied");
    } catch {
      setStatus("Copy failed");
    }
  }
  return <button type="button" onClick={() => void copy()}>{status || label}</button>;
}

const DOWNLOADS = {
  markdown: ["md", "text/markdown"], csv: ["csv", "text/csv"], tsv: ["tsv", "text/tab-separated-values"],
  json: ["json", "application/json"], diff: ["diff", "text/plain"],
};

export function ArtifactCard({ kind, content }: { kind: ArtifactKind; content: string }) {
  const [extension, mime] = DOWNLOADS[kind];
  return (
    <Collapsible title={TITLES[kind]} open={content.split("\n", OPEN_LINES + 1).length <= OPEN_LINES} actions={<>
      <CopyButton text={content} label="Copy" />
      <button type="button" onClick={() => saveTextFile("artifact." + extension, content, mime)}>Download</button>
    </>}>
      <ArtifactBody kind={kind} content={content} />
    </Collapsible>
  );
}

const EXTENSION_KINDS: Record<string, ArtifactKind> = {
  md: "markdown", markdown: "markdown", csv: "csv", tsv: "tsv", json: "json", diff: "diff", patch: "diff",
};

/** Workspace text, read only when asked for: by a button here, or by the link that opened the card. */
function FileContents({ path, line, endLine, auto }: Omit<MediaRef, "kind"> & { auto: boolean }) {
  const [whole, setWhole] = useState(false);
  const [file, setFile] = useState<WorkspaceFile | null>(null);
  const [status, setStatus] = useState("");
  async function read() {
    setStatus("Reading…");
    try {
      setFile(await readWorkspaceFile(path));
      setStatus("");
    } catch {
      setStatus("The file is unavailable.");
    }
  }
  // eslint-disable-next-line no-restricted-syntax -- a followed link reads its file at once.
  useEffect(() => {
    if (auto) void read();
  }, []);
  if (!file) {
    return (
      <>
        <button type="button" onClick={() => void read()}>Show contents</button>
        {status && <p role="status">{status}</p>}
      </>
    );
  }
  if (file.binary) return <p role="status">This is a binary file.</p>;
  const kind = EXTENSION_KINDS[path.slice(path.lastIndexOf(".") + 1).toLowerCase()];
  return (
    <>
      {line !== undefined && (
        <button type="button" onClick={() => setWhole(!whole)}>{whole ? "Show line " + line : "Show whole file"}</button>
      )}
      {line !== undefined && !whole
        ? <SourceLines content={file.content} line={line} endLine={endLine} truncated={file.truncated} />
        : kind ? <ArtifactBody kind={kind} content={file.content} />
        : <pre className="fw-artifact-scroll" tabIndex={0}><code>{file.content}</code></pre>}
      {file.truncated && <p role="note">The daemon returned only the start of this file.</p>}
    </>
  );
}

function OpenPdfButton({ path }: { path: string }) {
  const [status, setStatus] = useState("");
  async function open() {
    try {
      setStatus(await openDaemonPdf(path));
    } catch {
      setStatus("Open failed");
    }
  }
  return (
    <>
      <button type="button" aria-label={"Open " + fileName(path)} onClick={() => void open()}>Open</button>
      {status && <span role="status">{status}</span>}
    </>
  );
}

/** A file named in a message: closed until asked, with metadata, text or PDF actions. */
export function FileArtifactCard({ reference, open = false }: { reference: MediaRef; open?: boolean }) {
  const { path, line, endLine, kind } = reference;
  const [probe, setProbe] = useState<MediaProbe | null>(null);
  const [status, setStatus] = useState("");
  const suffix = line ? ":" + line + (endLine ? "-" + endLine : "") : "";
  const location = path + suffix;
  async function details() {
    setStatus("Reading…");
    try {
      setProbe(await probeDaemonMedia(path));
      setStatus("");
    } catch {
      setStatus("Details are unavailable.");
    }
  }
  return (
    <Collapsible title={fileName(path) + suffix} open={open} actions={<>
      <CopyButton text={location} label="Copy path" />
      {kind === "pdf" && <>
        {canOpenMedia() && <OpenPdfButton path={path} />}
        <DownloadButton source={{ kind: "local", value: path }} label={fileName(path)} />
      </>}
    </>}>
      <p className="fw-artifact-path"><code>{location}</code></p>
      {probe ? (
        <p>{[probe.mime, formatSize(probe.bytes), probe.page_count ? probe.page_count + " pages" : "", probe.refusal_reason]
          .filter(Boolean).join(" · ")}</p>
      ) : (
        <button type="button" onClick={() => void details()}>Show details</button>
      )}
      {status && <p role="status">{status}</p>}
      {kind !== "pdf" && <FileContents path={path} line={line} endLine={endLine} auto={open} />}
    </Collapsible>
  );
}

function SvgBlock({ code }: { code: string }) {
  const [open, setOpen] = useState(false);
  const src = "data:image/svg+xml;charset=utf-8," + encodeURIComponent(code);
  return (
    <figure className="fw-media">
      <button type="button" className="fw-media-zoom" aria-label="Enlarge SVG image" onClick={() => setOpen(true)}>
        <img src={src} alt="SVG image" />
      </button>
      {open && <MediaLightbox src={src} alt="SVG image" onClose={() => setOpen(false)}
        onDownload={() => {
          saveTextFile("image.svg", code, "image/svg+xml");
          return "Download started";
        }} />}
    </figure>
  );
}

/** Markdown text with its renderable fenced blocks shown as cards, in place. */
export function RichContent({ text }: { text: string }) {
  const segments = useMemo(() => transcriptSegments(text), [text]);
  return (
    <>
      {segments.map((segment, i) => {
        if (segment.type === "text") return <RichText key={i} text={segment.text} />;
        if (segment.block === "html") {
          return <HtmlPreviewCard key={i} html={segment.code} title={segment.title} height={segment.height} />;
        }
        if (segment.block === "svg") {
          return isSvgMarkup(segment.code) ? <SvgBlock key={i} code={segment.code} />
            : <pre key={i} className="fw-rt-pre"><code>{segment.code}</code></pre>;
        }
        return <ArtifactCard key={i} kind={segment.block} content={segment.code} />;
      })}
    </>
  );
}

/** Players and cards for the files a message names. */
export function MessageFiles({ text }: { text: string }) {
  const refs = useMemo(() => mediaRefs(text), [text]);
  const players = refs.flatMap(({ kind, path }) =>
    kind === "video" || kind === "audio" || kind === "svg" ? [{ kind, path }] : []);
  return (
    <>
      <MediaPlayers items={players} />
      {refs.map(ref => {
        if (ref.kind === "video" || ref.kind === "audio" || ref.kind === "svg") return null;
        const key = ref.path + ":" + (ref.line ?? "");
        return ref.kind === "html" ? <HtmlPreviewCard key={key} title={fileName(ref.path)} path={ref.path} />
          : <FileArtifactCard key={key} reference={ref} />;
      })}
    </>
  );
}
