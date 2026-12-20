import { Fragment, memo, type ReactNode } from "react";

export interface RichTextProps {
  text: string;
  className?: string;
}

const MAX_INLINE_DEPTH = 4;

/** Allow only http: and https: URLs; reject javascript:, data:, vbscript:, etc. */
export function isSafeHttpUrl(raw: string): boolean {
  const trimmed = raw.trim();
  if (!trimmed) return false;
  try {
    const parsed = new URL(trimmed);
    return parsed.protocol === "http:" || parsed.protocol === "https:";
  } catch {
    return false;
  }
}

/**
 * Tokenize inline Markdown: `code`, [label](url), **bold**, *italic*.
 * All unmatched text (including raw HTML tags like <script> or <img onerror=...>)
 * is returned as plain React text nodes and escaped by React.
 */
export function renderInline(input: string, depth: number = 0): ReactNode[] {
  if (!input) return [];
  if (depth >= MAX_INLINE_DEPTH) return [input];

  const nodes: ReactNode[] = [];
  // Order matters: inline code first (no nested formatting), then links, then **bold**, then *italic*.
  const tokenRe = /`([^`\n]+)`|\[([^\]]+)\]\(([^)\s]+)\)|\*\*([^\n*]+(?:\*(?!\*)[^\n*]*)*)\*\*|\*([^\n*]+)\*/g;

  let lastIndex = 0;
  let keyIdx = 0;
  let match: RegExpExecArray | null;

  while ((match = tokenRe.exec(input)) !== null) {
    if (match.index > lastIndex) {
      nodes.push(input.slice(lastIndex, match.index));
    }

    const key = `rt-in-${depth}-${keyIdx++}`;
    if (match[1] !== undefined) {
      nodes.push(
        <code key={key} className="fw-rt-code">
          {match[1]}
        </code>,
      );
    } else if (match[2] !== undefined && match[3] !== undefined) {
      const label = match[2];
      const url = match[3];
      // Image syntax stays inert here. Only the transcript's private reader can load previews.
      if (input[match.index - 1] !== "!" && isSafeHttpUrl(url)) {
        nodes.push(
          <a
            key={key}
            className="fw-rt-link"
            href={url.trim()}
            target="_blank"
            rel="noopener noreferrer"
          >
            {renderInline(label, depth + 1)}
          </a>,
        );
      } else {
        nodes.push(<Fragment key={key}>{match[0]}</Fragment>);
      }
    } else if (match[4] !== undefined) {
      nodes.push(
        <strong key={key} className="fw-rt-strong">
          {renderInline(match[4], depth + 1)}
        </strong>,
      );
    } else if (match[5] !== undefined) {
      nodes.push(
        <em key={key} className="fw-rt-em">
          {renderInline(match[5], depth + 1)}
        </em>,
      );
    }

    lastIndex = tokenRe.lastIndex;
  }

  if (lastIndex < input.length) {
    nodes.push(input.slice(lastIndex));
  }

  return nodes;
}

const FENCE_OPEN_RE = /^```([a-zA-Z0-9_+-]*)\s*$/;
const FENCE_CLOSE_RE = /^```\s*$/;
const HEADING_RE = /^(#{1,3})\s+(.+)$/;
const BULLET_RE = /^\s*[-*]\s+(.+)$/;
const NUMBERED_RE = /^\s*\d+\.\s+(.+)$/;

function isBlockStart(line: string): boolean {
  return (
    FENCE_OPEN_RE.test(line) ||
    HEADING_RE.test(line) ||
    BULLET_RE.test(line) ||
    NUMBERED_RE.test(line)
  );
}

/**
 * Zero-dependency, safe React Markdown renderer (no dangerouslySetInnerHTML).
 * Supports paragraphs, headings (#..###), **bold**, *italic*, `inline code`,
 * safe https?:// links, bullet lists (- / *), numbered lists (1.), and fenced code blocks.
 */
export const RichText = memo(function RichText({ text, className }: RichTextProps) {
  const normalized = text.replace(/\r\n?/g, "\n");
  const lines = normalized.split("\n");
  const blocks: ReactNode[] = [];
  let i = 0;
  let blockKey = 0;

  while (i < lines.length) {
    const line = lines[i];

    // Skip blank lines
    if (line.trim().length === 0) {
      i++;
      continue;
    }

    // Fenced code block
    const fenceMatch = FENCE_OPEN_RE.exec(line);
    if (fenceMatch) {
      const lang = fenceMatch[1] || undefined;
      const codeLines: string[] = [];
      i++;
      while (i < lines.length && !FENCE_CLOSE_RE.test(lines[i])) {
        codeLines.push(lines[i]);
        i++;
      }
      if (i < lines.length && FENCE_CLOSE_RE.test(lines[i])) {
        i++;
      }
      blocks.push(
        <pre key={`b-${blockKey++}`} className="fw-rt-pre" data-lang={lang}>
          <code className="fw-rt-code-block">{codeLines.join("\n")}</code>
        </pre>,
      );
      continue;
    }

    // Heading (#, ##, ###)
    const headingMatch = HEADING_RE.exec(line);
    if (headingMatch) {
      const level = headingMatch[1].length;
      const content = renderInline(headingMatch[2]);
      const key = `b-${blockKey++}`;
      if (level === 1) {
        blocks.push(<h1 key={key} className="fw-rt-h1">{content}</h1>);
      } else if (level === 2) {
        blocks.push(<h2 key={key} className="fw-rt-h2">{content}</h2>);
      } else {
        blocks.push(<h3 key={key} className="fw-rt-h3">{content}</h3>);
      }
      i++;
      continue;
    }

    // Bullet list (- or *)
    if (BULLET_RE.test(line)) {
      const items: string[] = [];
      while (i < lines.length) {
        const m = BULLET_RE.exec(lines[i]);
        if (!m) break;
        items.push(m[1]);
        i++;
      }
      blocks.push(
        <ul key={`b-${blockKey++}`} className="fw-rt-ul">
          {items.map((item, idx) => (
            <li key={idx} className="fw-rt-li">{renderInline(item)}</li>
          ))}
        </ul>,
      );
      continue;
    }

    // Numbered list (1., 2., ...)
    if (NUMBERED_RE.test(line)) {
      const items: string[] = [];
      while (i < lines.length) {
        const m = NUMBERED_RE.exec(lines[i]);
        if (!m) break;
        items.push(m[1]);
        i++;
      }
      blocks.push(
        <ol key={`b-${blockKey++}`} className="fw-rt-ol">
          {items.map((item, idx) => (
            <li key={idx} className="fw-rt-li">{renderInline(item)}</li>
          ))}
        </ol>,
      );
      continue;
    }

    // Paragraph: collect contiguous non-blank lines that don't start another block
    const paraLines: string[] = [];
    while (i < lines.length && lines[i].trim().length > 0 && !isBlockStart(lines[i])) {
      paraLines.push(lines[i]);
      i++;
    }
    blocks.push(
      <p key={`b-${blockKey++}`} className="fw-rt-p">
        {renderInline(paraLines.join(" "))}
      </p>,
    );
  }

  return (
    <div className={className ? `fw-richtext ${className}` : "fw-richtext"}>
      {blocks}
    </div>
  );
});
