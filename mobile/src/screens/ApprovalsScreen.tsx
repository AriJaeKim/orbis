import { useSyncExternalStore } from 'react';
import { messages } from '../api/humanApprovals';
import { Button, Card, Copy, Page } from '../ui';
import type { ApprovalController } from '../api/approvalController';
import { InteractionCard } from './InteractionCard';

export function ApprovalsScreen({ controller }: { controller: ApprovalController }) {
  const state = useSyncExternalStore(controller.subscribe, controller.snapshot);
  const { pending, cards, secrets, issue, section, secretIssue } = state;
  return <Page title="Approvals" busy={state.loading} refresh={controller.refresh}>
    {state.stopped && <Copy tone="error">{messages.replies_stopped}</Copy>}
    {issue && issue !== 'replies_stopped' && <Copy tone="error">{messages[issue]}</Copy>}
    <Button label="Refresh" disabled={state.loading} onPress={controller.refresh} />
    <Card title="Orbis approvals">
      {pending?.map(p => <Card key={p.id} title={p.title}>
        <Copy>{p.summary}</Copy><Copy tone="muted">{p.id} · {p.risk}</Copy>
      </Card>)}
      {pending?.length === 0 && <Copy>No pending Orbis approvals.</Copy>}
      {!pending && <Copy tone="muted">{state.loading ? 'Loading…' : 'Summary unavailable'}</Copy>}
    </Card>
    <Card title="T3 approvals and questions">
      {section && section !== issue && <Copy>{messages[section]}</Copy>}
      {state.truncated && <Copy>More requests in T3</Copy>}
      {cards.map(card => <InteractionCard key={controller.key(card)} {...{ card, controller }} />)}
      {!cards.length && !state.loading && !issue && !section && pending && <Copy>No pending T3 requests.</Copy>}
      {controller.missing().map(([key, a]) => <Card key={key} title={a.state}>
        <Copy>{a.id}</Copy>
        <Button label="Check status" disabled={state.loading || state.readOnly || a.state === 'sending'}
          onPress={() => void controller.check(key)} />
      </Card>)}
    </Card>
    <Card title="Owner secrets">
      {secretIssue && secretIssue !== issue && <Copy>{messages[secretIssue]}</Copy>}
      {secrets?.length === 0 && <Copy>No pending secret requests.</Copy>}
      {secrets?.map(card => <InteractionCard key={card.request_id} {...{ card, controller }} />)}
    </Card>
  </Page>;
}
