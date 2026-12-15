import { useEffect, useMemo, useRef, useState } from 'react';
import { View } from 'react-native';
import type { BacklogItem, ThreadSummary } from '../api/contracts';
import type { DaemonClient } from '../api/daemonClient';
import { UNKNOWN } from '../api/formatters';
import { Button, Card, Copy, Field, Metric, Page, errorText, styles, useReading } from '../ui';
import { approvalDraft, editDraft, type Drafts } from './consoleDrafts';

const SCHEDULER_LABELS: Record<string, string> = {
  executing: 'Executing',
  record_only: 'Record only',
  disabled: 'Disabled',
  unavailable: 'Unavailable',
};

function formatCount(value: number | null | undefined): string {
  return typeof value === 'number' && Number.isFinite(value) ? String(value) : UNKNOWN;
}

export function ConsoleScreen({ client, active = true }: { client: DaemonClient; active?: boolean }) {
  const threads = useReading(client.fetchThreads);
  const backlog = useReading(client.fetchBacklog);
  const schedules = useReading(client.fetchSchedules);
  const [selected, setSelected] = useState<string>();
  const [sending, setSending] = useState(false);
  const [drafts, setDrafts] = useState<Drafts>(() => new Map());
  const [approvalError, setApprovalError] = useState('');
  const activeThread = threads.data?.find(thread => thread.id === selected) ?? threads.data?.[0];
  const refreshThread = useRef<() => void>(undefined);
  const wasActive = useRef(active);

  function prepareApproval(item: BacklogItem) {
    const draft = approvalDraft(drafts, threads.data ?? [], item);
    if (draft.target) setSelected(draft.target);
    setApprovalError(draft.error ?? '');
    if (draft.text) {
      setDrafts(current => current.has(draft.target) ? current : editDraft(current, draft.target, draft.text));
    }
  }

  const refreshAll = () => {
    if (sending) return;
    void threads.refresh();
    void backlog.refresh();
    void schedules.refresh();
    refreshThread.current?.();
  };

  useEffect(() => {
    const returning = active && !wasActive.current;
    wasActive.current = active;
    if (returning && !sending) {
      void threads.refresh();
      void backlog.refresh();
      void schedules.refresh();
      refreshThread.current?.();
    }
  }, [active, sending, threads.refresh, backlog.refresh, schedules.refresh]);

  return <Page title="Console" busy={threads.busy || backlog.busy || schedules.busy} refresh={refreshAll}>
    {!!threads.error && <Copy tone="error">{threads.error}</Copy>}
    {threads.data?.length === 0 && <Copy tone="muted">No active threads.</Copy>}
    {!!threads.data?.length && <Card title="Threads">
      {threads.data.map(thread => <Button key={thread.id} label={thread.title}
        selected={thread.id === activeThread?.id} disabled={sending}
        onPress={() => setSelected(thread.id)} />)}
    </Card>}
    {activeThread && <Conversation key={activeThread.id} client={client} thread={activeThread}
      refreshThread={refreshThread} sending={sending} setSending={setSending}
      prompt={drafts.get(activeThread.id) ?? ''} setPrompt={text => {
        setApprovalError('');
        setDrafts(current => editDraft(current, activeThread.id, text));
      }} />}
    {!!approvalError && <Copy tone="error">{approvalError}</Copy>}
    <BacklogCard client={client} backlog={backlog} disabled={sending}
      onApproveInConsole={prepareApproval} />
    <SchedulesCard client={client} schedules={schedules} />
  </Page>;
}

function Conversation({ client, thread, refreshThread, sending, setSending, prompt, setPrompt }: {
  client: DaemonClient; thread: ThreadSummary; refreshThread: React.RefObject<(() => void) | undefined>;
  sending: boolean; setSending: (value: boolean) => void;
  prompt: string; setPrompt: (value: string) => void;
}) {
  const reader = useMemo(() => () => client.fetchThread(thread.id), [client, thread.id]);
  const messages = useReading(reader);
  const [reply, setReply] = useState<string>();
  const [error, setError] = useState('');
  const sendLock = useRef(false);
  const refresh = messages.refresh;
  useEffect(() => {
    refreshThread.current = () => { setReply(undefined); void refresh(); };
    return () => { refreshThread.current = undefined; };
  }, [refresh, refreshThread]);

  async function send() {
    const text = prompt.trim();
    if (!text || sendLock.current) return;
    sendLock.current = true;
    setSending(true);
    setError('');
    setReply(undefined);
    try {
      const answer = await client.sendPrompt(thread.id, text, { role: thread.role });
      setPrompt('');
      await messages.refresh();
      setReply(answer);
    } catch (failure) {
      setError(errorText(failure) + ' Pull to refresh before sending again.');
      void messages.refresh();
    } finally {
      sendLock.current = false;
      setSending(false);
    }
  }

  const lastMessage = messages.data?.at(-1);
  return <Card title="Conversation">
    {!!messages.error && <Copy tone="error">{messages.error}</Copy>}
    {messages.busy && <Copy tone="muted">Loading messages…</Copy>}
    {messages.data?.length === 0 && <Copy tone="muted">No recent messages.</Copy>}
    {messages.data?.map(message => <Card key={message.id}
      title={message.role === 'user' ? 'You' : message.role === 'assistant' ? 'Assistant' : message.role}>
      <Copy>{message.content}</Copy>
    </Card>)}
    {reply !== undefined && (lastMessage?.role !== 'assistant' || lastMessage.content !== reply)
      && <Card title="Latest reply"><Copy>{reply}</Copy></Card>}
    {!!error && <Copy tone="error">{error}</Copy>}
    <Field label="Prompt" multiline value={prompt} onChangeText={setPrompt} editable={!sending} />
    <Button label={sending ? 'Waiting for reply…' : 'Send prompt'} selected
      disabled={sending || messages.busy || !prompt.trim()} onPress={send} />
  </Card>;
}

