import { useEffect, useRef, useState } from "react";

const NEARBY_MARGIN = "300px";

/** Turns true, and stays so, once the element comes near the viewport. */
export function useNearby<T extends Element>() {
  const ref = useRef<T>(null);
  const [nearby, setNearby] = useState(typeof IntersectionObserver === "undefined");

  // eslint-disable-next-line no-restricted-syntax -- only the browser knows what the reader scrolls near.
  useEffect(() => {
    if (nearby || !ref.current) return;
    const observer = new IntersectionObserver(entries => {
      if (entries.some(entry => entry.isIntersecting)) setNearby(true);
    }, { rootMargin: NEARBY_MARGIN });
    observer.observe(ref.current);
    return () => observer.disconnect();
  }, [nearby]);

  return { ref, nearby };
}
