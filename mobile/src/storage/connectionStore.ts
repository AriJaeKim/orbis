import { type Connection, validateConnection } from '../api/connection';

export interface SecureStorage {
  getItemAsync(key: string): Promise<string | null>;
  setItemAsync(key: string, value: string): Promise<void>;
  deleteItemAsync(key: string): Promise<void>;
}

const KEY = 'orbis.connection.v1';

export function createConnectionStore(storage: SecureStorage) {
  return {
    async load(): Promise<Connection | null> {
      const stored = await storage.getItemAsync(KEY);
      if (stored === null) return null;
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
        throw new Error('The saved connection is invalid. Enter your connection again.');
      }
    },
    async save(connection: Connection) {
      await storage.setItemAsync(KEY, JSON.stringify(validateConnection(connection)));
    },
    async clear() {
      await storage.deleteItemAsync(KEY);
    },
  };
}
