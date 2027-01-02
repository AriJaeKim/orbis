import type { ApprovalController } from '../api/approvalController';

// A failed or partial read must never turn into a reassuring zero.
export function approvalSummary(state: ReturnType<ApprovalController['snapshot']>, unresolved: number) {
  const { pending, cards, secrets, loading, held, issue, section, secretIssue, truncated, stopped } = state;
  if (pending?.length || cards.length || secrets?.length || unresolved) return null;
  if (issue || section || secretIssue || truncated || stopped) return null;
  // A held inbox predates the disconnect, so its count stays unknown until a fresh read.
  if (loading || held) return 'Loading approvals…';
  return pending && secrets ? '0 pending approvals' : 'Approvals unavailable';
}
