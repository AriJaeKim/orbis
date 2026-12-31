import { useImperativeHandle, type Ref } from 'react';
import { formatCapabilities, formatPercent, UNKNOWN } from '../api/formatters';
import { useClock } from '../components/HostBar';
import type { HostView } from '../components/hostController';
import { AGE_TICK_MS, savedCopy } from '../components/staleness';
import { Copy, ListRow, Metric, useReading } from '../ui';

export function FleetScreen({ view, refresh, active }: {
  view: HostView; refresh: Ref<() => Promise<void>>; active: boolean;
}) {
  const { client, snapshot, connection } = view;
  const balance = useReading(client.fetchDelegationBalance, undefined, active);
  const live = connection === 'live';
  const now = useClock(AGE_TICK_MS, active && !live);
  // Peers come from the synced cache, machines from their own request.
  useImperativeHandle(refresh, () => balance.refresh, [balance.refresh]);
  return <>
    {balance.busy && !balance.data && <Copy tone="muted">Loading machines…</Copy>}
    {!!balance.error && <Copy tone="error">{balance.error}</Copy>}
    {balance.data?.length === 0 && <Copy tone="muted">No machines reported.</Copy>}
    {balance.data?.map(node => <ListRow key={node.id} title={node.id === 'local' ? 'Daemon host' : node.id}>
      <Metric label="Connection" value={node.reachable === null ? UNKNOWN : node.reachable ? 'Reachable' : 'Offline'} />
      <Metric label="CPU" value={formatPercent(node.cpu)} />
      <Metric label="RAM" value={formatPercent(node.ram)} />
      <Metric label="Active heavy jobs" value={node.jobs?.toString() ?? UNKNOWN} />
      <Copy tone="muted">Capabilities</Copy>
      <Copy>{formatCapabilities(node.capabilities)}</Copy>
    </ListRow>)}
    <ListRow title="Peers">
      {!live && <Copy tone="muted">{savedCopy(snapshot.lastSyncedAt, now)}</Copy>}
      {!snapshot.peers.length && <Copy tone="muted">
        {snapshot.lastSyncedAt === null ? UNKNOWN : 'No peers reported.'}</Copy>}
      {snapshot.peers.map(peer => <Metric key={peer.id} label={peer.id}
        value={live ? peer.status : 'Last known: ' + peer.status} />)}
    </ListRow>
  </>;
}
