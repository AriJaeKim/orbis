import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import { Image, Linking, Pressable, Share, Text, View } from 'react-native';
import { boundCards, type ApprovalController } from '../api/approvalController';
import { InteractionCard } from './InteractionCard';
import { messages as approvalMessages } from '../api/humanApprovals';
import type { ThreadPage, ThreadSummary } from '../api/contracts';
import { DaemonError, MAIN_CONSOLE_THREAD_ID, type DaemonClient } from '../api/daemonClient';
import { scoped, type DestinationReads } from '../routeRegistry';
import { formatCount, formatListTruncation, UNKNOWN } from '../api/formatters';
import { createConversationMedia, resolveConsoleThreads, unlistedBoxes } from '../api/consoleProjection';
import { mediaBasename } from '../api/threadImages';
import {
  type ExternalLinkRef, formatExternalLinkLabel, isSafeExternalUrl,
  type MediaProbeResult, resolveThreadLinkId, type ThreadLinkRef,
} from '../api/threadMedia';
import { ArtifactCard } from '../components/ArtifactCard';
import { DeliveryList, UnlistedDeliveries } from '../components/DeliveryList';
import { HtmlPreviewCard } from '../components/HtmlPreviewCard';
import { ImageLightboxModal } from '../components/ImageLightboxModal';
import { MediaAttachmentCard } from '../components/MediaAttachmentCard';
import type { HostController, HostView } from '../components/hostController';
import { prepareApprovalDraft } from './consoleDrafts';
import { ThreadHistory } from './threadHistory';
import { latestReply, PREVIEW_HEIGHT, ThreadPreviews } from './threadPreviews';
import { Button, Card, Copy, Field, ListRow, Metric, Page, Pill, Sheet, errorText, styles, usePalette, useReading } from '../ui';
import type { ThreadOutbox } from './threadOutbox';

const SCHEDULER_LABELS: Record<string, string> = {
  executing: 'Executing',
  record_only: 'Record only',
  disabled: 'Disabled',
  unavailable: 'Unavailable',
};

export function ConsoleScreen({ view, controller, active, shown, refreshing, approvals }: {
  approvals?: ApprovalController;
  view: HostView; controller: HostController; active: boolean; shown: boolean; refreshing: boolean;
}) {
  const { client, snapshot, connection, threadId, boxes } = view;
  const live = connection === 'live';
  const [partialThreads, setPartialThreads] = useState<{ client: DaemonClient; rows: ThreadSummary[] }>();
  const readThreads = useMemo(() => async (signal: AbortSignal) => {
    setPartialThreads(undefined);
    try {
      return await client.fetchThreads(signal, rows => {
        if (!signal.aborted) setPartialThreads({ client, rows });
      });
    } catch (error) {
      if (!signal.aborted) setPartialThreads(undefined);
      throw error;
    }
  }, [client]);
  // The synced copy is the list. A daemon without complete paging cannot sync, so
  // ask it directly once the stream has failed.
  const listing = useReading(readThreads, undefined, active && connection === 'offline');
  const threads: readonly ThreadSummary[] = resolveConsoleThreads(
    connection, client, listing.data, listing.error, partialThreads, snapshot.threads,
  );
  const activeThread = threads.find(thread => thread.id === threadId);
  const unlisted = useMemo(() => unlistedBoxes(threads, boxes), [threads, boxes]);
  const outbox = boxes.find(box => box.threadId === threadId);
  const fallback = activeThread ? undefined : threads[0]?.id;
  useEffect(() => {
    if (fallback) void controller.select(fallback);
  }, [controller, fallback]);
  const previews = useMemo(() => new ThreadPreviews(client.fetchThreadImage), [client, activeThread?.id]);
  const resolveThread = useCallback((link: ThreadLinkRef) => resolveThreadLinkId(link, threads), [threads]);
  const selectResolvedThread = useCallback((link: ThreadLinkRef) => {
    const resolved = resolveThreadLinkId(link, threads);
    if (resolved) void controller.select(resolved);
  }, [controller, threads]);
  const refreshThread = useRef<() => void>(undefined);
  const shiftScroll = useRef<((delta: number) => void) | null>(null);

  const refreshAll = () => {
    void controller.refresh();
    void approvals?.refresh();
    if (connection === 'offline') void listing.refresh();
    refreshThread.current?.();
  };

  return <Page title="Chat" busy={refreshing || listing.busy} refresh={refreshAll}
    onViewport={previews.viewport} shiftScroll={shiftScroll}>
    {connection === 'offline' && !!listing.error && <Copy tone="error">{listing.error}</Copy>}
    {!threads.length && <Copy tone="muted">{live || listing.data ? 'No active threads.'
      : connection === 'connecting' || listing.busy ? 'Loading threads…' : 'No threads saved on this device.'}</Copy>}
    {!!threads.length && <Card title="Threads">
      {threads.map(thread => <Button key={thread.id} label={thread.title}
        selected={thread.id === activeThread?.id}
        onPress={() => void controller.select(thread.id)} />)}
    </Card>}
    {activeThread && outbox && <Conversation key={activeThread.id} client={client} thread={activeThread} active={active}
      shown={shown}
      approvals={approvals} live={live} tail={view.tail} shiftScroll={delta => shiftScroll.current?.(delta)}
      previews={previews} refreshThread={refreshThread} outbox={outbox}
      resolveThread={resolveThread} onSelectThread={selectResolvedThread} />}
    {unlisted.map(box => <UnlistedDeliveries key={box.threadId} outbox={box} live={live} />)}
  </Page>;
}

