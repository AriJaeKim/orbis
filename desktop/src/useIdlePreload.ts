import { useSyncExternalStore } from "react";

// Nothing is preloaded at idle: a chunk is fetched on intent (hover or focus) or on first use.
// The hidden-window rule lives here too: no interval runs while the page is hidden, and the event stream stays
// open only while a reply is still arriving.

export function intentProps(preload: () => void) {
  return { onMouseEnter: preload, onFocus: preload };
}

export function isPageHidden(): boolean {
  return typeof document !== "undefined" && document.hidden === true;
}

function subscribeVisibility(onChange: () => void): () => void {
  document.addEventListener("visibilitychange", onChange);
  return () => document.removeEventListener("visibilitychange", onChange);
}

export function usePageHidden(): boolean {
  return useSyncExternalStore(subscribeVisibility, isPageHidden, () => false);
}

/// `setInterval` that is cleared while the page is hidden. On return it ticks once (unless the caller already
/// refreshes on visibility) and restarts. Returns the stop function.
export function startVisibleInterval(tick: () => void, ms: number, tickOnResume = true): () => void {
  let timer: ReturnType<typeof setInterval> | null = null;
  const pause = () => {
    if (timer !== null) clearInterval(timer);
    timer = null;
  };
  const resume = () => { timer = setInterval(tick, ms); };
  const onVisibility = () => {
    if (isPageHidden()) pause();
    else if (timer === null) {
      if (tickOnResume) tick();
      resume();
    }
  };
  if (!isPageHidden()) resume();
  document.addEventListener("visibilitychange", onVisibility);
  return () => {
    pause();
    document.removeEventListener("visibilitychange", onVisibility);
  };
}
