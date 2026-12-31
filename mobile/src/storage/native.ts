import { randomUUID } from 'expo-crypto';
import { fetch } from 'expo/fetch';
import * as SecureStore from 'expo-secure-store';
import * as SQLite from 'expo-sqlite';
import { Platform } from 'react-native';
import { safeDeviceName } from './deviceName';
import { openHostProfiles, type ProfileStorage } from './hostProfiles';
import type { SecureStorage, SecureStorageOptions } from './legacyConnection';

// SQLite is plaintext in the app sandbox (Android backups disabled). To enable
// SQLCipher, rebuild with expo-sqlite useSQLCipher, provision separate random
// keys in SecureStore per file, key each handle BEFORE schema access and migrate
// existing files via sqlcipher_export. Never derive a key from a bearer token.
const deviceName = safeDeviceName(Platform.OS === 'android' ? Platform.constants?.Model : 'iPhone or iPad');

let opening: Promise<ProfileStorage> | undefined;
export function openMobileStorage(secure: SecureStorage = SecureStore, options: SecureStorageOptions = {
  keychainAccessible: SecureStore.WHEN_UNLOCKED_THIS_DEVICE_ONLY,
}): Promise<ProfileStorage> {
  return opening ??= openHostProfiles({
    sqlite: SQLite, secure, options, uuid: randomUUID, transport: fetch, deviceName,
    onClose: () => { opening = undefined; },
  }).catch(error => {
    opening = undefined;
    throw error;
  });
}
