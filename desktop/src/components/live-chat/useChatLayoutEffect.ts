import { useEffect, useLayoutEffect } from "react";

// Client-side dispatch and cancellation must run before the next interaction.
// Static markup renders have no queue to drain or subscriptions to release.
export const useChatLayoutEffect = typeof window === "undefined" ? useEffect : useLayoutEffect;
