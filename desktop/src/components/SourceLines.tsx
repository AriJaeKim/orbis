import { useEffect, useMemo, useRef } from "react";

/** Lines drawn on each side of the one asked for, so a large file stays quick. */
const CONTEXT_LINES = 500;

interface Props {
  content: string;
  line: number;
  endLine?: number;
  /** The daemon returned only the start of the file. */
  truncated: boolean;
}

/** Numbered source, scrolled to a highlighted line or range. */
export function SourceLines({ content, line, endLine = line, truncated }: Props) {
  const lines = useMemo(() => {
    const all = content.split(/\r\n?|\n/);
    if (all.length > 1 && !all[all.length - 1]) all.pop();
    return all;
  }, [content]);
  const target = useRef<HTMLSpanElement>(null);
  const found = line <= lines.length;
  const focus = Math.min(line, lines.length);
  const from = Math.max(1, focus - CONTEXT_LINES);
  const to = Math.min(lines.length, focus + CONTEXT_LINES);

  // eslint-disable-next-line no-restricted-syntax -- bring the asked line into view once it is drawn.
  useEffect(() => {
    target.current?.scrollIntoView?.({ block: "center" });
  }, [content, line]);

  return (
    <>
      {!found && (
        <p role="note">
          {truncated ? `Line ${line} is past the part of this file that the daemon returned.`
            : `Line ${line} is past the end of this file, which has ${lines.length} lines.`}
        </p>
      )}
      <pre className="fw-artifact-scroll" tabIndex={0}>
        <code>
          {lines.slice(from - 1, to).map((text, i) => {
            const number = from + i;
            const marked = number >= line && number <= endLine;
            return (
              <span key={number} ref={number === line ? target : undefined} data-line={number}
                className={marked ? "fw-source-line fw-source-hit" : "fw-source-line"}
                aria-current={number === line ? "location" : undefined}>{text + "\n"}</span>
            );
          })}
        </code>
      </pre>
      {to - from + 1 < lines.length && <p role="note">Showing lines {from} to {to} of {lines.length}.</p>}
    </>
  );
}
