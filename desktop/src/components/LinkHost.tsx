import { Suspense, lazy, useEffect, useState } from "react";
import { LINK_EVENT, type LinkRequest } from "../linkTargets";
import { PanelErrorBoundary } from "./PanelErrorBoundary";

type Shown = Exclude<LinkRequest, { kind: "pull_request" }>;

const LinkViewer = lazy(() => import("./LinkViewer").then(module => ({ default: module.LinkViewer })));

/** Opens the files, T3 threads and backlog items that links in messages name. One per app. */
export function LinkHost() {
  const [target, setTarget] = useState<Shown | null>(null);
  const close = () => setTarget(null);

  // eslint-disable-next-line no-restricted-syntax -- links are drawn deep in lazy transcripts.
  useEffect(() => {
    const open = (event: Event) => {
      const { detail } = event as CustomEvent<LinkRequest>;
      // Desktop has no pull request view. Leaving the event alone sends it to the browser.
      if (detail.kind === "pull_request") return;
      event.preventDefault();
      setTarget(detail);
    };
    window.addEventListener(LINK_EVENT, open);
    return () => window.removeEventListener(LINK_EVENT, open);
  }, []);

  if (!target) return null;
  return (
    <PanelErrorBoundary key={JSON.stringify(target)} modal name="Link" onDismiss={close}>
      <Suspense fallback={null}><LinkViewer target={target} onClose={close} /></Suspense>
    </PanelErrorBoundary>
  );
}
