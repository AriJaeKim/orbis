import { type Connection, validateConnection, validateServerUrl } from '../api/connection';
import type { DaemonFetch } from '../api/daemonClient';
import { bindHost } from '../api/hostSession';
import { holdForUrlChange, initializeCache } from './cacheDb';
import { DEFAULT_DEVICE_NAME } from './deviceName';
import { createLegacyConnectionStore, InvalidLegacyConnection, type SecureStorage, type SecureStorageOptions } from './legacyConnection';
import { type Access, type Database, type SQLite, serial, transaction } from './sql';
import type { HostInput, HostProfile, HostProfiles, HostSession } from './types';

interface Dependencies {
  sqlite: SQLite;
  secure: SecureStorage;
  options?: SecureStorageOptions;
  transport: DaemonFetch;
  uuid(): string;
  /** Shown to the owner in Orbis Settings, where this phone can be disconnected. */
  deviceName?: string;
  onClose?(): void;
}

const fields = 'uuid,name,url,allowPrivateHttp,createdAt,lastConnectedAt';
type Row = Omit<HostProfile, 'allowPrivateHttp'> & { allowPrivateHttp: number };
const profile = (row: Row): HostProfile => Object.freeze({ ...row, allowPrivateHttp: row.allowPrivateHttp === 1 });
function key(uuid: string) {
  if (!/^[a-f\d]{8}-(?:[a-f\d]{4}-){3}[a-f\d]{12}$/i.test(uuid)) throw new Error('Invalid profile ID.');
  return 'orbis.host.' + uuid;
}

function normalize(input: HostInput) {
  const name = input.name.trim();
  if (!name) throw new Error('Enter a host name.');
  const { serverUrl: url, token, allowPrivateHttp } = validateConnection({ ...input, serverUrl: input.url });
  return { name, url, token, allowPrivateHttp };
}

export interface ProfileStorage extends HostProfiles {
  pendingCleanup(): Promise<number>;
  retryCleanup(): Promise<void>;
  connection: {
    load(): Promise<Connection | null>;
    save(candidate: Connection): Promise<void>;
    clear(): Promise<void>;
  };
}