function ImageGroup({ previews, id, count, onOpen }: {
  previews: ThreadPreviews; id: string; count: number; onOpen: (index: number) => void;
}) {
  const rows = useSyncExternalStore(previews.subscribe, () => previews.snapshot(id));
  return <View style={{ height: count * PREVIEW_HEIGHT }}
    onLayout={event => previews.layout(id, 'images', event.nativeEvent.layout.y)}>
    {rows?.map(({ index, reference, result }) =>
      <View key={reference} style={{ position: 'absolute', top: index * PREVIEW_HEIGHT,
        width: '100%', height: PREVIEW_HEIGHT, justifyContent: 'center' }}>
        {!result ? <Copy tone="muted">Loading image…</Copy>
          : 'failed' in result ? <Button label="Image unavailable. Retry" onPress={() => previews.retry(reference)} />
          : <Pressable accessibilityRole="button" accessibilityLabel={'Open image ' + mediaBasename(reference)}
              style={styles.fill} onPress={() => onOpen(index)}>
              <Image source={{ uri: result.uri }} resizeMode="contain" resizeMethod="resize" style={styles.fill}
                accessible accessibilityLabel={mediaBasename(reference)}
                onError={() => previews.decodeFailed(reference, result)} />
            </Pressable>}
      </View>)}
  </View>;
}

function LightboxHost({ client, previews, images, index, onIndexChange, onClose }: {
  client: DaemonClient; previews: ThreadPreviews; images: readonly string[];
  index: number; onIndexChange: (next: number) => void; onClose: () => void;
}) {
  const activeRef = images[index] ?? images[0] ?? '';
  const activeResult = useSyncExternalStore(
    previews.subscribe,
    () => (activeRef ? previews.cachedResult(activeRef) : undefined),
  );
  const [probe, setProbe] = useState<MediaProbeResult | null>(null);
  useEffect(() => {
    previews.focus(activeRef || undefined);
    return () => previews.focus(undefined);
  }, [previews, activeRef]);
  useEffect(() => {
    if (!activeRef) return;
    setProbe(null);
    const controller = new AbortController();
    void client.probeMedia(activeRef, controller.signal).then(
      result => { if (!controller.signal.aborted) setProbe(result); },
      () => { /* Optional metadata never blocks viewing. */ },
    );
    return () => controller.abort();
  }, [client, activeRef]);
  const items = useMemo(() => images.map((reference, idx) => {
    const res = idx === index ? activeResult : previews.cachedResult(reference);
    return {
      reference,
      label: reference,
      uri: res && 'uri' in res ? res.uri : undefined,
      failed: Boolean(res && 'failed' in res),
    };
  }), [images, index, activeResult, previews]);
  return <ImageLightboxModal visible items={items} index={index} onIndexChange={onIndexChange}
    onClose={onClose} onRetry={ref => previews.retry(ref)} probe={probe} />;
}

