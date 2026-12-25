import { useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import { AppState, Image, View } from 'react-native';
import type { ThreadSummary } from '../api/contracts';
import { DaemonError, type DaemonClient } from '../api/daemonClient';
import { formatListTruncation, UNKNOWN } from '../api/formatters';
import { imageGroups } from '../api/threadImages';
import { ThreadHistory } from './threadHistory';
import { latestReply, PREVIEW_HEIGHT, ThreadPreviews } from './threadPreviews';
import { Button, Card, Copy, Field, Metric, Page, errorText, styles, useReading } from '../ui';
import { ThreadOutbox } from './threadOutbox';

const SCHEDULER_LABELS: Record<string, string> = {
  executing: 'Executing',
  record_only: 'Record only',
  disabled: 'Disabled',
  unavailable: 'Unavailable',
};

function formatCount(value: number | null | undefined): string {
  return typeof value === 'number' && Number.isFinite(value) ? String(value) : UNKNOWN;
}

export function ConsoleScreen({ client, active: selectedTab = true }: { client: DaemonClient; active?: boolean }) {
  const [foreground, setForeground] = useState(AppState.currentState === 'active');
  useEffect(() => {
    const subscription = AppState.addEventListener('change', state => setForeground(state === 'active'));
    setForeground(AppState.currentState === 'active');
    return () => subscription.remove();
  }, []);
  const active = selectedTab && foreground;
  const [partialThreads, setPartialThreads] = useState<ThreadSummary[]>();
  const readThreads = useMemo(() => (signal: AbortSignal) => {
    setPartialThreads(undefined);
    return client.fetchThreads(signal, setPartialThreads);
  }, [client]);
  const listing = useReading(readThreads, undefined, active);
  // Keep the previous selection usable during refresh, even if it lives on a later page.
  const threads = { ...listing, data: listing.data ?? partialThreads };
  const readBacklog = useMemo(() => (signal: AbortSignal) => client.fetchBacklog(undefined, signal), [client]);
  const backlog = useReading(readBacklog, undefined, active);
  const schedules = useReading(client.fetchSchedules, undefined, active);
  const [selected, setSelected] = useState<string>();
  const outboxes = useMemo(() => new Map<string, ThreadOutbox>(), [client]);
  useLayoutEffect(() => {
    outboxes.forEach(box => box.setEnabled(true));
    return () => outboxes.forEach(box => box.setEnabled(false));
  }, [outboxes]);
  const activeThread = threads.data?.find(thread => thread.id === selected) ?? threads.data?.[0];
  const threadId = activeThread?.id;
  const outbox = useMemo(() => threadId ? outboxes.get(threadId) ?? new ThreadOutbox(client, threadId) : undefined,
    [client, outboxes, threadId]);
  useLayoutEffect(() => {
    if (threadId && outbox) outboxes.set(threadId, outbox);
  }, [outboxes, threadId, outbox]);
  const previews = useMemo(() => new ThreadPreviews(client.fetchThreadImage), [client, activeThread?.id]);
  const refreshThread = useRef<() => void>(undefined);
  const shiftScroll = useRef<((delta: number) => void) | null>(null);

  const refreshAll = () => {
    void threads.refresh();
    void backlog.refresh();
    void schedules.refresh();
    refreshThread.current?.();
  };

  return <Page title="Console" busy={threads.busy || backlog.busy || schedules.busy} refresh={refreshAll}
    onViewport={previews.viewport} shiftScroll={shiftScroll}>
    {!!threads.error && <Copy tone="error">{threads.error}</Copy>}
    {threads.data?.length === 0 && <Copy tone="muted">No active threads.</Copy>}
    {!!threads.data?.length && <Card title="Threads">
      {threads.data.map(thread => <Button key={thread.id} label={thread.title}
        selected={thread.id === activeThread?.id}
        onPress={() => setSelected(thread.id)} />)}
    </Card>}
    {activeThread && outbox && <Conversation key={activeThread.id} client={client} thread={activeThread} active={active}
      shiftScroll={delta => shiftScroll.current?.(delta)}
      previews={previews} refreshThread={refreshThread} outbox={outbox} />}
    <BacklogCard client={client} backlog={backlog} />
    <SchedulesCard client={client} schedules={schedules} />
  </Page>;
}

function ImageGroup({ previews, id, count }: { previews: ThreadPreviews; id: string; count: number }) {
  const rows = useSyncExternalStore(previews.subscribe, () => previews.snapshot(id));
  return <View style={{ height: count * PREVIEW_HEIGHT }}
    onLayout={event => previews.layout(id, 'images', event.nativeEvent.layout.y)}>
    {rows?.map(({ index, reference, result }) =>
      <View key={reference} style={{ position: 'absolute', top: index * PREVIEW_HEIGHT,
        width: '100%', height: PREVIEW_HEIGHT, justifyContent: 'center' }}>
        {!result ? <Copy tone="muted">Loading image…</Copy>
          : 'failed' in result ? <Button label="Image unavailable. Retry" onPress={() => previews.retry(reference)} />
          : <Image source={{ uri: result.uri }} resizeMode="contain" resizeMethod="resize" style={styles.fill}
            accessible accessibilityLabel={reference} onError={() => previews.decodeFailed(reference, result)} />}
      </View>)}
  </View>;
}

function Conversation({ client, thread, active, previews, refreshThread, shiftScroll, outbox }: {
  shiftScroll: (delta: number) => void;
  active: boolean;
  previews: ThreadPreviews;
  client: DaemonClient; thread: ThreadSummary; refreshThread: React.RefObject<(() => void) | undefined>;
  outbox: ThreadOutbox;
}) {
  const history = useMemo(() => new ThreadHistory(client.fetchThreadPage, thread.id), [client, thread.id]);
  const messages = useSyncExternalStore(history.subscribe, history.snapshot);
  const data = messages.page?.messages;
  const { draft, revision, prompt, steering, queue, notices, reply, held } =
    useSyncExternalStore(outbox.subscribe, outbox.snapshot);
  useLayoutEffect(() => {
    if (!active) return;
    refreshThread.current = history.refresh;
    void history.start();
    return () => {
      refreshThread.current = undefined;
      history.pause();
    };
  }, [active, history, refreshThread]);
  useEffect(() => {
    if (reply) void history.refresh();
  }, [history, reply]);

  const latest = latestReply(reply, data?.at(-1));
  useEffect(() => {
    if (reply && latest === undefined) outbox.clearReply(reply);
  }, [latest, reply, outbox]);
  const groups = useMemo(() => imageGroups(data ?? [], latest).map((group, index) => ({
    ...group, id: data?.[index] ? 'message:' + data[index].id : 'latest',
    content: data?.[index]?.content ?? latest,
  })), [data, latest]);
  useLayoutEffect(() => () => previews.pause(), [previews]);
  useLayoutEffect(() => {
    if (active) previews.show(groups);
    else previews.pause();
  }, [active, groups, previews]);
  function messageCard(index: number, title: string, content: string) {
    const { id, images } = groups[index];
    return <Card key={id} title={title} onLayout={event => {
      const y = event.nativeEvent.layout.y;
      if (images.length) previews.layout(id, 'card', y);
      const delta = history.anchor.layout(id, index === 0, y);
      if (delta) shiftScroll(delta);
    }}>
      <Copy>{content}</Copy>
      {images.length > 0 && <ImageGroup id={id} previews={previews} count={images.length} />}
    </Card>;
  }
  return <Card title="Conversation" onLayout={event => previews.conversation(event.nativeEvent.layout.y)}>
    {!!messages.error && <Copy tone="error">{messages.error}</Copy>}
    {messages.busy && !data && <Copy tone="muted">Loading messages…</Copy>}
    {messages.page?.olderCursor && <Button label={messages.busy ? 'Loading…' : 'Load older messages'}
      disabled={messages.busy} onPress={history.older} />}
    {data?.length === 0 && <Copy tone="muted">No recent messages.</Copy>}
    {data?.map((message, index) => messageCard(index,
      message.role === 'user' ? 'You' : message.role === 'assistant' ? 'Assistant' : message.role, message.content))}
    {latest !== undefined && messageCard(groups.length - 1, 'Latest reply', latest)}
    {prompt && <Copy tone="muted">Waiting for reply · {prompt.text}</Copy>}
    {notices.map(item => <View key={item.id}>
      <Copy tone={item.error ? 'error' : 'muted'}>
        {item.error ?? 'Queued by daemon. Read status unknown.'} · {item.text}
      </Copy>
      {item.error && <Button label="Copy text to draft" disabled={!!draft} onPress={() => outbox.copyToDraft(item.id)} />}
      <Button label="Dismiss" onPress={() => outbox.dismiss(item.id)} />
    </View>)}
    {steering && <Copy tone="muted">Sending follow-up · {steering.text}</Copy>}
    {queue.map(item => <Copy key={item.id} tone="muted">Queued on this device · {item.text}</Copy>)}
    {held && <View>
      <Copy tone="muted">{held === 'busy' ? 'Thread busy. Continue when the turn ends.'
        : 'Queue paused. Check history before continuing.'}</Copy>
      <Button label="Continue queued turns" disabled={!!prompt || !!steering} onPress={outbox.resume} />
    </View>}
    <Field label="Prompt" multiline value={draft} onChangeText={outbox.edit} />
    <Button label={prompt || steering || queue.length ? 'Send follow-up' : 'Send prompt'} selected
      disabled={!draft.trim()} onPress={() => outbox.submit(revision, data?.at(-1)?.id)} />
  </Card>;
}

function BacklogCard({ client, backlog }: {
  client: DaemonClient;
  backlog: ReturnType<typeof useReading<Awaited<ReturnType<DaemonClient['fetchBacklog']>>>>;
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
      if (failure instanceof DaemonError && failure.status === 409) await backlog.refresh();
      setNotice({ text: errorText(failure), failed: true });
    } finally {
      setBusyId(undefined);
    }
  }

  const truncation = backlog.data ? formatListTruncation(backlog.data.items.length, backlog.data.total) : null;

  return <Card title="Backlog">
    <Metric label="Total items" value={formatCount(backlog.data?.total)} />
    {truncation && <Copy tone="muted">{truncation}</Copy>}
    {!!backlog.error && <Copy tone="error">{backlog.error}</Copy>}
    {notice && <Copy tone={notice.failed ? 'error' : 'muted'}>{notice.text}</Copy>}
    {backlog.data?.items.length === 0 && <Copy tone="muted">No backlog items.</Copy>}
    {backlog.data?.items.map(item => {
      const canAct = item.status === 'todo' && !busyId;
      return <Card key={item.id} title={[item.priority ?? UNKNOWN, item.id, item.repo].join(' · ')}>
        <Copy>{item.title}</Copy>
        <Metric label="Status" value={item.status ?? UNKNOWN} />
        {item.status === 'todo' && <View style={styles.row}>
          <Button label={busyId === item.id ? 'Approving…' : 'Approve'} selected disabled={!canAct}
            onPress={() => void act(item.id, () => client.approveBacklogItem(item.id),
              'Approved ' + item.id + ' (in progress).')} />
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