function BacklogCard({ client, backlog, disabled, onApproveInConsole }: {
  client: DaemonClient;
  backlog: ReturnType<typeof useReading<Awaited<ReturnType<DaemonClient['fetchBacklog']>>>>;
  disabled: boolean;
  onApproveInConsole: (item: BacklogItem) => void;
}) {
  const [busyId, setBusyId] = useState<string>();
  const [notice, setNotice] = useState<{ text: string; failed: boolean }>();

  async function act(id: string, task: () => Promise<unknown>, success: string) {
    if (busyId) return;
    setBusyId(id);
    setNotice(undefined);
    try {
      await task();
      await backlog.refresh();
      setNotice({ text: success, failed: false });
    } catch (failure) {
      setNotice({ text: errorText(failure), failed: true });
    } finally {
      setBusyId(undefined);
    }
  }

  return <Card title="Backlog">
    <Metric label="Total items" value={formatCount(backlog.data?.total)} />
    {!!backlog.error && <Copy tone="error">{backlog.error}</Copy>}
    {notice && <Copy tone={notice.failed ? 'error' : 'muted'}>{notice.text}</Copy>}
    {backlog.data?.items.length === 0 && <Copy tone="muted">No backlog items.</Copy>}
    {backlog.data?.items.map(item => {
      const keyed = item.branch != null || item.prNumber != null;
      const canAct = item.status === 'todo' && !busyId && !disabled;
      return <Card key={item.id} title={[item.priority ?? UNKNOWN, item.id, item.repo].join(' · ')}>
        <Copy>{item.title}</Copy>
        <Metric label="Status" value={item.status ?? UNKNOWN} />
        {item.status === 'todo' && <View style={styles.row}>
          {keyed
            ? <Button label={busyId === item.id ? 'Approving…' : 'Approve'} selected disabled={!canAct}
                onPress={() => void act(item.id, () => client.approveBacklogItem(item),
                  'Approved ' + item.id + ' (in progress).')} />
            : <Button label="Approve in console" disabled={disabled}
                onPress={() => onApproveInConsole(item)} />}
          <Button label={busyId === item.id ? 'Dropping…' : 'Drop'} disabled={!canAct}
            onPress={() => void act(item.id,
              () => client.closeBacklogItem(item.id, 'Dropped from mobile console'),
              'Dropped ' + item.id + '.')} />
        </View>}
      </Card>;
    })}
  </Card>;
}

function SchedulesCard({ client, schedules }: {
  client: DaemonClient;
  schedules: ReturnType<typeof useReading<Awaited<ReturnType<DaemonClient['fetchSchedules']>>>>;
}) {
  const [runningId, setRunningId] = useState<string>();
  const [notice, setNotice] = useState<{ text: string; failed: boolean }>();
  const scheduler = schedules.data?.scheduler;
  const modeLabel = scheduler?.mode ? (SCHEDULER_LABELS[scheduler.mode] ?? scheduler.mode) : UNKNOWN;
  const canExecute = scheduler?.executes === true;

  async function trigger(id: string, name: string) {
    if (runningId) return;
    setRunningId(id);
    setNotice(undefined);
    try {
      await client.runSchedule(id);
      await schedules.refresh();
      setNotice({ text: 'Queued run for ' + name + '.', failed: false });
    } catch (failure) {
      setNotice({ text: errorText(failure), failed: true });
    } finally {
      setRunningId(undefined);
    }
  }

  return <Card title="Schedules">
    <Metric label="Scheduler" value={modeLabel} />
    <Metric label="Active" value={formatCount(schedules.data?.active)} />
    {scheduler?.degraded === true && <Copy tone="error">
      {scheduler.reason ? 'Scheduler degraded: ' + scheduler.reason : 'Scheduler is degraded.'}
    </Copy>}
    {!!schedules.error && <Copy tone="error">{schedules.error}</Copy>}
    {notice && <Copy tone={notice.failed ? 'error' : 'muted'}>{notice.text}</Copy>}
    {schedules.data?.schedules.length === 0 && <Copy tone="muted">No schedules configured.</Copy>}
    {schedules.data?.schedules.map(item => <Card key={item.id} title={item.name}>
      <Metric label="Status" value={item.status} />
      <Metric label="Runs" value={formatCount(item.runCount)} />
      <Metric label="Last outcome" value={item.lastOutcome ?? UNKNOWN} />
      <Button label={runningId === item.id ? 'Queueing…' : 'Run now'}
        disabled={!canExecute || runningId !== undefined}
        onPress={() => void trigger(item.id, item.name)} />
    </Card>)}
  </Card>;
}
