import type { DaemonClient } from '../api/daemonClient';
import { formatCapabilities, formatPercent, UNKNOWN } from '../api/formatters';
import { Button, Card, Copy, Metric, Page, useReading } from '../ui';

export function FleetScreen({ client }: { client: DaemonClient }) {
  const balance = useReading(client.fetchDelegationBalance);
  return <Page title="Fleet" busy={balance.busy} refresh={balance.refresh}>
    <Button label="Refresh fleet" onPress={balance.refresh} disabled={balance.busy} />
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
  </Page>;
}
