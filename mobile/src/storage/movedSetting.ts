import type { SecureStorage, SecureStorageOptions } from './legacyConnection';
import { serial } from './sql';

export interface Preferences {
  getItem(key: string): Promise<string | null>;
  setItem(key: string, value: string): Promise<unknown>;
}

/** A setting that is not a secret. Older builds kept it in the Keystore; the first read moves it. */
export function movedSetting(key: string, preferences: Preferences,
  keystore: Pick<SecureStorage, 'getItemAsync' | 'deleteItemAsync'>, options: SecureStorageOptions) {
  // A save made during the move must land after it, not under the old value.
  const ordered = serial();
  return {
    load: () => ordered(async () => {
      const saved = await preferences.getItem(key);
      if (saved !== null) return saved;
      const legacy = await keystore.getItemAsync(key, options);
      if (legacy === null) return null;
      try {
        await preferences.setItem(key, legacy);
        await keystore.deleteItemAsync(key, options);
      } catch { /* The old copy stays in use until a later move succeeds. */ }
      return legacy;
    }),
    save: (value: string) => ordered(async () => { await preferences.setItem(key, value); }),
  };
}