export async function openHostProfiles(deps: Dependencies): Promise<ProfileStorage> {
  const { sqlite, secure, options } = deps;
  const db = await sqlite.openDatabaseAsync('orbis.profiles.db');
  const queue = serial();
  let closed = false;
  let current: { session: HostSession; abort: AbortController; cache: Database } | undefined;
  function run<T>(work: () => Promise<T>) {
    return queue(() => {
      if (closed) throw new Error('Storage closed.');
      return work();
    });
  }
  async function invalidate(id?: string) {
    if (!current || (id && current.session.profile.uuid !== id)) return;
    current.abort.abort();
    await current.cache.closeAsync();
    current = undefined;
  }

  async function find(id: string) {
    const [row] = await db.getAllAsync<Row>('SELECT ' + fields + ' FROM profiles WHERE uuid=? AND deleting=0', id);
    if (!row) throw new Error('Unknown host profile.');
    return profile(row);
  }

  async function credential(host: HostProfile) {
    const raw = await secure.getItemAsync(key(host.uuid), options);
    let saved;
    try { saved = raw && JSON.parse(raw); }
    catch { throw new Error('Re-enter this host credential.'); }
    // If an edit was interrupted between stores, never send the new token to the old URL.
    if (saved?.url !== host.url || typeof saved.token !== 'string') throw new Error('Re-enter this host credential.');
    return saved.token as string;
  }

  async function purge(id: string) {
    await invalidate(id);
    await secure.deleteItemAsync(key(id), options);
    const file = key(id) + '.db';
    // Expo rejects deletion of a missing file. Materialize even a never-opened
    // profile, making recovery after an interrupted deletion idempotent.
    const cache = await sqlite.openDatabaseAsync(file);
    // Force SQLite to recover a hot rollback journal before Android unlinks the file.
    try { await cache.getAllAsync('PRAGMA user_version'); }
    finally { await cache.closeAsync(); }
    await sqlite.deleteDatabaseAsync(file);
  }

  async function purgeAndForget(id: string, retryLater = false) {
    try { await purge(id); }
    catch (error) {
      if (retryLater) return;
      throw error;
    }
    // Registry failures must surface even when one host's files are unavailable.
    await db.runAsync('DELETE FROM profiles WHERE uuid=?', id);
  }

  const pending = () => db.getAllAsync<Row>('SELECT uuid FROM profiles WHERE deleting=1');
  async function sweep() {
    for (const { uuid } of await pending()) {
      await purgeAndForget(uuid, true);
    }
  }

  async function add(input: HostInput, migrating = false) {
    const { name, url, token, allowPrivateHttp } = normalize(input);
    const id = deps.uuid();
    const tokenKey = key(id);
    // Unfinished creations are collected by the same startup sweep as removals.
    await db.runAsync(`INSERT INTO profiles(uuid,name,url,allowPrivateHttp,createdAt,deleting)
      VALUES (?,?,?,?,?,1)`, id, name, url, Number(allowPrivateHttp), Date.now());
    try {
      await secure.setItemAsync(tokenKey, JSON.stringify({ url, token }), options);
      await db.runAsync(`UPDATE profiles SET deleting=0, migrated=?,
        active=NOT EXISTS(SELECT 1 FROM profiles WHERE active=1) WHERE uuid=?`, Number(migrating), id);
    } catch (error) {
      await purgeAndForget(id);
      throw error;
    }
    return find(id);
  }

  async function edit(id: string, changes: Partial<HostInput>) {
    const old = await find(id);
    const url = validateServerUrl(changes.url ?? old.url, changes.allowPrivateHttp ?? old.allowPrivateHttp);
    const moved = url !== old.url;
    if (moved && !changes.token) throw new Error('Enter the credential for the new address.');
    const { token, name, allowPrivateHttp } = normalize({
      name: changes.name ?? old.name, url, allowPrivateHttp: changes.allowPrivateHttp ?? old.allowPrivateHttp,
      token: changes.token ?? await credential(old),
    });
    await invalidate(id);
    if (moved) {
      const cache = await sqlite.openDatabaseAsync(key(id) + '.db');
      try {
        await initializeCache(cache);
        await holdForUrlChange(cache);
      } finally { await cache.closeAsync(); }
    }
    if (changes.token !== undefined) {
      await secure.setItemAsync(key(id), JSON.stringify({ url, token }), options);
    }
    await db.runAsync('UPDATE profiles SET name=?,url=?,allowPrivateHttp=?,lastConnectedAt=? WHERE uuid=?',
      name, url, Number(allowPrivateHttp), moved ? null : old.lastConnectedAt, id);
    return find(id);
  }

  // Local only: the ended session's client can no longer send. A deleted host stays deleted.
  async function settleLate<T>(id: string, work: (db: Database) => Promise<T>) {
    await find(id);
    if (current?.session.profile.uuid === id) return work(current.cache);
    const cache = await sqlite.openDatabaseAsync(key(id) + '.db');
    try {
      await initializeCache(cache);
      return await work(cache);
    } finally { await cache.closeAsync(); }
  }

  async function selected() {
    const [row] = await db.getAllAsync<Row>('SELECT ' + fields + ' FROM profiles WHERE active=1 AND deleting=0');
    return row ? profile(row) : null;
  }

  async function remove(id: string) {
    const [row] = await db.getAllAsync('SELECT uuid FROM profiles WHERE uuid=?', id);
    if (!row) throw new Error('Unknown host profile.');
    await db.runAsync('UPDATE profiles SET active=0,deleting=1 WHERE uuid=?', id);
    await purgeAndForget(id);
  }

  async function select(id: string) {
    if (current?.session.profile.uuid === id) return current.session;
    const host = await find(id);
    const token = await credential(host);
    const cache = await sqlite.openDatabaseAsync(key(id) + '.db');
    try {
      await initializeCache(cache);
      const abort = new AbortController();
      const access: Access = work => run(async () => {
        if (abort.signal.aborted) throw new Error('Inactive profile.');
        return work(cache);
      });
      // A refusal or a cancel can queue behind the switch that ends this session.
      // Dropping that write would leave the row pending, and a restart would send it.
      const settle: Access = work => run(() => abort.signal.aborted ? settleLate(id, work) : work(cache));
      const session = bindHost(host, token, deps.transport, deps.uuid, abort.signal, access, settle, () =>
        access(async () => {
          await db.runAsync('UPDATE profiles SET lastConnectedAt=? WHERE uuid=?', Date.now(), id);
          return find(id);
        }), deps.deviceName ?? DEFAULT_DEVICE_NAME, deviceKey =>
        access(() => secure.setItemAsync(key(id), JSON.stringify({ url: host.url, token: deviceKey }), options)));
      await invalidate();
      await transaction(db, async () => {
        await db.execAsync('UPDATE profiles SET active=0 WHERE active=1');
        await db.runAsync('UPDATE profiles SET active=1 WHERE uuid=?', id);
      });
      current = { session, abort, cache };
      return session;
    } catch (error) {
      await cache.closeAsync();
      throw error;
    }
  }

  try {
    await db.execAsync(`
      CREATE TABLE IF NOT EXISTS profiles(uuid TEXT PRIMARY KEY, name TEXT NOT NULL, url TEXT NOT NULL,
        allowPrivateHttp INTEGER NOT NULL, createdAt INTEGER NOT NULL, lastConnectedAt INTEGER,
        active INTEGER DEFAULT 0, deleting INTEGER DEFAULT 0, migrated INTEGER DEFAULT 0);
      CREATE UNIQUE INDEX IF NOT EXISTS selected ON profiles(active) WHERE active=1;
    `);
    await sweep();
    const legacy = createLegacyConnectionStore(secure, options);
    const saved = await legacy.load().catch(async error => {
      // Invalid saved bytes can be replaced. A locked keystore must still surface.
      if (!(error instanceof InvalidLegacyConnection)) throw error;
      try { await legacy.clear(); }
      catch { /* Retry invalid-record cleanup on next open without blocking Settings. */ }
      return null;
    });
    if (saved) {
      // Keep the marker until both old keys are gone, even across a process kill.
      const migrated = await db.getAllAsync('SELECT uuid FROM profiles WHERE migrated=1');
      if (!migrated.length) await add({ ...saved, name: new URL(saved.serverUrl).host, url: saved.serverUrl }, true);
      await legacy.clear();
    }
    await db.execAsync('UPDATE profiles SET migrated=0 WHERE migrated=1');
  } catch (error) {
    await db.closeAsync();
    throw error;
  }

  return {
    pendingCleanup: () => run(async () => (await pending()).length),
    retryCleanup: () => run(sweep),
    list: () => run(async () => (await db.getAllAsync<Row>(
      'SELECT ' + fields + ' FROM profiles WHERE deleting=0 ORDER BY rowid')).map(profile)),
    active: () => run(async () => {
      const row = await selected();
      return row ? select(row.uuid) : null;
    }),
    add: input => run(() => add(input)),
    edit: (id, changes) => run(() => edit(id, changes)),
    switchTo: id => run(() => select(id)),
    remove: id => run(() => remove(id)),
    // Compatibility for the single-connection Settings screen until Wave 3D.
    // Never re-create the legacy SecureStore entry after migration.
    connection: {
      load: () => run(async () => {
        const host = await selected();
        if (!host) return null;
        return validateConnection({ serverUrl: host.url, allowPrivateHttp: host.allowPrivateHttp,
          token: await credential(host) });
      }),
      save: candidate => run(async () => {
        const host = await selected();
        const { serverUrl: url, token, allowPrivateHttp } = validateConnection(candidate);
        if (host) await edit(host.uuid, { url, token, allowPrivateHttp });
        else await add({ name: new URL(url).host, url, token, allowPrivateHttp });
      }),
      clear: () => run(async () => {
        const host = await selected();
        if (host) await remove(host.uuid);
      }),
    },
    close: () => run(async () => {
      await invalidate();
      await db.closeAsync();
      closed = true;
      deps.onClose?.();
    }),
  };
}
