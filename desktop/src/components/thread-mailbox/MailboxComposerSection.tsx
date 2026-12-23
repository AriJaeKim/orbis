import type { FormEvent } from "react";
import type { MessageKind, MessageUrgency } from "../../generated/v1-mailbox";
import {
  isClaudeRecipient,
  MAX_BODY_BYTES,
  MAX_SUBJECT_BYTES,
  MESSAGE_KINDS,
  MESSAGE_URGENCIES,
  type RecipientEntry,
} from "./mailboxIsolation";

export interface MailboxComposerSectionProps {
  senderMlExcluded: boolean;
  refusalNotice: string;
  deliverableRecipients: readonly RecipientEntry[];
  recipientSelect: string;
  customTo: string;
  kind: MessageKind;
  urgency: MessageUrgency;
  subject: string;
  body: string;
  bodyBytes: number;
  bodyOverCap: boolean;
  replyTo: string;
  refsText: string;
  mlToggle: boolean;
  effectiveMlTainted: boolean;
  mlIsolationEnabled?: boolean;
  busy: boolean;
  onRecipientSelectChange: (value: string) => void;
  onCustomToChange: (value: string) => void;
  onKindChange: (value: MessageKind) => void;
  onUrgencyChange: (value: MessageUrgency) => void;
  onSubjectChange: (value: string) => void;
  onBodyChange: (value: string) => void;
  onReplyToChange: (value: string) => void;
  onRefsTextChange: (value: string) => void;
  onMlToggleChange: (value: boolean) => void;
  onSubmit: (ev: FormEvent) => void;
}

export function MailboxComposerSection(props: MailboxComposerSectionProps) {
  const {
    senderMlExcluded, refusalNotice, deliverableRecipients,
    recipientSelect, customTo, kind, urgency, subject, body,
    bodyBytes, bodyOverCap, replyTo, refsText, mlToggle, effectiveMlTainted, mlIsolationEnabled = true, busy,
    onRecipientSelectChange, onCustomToChange, onKindChange, onUrgencyChange,
    onSubjectChange, onBodyChange, onReplyToChange, onRefsTextChange,
    onMlToggleChange, onSubmit,
  } = props;

  return (
    <section className="mb-card" aria-label="Compose Message">
      <div className="mb-head">
        <h3 className="mb-title">Compose Message</h3>
        {senderMlExcluded && (
          <strong className="mb-badge mb-badge-ml" data-testid="mailbox-sender-ml-badge">
            Sender ML-Isolated (Claude Excluded)
          </strong>
        )}
      </div>
      {refusalNotice && (
        <p className="mb-notice" role="alert" data-testid="mailbox-refusal-notice">
          {refusalNotice}
        </p>
      )}
      <form className="mb-form" onSubmit={onSubmit}>
        <div className="mb-grid">
          <label className="mb-field">
            <span>Recipient</span>
            <select
              name="recipient_select"
              className="mb-input"
              value={recipientSelect}
              onChange={(e) => onRecipientSelectChange(e.target.value)}
            >
              <option value="">-- Select recipient --</option>
              {deliverableRecipients.map((entry) => {
                const claude = isClaudeRecipient(entry);
                return (
                  <option
                    key={entry.address}
                    value={entry.address}
                    data-claude-bound={claude ? "true" : "false"}
                    disabled={mlIsolationEnabled && effectiveMlTainted && claude}
                  >
                    {entry.label}{claude ? " [Claude-bound]" : ""}
                  </option>
                );
              })}
            </select>
          </label>
          <label className="mb-field">
            <span>Custom recipient</span>
            <input
              name="custom_to"
              className="mb-input"
              placeholder="Custom address (orbis:<id>, t3:<id>, delegate:<id>)"
              value={customTo}
              onChange={(e) => onCustomToChange(e.target.value)}
            />
          </label>
          <label className="mb-field">
            <span>Kind</span>
            <select
              name="kind"
              className="mb-input"
              value={kind}
              onChange={(e) => onKindChange(e.target.value as MessageKind)}
            >
              {MESSAGE_KINDS.map((k) => <option key={k} value={k}>{k}</option>)}
            </select>
          </label>
          <label className="mb-field">
            <span>Urgency</span>
            <select
              name="urgency"
              className="mb-input"
              value={urgency}
              onChange={(e) => onUrgencyChange(e.target.value as MessageUrgency)}
            >
              {MESSAGE_URGENCIES.map((u) => <option key={u.value} value={u.value}>{u.label}</option>)}
            </select>
          </label>
        </div>
        <label className="mb-field">
          <span>Subject</span>
          <input
            name="subject"
            className="mb-input"
            maxLength={MAX_SUBJECT_BYTES}
            required
            value={subject}
            onChange={(e) => onSubjectChange(e.target.value)}
          />
        </label>
        <label className="mb-field">
          <span>Body</span>
          <textarea
            name="body"
            className="mb-input"
            required
            value={body}
            onChange={(e) => onBodyChange(e.target.value)}
          />
        </label>
        <span className="mb-status" data-testid="mailbox-byte-counter">
          {bodyBytes} / {MAX_BODY_BYTES} B{bodyOverCap ? " (exceeds cap)" : ""}
        </span>
        <div className="mb-grid">
          <label className="mb-field">
            <span>Reply to</span>
            <input
              name="reply_to"
              className="mb-input"
              placeholder="Optional reply_to message ID"
              value={replyTo}
              onChange={(e) => onReplyToChange(e.target.value)}
            />
          </label>
          <label className="mb-field">
            <span>Refs</span>
            <input
              name="refs"
              className="mb-input"
              placeholder="Optional refs (comma-separated)"
              value={refsText}
              onChange={(e) => onRefsTextChange(e.target.value)}
            />
          </label>
        </div>
        <label className="mb-field mb-field-inline">
          <input
            type="checkbox"
            name="ml_tainted"
            checked={mlToggle}
            onChange={(e) => onMlToggleChange(e.target.checked)}
          />
          <span>ML-tainted context</span>
        </label>
        <div className="mb-actions">
          <button type="submit" className="btn" disabled={bodyOverCap || busy}>
            Send message
          </button>
        </div>
      </form>
    </section>
  );
}