function MessageLinks({ externalLinks, threadLinks, resolveThread, onSelectThread }: {
  externalLinks: readonly ExternalLinkRef[]; threadLinks: readonly ThreadLinkRef[];
  resolveThread: (link: ThreadLinkRef) => string | null;
  onSelectThread: (link: ThreadLinkRef) => void;
}) {
  const colors = usePalette();
  const [linkError, setLinkError] = useState('');
  if (!externalLinks.length && !threadLinks.length) return null;
  return <View style={{ gap: 6 }}>
    <View style={styles.row}>
      {threadLinks.map(link => {
        const resolved = resolveThread(link);
        return <Button key={'t:' + (link.scheme ?? 'orbis') + ':' + link.threadId} label={link.label}
          disabled={!resolved}
          onPress={() => {
            if (resolved) { setLinkError(''); onSelectThread(link); }
            else setLinkError('Thread not found on this host.');
          }} />;
      })}
      {externalLinks.map(link => (
        <Pressable key={'u:' + link.url} accessibilityRole="link" hitSlop={6}
          onPress={() => {
            setLinkError('');
            const safe = isSafeExternalUrl(link.url);
            if (!safe) { setLinkError('Blocked unsafe link.'); return; }
            void Linking.openURL(safe).catch(() => setLinkError('Could not open link on this device.'));
          }}
          onLongPress={() => {
            setLinkError('');
            void Share.share({ message: link.url }).catch(() => setLinkError('Could not open share sheet.'));
          }}
          style={[styles.button, { backgroundColor: colors.bg, borderColor: colors.line }]}>
          <Text numberOfLines={1} style={{
            color: colors.link, fontWeight: '600', maxWidth: 220, textDecorationLine: 'underline',
          }}>
            {formatExternalLinkLabel(link.url, link.label)}
          </Text>
        </Pressable>
      ))}
    </View>
    {!!linkError && <Copy tone="error">{linkError}</Copy>}
  </View>;
}

function ThreadApprovals({ controller, thread }: { controller: ApprovalController; thread: string }) {
  const state = useSyncExternalStore(controller.subscribe, controller.snapshot);
  const cards = boundCards(state.cards, thread);
  if (!cards.length && !['stale_request', 'approval_not_found', 't3_refused', 'owner_session_required']
    .includes(state.issue ?? '')) return null;
  return <>
    {state.stopped && <Copy tone="error">{approvalMessages.replies_stopped}</Copy>}
    {state.issue && state.issue !== 'replies_stopped' && <Copy tone="error">{approvalMessages[state.issue]}</Copy>}
    {cards.map(card => <InteractionCard key={controller.key(card)} {...{ controller, card }} />)}
  </>;
}

