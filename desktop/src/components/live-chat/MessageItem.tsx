import type { ReplyToggle } from "../ReplyDisclosure";
import { ActivityCard, ChatMessageContent } from "../ChatMessageContent";
import { formatBytes } from "./liveChatState";
import type { ChatMessage, ToolCallCard } from "./types";

function toolStatusLabel(status: ToolCallCard["status"]): string {
  switch (status) {
    case "pending_approval":
      return "Needs Approval";
    case "approved":
      return "Approved";
    case "rejected":
      return "Rejected";
    case "running":
      return "Running";
    case "completed":
      return "Completed";
    case "failed":
      return "Failed";
  }
}

interface MessageItemProps {
  message: ChatMessage;
  disclosure: ReplyToggle;
  onToggleCard: (cardId: string) => void;
  onApprove?: (cardId: string) => void;
  onReject?: (cardId: string) => void;
  onRestore?: () => void;
  pendingToolIds?: ReadonlySet<string>;
}

export function MessageItem({ message, disclosure, onToggleCard, onApprove, onReject, pendingToolIds, onRestore }: MessageItemProps) {
  const kind = message.role === "assistant" ? "orchestrator" : message.role;
  const roleLabel =
    message.role === "user" ? "You" : message.role === "assistant" ? "Agent" : "System";

  return (
    <article className={`orch-entry orch-${kind} lc-msg lc-msg-${message.role}`}>
      <div className="lc-msg-head">
        <span className="lc-msg-role">{roleLabel}</span>
        {message.streaming && <span className="lc-streaming-pill">Streaming</span>}
      </div>

      <ChatMessageContent kind={kind} images={message.images}
        text={message.text} createdAt={message.createdAt} ragTrace={message.ragTrace} disclosure={disclosure} />

      {message.attachments && message.attachments.length > 0 && (
        <div className="lc-chips" aria-label="Message attachments">
          {message.attachments.map((att) => (
            <span key={att.id} className="lc-file-chip">
              <span className="lc-file-name">{att.filename}</span>
              <span className="lc-file-size">{formatBytes(att.sizeBytes)}</span>
            </span>
          ))}
        </div>
      )}

      {message.delivery === "waiting" && <div className="lc-delivery" role="status">Queued for next turn</div>}
      {message.delivery === "steering" && <div className="lc-delivery" role="status">Sending follow-up?</div>}
      {message.delivery === "steered" && <div className="lc-delivery" role="status">Steered</div>}
      {message.delivery === "queued" && <div className="lc-delivery" role="status">Queued for current turn</div>}
      {message.delivery === "pending" && <div className="lc-delivery" role="status">Pending</div>}
      {message.delivery === "rejected" && (
        <div className="lc-delivery lc-delivery-rejected" role="status">
          <span>Not sent{message.deliveryReason ? `: ${message.deliveryReason}` : "."}</span>
          {onRestore && !message.restored && (
            <button type="button" className="lc-restore-btn" onClick={onRestore}>Restore to composer</button>
          )}
          {message.restored && <span>Restored to composer.</span>}
        </div>
      )}
      {message.delivery === "unknown" && (
        <div className="lc-delivery lc-delivery-unknown" role="status">
          Delivery unknown: the host may have received this. It was not resent automatically.
          {message.clientRequestId && onRestore && !message.restored && (
            <button type="button" className="lc-restore-btn" onClick={onRestore}>Restore for retry</button>
          )}
        </div>
      )}
      {message.interrupted && (
        <div className="lc-delivery lc-delivery-interrupted" role="status">Run interrupted; partial output kept.</div>
      )}

      {message.toolCalls && message.toolCalls.length > 0 && (
        <div className="lc-tool-list">
          {message.toolCalls.map((card) => {
            const expanded = !(card.collapsed ?? false);
            const isPending = card.status === "pending_approval";
            const waitingForHost = pendingToolIds?.has(card.id) ?? false;
            return (
              <ActivityCard key={card.id} title={card.toolName} status={card.status}
                label={toolStatusLabel(card.status)} expanded={expanded} onToggle={() => onToggleCard(card.id)}
                summary={card.summary}>
                {card.argsPreview && <pre className="lc-tool-pre">{card.argsPreview}</pre>}
                {card.diffLines && card.diffLines.length > 0 && (
                  <pre className="lc-tool-pre">{card.diffLines.join("\n")}</pre>
                )}
                {isPending && (
                  <div className="lc-tool-actions">
                    <button
                      type="button"
                      className="lc-btn lc-btn-approve"
                      disabled={!onApprove || waitingForHost}
                      onClick={() => onApprove?.(card.id)}
                    >
                      Approve
                    </button>
                    <button
                      type="button"
                      className="lc-btn lc-btn-danger"
                      disabled={!onReject || waitingForHost}
                      onClick={() => onReject?.(card.id)}
                    >
                      Reject
                    </button>
                    {waitingForHost && <span role="status">Waiting for host confirmation…</span>}
                    {!onApprove && !onReject && <span>Tool decisions require an active run and a host backend.</span>}
                  </div>
                )}
              </ActivityCard>
            );
          })}
        </div>
      )}
    </article>
  );
}
