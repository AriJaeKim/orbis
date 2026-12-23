import { useContext } from "react";
import { WorkbenchChatContext } from "../live-chat/WorkbenchChatContext";
import { defaultMailboxClient, type MailboxClient } from "./mailboxClient";
import { MailboxComposerSection } from "./MailboxComposerSection";
import { PAGE_LIMIT } from "./mailboxIsolation";
import { useThreadMailbox } from "./useThreadMailbox";
import "./threadMailbox.css";

export interface ThreadMailboxPanelProps {
  client?: MailboxClient;
  activeThreadId?: string | null;
}

export const WITHHELD_PAYLOAD_TEXT = "[ML-tainted payload withheld in Claude-bound view]";

export function ThreadMailboxPanel({
  client = defaultMailboxClient,
  activeThreadId: activeThreadProp,
}: ThreadMailboxPanelProps = {}) {
  const chatCtx = useContext(WorkbenchChatContext);
  const liveActiveId = (activeThreadProp ?? chatCtx.thread?.id ?? "").trim();
  const ctxId = (chatCtx.thread?.id ?? "").trim();
  const matchesCtx = Boolean(chatCtx.thread)
    && (activeThreadProp == null || liveActiveId === ctxId || liveActiveId === `orbis:${ctxId}`);
  const activeThreadProvider = matchesCtx ? (chatCtx.thread?.provider ?? "") : "";
  const activeThreadModel = matchesCtx ? (chatCtx.thread?.model ?? "") : "";
  const state = useThreadMailbox({
    client,
    liveActiveId,
    activeThreadProvider,
    activeThreadModel,
  });

  return (
    <section className="mb-panel" aria-label="Unified Thread Mailbox" data-testid="thread-mailbox-panel">
      <div className="mb-card">
        <form className="mb-form" onSubmit={state.handleApplyFilter}>
          <div className="mb-grid">
            <label className="mb-field">
              <span>Filter to</span>
              <input
                name="to"
                className="mb-input"
                placeholder="Recipient filter (blank for all)"
                value={state.toFilterInput}
                onChange={(e) => state.setToFilterInput(e.target.value)}
              />
            </label>
            <label className="mb-field mb-field-inline">
              <input
                type="checkbox"
                name="include_refused"
                checked={state.includeRefusedInput}
                onChange={(e) => state.setIncludeRefusedInput(e.target.checked)}
              />
              <span>Include refused</span>
            </label>
          </div>
          <div className="mb-actions">
            <button type="submit" className="btn" disabled={state.busy}>Apply filter</button>
            <button type="button" className="btn" disabled={state.busy} onClick={state.onRefresh}>
              Refresh
            </button>
          </div>
        </form>
        <p className="mb-status" role="status" data-testid="mailbox-status">{state.statusText}</p>
        <p className="mb-status" data-testid="mailbox-summary">{state.inboxSummary}</p>
        {state.discardedNotice && (
          <p className="mb-status" data-testid="mailbox-discarded">{state.discardedNotice}</p>
        )}
        <ol className="mb-list" data-testid="mailbox-list">
          {state.messages.map((msg) => {
            const tainted = msg.ml_tainted !== false;
            const withheld = tainted && state.claudeView;
            return (
              <li key={msg.id} className="mb-row" data-msg-id={msg.id}>
                <div className="mb-row-head">
                  <strong>#{msg.seq} {msg.id}</strong>
                  <span className="mb-badge">[{msg.kind}]</span>
                  <span className="mb-badge">[{msg.urgency || "queue"}]</span>
                  <span className="mb-badge" data-testid={`msg-state-${msg.id}`}>[{msg.state}]</span>
                  {tainted && <span className="mb-badge mb-badge-ml">[ML-Tainted]</span>}
                </div>
                <p className="mb-meta">
                  {[
                    `From ${msg.from} -> ${msg.to}`,
                    msg.ts,
                    msg.reply_to ? `reply_to ${msg.reply_to}` : "",
                    msg.refusal_reason ? `refusal: ${msg.refusal_reason}` : "",
                  ].filter(Boolean).join(" · ")}
                </p>
                <p className="mb-payload" data-testid={`msg-payload-${msg.id}`}>
                  {withheld ? WITHHELD_PAYLOAD_TEXT : `${msg.subject || "(no subject)"} — ${msg.body || ""}`}
                </p>
                <div className="mb-actions">
                  <button type="button" className="btn" onClick={() => state.handleReplyClick(msg)}>
                    Reply
                  </button>
                  <button
                    type="button"
                    className="btn"
                    disabled={state.busy || msg.state === "acked" || msg.state === "refused"}
                    onClick={() => state.handleAck(msg)}
                  >
                    Acknowledge
                  </button>
                </div>
              </li>
            );
          })}
        </ol>
        <div className="mb-actions">
          <button type="button" className="btn" disabled={!state.hasMore || state.busy} onClick={state.onLoadNext}>
            Load next {PAGE_LIMIT}
          </button>
        </div>
      </div>

      <MailboxComposerSection
        senderMlExcluded={state.senderMlExcluded}
        refusalNotice={state.refusalNotice}
        deliverableRecipients={state.deliverableRecipients}
        recipientSelect={state.recipientSelect}
        customTo={state.customTo}
        kind={state.kind}
        urgency={state.urgency}
        subject={state.subject}
        body={state.body}
        bodyBytes={state.bodyBytes}
        bodyOverCap={state.bodyOverCap}
        replyTo={state.replyTo}
        refsText={state.refsText}
        mlToggle={state.mlToggle}
        effectiveMlTainted={state.effectiveMlTainted}
        mlIsolationEnabled={state.mlIsolationEnabled}
        busy={state.busy}
        onRecipientSelectChange={state.onRecipientSelectChange}
        onCustomToChange={state.onCustomToChange}
        onKindChange={state.setKind}
        onUrgencyChange={state.setUrgency}
        onSubjectChange={state.setSubject}
        onBodyChange={state.setBody}
        onReplyToChange={state.setReplyTo}
        onRefsTextChange={state.setRefsText}
        onMlToggleChange={state.setMlToggle}
        onSubmit={state.handleSend}
      />
    </section>
  );
}

export default ThreadMailboxPanel;
