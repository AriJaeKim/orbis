import { useEffect, useMemo, useRef, useState } from 'react';
import type { DaemonClient } from '../api/daemonClient';
import { Button, Card, Copy, Field, Page, errorText, useReading } from '../ui';

export function ConsoleScreen({ client }: { client: DaemonClient }) {
  const threads = useReading(client.fetchThreads);
  const [selected, setSelected] = useState<string>();
  const [sending, setSending] = useState(false);
  const threadId = threads.data?.find(thread => thread.id === selected)?.id ?? threads.data?.[0]?.id;
  const refreshThread = useRef<() => void>(undefined);
  return <Page title="Console" busy={threads.busy}
    refresh={() => { if (!sending) { void threads.refresh(); refreshThread.current?.(); } }}>
    {!!threads.error && <Copy tone="error">{threads.error}</Copy>}
    {threads.data?.length === 0 && <Copy tone="muted">No active threads.</Copy>}
    {!!threads.data?.length && <Card title="Threads">
      {threads.data.map(thread => <Button key={thread.id} label={thread.title}
        selected={thread.id === threadId} disabled={sending} onPress={() => setSelected(thread.id)} />)}
    </Card>}
    {threadId && <Conversation key={threadId} client={client} threadId={threadId}
      refreshThread={refreshThread} sending={sending} setSending={setSending} />}
  </Page>;
}

function Conversation({ client, threadId, refreshThread, sending, setSending }: {
  client: DaemonClient; threadId: string; refreshThread: React.RefObject<(() => void) | undefined>;
  sending: boolean; setSending: (value: boolean) => void;
}) {
  const reader = useMemo(() => () => client.fetchThread(threadId), [client, threadId]);
  const messages = useReading(reader);
  const [prompt, setPrompt] = useState('');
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
      const answer = await client.sendPrompt(threadId, text);
      setPrompt('');
      await messages.refresh();
      setReply(answer);
    } catch (failure) {
      setError(errorText(failure) + ' Pull to refresh before sending again.');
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
