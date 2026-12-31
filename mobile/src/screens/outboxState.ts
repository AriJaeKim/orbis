import type { DeliveredMode } from '../api/contracts';
import { UNBOUND_STEER, unboundSteer } from '../storage/durableOutbox';
import type { Draft, OutboxItem } from '../storage/types';
import type { PendingReply } from './threadPreviews';

export type Submission = Readonly<{
  id: string; text: string; previousId?: string; uploadIds?: readonly string[];
  // A late submission must never steer a different, subsequent turn.
  probeEpoch?: number; probeUntil?: number; probeOnBusy: boolean;
  steerFor?: string; steer?: boolean; deliveredMode?: DeliveredMode;
  /** Set on a held message the device could not delete. It is still held. */
  discardFailed?: boolean;
}>;
// A rejected ID can never be reused. Every other retry keeps the original ID,
// which is what lets the daemon recognize a message it already has.
export type FailedSubmission = Submission & Readonly<{ error: string; needsNewId: boolean }>;
export type Notice = Readonly<{ recovery?: Draft; id: string; text: string; error?: string; deliveredMode?: DeliveredMode }>;
export type OutboxState = Readonly<{
  draftId?: string; uploadIds?: readonly string[]; draftError?: boolean;
  draft: string; revision: number; prompt?: Submission; steering?: Submission;
  /** Being written to SQLite. Nothing leaves this list for the network. */
  saving: readonly Submission[];
  queue: readonly Submission[];
  /** Written for an earlier server address. Only release('blocked') may queue these. */
  blocked: readonly Submission[];
  failed: readonly FailedSubmission[];
  sent: readonly Submission[];
  notices: readonly Notice[]; reply?: PendingReply;
  held?: 'busy' | 'unreached' | 'unconfirmed'; heldReason?: string;
}>;

export const ID_CONFLICTS = new Set(['prompt_id_conflict', 'client_request_id_conflict', 'prompt_id_already_used']);
export const ID_CONFLICT_TEXT = 'The daemon already used this message ID. Retry sends it with a new one.';
const fromRow = ({ clientRequestId, prompt, uploadIds, deliveryMode, expectedRequestId }: OutboxItem): Submission =>
  ({ id: clientRequestId, text: prompt, uploadIds, probeOnBusy: false,
    ...(deliveryMode === 'steer' && { steer: true, steerFor: expectedRequestId ?? undefined }) });
function failedRow(row: OutboxItem): FailedSubmission {
  const needsNewId = ID_CONFLICTS.has(row.error ?? '');
  // flush() stores a bare code. This class stores the sentence it showed.
  const error = needsNewId ? ID_CONFLICT_TEXT
    : !row.error ? 'Not sent.' : /^[a-z\d_]+$/.test(row.error) ? 'Failed: ' + row.error + '.' : row.error;
  return { ...fromRow(row), needsNewId, error };
}

export function restoreOutbox(rows: readonly OutboxItem[], drafts: readonly Draft[],
  carried: OutboxState | undefined, persistent: boolean) {
  // A failure that could not be written, such as one that raced the switch, still counts.
  const unwritten = (row: OutboxItem) =>
    row.state === 'pending' ? carried?.failed.find(item => item.id === row.clientRequestId) : undefined;
  const stranded = rows.filter(row => unboundSteer(row) && !unwritten(row));
  const queue = rows.filter(row => row.state === 'pending' && !unwritten(row) && !unboundSteer(row)).map(fromRow);
  // A failed enqueue retains the exact submitted revision, even if SQLite only
  // has an older save under the same ID. Never offer both versions.
  const notices = carried?.notices.filter(item => item.error &&
    (item.recovery || !drafts.some(d => d.id === item.id))) ?? [];
  const recovered = new Set(notices.map(item => item.recovery?.id));
  const [current, ...recoveries] = drafts.filter(d => !recovered.has(d.id));
  const local = carried?.draftError || !persistent;
  const state: OutboxState = {
    draftId: local ? carried?.draftId : current?.id,
    uploadIds: local ? carried?.uploadIds : current?.uploadIds,
    draftError: carried?.draftError,
    draft: (local ? carried?.draft : current?.text) ?? '', revision: 0, saving: [], sent: [], queue,
    blocked: rows.filter(row => row.state === 'held').map(fromRow),
    failed: rows.flatMap(row => row.state === 'failed' ? failedRow(row) : unwritten(row)
      ?? (stranded.includes(row) ? { ...fromRow(row), needsNewId: false, error: UNBOUND_STEER } : [])),
    // Follow-ups must not overtake a stranded steer without the user.
    held: rows.some(row => row.unconfirmed || unwritten(row)) || (stranded.length && queue.length)
      ? 'unconfirmed' : undefined,
    notices: [
      ...notices,
      ...recoveries.map(recovery => ({ id: recovery.id, text: recovery.text, recovery, error: 'Unsent draft.' })),
    ],
  };
  return { state, unwritten, stranded };
}