function Conversation({ client, thread, active, shown, live, tail, previews, refreshThread, shiftScroll, outbox, approvals, resolveThread, onSelectThread }: {
  approvals?: ApprovalController;
  shiftScroll: (delta: number) => void;
  active: boolean; live: boolean; tail: ThreadPage | null;
  // The tab is selected, even while the app is in the background. Unmounting cards there loses typed drafts.
  shown: boolean;
  previews: ThreadPreviews;
  client: DaemonClient; thread: ThreadSummary; refreshThread: React.RefObject<(() => void) | undefined>;
  outbox: ThreadOutbox; resolveThread: (link: ThreadLinkRef) => string | null;
  onSelectThread: (link: ThreadLinkRef) => void;
}) {
  const [lightbox, setLightbox] = useState<{ images: readonly string[]; index: number } | null>(null);
  useEffect(() => { if (!active) setLightbox(null); }, [active, thread.id]);
  // The saved tail is the first frame. Later tails merge in as the host syncs.
  const [history] = useState(() => new ThreadHistory(client.fetchThreadPage, thread.id, tail));
  useEffect(() => history.receive(tail), [history, tail]);
  const messages = useSyncExternalStore(history.subscribe, history.snapshot);
  const data = messages.page?.messages;
  const { draft, draftError, uploadIds, revision, prompt, steering, queue, notices, reply, sent } =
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
  useEffect(() => {
    if (data && sent.length) outbox.settle(data);
  }, [data, sent, outbox]);

  const latest = latestReply(reply, data?.at(-1));
  useEffect(() => {
    if (reply && latest === undefined) outbox.clearReply(reply);
  }, [latest, reply, outbox]);
  const [projectMedia] = useState(createConversationMedia);
  const media = useMemo(() => projectMedia(data, latest), [projectMedia, data, latest]);
  const groups = useMemo(() => media.groups.map((group, index) => ({
    ...group, id: data?.[index] ? 'message:' + data[index].id : 'latest',
    content: data?.[index]?.content ?? latest,
  })), [media, data, latest]);
  useLayoutEffect(() => () => previews.pause(), [previews]);
  useLayoutEffect(() => {
    if (active) previews.show(groups);
    else previews.pause();
  }, [active, groups, previews]);
  function messageCard(index: number, title: string, content: string) {
    const { id, images } = groups[index];
    const rich = media.rich[index];
    return <Card key={id} title={title} onLayout={event => {
      const y = event.nativeEvent.layout.y;
      if (images.length) previews.layout(id, 'card', y);
      const delta = history.anchor.layout(id, index === 0, y);
      if (delta) shiftScroll(delta);
    }}>
      <Copy>{content}</Copy>
      {rich && <MessageLinks externalLinks={rich.externalLinks} threadLinks={rich.threadLinks}
        resolveThread={resolveThread} onSelectThread={onSelectThread} />}
      {images.length > 0 && <ImageGroup id={id} previews={previews} count={images.length}
        onOpen={imgIndex => setLightbox({ images, index: imgIndex })} />}
      {rich?.attachments.map(item => <MediaAttachmentCard key={item.path} item={item} client={client}
        threadId={thread.id} />)}
      {rich?.htmlPreviews.map(item => <HtmlPreviewCard key={item.id} item={item} client={client}
        threadId={thread.id} />)}
      {rich?.artifacts.map(item => <ArtifactCard key={item.id} item={item} client={client} />)}
    </Card>;
  }
  return <Card title="Conversation" onLayout={event => previews.conversation(event.nativeEvent.layout.y)}>
    {lightbox && <LightboxHost client={client} previews={previews} images={lightbox.images}
      index={lightbox.index} onIndexChange={next => setLightbox(prev => prev ? { ...prev, index: next } : null)}
      onClose={() => setLightbox(null)} />}
    {!!messages.error && <Copy tone="error">{messages.error}</Copy>}
    {messages.busy && !data && <Copy tone="muted">Loading messages…</Copy>}
    {messages.page?.olderCursor && <Button label={messages.busy ? 'Loading…' : 'Load older messages'}
      disabled={messages.busy} onPress={history.older} />}
    {data?.length === 0 && <Copy tone="muted">No recent messages.</Copy>}
    {data?.map((message, index) => messageCard(index,
      message.role === 'user' ? 'You' : message.role === 'assistant' ? 'Assistant' : message.role, message.content))}
    {latest !== undefined && messageCard(groups.length - 1, 'Latest reply', latest)}
    <DeliveryList outbox={outbox} live={live} />
    {notices.map(item => <View key={item.id}>
      <Copy tone={item.error ? 'error' : 'muted'}>
        {item.error ?? (item.deliveredMode === 'steered' ? 'Accepted by running agent.' : 'Queued by daemon. Read status unknown.')} · {item.text}
      </Copy>
      {item.error && <Button label="Restore draft" disabled={!!draft || !!uploadIds?.length} onPress={() => outbox.copyToDraft(item.id)} />}
      <Button label="Dismiss" onPress={() => outbox.dismiss(item.id)} />
    </View>)}
    {shown && approvals && thread.id.startsWith('t3:') && <ThreadApprovals controller={approvals} thread={thread.id} />}
    {draftError && <Copy tone="error">Draft changes could not be saved on this device.</Copy>}
    {!!uploadIds?.length && <Button label={'Remove attached files (' + uploadIds.length + ')'}
      onPress={() => outbox.edit(draft, [])} />}
    <Field label="Prompt" multiline value={draft} onChangeText={outbox.edit} />
    <Button label={!live ? 'Queue prompt' : prompt || steering || queue.length ? 'Send follow-up' : 'Send prompt'} selected
      disabled={!draft.trim()} onPress={() => outbox.submit(revision, data?.at(-1)?.id)} />
  </Card>;
}

function ProjectMemory({ id, reads, active }: { id: string; reads: DestinationReads; active: boolean }) {
  const read = useMemo(() => (signal: AbortSignal) => reads.memory(id, signal), [reads, id]);
  const memory = useReading(read, undefined, active);
  return <Card title="Memory"><Copy>{memory.data?.join('\n') || (memory.data ? 'No memories' : UNKNOWN)}</Copy></Card>;
}

