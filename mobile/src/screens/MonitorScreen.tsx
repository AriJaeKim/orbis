import { useImperativeHandle, type Ref } from 'react';
import { formatMemory, formatPercent, formatReset, UNKNOWN } from '../api/formatters';
import { useClock } from '../components/HostBar';
import type { HostView } from '../components/hostController';
import { savedCopy } from '../components/staleness';
import { Copy, ListRow, Metric, useReading } from '../ui';

const MONITOR_REFRESH_MS = 15_000;
const CLOCK_TICK_MS = 1_000;
const MAX_SAMPLE_AGE_MS = 30_000;
const PROVIDER_NAMES: Record<string, string> = { claude: 'Claude', codex: 'Codex', gemini: 'Gemini' };

export function MonitorScreen({ view, refresh, active }: {
  view: HostView; refresh: Ref<() => Promise<void>>; active: boolean;
}) {
  const { client, snapshot } = view;
  const quotas = useReading(client.fetchStatus, MONITOR_REFRESH_MS, active);
  const resources = useReading(client.fetchResources, MONITOR_REFRESH_MS, active);
  const now = useClock(CLOCK_TICK_MS, active);
  const sample = resources.data;
  const fresh = sample?.sampledAt != null && Math.abs(now - sample.sampledAt) <= MAX_SAMPLE_AGE_MS;
  // useReading drops its value on failure, so a live reading always wins and never lingers.
  const shown = quotas.data ?? snapshot.quotas;
  useImperativeHandle(refresh, () => async () => {
    await Promise.all([quotas.refresh(), resources.refresh()]);
  }, [quotas.refresh, resources.refresh]);
  return <>
    <ListRow title="Daemon resources">
      <Metric label="CPU" value={formatPercent(fresh ? sample.cpu : null)} />
      <Metric label="Resident memory" value={formatMemory(fresh ? sample.ramBytes : null)} />
      {!!resources.error && <Copy tone="error">{resources.error}</Copy>}
    </ListRow>
    {!!quotas.error && <Copy tone="error">{quotas.error}</Copy>}
    {!quotas.data && shown.length > 0 && <Copy tone="muted">{savedCopy(snapshot.lastSyncedAt, now)}</Copy>}
    {!shown.length && <ListRow title="Provider quota"><Copy>{UNKNOWN}</Copy></ListRow>}
    {shown.map(({ provider, windows }) => <ListRow key={provider}
      title={PROVIDER_NAMES[provider] ?? provider}>
      {windows.length === 0 && <Copy>{UNKNOWN}</Copy>}
      {windows.map(window => <Quota key={window.label} {...window} now={now} />)}
    </ListRow>)}
  </>;
}

function Quota({ label, percent, resetsAt, now }: {
  label: string; percent: number | null; resetsAt: number | null; now: number;
}) {
  const reset = formatReset(resetsAt, now);
  return <>
    <Metric label={label + ' used'} value={formatPercent(reset === 'Reset time passed' ? null : percent)} />
    <Metric label="Reset" value={reset} />
  </>;
}
