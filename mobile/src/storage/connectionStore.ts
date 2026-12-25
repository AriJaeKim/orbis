import { type Connection, validateConnection } from '../api/connection';

export interface SecureStorageOptions {
  keychainAccessible?: number;
}

export interface SecureStorage {
  getItemAsync(key: string, options?: SecureStorageOptions): Promise<string | null>;
  setItemAsync(key: string, value: string, options?: SecureStorageOptions): Promise<void>;
  deleteItemAsync(key: string, options?: SecureStorageOptions): Promise<void>;
}

const KEY = 'orbis.connection.v1';

export function createConnectionStore(storage: SecureStorage, options?: SecureStorageOptions) {
  return {
    async load(): Promise<Connection | null> {
      const stored = options
        ? await storage.getItemAsync(KEY, options)
        : await storage.getItemAsync(KEY);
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
      const serialized = JSON.stringify(validateConnection(connection));
      if (options) await storage.setItemAsync(KEY, serialized, options);
      else await storage.setItemAsync(KEY, serialized);
    },
    async clear() {
      if (options) await storage.deleteItemAsync(KEY, options);
      else await storage.deleteItemAsync(KEY);
    },
  };
}
