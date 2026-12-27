import { useEffect, useRef, useState } from 'react';
import { Alert, View } from 'react-native';
import type { Connection } from '../api/connection';
import type { DaemonClient } from '../api/daemonClient';
import type { Grants } from '../api/contracts';
import type { HostController, HostState } from '../components/hostController';
import { HostManager } from '../components/HostManager';
import { Button, Card, Copy, Field, Page, errorText, styles, type ThemeName } from '../ui';

export function SettingsScreen({ hosts, controller, test, loadSaved, theme, setTheme }: {
  hosts: HostState; controller: HostController;
  test: (connection: Connection) => Promise<void>; loadSaved: () => Promise<Connection | null>;
  theme: ThemeName; setTheme: (theme: ThemeName) => void;
}) {
  const { active } = hosts;
  return <Page title="Settings">
    <HostManager state={hosts} {...{ controller, test, loadSaved }} />
    <Card title="Appearance">
      <View style={styles.row}>
        <Button label="Obsidian" selected={theme === 'dark'} onPress={() => setTheme('dark')} />
        <Button label="Alabaster" selected={theme === 'light'} onPress={() => setTheme('light')} />
        <Button label="High Contrast" selected={theme === 'high-contrast'} onPress={() => setTheme('high-contrast')} />
        <Button label="XREAL HUD" selected={theme === 'xreal-hud'} onPress={() => setTheme('xreal-hud')} />
      </View>
    </Card>
    {/* Keyed by session, so text loaded from one host can never be saved to another. */}
    {active && <GrantsEditor key={active.key} client={active.client} />}
  </Page>;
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

  return <Card title="Standing Grants">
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
  </Card>;
}
