import { InvalidDaemonResponse } from '../api/contracts';
import { type DaemonClient, DaemonError, PromptRejected } from '../api/daemonClient';
import { type Access, type Database, serial, transaction } from './sql';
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

/** A steer with no turn ID would land in whatever turn is running now, so never replay one unasked. */
export const unboundSteer = (row: OutboxItem) =>
  row.state === 'pending' && row.deliveryMode === 'steer' && !row.expectedRequestId;
export const UNBOUND_STEER = 'Delivery uncertain. Check the thread before resending. Retry sends it again.';

/** `settle` still writes after the session ended. Only writes that stop a send may use it. */
export function durableOutbox(access: Access, settle: Access, client: DaemonClient, url: string, uuid: () => string,
  onTransient?: () => void): DurableOutbox {
  const drain = serial();
  const list = () => access(async db => {
    const rows = await db.getAllAsync<Row>(`SELECT client_request_id AS clientRequestId,
      payload,createdAt,state,error FROM durable_outbox ORDER BY rowid`);
    return rows.map(({ payload, ...row }): OutboxItem => ({ ...JSON.parse(payload), ...row }));
  });
  const clearPause = async (db: Database, thread: string) => {
    await db.runAsync(`UPDATE durable_outbox SET payload=json_remove(payload,'$.unconfirmed')
      WHERE json_extract(payload,'$.threadId')=?`, thread);
  };
  const discard: DurableOutbox['discard'] = (id, pause) => {
    const remove = async (db: Database) => {
      await db.runAsync('DELETE FROM durable_outbox WHERE client_request_id=?', id);
    };
    if (pause?.action === 'keep') {
      // The failed parent may be the only durable evidence of the pause.
      // Transfer it atomically so a restart cannot replay its follow-ups.
      return settle(db => transaction(db, async () => {
        const owned = (await db.getAllAsync(`SELECT 1 FROM durable_outbox
          WHERE client_request_id=? AND json_extract(payload,'$.unconfirmed')`, id)).length;
        await remove(db);
        // Another row may still hold the pause. If none does, as after a failed
        // write of the failure itself, the follow-ups have to take it over.
        if (!owned && (await db.getAllAsync(`SELECT 1 FROM durable_outbox
          WHERE json_extract(payload,'$.threadId')=? AND json_extract(payload,'$.unconfirmed')`,
          pause.threadId)).length) return;
        await db.runAsync(`UPDATE durable_outbox SET payload=json_set(payload,'$.unconfirmed',json('true'))
          WHERE state='pending' AND json_extract(payload,'$.threadId')=?`, pause.threadId);
      }));
    }
    if (!pause) return settle(remove);
    // Only the active session may resume sends. Commit both changes together.
    return access(db => transaction(db, async () => {
      await remove(db);
      await clearPause(db, pause.threadId);
    }));
  };
  // A held row belongs to another address. Only confirmHeld or discard may move it.
  const markFailed = (id: string, error: string, pause = false) => settle(async db => {
    await db.runAsync(
      `UPDATE durable_outbox SET state='failed',error=?,payload=json_set(payload,'$.unconfirmed',json(?))
       WHERE client_request_id=? AND state='pending'`, error, JSON.stringify(pause), id);
  });
  // One transaction: the new ID keeps the row's rowid, which is the restore order.
  const requeue: DurableOutbox['requeue'] = (id, newId) => access(async db => {
    const next = newId ? uuid() : id;
    let paused = false;
    let ahead: string[] = [];
    await transaction(db, async () => {
      const rows = await db.getAllAsync<{ thread: string; position: number }>(
        `UPDATE durable_outbox SET client_request_id=?,state='pending',error=NULL,
         payload=json_remove(payload,'$.unconfirmed') WHERE client_request_id=? AND state IN ('pending','failed')
         RETURNING json_extract(payload,'$.threadId') AS thread,rowid AS position`, next, id);
      if (!rows.length) throw new Error('Message can no longer be retried.');
      const [{ thread, position }] = rows;
      paused = !!(await db.getAllAsync(`SELECT 1 FROM durable_outbox
        WHERE json_extract(payload,'$.threadId')=? AND json_extract(payload,'$.unconfirmed')`, thread)).length;
      ahead = (await db.getAllAsync<{ id: string }>(`SELECT client_request_id AS id FROM durable_outbox
        WHERE state='pending' AND json_extract(payload,'$.threadId')=? AND rowid<?`, thread, position)).map(row => row.id);
    });
    return { id: next, paused, ahead };
  });

  const setDelivery = (id: string, mode: 'prompt' | 'steer', expected?: string) => access(async db => {
    const rows = await db.getAllAsync(
      `UPDATE durable_outbox SET payload=json_set(payload,'$.deliveryMode',?,'$.expectedRequestId',?)
       WHERE client_request_id=? AND state='pending' RETURNING client_request_id`, mode, expected ?? null, id);
    if (!rows.length) throw new Error('Message is no longer pending.');
  });
  const resumeThread = (thread: string) => access(db => clearPause(db, thread));

  async function flush() {
    const rows = await list();
    const blocked = new Set(rows.filter(r => r.unconfirmed).map(r => r.threadId));
    let transient: Error | undefined;
    for (const item of rows) {
      if (item.state !== 'pending' || blocked.has(item.threadId)) continue;
      const { clientRequestId: requestId, threadId, prompt, uploadIds } = item;
      // A queued discard can happen while an earlier prompt is in flight.
      const pending = await access(db => db.getAllAsync(
        "SELECT 1 FROM durable_outbox WHERE client_request_id=? AND state='pending'", requestId));
      if (!pending.length) continue;
      if (unboundSteer(item)) {
        const followUps = rows.some(r => r !== item && r.state === 'pending' && r.threadId === threadId);
        await markFailed(requestId, UNBOUND_STEER, followUps);
        if (followUps) blocked.add(threadId);
        continue;
      }
      try {
        if (item.deliveryMode === 'steer') {
          await client.steerThread(threadId, prompt, requestId, item.expectedRequestId!);
        } else {
          await client.sendPrompt(threadId, prompt, { requestId, uploadIds });
        }
      } catch (error) {
        if (!(error instanceof DaemonError || error instanceof InvalidDaemonResponse)) throw error;
        if (item.deliveryMode === 'steer' && error instanceof DaemonError && error.status === 409
            && (error.code === 'steer_turn_mismatch' || error.code === 'thread_idle')) {
          await setDelivery(requestId, 'prompt');
          blocked.add(threadId);
          transient ??= error;
          continue;
        }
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
    drafts: {
      id: uuid,
      list: () => access(async db => (await db.getAllAsync<{ payload: string }>(
        'SELECT payload FROM drafts ORDER BY rowid DESC')).map(row => JSON.parse(row.payload))),
      save: draft => access(async db => {
        if (draft.text || draft.uploadIds?.length) {
          await db.runAsync('INSERT OR REPLACE INTO drafts VALUES (?,?,?)',
            draft.id, draft.threadId, JSON.stringify(draft));
        } else await db.runAsync('DELETE FROM drafts WHERE id=? AND threadId=?', draft.id, draft.threadId);
      }),
    },
    enqueue({ threadId, prompt, uploadIds, deliveryMode = 'prompt', expectedRequestId }, draftId) {
      if (!threadId.trim() || !prompt.trim()) return Promise.reject(new Error('Empty thread or prompt.'));
      const id = uuid();
      const payload = JSON.stringify({ threadId, prompt, uploadIds, deliveryMode, expectedRequestId });
      return access(async db => {
        await transaction(db, async () => {
          await db.runAsync("INSERT INTO durable_outbox VALUES (?,?,?,'pending',NULL)", id, payload, Date.now());
          if (draftId) await db.runAsync('DELETE FROM drafts WHERE id=? AND threadId=?', draftId, threadId);
        });
        return id;
      });
    },
    list, discard, markFailed, requeue, setDelivery, resumeThread,
    flush: () => drain(flush),
    confirmHeld(destination) {
      return access(async db => {
        if (destination !== url) throw new Error('Confirm the current server address.');
        await db.execAsync("UPDATE durable_outbox SET state='pending' WHERE state='held'");
      });
    },
  };
}