export function WorkScreen({ view, controller, reads, active, scope, setScope, openChat }: {
  controller: HostController; view: HostView; reads: DestinationReads; active: boolean; scope: string;
  setScope: (id: string) => void; openChat: (thread: string) => void;
}) {
  const projects = useReading(reads.projects, undefined, active);
  const backlog = useReading(reads.backlog, undefined, active);
  const schedules = useReading(view.client.fetchSchedules, undefined, active);
  const selected = projects.data?.find(p => p.id === scope);
  const [choosing, setChoosing] = useState(false);
  function choose(id: string) {
    setScope(id);
    setChoosing(false);
  }
  const projectName = selected?.name ?? (scope ? projects.busy ? 'Loading…' : 'Unavailable' : 'All');
  return <Page title="Work" busy={projects.busy || backlog.busy || schedules.busy}
    refresh={() => { void projects.refresh(); void backlog.refresh(); void schedules.refresh(); }}>
    <Pill label={'Project: ' + projectName} onPress={() => setChoosing(true)} />
    <Sheet title="Project" open={active && choosing} onClose={() => setChoosing(false)}>
      <Button label="All projects" selected={!scope} onPress={() => choose('')} />
      {projects.data?.map(p => <Button key={p.id} label={p.name} selected={scope === p.id} onPress={() => choose(p.id)} />)}
      {!!projects.error && <Copy tone="error">{projects.error}</Copy>}
    </Sheet>
    {!!projects.error && <Copy tone="error">{projects.error}</Copy>}
    {!!scope && !selected && !projects.busy && <Copy>Project unavailable</Copy>}
    {selected && <>
      <Card title={selected.name}>
        <Metric label="Goal" value={selected.goal || UNKNOWN} />
        <Metric label="Milestones" value={selected.milestones.join('\n') || UNKNOWN} />
        <Metric label="Docs" value={selected.docs.join('\n') || UNKNOWN} />
        <Metric label="Rules" value={selected.rules.join('\n') || UNKNOWN} />
        {!!selected.thread && <Button label="Open project chat" disabled={!view.snapshot.threads.some(t => t.id === selected.thread)}
          onPress={() => openChat(selected.thread)} />}
      </Card>
      <Card title="Project lanes">
        {selected.lanes.map(lane => <Button key={lane.id} label={lane.title}
          disabled={!view.snapshot.threads.some(t => t.id === lane.id)} onPress={() => openChat(lane.id)} />)}
        {!selected.lanes.length && <Copy>No linked lanes</Copy>}
      </Card>
      <ProjectMemory key={selected.id} id={selected.id} reads={reads} active={active} />
    </>}
    <BacklogCard client={view.client} controller={controller} openChat={openChat} backlog={backlog} scope={scope} repoKeys={selected?.repoKeys} />
    <SchedulesCard client={view.client} schedules={schedules} />
  </Page>;
}

function BacklogCard({ client, controller, openChat, backlog, scope, repoKeys }: {
  controller: HostController; openChat: (thread: string) => void;
  repoKeys?: string[];
  scope: string;
  client: DaemonClient;
  backlog: ReturnType<typeof useReading<Awaited<ReturnType<DestinationReads['backlog']>>>>;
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

  async function draftApproval(item: Parameters<typeof prepareApprovalDraft>[1]) {
    setNotice(undefined);
    const { error } = await prepareApprovalDraft(controller, item);
    if (error) setNotice({ text: error, failed: true });
    else openChat(MAIN_CONSOLE_THREAD_ID);
  }

  const items = backlog.data && scoped(backlog.data.items, scope, repoKeys);
  const truncation = backlog.data ? formatListTruncation(backlog.data.items.length, backlog.data.total) : null;

  return <Card title="Backlog">
    <Metric label={scope ? "Matching items loaded" : "Total items"} value={formatCount(scope ? items?.length : backlog.data?.total)} />
    {truncation && <Copy tone="muted">{truncation}</Copy>}
    {!!backlog.error && <Copy tone="error">{backlog.error}</Copy>}
    {notice && <Copy tone={notice.failed ? 'error' : 'muted'}>{notice.text}</Copy>}
    {items?.length === 0 && <Copy tone="muted">No matching items in this page.</Copy>}
    {items?.map(item => {
      const canAct = item.status === 'todo' && !busyId;
      return <ListRow key={item.id} title={[item.priority ?? UNKNOWN, item.id, item.repo].join(' · ')}>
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
          <Button label="Draft in main console" disabled={!canAct} onPress={() => void draftApproval(item)} />
        </View>}
      </ListRow>;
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

  return <Card title="Schedules · All projects">
    <Metric label="Scheduler" value={modeLabel} />
    <Metric label="Active" value={formatCount(schedules.data?.active)} />
    {scheduler?.degraded === true && <Copy tone="error">
      {scheduler.reason ? 'Scheduler degraded: ' + scheduler.reason : 'Scheduler is degraded.'}
    </Copy>}
    {!!schedules.error && <Copy tone="error">{schedules.error}</Copy>}
    {notice && <Copy tone={notice.failed ? 'error' : 'muted'}>{notice.text}</Copy>}
    {schedules.data?.schedules.length === 0 && <Copy tone="muted">No schedules configured.</Copy>}
    {schedules.data?.schedules.map(item => <ListRow key={item.id} title={item.name}>
      <Metric label="Status" value={item.status} />
      <Metric label="Runs" value={formatCount(item.runCount)} />
      <Metric label="Last outcome" value={item.lastOutcome ?? UNKNOWN} />
      <Button label={runningId === item.id ? 'Queueing…' : 'Run now'}
        disabled={!canExecute || runningId !== undefined}
        onPress={() => void trigger(item.id, item.name)} />
    </ListRow>)}
  </Card>;
}
