/// Last good daemon reply per source, so a view that mounts again paints it at once and revalidates behind it.
/// Keyed by the client or loader object itself: a different daemon client never sees another one's data.
const cache = new WeakMap<object, unknown>();

export const readView = <T>(source: object): T | null => (cache.get(source) as T | undefined) ?? null;

export function writeView(source: object, data: unknown): void {
  if (data === null) cache.delete(source);
  else cache.set(source, data);
}
