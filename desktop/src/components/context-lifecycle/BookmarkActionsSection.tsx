import type { FormEvent } from "react";

export interface BookmarkActionsSectionProps {
  bookmarkInfo: string;
  bookmarkPreview: string;
  bookmarkSummary: string;
  bookmarkGoals: string;
  bookmarkNext: string;
  clearLastMsg: string;
  clearHandoff: string;
  restoreSha: string;
  restorePrompt: string;
  keyMatches: boolean;
  isNative: boolean;
  bookmarkStale: boolean;
  busy: boolean;
  onBookmarkSummaryChange: (value: string) => void;
  onBookmarkGoalsChange: (value: string) => void;
  onBookmarkNextChange: (value: string) => void;
  onSaveBookmark: (ev: FormEvent) => void;
  onClearLastMsgChange: (value: string) => void;
  onClearHandoffChange: (value: string) => void;
  onClear: (ev: FormEvent) => void;
  onRestoreShaChange: (value: string) => void;
  onRestore: (ev: FormEvent) => void;
  onCopyPrompt: () => void;
}

export function BookmarkActionsSection(props: BookmarkActionsSectionProps) {
  const {
    bookmarkInfo, bookmarkPreview, bookmarkSummary, bookmarkGoals, bookmarkNext,
    clearLastMsg, clearHandoff, restoreSha, restorePrompt,
    keyMatches, isNative, bookmarkStale, busy,
    onBookmarkSummaryChange, onBookmarkGoalsChange, onBookmarkNextChange, onSaveBookmark,
    onClearLastMsgChange, onClearHandoffChange, onClear,
    onRestoreShaChange, onRestore, onCopyPrompt,
  } = props;

  return (
    <section className="cl-card" aria-label="Bookmark, Clear, and Restore">
      <h3 className="cl-title">Bookmark / Clear / Restore</h3>
      <p className="cl-status" data-testid="lifecycle-bookmark-info">{bookmarkInfo}</p>
      {bookmarkPreview && (
        <pre className="cl-pre" data-testid="lifecycle-bookmark-preview">{bookmarkPreview}</pre>
      )}

      <form className="cl-form" onSubmit={onSaveBookmark}>
        <label className="cl-field">
          <span>Summary</span>
          <textarea
            name="bookmark_summary"
            className="cl-input"
            placeholder="Bookmark summary"
            required
            disabled={!keyMatches || busy}
            value={bookmarkSummary}
            onChange={(e) => onBookmarkSummaryChange(e.target.value)}
          />
        </label>
        <div className="cl-grid">
          <label className="cl-field">
            <span>Active goals</span>
            <input
              name="bookmark_goals"
              className="cl-input"
              placeholder="Active goals (comma-separated)"
              disabled={!keyMatches || busy}
              value={bookmarkGoals}
              onChange={(e) => onBookmarkGoalsChange(e.target.value)}
            />
          </label>
          <label className="cl-field">
            <span>Next step</span>
            <input
              name="bookmark_next"
              className="cl-input"
              placeholder="Next step"
              disabled={!keyMatches || busy}
              value={bookmarkNext}
              onChange={(e) => onBookmarkNextChange(e.target.value)}
            />
          </label>
        </div>
        <div className="cl-actions">
          <button type="submit" className="btn" disabled={!keyMatches || busy}>Save bookmark</button>
        </div>
      </form>

      <p className="cl-status" data-testid="lifecycle-clear-note">
        {isNative
          ? "Native thread clear requires confirmation and preserves the handoff summary."
          : "Clear is disabled for t3:* threads (only native orbis:* threads can be cleared here)."}
      </p>
      <form className="cl-form" onSubmit={onClear}>
        <label className="cl-field">
          <span>Expected last message ID</span>
          <input
            name="clear_last_msg"
            className="cl-input"
            placeholder="Expected last message ID"
            disabled={!keyMatches || !isNative || busy}
            value={clearLastMsg}
            onChange={(e) => onClearLastMsgChange(e.target.value)}
          />
        </label>
        <label className="cl-field">
          <span>Handoff summary</span>
          <textarea
            name="clear_handoff"
            className="cl-input"
            placeholder="Handoff summary for cleared thread"
            disabled={!keyMatches || !isNative || busy}
            value={clearHandoff}
            onChange={(e) => onClearHandoffChange(e.target.value)}
          />
        </label>
        <div className="cl-actions">
          <button type="submit" className="btn" disabled={!keyMatches || !isNative || busy}>
            Clear native thread
          </button>
        </div>
      </form>

      <form className="cl-form" onSubmit={onRestore}>
        <label className="cl-field">
          <span>Expected SHA-256</span>
          <input
            name="restore_sha"
            className="cl-input"
            placeholder="Expected SHA-256 (optional)"
            disabled={!keyMatches || busy}
            value={restoreSha}
            onChange={(e) => onRestoreShaChange(e.target.value)}
          />
        </label>
        <div className="cl-actions">
          <button type="submit" className="btn" disabled={!keyMatches || bookmarkStale || busy}>
            Restore bookmark
          </button>
          <button
            type="button"
            className="btn"
            disabled={!restorePrompt || !keyMatches || busy}
            onClick={onCopyPrompt}
          >
            Copy restore prompt
          </button>
        </div>
      </form>
      {restorePrompt && (
        <pre className="cl-pre" data-testid="lifecycle-restore-prompt">{restorePrompt}</pre>
      )}
    </section>
  );
}
