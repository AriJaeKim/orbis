import { formatCapabilities, formatPercent, UNKNOWN } from '../api/formatters';
import { useClock } from '../components/HostBar';
import type { HostController, HostView } from '../components/hostController';
import { AGE_TICK_MS, savedCopy } from '../components/staleness';
import { Button, Card, Copy, Metric, Page, useReading } from '../ui';

export function FleetScreen({ view, controller, active }: {
  view: HostView; controller: HostController; active: boolean;
}) {
  const { client, snapshot, connection } = view;
  const balance = useReading(client.fetchDelegationBalance, undefined, active);
  const live = connection === 'live';
  const now = useClock(AGE_TICK_MS, active && !live);
  // Peers come from the synced cache, machines from their own request.
  const refresh = () => { void balance.refresh(); void controller.refresh(); };
  return <Page title="Fleet" busy={balance.busy} refresh={refresh}>
    <Button label="Refresh fleet" onPress={refresh} disabled={balance.busy} />
    {!!balance.error && <Copy tone="error">{balance.error}</Copy>}
    {balance.data?.length === 0 && <Copy tone="muted">No machines reported.</Copy>}
    {balance.data?.map(node => <Card key={node.id} title={node.id === 'local' ? 'Daemon host' : node.id}>
      <Metric label="Connection" value={node.reachable === null ? UNKNOWN : node.reachable ? 'Reachable' : 'Offline'} />
      <Metric label="CPU" value={formatPercent(node.cpu)} />
      <Metric label="RAM" value={formatPercent(node.ram)} />
      <Metric label="Active heavy jobs" value={node.jobs?.toString() ?? UNKNOWN} />
      <Copy tone="muted">Capabilities</Copy>
      <Copy>{formatCapabilities(node.capabilities)}</Copy>
    </Card>)}
    <Card title="Peers">
      {!live && <Copy tone="muted">{savedCopy(snapshot.lastSyncedAt, now)}</Copy>}
      {!snapshot.peers.length && <Copy tone="muted">
        {snapshot.lastSyncedAt === null ? UNKNOWN : 'No peers reported.'}</Copy>}
      {snapshot.peers.map(peer => <Metric key={peer.id} label={peer.id}
        value={live ? peer.status : 'Last known: ' + peer.status} />)}
    </Card>
  </Page>;
}
