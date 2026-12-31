// Test-only Node entry point. The native module graph never imports node:sqlite.
import { randomUUID } from 'node:crypto';
import { mkdtempSync, rmSync, unlinkSync } from 'node:fs';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import type { TestContext } from 'node:test';
import type { DaemonFetch } from '../api/daemonClient';
import { V1_ROUTES } from '../generated/v1-client';
import { openHostProfiles } from './hostProfiles';
import type { SQLite } from './sql';
import type { ProfileStorage } from './hostProfiles';

export function nodeSQLite(directory: string): SQLite {
  return {
    async openDatabaseAsync(name) {
      const db = new DatabaseSync(join(directory, name));
      return {
        async execAsync(sql) { db.exec(sql); },
        async runAsync(sql, ...args) { db.prepare(sql).run(...args); },
        async getAllAsync<T>(sql: string, ...args: (string | number | null)[]) {
          return db.prepare(sql).all(...args) as T[];
        },
        async closeAsync() { db.close(); },
      };
    },
    async deleteDatabaseAsync(name) { unlinkSync(join(directory, name)); },
  };
}

/** Unless a test answers `pairing`, the daemon is one from before device keys. */
export function fixture(t: TestContext, api: DaemonFetch,
  pairing: DaemonFetch = async () => response({}, 404)) {
  const transport: DaemonFetch = (url, init) =>
    (new URL(url).pathname === V1_ROUTES.postPairingDevice ? pairing : api)(url, init);
  const directory = mkdtempSync(join(__dirname, '../../node_modules/orbis-sqlite-'));
  const sqlite = nodeSQLite(directory);
  const secrets = new Map<string, string>();
  const secure = {
    async getItemAsync(key: string) { return secrets.get(key) ?? null; },
    async setItemAsync(key: string, value: string) { secrets.set(key, value); },
    async deleteItemAsync(key: string) { secrets.delete(key); },
  };
  let profiles: ProfileStorage | undefined;
  async function close() {
    await profiles?.close();
    profiles = undefined;
  }
  t.after(async () => {
    await close();
    rmSync(directory, { recursive: true });
  });
  async function open() {
    await close();
    return profiles = await openHostProfiles({ sqlite, secure, transport, uuid: randomUUID });
  }
  const path = (id: string) => join(directory, 'orbis.host.' + id + '.db');
  return { open, close, path, directory, sqlite, secrets, secure };
}

export const input = (n = 1) => ({
  name: 'PC ' + n, url: 'http://100.64.0.' + n + ':39280', allowPrivateHttp: true, token: String(n).repeat(32),
});
export const response = (body: unknown, status = 200) => ({
  ok: status >= 200 && status < 300, status, json: async () => body,
});
