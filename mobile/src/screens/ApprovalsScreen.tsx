import { messages } from '../api/humanApprovals';
import { Button, Card, Copy, ListRow } from '../ui';
import type { ApprovalController } from '../api/approvalController';
import { approvalSummary } from './approvalSummary';
import { InteractionCard } from './InteractionCard';

export function ApprovalsScreen({ controller, state }: {
  controller: ApprovalController; state: ReturnType<ApprovalController['snapshot']>;
}) {
  const { pending, cards, secrets, issue, section, secretIssue } = state;
  const missing = controller.missing();
  const summary = approvalSummary(state, missing.length);
  return <>
    {state.stopped && <Copy tone="error">{messages.replies_stopped}</Copy>}
    {issue && issue !== 'replies_stopped' && <Copy tone="error">{messages[issue]}</Copy>}
    {section && section !== issue && <Copy>{messages[section]}</Copy>}
    {secretIssue && secretIssue !== issue && secretIssue !== section && <Copy>{messages[secretIssue]}</Copy>}
    {state.truncated && <Copy>More requests in T3</Copy>}
    {summary && <Copy tone="muted">{summary}</Copy>}
    {!!pending?.length && <Card title="Pending approvals">
      {pending.map(p => <ListRow key={p.id} title={p.title}>
        <Copy>{p.summary}</Copy><Copy tone="muted">{p.id} · {p.risk}</Copy>
      </ListRow>)}
    </Card>}
    {(cards.length > 0 || missing.length > 0) && <Card title="T3 approvals and questions">
      {cards.map(card => <InteractionCard key={controller.key(card)} {...{ card, controller }} />)}
      {missing.map(([key, a]) => <ListRow key={key} title={a.state}>
        <Copy>{a.id}</Copy>
        <Button label="Check status" disabled={state.loading || state.readOnly || state.held || a.state === 'sending'}
          onPress={() => void controller.check(key)} />
      </ListRow>)}
    </Card>}
    {!!secrets?.length && <Card title="Owner secrets">
      {secrets.map(card => <InteractionCard key={card.request_id} {...{ card, controller }} />)}
    </Card>}
  </>;
}
