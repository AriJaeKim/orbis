import { useState, type ReactNode } from "react";
import { MessageFiles, RichContent } from "./ArtifactCard";
import type { TranscriptMedia } from "../threadTranscript";
import { LinkedText } from "../RichText";
import { TranscriptImages } from "./TranscriptImages";
import { ReplyDisclosure, type ReplyToggle } from "./ReplyDisclosure";
import { RagTraceCard } from "./rag-trace";
import { CopyEntryButton } from "./orchestrator-page/CopyEntryButton";
import { formatEntryTimestamp, type StreamEntry } from "./orchestrator-page/orchestratorPageModel";
import "./live-chat/live-chat-feed.css";

interface ActivityProps {
  title: string;
  status: string;
  label: string;
  summary: string;
  expanded?: boolean;
  onToggle?: () => void;
  children?: ReactNode;
}

// Active approvals stay controlled by the composer. Recorded steps are read-only.
export function ActivityCard({ title, status, label, summary, expanded, onToggle, children }: ActivityProps) {
  const [open, setOpen] = useState(false);
  const visible = expanded ?? open;
  return (
    <div className={status === "pending_approval" ? "lc-tool-card lc-tool-pending" : "lc-tool-card"}>
      <button type="button" className="lc-tool-toggle" aria-expanded={visible}
        onClick={onToggle ?? (() => setOpen(!open))}>
        <span className="lc-tool-title">{title}</span>
        <span className={`lc-tool-status lc-tool-status-${status}`}>{label}</span>
      </button>
      {visible && (
        <div className="lc-tool-details">
          <p className="lc-tool-summary">{summary}</p>
          {children}
        </div>
      )}
    </div>
  );
}

type Props = Omit<StreamEntry, "seq"> & TranscriptMedia & { disclosure: ReplyToggle };

export function ChatMessageContent({ kind, text, images, createdAt, partial, ragTrace, activity, disclosure }: Props) {
  const ts = formatEntryTimestamp(createdAt);
  const steps = activity?.length ? (
    <div className="lc-tool-list">
      {activity.map(step => {
        const status = step.status === "error" ? "failed" : step.status === "done" ? "completed" : step.status;
        return <ActivityCard key={step.id} title={step.title} status={status}
          label={status.charAt(0).toUpperCase() + status.slice(1)} summary={step.detail} />;
      })}
    </div>
  ) : null;
  const previews = <>
    <TranscriptImages key={disclosure.disclosureKey} text={text} images={images} />
    <MessageFiles key={"files-" + disclosure.disclosureKey} text={text} />
  </>;
  if (kind === "user") return <><LinkedText text={text} />{previews}</>;
  if (kind !== "orchestrator") return <>{steps}{text && <RichContent text={text} />}{previews}</>;
  return (
    <>
      <ReplyDisclosure {...disclosure} text={text}>
        {ragTrace && <RagTraceCard trace={ragTrace} />}
        {steps}
        {text && <RichContent text={text} />}
        {(!disclosure.hidden || disclosure.streaming) && previews}
      </ReplyDisclosure>
      <footer className="orch-msg-foot">
        {partial && <span className="orch-partial-badge" role="status">Partial (token limit reached)</span>}
        <CopyEntryButton text={text} />
        {ts && <time className="orch-msg-time" dateTime={createdAt}>{ts}</time>}
      </footer>
    </>
  );
}
