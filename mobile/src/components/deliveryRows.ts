import { DISCARD_FAILED, type OutboxState } from '../screens/threadOutbox';

export type DeliveryStatus = 'queued' | 'sending' | 'held' | 'failed' | 'sent';
export type DeliveryRow = Readonly<{
  id: string; text: string; status: DeliveryStatus; detail: string;
  canRetry: boolean; canCancel: boolean; canDismiss: boolean;
}>;
export const STATUS_LABELS: Record<DeliveryStatus, string> = {
  queued: 'Queued', sending: 'Sending', held: 'Held', failed: 'Failed', sent: 'Sent',
};

/** One row per message that history does not show yet, oldest first. */
export function deliveryRows(state: OutboxState, live: boolean): DeliveryRow[] {
  const { sent, prompt, steering, failed, blocked, queue, saving, held, heldReason } = state;
  const row = (item: { id: string; text: string }, status: DeliveryStatus, detail: string,
    actions: Partial<Pick<DeliveryRow, 'canRetry' | 'canCancel' | 'canDismiss'>> = {}): DeliveryRow => ({
    id: item.id, text: item.text, status, detail, canRetry: false, canCancel: false, canDismiss: false, ...actions,
  });
  const reason = held === 'busy' ? 'Thread busy. Retries when the turn ends.'
    : held === 'unreached' ? (heldReason ?? 'Could not reach the daemon.') + ' Retries automatically.'
    : held === 'unconfirmed' ? 'Paused behind a failed message.'
    : !live ? 'Saved on this device. Sends when connected.'
    : 'Waiting for the turn before it.';
  return [
    ...sent.map(item => row(item, 'sent', 'The daemon has this message.', { canDismiss: true })),
    ...failed.map(item => row(item, 'failed', item.error, { canRetry: true, canCancel: true })),
    ...blocked.map(item => row(item, 'held', (item.discardFailed ? DISCARD_FAILED + ' ' : '')
      + 'The server address changed. Confirm the new address to send.',
      { canCancel: true })),
    ...(prompt ? [row(prompt, 'sending', 'Waiting for reply.')] : []),
    ...(steering ? [row(steering, 'sending', 'Adding to the current turn.')] : []),
    ...queue.map((item, index) => row(item, 'queued', reason, {
      // Only the head can go next. Retrying a later row would reorder the conversation.
      canRetry: index === 0 && !prompt && !steering && (!!held || !live), canCancel: true,
    })),
    ...saving.map(item => row(item, 'queued', 'Saving on this device.')),
  ];
}
