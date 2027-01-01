import { useEffect, useLayoutEffect } from "react";

/// Use useLayoutEffect in browser/WebView2 (so the shell captures focus before modal effects run)
/// while avoiding React SSR warnings in renderToStaticMarkup unit tests.
export const useIsomorphicLayoutEffect = typeof window !== "undefined" ? useLayoutEffect : useEffect;
