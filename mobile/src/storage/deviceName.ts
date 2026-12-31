const MAX_CHARS = 64;
export const DEFAULT_DEVICE_NAME = 'Orbis phone app';

/** The name the owner sees in Orbis Settings. The daemon refuses an empty or longer one, or control characters. */
export function safeDeviceName(raw: unknown) {
  if (typeof raw !== 'string') return DEFAULT_DEVICE_NAME;
  const name = Array.from(raw.replace(/\p{Cc}/gu, '').trim()).slice(0, MAX_CHARS).join('').trim();
  return name || DEFAULT_DEVICE_NAME;
}
