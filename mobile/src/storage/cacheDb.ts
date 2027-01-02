import type { ProviderQuota, ThreadMessage, ThreadPage, ThreadSummary } from '../api/contracts';
import type { CacheSnapshot, Peer } from './types';
import { type Access, type Database, transaction } from './sql';

export async function initializeCache(db: Database) {
  await db.execAsync(`
    PRAGMA foreign_keys=ON;
    PRAGMA journal_mode=DELETE;
    PRAGMA synchronous=FULL;
    CREATE TABLE IF NOT EXISTS drafts(id TEXT PRIMARY KEY, threadId TEXT NOT NULL, payload TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS threads(id TEXT PRIMARY KEY, position INTEGER, data TEXT, olderCursor TEXT);
    CREATE TABLE IF NOT EXISTS messages(
      threadId TEXT REFERENCES threads(id) ON DELETE CASCADE,
      id TEXT NOT NULL, position INTEGER, data TEXT, PRIMARY KEY(threadId,id));
    CREATE TABLE IF NOT EXISTS quotas(provider TEXT PRIMARY KEY, data TEXT);
    CREATE TABLE IF NOT EXISTS peers(id TEXT PRIMARY KEY, data TEXT);
    CREATE TABLE IF NOT EXISTS sync_cursors(
      singleton INTEGER PRIMARY KEY CHECK(singleton=1), lastEventId TEXT, lastSyncedAt INTEGER);
    INSERT OR IGNORE INTO sync_cursors(singleton) VALUES (1);
    CREATE TABLE IF NOT EXISTS durable_outbox(
      client_request_id TEXT PRIMARY KEY, payload TEXT NOT NULL, createdAt INTEGER NOT NULL,
      state TEXT NOT NULL CHECK(state IN ('pending','held','failed')), error TEXT);
    CREATE TEMP TABLE IF NOT EXISTS tails(id TEXT PRIMARY KEY, page TEXT NOT NULL);
  `);
}

/** Another address can be another daemon. Drop what the old one said and hold what was written for it. */
export async function holdForUrlChange(db: Database) {
  await transaction(db, async () => {
    await db.execAsync(`
      UPDATE durable_outbox SET state='held',error=NULL WHERE state IN ('pending','failed');
      DELETE FROM drafts;
      DELETE FROM messages;
      DELETE FROM threads;
      DELETE FROM quotas;
      DELETE FROM peers;
      UPDATE sync_cursors SET lastEventId=NULL, lastSyncedAt=NULL;
    `);
  });
}

type JsonRow = { data: string };
async function readRows<T>(db: Database, sql: string, ...args: string[]): Promise<T[]> {
  return (await db.getAllAsync<JsonRow>(sql, ...args)).map(row => JSON.parse(row.data));
}

export function cacheDb(access: Access) {
  function snapshot(): Promise<CacheSnapshot> {
    return access(async db => {
      const [cursor] = await db.getAllAsync<Pick<CacheSnapshot, 'lastEventId' | 'lastSyncedAt'>>(
        'SELECT lastEventId, lastSyncedAt FROM sync_cursors');
      return {
        ...cursor,
        threads: await readRows<ThreadSummary>(db, 'SELECT data FROM threads ORDER BY position'),
        quotas: await readRows<ProviderQuota>(db, 'SELECT data FROM quotas ORDER BY rowid'),
        peers: await readRows<Peer>(db, 'SELECT data FROM peers ORDER BY rowid'),
      };
    });
  }

  function tail(id: string): Promise<ThreadPage | null> {
    return access(async db => {
      const [thread] = await db.getAllAsync<{ olderCursor: string | null }>(
        'SELECT olderCursor FROM threads WHERE id=?', id);
      if (!thread) return null;
      const messages = await readRows<ThreadMessage>(db,
        'SELECT data FROM messages WHERE threadId=? ORDER BY position', id);
      return { ...thread, messages };
    });
  }

  // Stage one page at a time, off the JS heap. A dropped page or process
  // leaves the previous complete snapshot and replay cursor together.
  const clear = () => access(db => db.execAsync('DELETE FROM tails'));
  const stage = (id: string, page: ThreadPage) => access(async db => {
    await db.runAsync('INSERT INTO tails VALUES (?,?)', id, JSON.stringify(page));
  });

  /** An undefined lastEventId keeps the replay cursor where it is. */
  function publish(lastEventId: string | null | undefined, listing?: Pick<CacheSnapshot, 'threads' | 'quotas' | 'peers'>) {
    return access(db => transaction(db, async () => {
      if (listing) {
        await db.execAsync('UPDATE threads SET position=NULL; DELETE FROM quotas; DELETE FROM peers;');
        await db.runAsync(`INSERT INTO threads(id,position,data)
          SELECT json_extract(value,'$.id'),key,value FROM json_each(?) WHERE true
          ON CONFLICT(id) DO UPDATE SET position=excluded.position,data=excluded.data`,
          JSON.stringify(listing.threads));
        await db.execAsync('DELETE FROM threads WHERE position IS NULL');
        await db.runAsync("INSERT INTO quotas SELECT json_extract(value,'$.provider'),value FROM json_each(?)",
          JSON.stringify(listing.quotas));
        await db.runAsync("INSERT INTO peers SELECT json_extract(value,'$.id'),value FROM json_each(?)",
          JSON.stringify(listing.peers));
      }
      await db.execAsync(`
        DELETE FROM messages WHERE threadId IN (SELECT id FROM tails);
        UPDATE threads SET data=json_remove(data,'$.tailStale'),
          olderCursor=(SELECT json_extract(page,'$.olderCursor') FROM tails WHERE tails.id=threads.id)
          WHERE id IN (SELECT id FROM tails);
        INSERT INTO messages
          SELECT tails.id,json_extract(m.value,'$.id'),m.key,m.value
          FROM tails,json_each(tails.page,'$.messages') AS m;
        DELETE FROM tails;
      `);
      await db.runAsync('UPDATE sync_cursors SET lastSyncedAt=?', Date.now());
      if (lastEventId !== undefined) await db.runAsync('UPDATE sync_cursors SET lastEventId=?', lastEventId);
    }));
  }

  const checkpoint = (id: string | null) => access(async db => {
    await db.runAsync('UPDATE sync_cursors SET lastEventId=?', id);
  });
  const hasThread = (id: string) => access(async db =>
    (await db.getAllAsync('SELECT 1 FROM threads WHERE id=?', id)).length === 1);
  return { snapshot, tail, hasThread, clear, stage, publish, checkpoint };
}
export type CacheDb = ReturnType<typeof cacheDb>;
