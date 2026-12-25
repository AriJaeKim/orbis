import { useEffect } from "react";

/// Fetches the view chunks while the app is idle, so a first visit does not flash an empty frame.
export function useIdlePreload(loaders: readonly (() => void)[]): void {
  // eslint-disable-next-line no-restricted-syntax -- external sync: schedule chunk loads with the browser.
  useEffect(() => {
    const run = () => loaders.forEach((load) => load());
    if (typeof window.requestIdleCallback === "function") {
      const id = window.requestIdleCallback(run, { timeout: 4000 });
      return () => window.cancelIdleCallback(id);
    }
    const id = window.setTimeout(run, 1500);
    return () => window.clearTimeout(id);
  }, [loaders]);
}
