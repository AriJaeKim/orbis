import { isLiveTauri, isOfflineError } from "../api";
import { isBrowserDaemonActive } from "../browserDaemonTransport";
import { errorCode, errorText } from "../format";
import { shareSnapshot } from "../pollSnapshot";

/// Live command state: demo fallback is populated ONLY when truly offline (!isTauri()).
/// Live Tauri errors preserve previously loaded live data without clobbering it with demo metrics.
export interface LoadState<T> {
  data: T | null;
  offline: string | null;
  error: string | null;
  errorCode: string | null;
}

export function applyLoadResult<T>(
  result: PromiseSettledResult<T>,
  previous: LoadState<T> | null,
  fallback: () => T,
  offlineEnv: boolean,
): LoadState<T> {
  if (result.status === "fulfilled") {
    return shareSnapshot(previous, { data: result.value, offline: null, error: null, errorCode: null })!;
  }
  const err = result.reason;
  if (offlineEnv && isOfflineError(err)) {
    return { data: fallback(), offline: errorText(err), error: null, errorCode: null };
  }
  const preservedLive = previous !== null && previous.offline === null && previous.data !== null ? previous.data : null;
  return shareSnapshot(previous, { data: preservedLive, offline: null, error: errorText(err), errorCode: errorCode(err) })!;
}

export async function loadResource<T>(
  fetch: () => Promise<T>,
  fallback: () => T,
  previous: LoadState<T> | null = null,
  offlineEnv: boolean = !isLiveTauri() && !isBrowserDaemonActive(),
): Promise<LoadState<T>> {
  const [settled] = await Promise.allSettled([fetch()]);
  return applyLoadResult(settled, previous, fallback, offlineEnv);
}
