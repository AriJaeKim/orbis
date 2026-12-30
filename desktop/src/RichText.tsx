import { Fragment, memo, type MouseEvent, type ReactNode } from "react";
import { followLink, linkTarget, proseTarget, type LinkTarget } from "./linkTargets";

export { isSafeHttpUrl } from "./linkTargets";

export interface RichTextProps {
  text: string;
  className?: string;
}

const MAX_INLINE_DEPTH = 4;
const MAX_WORD_CHARS = 2048;

/** Never lets the web view navigate: a web link opens in the system browser, any other in the app. */
function TargetLink({ target, children }: { target: LinkTarget; children: ReactNode }) {
  const open = (event: MouseEvent) => {
    event.preventDefault();
    followLink(target);
  };
  if (!("url" in target)) {
    return <button type="button" className="fw-rt-link fw-rt-link-app" onClick={open}>{children}</button>;
  }
  return (
    <a
      className="fw-rt-link"
      href={target.url}
      target="_blank"
      rel="noopener noreferrer"
      onClick={open}
      onAuxClick={event => { if (event.button === 1) open(event); }}
    >
      {children}
    </a>
  );
}

/** Splits a word from the punctuation and emphasis marks around it. The stars of a glob (`**` + `/`) stay. */
const WORD = /^((?:[("'<[]|\*+(?![*/\\]))*)(.*?)([)\].,;:!?"'>*]*)$/;

const PUNCTUATION = /[\p{P}\p{S}]/u;
const TRAILING_MARKS = /^[)\].,;:!?"'>*]*$/;
/** A word that starts a heading or list item, which RichText renders as its own block. */
const BLOCK_MARK = /^(?:#{1,3}|[-*]|\d+\.)$/;

/** Emphasis still open, carried from one run of text to the next. */
interface Emphasis {
  open?: string;
}

/** Where a word continues past a star run that closes `opening` (CommonMark right-flanking), else 0. */
function closerEnd(word: string, opening: string, from: number): number {
  for (const run of word.matchAll(/\*+/g)) {
    const end = run.index + run[0].length;
    // A run that ends the word is left to the suffix rules. A lone `**` cannot close `*`.
    if (run.index <= from || TRAILING_MARKS.test(word.slice(end))) continue;
    if (run[0].length < opening.length || (opening === "*" && run[0] === "**")) continue;
    const next = word[end];
    // The stars of a glob stay.
    if (next === "/" || next === "\\") continue;
    if (!PUNCTUATION.test(word[run.index - 1]) || PUNCTUATION.test(next)) return end;
  }
  return 0;
}

/** Plain text with its web addresses, file:line names, thread links and backlog IDs made into links. */
function linkWords(text: string, key: string, emphasis: Emphasis = {}): ReactNode[] {
  // Every form of target has one of these, so most text without emphasis is returned as it is.
  if (!emphasis.open && !/:\/\/|:\d|#L\d|BL-\d|[*/\\]/.test(text)) return [text];
  const nodes: ReactNode[] = [];
  let plain = "";
  const addWord = (word: string, id: string) => {
    const match = word.length <= MAX_WORD_CHARS && WORD.exec(word);
    if (!match) {
      plain += word;
      return;
    }
    const [, before, core, suffix] = match;
    // Only a matching emphasis delimiter can take stars out of a URL or path.
    const openingHere = core ? before.match(/\*+/)?.[0] : undefined;
    const opening = openingHere ?? emphasis.open;
    const end = opening ? closerEnd(word, opening, openingHere ? before.length : 0) : 0;
    if (end) {
      addWord(word.slice(0, end), id);
      addWord(word.slice(end), `${id}-${end}`);
      return;
    }
    const closing = opening ? suffix.lastIndexOf(opening) : -1;
    if (openingHere && closing < 0) emphasis.open = openingHere;
    // `closing > 0` is a closer after punctuation alone, as in the `)**` that ends a Markdown link.
    if (!openingHere && closing >= 0 && (core || closing > 0)) emphasis.open = undefined;
    const literalEnd = (closing < 0 ? suffix : suffix.slice(0, closing)).lastIndexOf("*") + 1;
    const body = core + suffix.slice(0, literalEnd);
    const after = suffix.slice(literalEnd);
    // A closing bracket belongs to an address that opened one.
    const bracket = body.includes("(") && after.startsWith(")") ? ")" : "";
    const target = body ? proseTarget(body + bracket) : null;
    if (!target) {
      plain += word;
      return;
    }
    if (plain + before) nodes.push(plain + before);
    nodes.push(<TargetLink key={`${key}-${id}`} target={target}>{body + bracket}</TargetLink>);
    plain = after.slice(bracket.length);
  };
  const words = text.split(/(\s+)/);
  words.forEach((word, i) => {
    // A blank line, heading or list item ends the block, and its open emphasis with it.
    const lineBreaks = word.match(/\r\n?|\n/g)?.length ?? 0;
    if (lineBreaks > 1 || (lineBreaks === 1 && BLOCK_MARK.test(words[i + 1] ?? ""))) emphasis.open = undefined;
    addWord(word, String(i));
  });
  if (plain) nodes.push(plain);
  return nodes;
}

/** Text exactly as typed, Markdown marks included, with only its links made active. */
export function LinkedText({ text }: { text: string }) {
  const nodes: ReactNode[] = [];
  let last = 0;
  const emphasis: Emphasis = {};
  // The address in `code` or [label](address) is wrapped in marks that would hide it from linkWords.
  for (const match of text.matchAll(/`([^`\n]+)`|\[[^\]\n]+\]\(([^)\s]+)\)/g)) {
    const raw = match[1] ?? match[2];
    const target = match[1] === undefined ? linkTarget(raw) : proseTarget(raw.trim());
    // Image syntax stays inert, as it does in RichText.
    if (!target || (match[1] === undefined && text[match.index - 1] === "!")) continue;
    const start = match.index + match[0].length - 1 - raw.length;
    nodes.push(...linkWords(text.slice(last, start), `rt-plain-${last}`, emphasis),
      <TargetLink key={`rt-mark-${start}`} target={target}>{raw}</TargetLink>);
    last = start + raw.length;
  }
  return <>{nodes}{linkWords(text.slice(last), `rt-plain-${last}`, emphasis)}</>;
}

/**
 * Tokenize inline Markdown: `code`, [label](url), **bold**, *italic*, and bare links.
 * All unmatched text (including raw HTML tags like <script> or <img onerror=...>)
 * is returned as plain React text nodes and escaped by React.
 */
export function renderInline(input: string, depth: number = 0, inLink = false): ReactNode[] {
  if (!input) return [];
  if (depth >= MAX_INLINE_DEPTH) return [input];

  const nodes: ReactNode[] = [];
  const addText = (text: string) => {
    nodes.push(...(inLink ? [text] : linkWords(text, `rt-word-${depth}-${nodes.length}`)));
  };
  // Order matters: code, links, bold, italic. An emphasis opener has no trailing whitespace.
  const tokenRe = /`([^`\n]+)`|\[([^\]]+)\]\(([^)\s]+)\)|\*\*(?!\s)([^\n*]+(?:\*(?!\*)[^\n*]*)*)\*\*|\*(?!\s)([^\n*]+)\*/g;

  let lastIndex = 0;
  let keyIdx = 0;
  let match: RegExpExecArray | null;

  while ((match = tokenRe.exec(input)) !== null) {
    if (match.index > lastIndex) {
      addText(input.slice(lastIndex, match.index));
    }

    const key = `rt-in-${depth}-${keyIdx++}`;
    if (match[1] !== undefined) {
      const target = inLink ? null : proseTarget(match[1].trim());
      const code = <code key={key} className="fw-rt-code">{match[1]}</code>;
      nodes.push(target ? <TargetLink key={key} target={target}>{code}</TargetLink> : code);
    } else if (match[2] !== undefined && match[3] !== undefined) {
      const label = match[2];
      // Image syntax stays inert here. Only the transcript's private reader can load previews.
      const target = inLink || input[match.index - 1] === "!" ? null : linkTarget(match[3]);
      if (target) {
        nodes.push(<TargetLink key={key} target={target}>{renderInline(label, depth + 1, true)}</TargetLink>);
      } else {
        nodes.push(<Fragment key={key}>{match[0]}</Fragment>);
      }
    } else if (match[4] !== undefined) {
      nodes.push(
        <strong key={key} className="fw-rt-strong">
          {renderInline(match[4], depth + 1, inLink)}
        </strong>,
      );
    } else if (match[5] !== undefined) {
      nodes.push(
        <em key={key} className="fw-rt-em">
          {renderInline(match[5], depth + 1, inLink)}
        </em>,
      );
    }

    lastIndex = tokenRe.lastIndex;
  }

  if (lastIndex < input.length) {
    addText(input.slice(lastIndex));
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
 * safe https?://, file, thread and backlog links, bullet lists (- / *), numbered lists (1.), and fenced code blocks.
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
