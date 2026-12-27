import { InvalidDaemonResponse } from '../api/contracts';
import { type DaemonClient, DaemonError, PromptRejected } from '../api/daemonClient';
import { type Access, serial } from './sql';
import type { DurableOutbox, OutboxItem, Prompt } from './types';

type Row = Omit<OutboxItem, keyof Prompt> & { payload: string };

const PERMANENT_CONFLICTS = new Set([
  'client_request_id_conflict', 'prompt_id_already_used', 'prompt_id_conflict',
  'prompt_interrupted', 'claude_ml_context_excluded', 'read_only_unavailable',
]);
export function permanentRejection(error: DaemonError) {
  return error instanceof PromptRejected || [400, 403, 404, 413, 422].includes(error.status ?? 0)
    || (error.status === 409 && PERMANENT_CONFLICTS.has(error.code ?? ''));
}

/** `settle` still writes after the session ended. Only writes that stop a send may use it. */
export function durableOutbox(access: Access, settle: Access, client: DaemonClient, url: string, uuid: () => string,
  onTransient?: () => void): DurableOutbox {
  const drain = serial();
  const list = () => access(async db => {
    const rows = await db.getAllAsync<Row>(`SELECT client_request_id AS clientRequestId,
      payload,createdAt,state,error FROM durable_outbox ORDER BY rowid`);
    return rows.map(({ payload, ...row }): OutboxItem => ({ ...JSON.parse(payload), ...row }));
  });
  const discard = (id: string) => settle(async db => {
    await db.runAsync('DELETE FROM durable_outbox WHERE client_request_id=?', id);
  });
  // A held row belongs to another address. Only confirmHeld or discard may move it.
  const markFailed = (id: string, error: string) => settle(async db => {
    await db.runAsync(
      "UPDATE durable_outbox SET state='failed',error=? WHERE client_request_id=? AND state='pending'", error, id);
  });
  const requeue = (id: string) => access(async db => {
    await db.runAsync(
      "UPDATE durable_outbox SET state='pending',error=NULL WHERE client_request_id=? AND state='failed'", id);
  });

  async function flush() {
    const blocked = new Set<string>();
    let transient: Error | undefined;
    for (const item of await list()) {
      if (item.state !== 'pending' || blocked.has(item.threadId)) continue;
      const { clientRequestId: requestId, threadId, prompt, uploadIds } = item;
      // A queued discard can happen while an earlier prompt is in flight.
      const pending = await access(db => db.getAllAsync(
        "SELECT 1 FROM durable_outbox WHERE client_request_id=? AND state='pending'", requestId));
      if (!pending.length) continue;
      try {
        await client.sendPrompt(threadId, prompt, { requestId, uploadIds });
      } catch (error) {
        if (!(error instanceof DaemonError || error instanceof InvalidDaemonResponse)) throw error;
        if (error instanceof DaemonError && permanentRejection(error)) {
          const code = error.code ?? (error.status ? 'http_' + error.status : 'prompt_failed');
          await markFailed(requestId, code);
          continue;
        }
        if (!(error instanceof DaemonError && error.status === 409 && error.code === 'duplicate_request_id')) {
          blocked.add(threadId);
          transient ??= error;
          continue;
        }
      }
      await discard(requestId);
    }
    if (transient) {
      onTransient?.();
      throw transient;
    }
  }

  return {
    enqueue({ threadId, prompt, uploadIds }) {
      if (!threadId.trim() || !prompt.trim()) return Promise.reject(new Error('Empty thread or prompt.'));
      const id = uuid();
      const payload = JSON.stringify({ threadId, prompt, uploadIds });
      return access(async db => {
        await db.runAsync("INSERT INTO durable_outbox VALUES (?,?,?,'pending',NULL)", id, payload, Date.now());
        return id;
      });
    },
    list, discard, markFailed, requeue,
    flush: () => drain(flush),
    confirmHeld(destination) {
      return access(async db => {
        if (destination !== url) throw new Error('Confirm the current server address.');
        await db.execAsync("UPDATE durable_outbox SET state='pending' WHERE state='held'");
      });
    },
  };
}
