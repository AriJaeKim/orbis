import { useRef, useState } from 'react';
import { Alert, View } from 'react-native';
import { Button, Card, Copy, errorText, styles } from '../ui';
import type { HostController, HostView } from './hostController';

const MAX_LISTED = 3;

/** Shown above every tab, because a held message belongs to no address until this is answered. */
export function HeldPrompts({ view, controller }: { view: HostView; controller: HostController }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const lock = useRef(false);
  const { held, profile, snapshot } = view;
  if (!held.length) return null;

  async function act(task: () => Promise<unknown>) {
    if (lock.current) return;
    lock.current = true;
    setBusy(true);
    setError('');
    try { await task(); }
    catch (failure) { setError(errorText(failure)); }
    finally { lock.current = false; setBusy(false); }
  }

  const count = held.length === 1 ? '1 message' : held.length + ' messages';
  return <View style={styles.bar}><Card title={count + ' held'}>
    <Copy>The address of {profile.name} changed after you wrote {held.length === 1 ? 'this' : 'these'}. Send to {profile.url}?</Copy>
    {held.slice(0, MAX_LISTED).map(item => <Copy key={item.id} tone="muted" lines={2}>
      {(snapshot.threads.find(thread => thread.id === item.threadId)?.title ?? item.threadId) + ' · ' + item.text}
    </Copy>)}
    {held.length > MAX_LISTED && <Copy tone="muted">{held.length - MAX_LISTED} more in Console.</Copy>}
    {!!error && <Copy tone="error">{error}</Copy>}
    <View style={styles.row}>
      <Button label={'Send ' + count} selected disabled={busy}
        onPress={() => void act(() => controller.confirmHeld(profile.url))} />
      <Button label="Discard" disabled={busy} onPress={() => Alert.alert('Discard ' + count + '?',
        'Held messages are deleted from this device and never sent.', [
          { text: 'Cancel', style: 'cancel' },
          { text: 'Discard', style: 'destructive',
            onPress: () => void act(() => Promise.all(held.map(controller.discardHeld))) },
        ])} />
    </View>
  </Card></View>;
}
