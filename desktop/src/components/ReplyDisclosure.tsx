import { useCallback, useId, useState, type ReactNode } from "react";
import "./replyDisclosure.css";

const ORCH_COLLAPSE_PREVIEW_CHARS = 120;

function ReplyPreview({ text }: { text: string }) {
  const lines = text.split(/\r\n?|\n/);
  const first = Array.from(lines.find(line => line.trim())?.trim() || "Reply");
  const preview = first.slice(0, ORCH_COLLAPSE_PREVIEW_CHARS).join("") +
    (first.length > ORCH_COLLAPSE_PREVIEW_CHARS ? "\u2026" : "");
  return (
    <div className="reply-preview">
      <span>{preview}</span>
      <small>{lines.length} {lines.length === 1 ? "line" : "lines"} {"\u00b7"} {Array.from(text).length} chars</small>
    </div>
  );
}

export function useReplyDisclosure(thread: string, replies: { id: string; streaming?: boolean }[]) {
  const [collapsed, setCollapsed] = useState(new Set<string>());
  const key = (id: string) => JSON.stringify([thread, id]);
  const streamingIds = new Set(replies.filter(reply => reply.streaming).map(reply => reply.id));
  const ready = replies.filter(reply => !reply.streaming).map(reply => key(reply.id));
  const allCollapsed = ready.length > 0 && ready.every(id => collapsed.has(id));

  const toggle = useCallback((ids: string[], expand: boolean) => {
    setCollapsed(previous => {
      const next = new Set(previous);
      for (const id of ids) {
        if (expand) next.delete(id);
        else next.add(id);
      }
      return next;
    });
  }, []);

  return {
    toolbar: replies.length > 0 && (
      <button type="button" className="reply-toggle" disabled={!ready.length}
        onClick={() => toggle(ready, allCollapsed)}>
        {allCollapsed ? "Expand all" : "Collapse all"}
      </button>
    ),
    props(id: string): ReplyToggle {
      const hidden = collapsed.has(key(id));
      return { hidden, streaming: streamingIds.has(id), disclosureKey: key(id), toggle };
    },
  };
}

export interface ReplyToggle {
  hidden: boolean;
  streaming: boolean;
  disclosureKey: string;
  toggle: (ids: string[], expand: boolean) => void;
}

type ReplyProps = ReplyToggle & {
  text: string;
  children: ReactNode;
};

export function ReplyDisclosure({ hidden, disclosureKey, toggle, streaming, text, children }: ReplyProps) {
  const bodyId = useId();
  const expanded = streaming || !hidden;
  const action = expanded ? "Collapse" : "Expand";
  return (
    <>
      <button type="button" className="reply-toggle" aria-label={action + " reply"}
        aria-expanded={expanded} aria-controls={bodyId} disabled={streaming} onClick={() => toggle([disclosureKey], hidden)}>
        <span aria-hidden="true">{expanded ? "\u25be" : "\u25b8"}</span> {action}
      </button>
      {!expanded && <ReplyPreview text={text} />}
      <div id={bodyId} hidden={!expanded}>{children}</div>
    </>
  );
}
