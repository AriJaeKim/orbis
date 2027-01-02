import { useLayoutEffect, useRef, useState, useSyncExternalStore } from 'react';
import { View } from 'react-native';
import type {
  ApprovalAnswer, ApprovalCard, ApprovalChoice, ApprovalQuestion, ApprovalSecretMetadata,
} from '../generated/v1-approvals';
import { Button, Copy, Field, ListRow, Metric } from '../ui';
import {
  ApprovalController,
  createSecretDraft,
  type SecretDraft,
  validReply,
} from '../api/approvalController';

type Props = { controller: ApprovalController; card: ApprovalCard | ApprovalSecretMetadata };
const labels = { accept: 'Accept once', decline: 'Decline', cancel: 'Cancel' };

function Question({ question: q, answer, set }: {
  question: ApprovalQuestion; answer?: ApprovalAnswer; set: (answer?: ApprovalAnswer) => void;
}) {
  const ids = answer?.kind === 'multiple' ? answer.option_ids : answer?.kind === 'single' ? [answer.option_id] : [];
  const question_id = q.id;
  function toggle(id: string) {
    const selected = ids.includes(id);
    if (q.mode === 'single') return set(selected ? undefined : { kind: 'single', question_id, option_id: id });
    const option_ids = selected ? ids.filter(i => i !== id) : [...ids, id];
    set(option_ids.length ? { kind: 'multiple', question_id, option_ids } : undefined);
  }
  return <View>
    <Copy>{q.text}{q.required ? ' (required)' : ' (optional)'}</Copy>
    {q.mode !== 'text' && <>
      <Copy tone="muted">{q.mode === 'single' ? 'Choose one' : 'Choose one or more'}</Copy>
      {q.options.map(o => <View key={o.id}>
        <Button label={o.label} selected={ids.includes(o.id)} onPress={() => toggle(o.id)} />
        {!!o.description && <Copy tone="muted">{o.description}</Copy>}
      </View>)}
    </>}
    {q.allow_text && <Field label={q.mode === 'text' ? 'Answer' : 'Or enter an answer'}
      value={answer?.kind === 'text' ? answer.text : ''} autoComplete="off" maxLength={2000}
      onChangeText={text => set(text ? { kind: 'text', question_id, text } : undefined)} />}
  </View>;
}

function Secret({ controller, card }: { controller: ApprovalController; card: ApprovalSecretMetadata }) {
  const [version, reset] = useState(0);
  const draftRef = useRef<SecretDraft | null>(null);
  useLayoutEffect(() => {
    const draft = createSecretDraft(controller, () => reset(n => n + 1));
    draftRef.current = draft;
    return () => {
      draft.dispose();
      if (draftRef.current === draft) draftRef.current = null;
    };
  }, [controller]);
  const enabled = controller.canSecret(card, false);
  function submit(cancel: boolean) {
    void draftRef.current?.submit(card, cancel);
  }
  return <ListRow title={card.label}>
    <Copy>{card.hint}</Copy>
    <Metric label="Delivery" value={card.delivery} />
    <Metric label="Expires" value={card.expires_at} />
    {!controller.snapshot().stopped && <Field key={version} label="Secret" editable={!!enabled}
      secureTextEntry autoComplete="off" autoCorrect={false}
      textContentType="none" importantForAutofill="noExcludeDescendants"
      onChangeText={text => draftRef.current?.change(text)}
      submitBehavior="submit" onSubmitEditing={() => submit(false)} />}
    <Button label="Submit secret" disabled={!enabled} onPress={() => submit(false)} />
    <Button label="Cancel request" disabled={!controller.canSecret(card, true)} onPress={() => submit(true)} />
  </ListRow>;
}

export function InteractionCard({ controller, card }: Props) {
  const state = useSyncExternalStore(controller.subscribe, controller.snapshot);
  const [choice, choose] = useState<ApprovalChoice>();
  const [answers, edit] = useState<ApprovalAnswer[]>([]);
  function clear() { choose(undefined); edit([]); }
  useLayoutEffect(() => controller.onWipe(clear), [controller]);
  if ('request_id' in card) return <Secret card={card} controller={controller} />;
  const b = card.body;
  if (b.kind === 'secret') return <ListRow title="Waiting in T3">
    <Copy>{b.label}</Copy><Copy>{b.hint}</Copy><Copy>Complete in T3</Copy>
  </ListRow>;
  const status = controller.attempt(card)?.state ?? card.state;
  const reply = { kind: 'question', answers } as const;
  const enabled = controller.canReply(card);
  return <ListRow title={b.kind === 'approval' ? b.title : 'T3 question'}>
    <Metric label="Requested by" value={card.requested_by} />
    <Metric label="Thread" value={card.thread_id} />
    {!!card.expires_at && <Metric label="Expires" value={card.expires_at} />}
    {b.kind === 'approval' && <>
      <Metric label="Action" value={b.action} />
      <Metric label="Target" value={b.target} />
      <Metric label="Scope" value={b.scope} />
      <Metric label="Effect" value={b.effect} />
      {enabled && <>
        {b.allowed.map(c => <Button key={c} label={labels[c]} selected={choice === c} onPress={() => choose(c)} />)}
        {choice && b.allowed.includes(choice) && <Button label={'Confirm ' + labels[choice].toLowerCase()}
          onPress={() => { clear(); void controller.respond(card, { kind: 'approval', decision: choice }); }} />}
      </>}
    </>}
    {b.kind === 'question' && !enabled && status === 'pending' &&
      b.questions.map(q => <Copy key={q.id}>{q.text}</Copy>)}
    {b.kind === 'question' && enabled && <>
      {b.questions.map(q => <Question key={q.id} question={q} answer={answers.find(a => a.question_id === q.id)}
        set={next => edit(previous => {
          const rest = previous.filter(a => a.question_id !== q.id);
          return next ? [...rest, next] : rest;
        })} />)}
      <Button label="Submit answers" disabled={!validReply(card, reply)}
        onPress={() => { clear(); void controller.respond(card, reply); }} />
    </>}
    {status !== 'pending' && <Copy>{status.replaceAll('_', ' ')}</Copy>}
    {status === 'unconfirmed' && (controller.attempt(card)
      ? <Button label="Check status" disabled={state.readOnly || state.loading || state.held}
          onPress={() => void controller.check(controller.key(card))} />
      : <Copy>Check in T3</Copy>)}
  </ListRow>;
}
