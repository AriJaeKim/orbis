import { useSyncExternalStore } from 'react';
import type { ApprovalController } from '../api/approvalController';
import { formatCount, formatPercent, formatReset, UNKNOWN } from '../api/formatters';
import type { HostController, HostView } from '../components/hostController';
import type { DestinationReads } from '../routeRegistry';
import { Button, Card, Copy, Metric, Page, useReading } from '../ui';
import { ApprovalsScreen } from './ApprovalsScreen';

const NOW_REFRESH_MS = 30_000;

export function NowScreen({ view, reads, approvals, controller, active, onProject }: {
  approvals: ApprovalController; controller: HostController;
  view: HostView; reads: DestinationReads; active: boolean; onProject: (id: string) => void;
}) {
  const projects = useReading(reads.projects, NOW_REFRESH_MS, active);
  const decisions = useReading(reads.decisions, NOW_REFRESH_MS, active);
  const jobs = useReading(reads.jobs, NOW_REFRESH_MS, active);
  const quotas = useReading(view.client.fetchStatus, NOW_REFRESH_MS, active);
  const pins = projects.data?.filter(project => project.pinned);
  const live = view.connection === 'live';
  const inbox = useSyncExternalStore(approvals.subscribe, approvals.snapshot);
  return <Page title="Now" busy={projects.busy || decisions.busy || jobs.busy || quotas.busy || inbox.loading}
    refresh={() => {
      void controller.refresh();
      void approvals.refresh();
      for (const item of [projects, decisions, jobs, quotas]) void item.refresh();
    }}>
    <ApprovalsScreen controller={approvals} state={inbox} />
    <Card title={view.profile.name}>
      <Metric label="Health" value={view.connection} />
      <Metric label="Pending decisions" value={live ? formatCount(decisions.data) : UNKNOWN} />
      <Metric label="Running jobs" value={live ? formatCount(jobs.data) : UNKNOWN} />
      <Copy tone="muted">Usage</Copy>
      {!live || !quotas.data?.length ? <Copy>{UNKNOWN}</Copy> : quotas.data.map(provider =>
        <Metric key={provider.provider} label={provider.provider} value={provider.windows.map(w =>
          w.label + ' ' + formatPercent(formatReset(w.resetsAt, Date.now()) === 'Reset time passed' ? null : w.percent)
        ).join(' · ') || UNKNOWN} />)}
    </Card>
    <Card title="Pinned projects">
      {pins?.map(p => <Button key={p.id} label={p.name} onPress={() => onProject(p.id)} />)}
      {!pins?.length && <Copy>{pins ? 'No pinned projects' : UNKNOWN}</Copy>}
    </Card>
  </Page>;
}
