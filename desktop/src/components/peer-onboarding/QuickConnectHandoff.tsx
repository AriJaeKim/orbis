// The live Quick Connect panel inside setup. Setup reads provider state again only when asked to.
import { useEffect, useState } from "react";
import { testProviderConnection } from "../../panelWiringActions";
import { loadProviderAuth } from "../../panelWorkbench/panelFeeds";
import { ProviderConnectPanel } from "../provider-connect/ProviderConnectPanel";

type Feed = Awaited<ReturnType<typeof loadProviderAuth>>;

export default function QuickConnectHandoff() {
  const [feed, setFeed] = useState<Feed | null>(null);
  const [failed, setFailed] = useState(false);
  // eslint-disable-next-line no-restricted-syntax -- external sync: read provider sign-in status when the panel opens.
  useEffect(() => {
    let live = true;
    loadProviderAuth().then((next) => { if (live) setFeed(next); }, () => { if (live) setFailed(true); });
    return () => { live = false; };
  }, []);
  return (
    <>
      {failed && <p className="banner warn" role="status">Provider sign-in status is unavailable. Unknown is shown below.</p>}
      <ProviderConnectPanel observations={feed?.observations} onTestConnection={(id) => testProviderConnection(id)} />
    </>
  );
}
