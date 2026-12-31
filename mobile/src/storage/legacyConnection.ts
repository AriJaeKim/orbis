import { type Connection, validateConnection } from '../api/connection';

export interface SecureStorageOptions {
  keychainAccessible?: number;
}

export interface SecureStorage {
  getItemAsync(key: string, options?: SecureStorageOptions): Promise<string | null>;
  setItemAsync(key: string, value: string, options?: SecureStorageOptions): Promise<void>;
  deleteItemAsync(key: string, options?: SecureStorageOptions): Promise<void>;
}

const LEGACY_KEY = 'orbis.connection.v1';
const KEY = 'orbis.connection.v2';

export class InvalidLegacyConnection extends Error {}

function parseStoredConnection(stored: string): Connection {
  try {
    const value: unknown = JSON.parse(stored);
    if (typeof value !== 'object' || !value || !('serverUrl' in value) || !('token' in value)
      || typeof value.serverUrl !== 'string' || typeof value.token !== 'string') {
      throw new Error();
    }
    return validateConnection({
      serverUrl: value.serverUrl,
      token: value.token,
      allowPrivateHttp: 'allowPrivateHttp' in value && value.allowPrivateHttp === true,
    });
  } catch {
    throw new InvalidLegacyConnection('The saved connection is invalid. Enter your connection again.');
  }
}

export function createLegacyConnectionStore(storage: SecureStorage, options?: SecureStorageOptions) {
  const get = (key: string) =>
    options ? storage.getItemAsync(key, options) : storage.getItemAsync(key);
  const set = (key: string, value: string) =>
    options ? storage.setItemAsync(key, value, options) : storage.setItemAsync(key, value);
  const del = (key: string) =>
    options ? storage.deleteItemAsync(key, options) : storage.deleteItemAsync(key);
  const bestEffortDelete = async (key: string) => {
    try {
      await del(key);
    } catch {
      // Best-effort cleanup of the legacy key after v2 has been written.
    }
  };

  return {
    async load(): Promise<Connection | null> {
      const current = await get(KEY);
      if (current !== null) {
        const parsed = parseStoredConnection(current);
        await bestEffortDelete(LEGACY_KEY);
        return parsed;
      }
      const legacy = await get(LEGACY_KEY);
      if (legacy === null) return null;
      const parsed = parseStoredConnection(legacy);
      await set(KEY, JSON.stringify(parsed));
      await bestEffortDelete(LEGACY_KEY);
      return parsed;
    },
    async save(connection: Connection) {
      const serialized = JSON.stringify(validateConnection(connection));
      await set(KEY, serialized);
      await bestEffortDelete(LEGACY_KEY);
    },
    async clear() {
      const results = await Promise.allSettled([KEY, LEGACY_KEY].map(async key => del(key)));
      for (const result of results) if (result.status === 'rejected') throw result.reason;
    },
  };
}
