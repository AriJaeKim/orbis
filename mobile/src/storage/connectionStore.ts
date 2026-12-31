import type { Connection } from '../api/connection';
import type { SecureStorage, SecureStorageOptions } from './legacyConnection';
import { openMobileStorage } from './native';

export type { SecureStorage, SecureStorageOptions } from './legacyConnection';

export function createConnectionStore(storage: SecureStorage, options?: SecureStorageOptions) {
  const open = () => openMobileStorage(storage, options);
  return {
    load: async () => (await open()).connection.load(),
    save: async (candidate: Connection) => (await open()).connection.save(candidate),
    clear: async () => (await open()).connection.clear(),
  };
}
