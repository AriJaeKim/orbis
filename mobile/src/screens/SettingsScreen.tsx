import { useEffect, useRef, useState } from 'react';
import { randomUUID } from 'expo-crypto';
import { Alert, View } from 'react-native';
import type { Connection } from '../api/connection';
import type { DaemonClient } from '../api/daemonClient';
import type { Grants } from '../api/contracts';
import type { HostController, HostState } from '../components/hostController';
import { HostManager } from '../components/HostManager';
import { Button, Copy, DisclosureRow, Field, NOT_CONNECTED, Page, errorText, styles, type ThemeName } from '../ui';
import { FleetScreen } from './FleetScreen';
import { MonitorScreen } from './MonitorScreen';

export function SettingsScreen({ hosts, controller, test, loadSaved, theme, setTheme }: {
  hosts: HostState; controller: HostController;
  test: (connection: Connection) => Promise<void>; loadSaved: () => Promise<Connection | null>;
  theme: ThemeName; setTheme: (theme: ThemeName) => void;
}) {
  const { active, foreground } = hosts;
  const usage = useRef<() => Promise<void>>(null);
  const fleet = useRef<() => Promise<void>>(null);
  const [refreshing, setRefreshing] = useState(false);
  async function refresh() {
    setRefreshing(true);
    try {
      await Promise.all([controller.refresh(), usage.current?.(), fleet.current?.()]);
    } finally {
      setRefreshing(false);
    }
  }
  const disconnected = <Copy tone="muted">{NOT_CONNECTED}</Copy>;
  return <Page title="System" busy={refreshing} refresh={active && foreground ? refresh : undefined}>
    <DisclosureRow title="Usage">
      {active ? <MonitorScreen key={active.key} view={active} active={foreground} refresh={usage} /> : disconnected}
    </DisclosureRow>
    <DisclosureRow title="Fleet">
      {active ? <FleetScreen key={active.key} view={active} active={foreground} refresh={fleet} /> : disconnected}
    </DisclosureRow>
    <DisclosureRow title="Hosts & Appearance" initiallyOpen={!active}>
      <HostManager state={hosts} {...{ controller, test, loadSaved }} />
      <Copy tone="muted">Appearance</Copy>
      <View style={styles.row}>
        <Button label="Obsidian" selected={theme === 'dark'} onPress={() => setTheme('dark')} />
        <Button label="Alabaster" selected={theme === 'light'} onPress={() => setTheme('light')} />
        <Button label="High Contrast" selected={theme === 'high-contrast'} onPress={() => setTheme('high-contrast')} />
        <Button label="XREAL HUD" selected={theme === 'xreal-hud'} onPress={() => setTheme('xreal-hud')} />
      </View>
    </DisclosureRow>
    {active && foreground && <DisclosureRow title="Push alerts">
      <PushAlerts key={active.key} client={active.client} />
    </DisclosureRow>}
    {/* Preserve edits on collapse, but never carry a draft into a different session. */}
    <DisclosureRow key={active?.key} title="Standing Grants" keepMounted>
      {active ? <GrantsEditor key={active.key} client={active.client} /> : disconnected}
    </DisclosureRow>
  </Page>;
}

function PushAlerts({ client }: { client: DaemonClient }) {
  const [endpoint, setEndpoint] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState(false);
  async function update(enable: boolean) {
    if (busy) return;
    setBusy(true);
    setNotice('');
    try {
      if (enable) await client.registerPush(endpoint.trim(), randomUUID());
      else await client.unregisterPush();
      setEndpoint('');
      setNotice(enable ? 'Endpoint registered for this host.' : 'Push alerts disabled for this host.');
    } catch {
      setNotice('Could not update push alerts. Check the pairing for this phone and try again.');
    } finally {
      setBusy(false);
    }
  }
  return <>
    <Copy tone="muted">Use a private HTTPS endpoint from your push distributor. The relay sees alert severity, timing and a random event ID.</Copy>
    <Field label="Push endpoint" value={endpoint} onChangeText={setEndpoint} secureTextEntry
      autoComplete="off" editable={!busy} maxLength={4096} />
    <View style={styles.row}>
      <Button label="Register endpoint" disabled={busy || !endpoint.trim().startsWith('https://')} onPress={() => void update(true)} />
      <Button label="Turn off" disabled={busy} onPress={() => void update(false)} />
    </View>
    {!!notice && <Copy>{notice}</Copy>}
  </>;
}

function GrantsEditor({ client }: { client: DaemonClient }) {
  const [original, setOriginal] = useState<Grants>();
  const [content, setContent] = useState('');
  const [notice, setNotice] = useState<{ text: string; failed: boolean }>();
  const [busy, setBusy] = useState(false);
  const generation = useRef(0);
  const lock = useRef(false);
  const changed = original?.content != null && content !== original.content;

  async function sync(write?: { original: Grants; content: string }) {
    if (lock.current) return;
    lock.current = true;
    const version = generation.current;
    setBusy(true);
    setNotice(undefined);
    try {
      let result = await client.fetchGrants();
      if (version !== generation.current) return;
      if (write) {
        if (result.status === 'tampered' || result.status !== write.original.status
          || result.sha256 !== write.original.sha256) {
          throw new Error('Standing Grants changed on the daemon. Reload before editing again.');
        }
        result = await client.saveGrants(write.content, write.original.sha256);
        if (result.status !== 'verified' || result.content !== write.content) {
          throw new Error('The daemon could not verify the saved document. Reload before editing again.');
        }
      }
      if (version !== generation.current) return;
      setOriginal(result);
      setContent(result.content ?? '');
      if (write) setNotice({ text: 'Standing Grants saved.', failed: false });
    } catch (failure) {
      if (version === generation.current) setNotice({ text: errorText(failure), failed: true });
    } finally {
      if (version === generation.current) {
        lock.current = false;
        setBusy(false);
      }
    }
  }

  useEffect(() => {
    setOriginal(undefined);
    setContent('');
    void sync();
    return () => { generation.current += 1; lock.current = false; };
  }, [client]);

  return <>
    {!!notice && <Copy tone={notice.failed ? 'error' : undefined}>{notice.text}</Copy>}
    {original?.status === 'tampered' && <Copy tone="error">
      The daemon could not verify this document. Check it on the daemon host.
    </Copy>}
    {original?.content != null && <Field label="Standing Grants document" value={content} multiline
      editable={!busy} onChangeText={setContent} style={styles.editor} />}
    <View style={styles.row}>
      <Button label={busy ? 'Working…' : 'Reload grants'} disabled={busy}
        onPress={() => {
          if (!changed) { void sync(); return; }
          Alert.alert('Discard local edits?', 'Reload the document from the daemon.', [
            { text: 'Cancel', style: 'cancel' },
            { text: 'Reload', onPress: () => void sync() },
          ]);
        }} />
      {original?.content != null && <Button label="Save grants" selected disabled={busy || !changed}
        onPress={() => Alert.alert('Update Standing Grants?', 'This replaces the daemon’s grants document.', [
          { text: 'Cancel', style: 'cancel' },
          { text: 'Update grants', onPress: () => void sync({ original, content }) },
        ])} />}
    </View>
  </>;
}
