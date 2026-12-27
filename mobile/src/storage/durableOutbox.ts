import { type DaemonClient, DaemonError } from '../api/daemonClient';
import { type Access, serial } from './sql';
import type { DurableOutbox, OutboxItem, Prompt } from './types';

type Row = Omit<OutboxItem, keyof Prompt> & { payload: string };

export function durableOutbox(access: Access, client: DaemonClient, url: string, uuid: () => string): DurableOutbox {
  const drain = serial();
  const list = () => access(async db => {
    const rows = await db.getAllAsync<Row>(`SELECT client_request_id AS clientRequestId,
      payload,createdAt,state,error FROM durable_outbox ORDER BY rowid`);
    return rows.map(({ payload, ...row }): OutboxItem => ({ ...JSON.parse(payload), ...row }));
  });
  const discard = (id: string) => access(async db => {
    await db.runAsync('DELETE FROM durable_outbox WHERE client_request_id=?', id);
  });

  async function flush() {
    for (const item of await list()) {
      if (item.state !== 'pending') continue;
      const { clientRequestId: requestId, threadId, prompt, uploadIds } = item;
      // A queued discard can happen while an earlier prompt is in flight.
      const pending = await access(db => db.getAllAsync(
        "SELECT 1 FROM durable_outbox WHERE client_request_id=? AND state='pending'", requestId));
      if (!pending.length) continue;
      try {
        await client.sendPrompt(threadId, prompt, { requestId, uploadIds });
      } catch (error) {
        if (!(error instanceof DaemonError)) throw error;
        if (error.code === 'prompt_id_conflict') {
          await access(db => db.runAsync(
            "UPDATE durable_outbox SET state='failed',error=? WHERE client_request_id=?", error.code, requestId));
          continue;
        }
        if (error.status !== 409 || error.code !== 'duplicate_request_id') throw error;
      }
      await discard(requestId);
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
    list, discard,
    flush: () => drain(flush),
    confirmHeld(destination) {
      return access(async db => {
        if (destination !== url) throw new Error('Confirm the current server address.');
        await db.execAsync("UPDATE durable_outbox SET state='pending' WHERE state='held'");
      });
    },
  };
}
