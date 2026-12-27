// Poll results are immutable JSON trees. Reuse equal branches even when a
// sibling (for example snapshot_age_s) changes or object keys arrive reordered.
export function shareSnapshot<T>(previous: T, next: T): T {
  if (Object.is(previous, next)) return previous;
  if (!previous || !next || typeof previous !== "object" || typeof next !== "object"
    || Array.isArray(previous) !== Array.isArray(next)) return next;

  const keys = Object.keys(next) as (keyof T)[];
  let equal = keys.length === Object.keys(previous).length;
  let shared = next;
  for (const key of keys) {
    if (!Object.prototype.hasOwnProperty.call(previous, key)) {
      equal = false;
      continue;
    }
    const value = shareSnapshot(previous[key], next[key]);
    if (!Object.is(value, previous[key])) equal = false;
    if (!Object.is(value, next[key])) {
      if (shared === next) shared = (Array.isArray(next) ? [...next] : { ...next }) as typeof next;
      shared[key] = value;
    }
  }
  return equal ? previous : shared;
}
