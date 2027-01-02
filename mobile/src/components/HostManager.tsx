import { useRef, useState } from 'react';
import { Alert, Switch, View } from 'react-native';
import type { Connection } from '../api/connection';
import type { HostProfile } from '../storage/types';
import { Button, Copy, Field, ListRow, Metric, errorText, styles, usePalette } from '../ui';
import type { HostController, HostState } from './hostController';
import { deleteWarning, draftFrom, emptyDraft, planEdit, testTarget, type HostDraft } from './hostForm';
import { formatAge } from './staleness';

export function HostManager({ state, controller, test, loadSaved }: {
  state: HostState; controller: HostController;
  test: (connection: Connection) => Promise<void>; loadSaved: () => Promise<Connection | null>;
}) {
  const colors = usePalette();
  const { profiles, active, switchingTo } = state;
  // undefined: no form. null: a new host.
  const [editing, setEditing] = useState<HostProfile | null | undefined>(profiles.length ? undefined : null);
  const [draft, setDraft] = useState<HostDraft>(emptyDraft);
  const [notice, setNotice] = useState<{ text: string; failed: boolean }>();
  const [busy, setBusy] = useState(false);
  const activeId = active?.profile.uuid;
  const [owner, setOwner] = useState(activeId);
  const lock = useRef(false);
  const isActive = (host: HostProfile) => host.uuid === active?.profile.uuid;
  const unsent = (host: HostProfile) => isActive(host) ? active?.unsent : undefined;
  const set = (change: Partial<HostDraft>) => setDraft(previous => ({ ...previous, ...change }));

  async function act(task: () => Promise<void>, success: string) {
    if (lock.current) return;
    lock.current = true;
    setBusy(true);
    setNotice(undefined);
    try {
      await task();
      setNotice({ text: success, failed: false });
    } catch (failure) {
      setNotice({ text: errorText(failure), failed: true });
    } finally {
      lock.current = false;
      setBusy(false);
    }
  }
  function open(host: HostProfile | null) {
    setEditing(host);
    setDraft(host ? draftFrom(host) : emptyDraft);
    setNotice(undefined);
  }
  function close() {
    setEditing(undefined);
    // Do not keep a typed token in memory after the form is gone.
    setDraft(emptyDraft);
  }

  // A half-typed edit or token belongs to the host that was active when it was opened.
  // An action started here reports its own result after this.
  if (activeId && activeId !== owner) {
    setOwner(activeId);
    close();
    setNotice(undefined);
  }

  function save() {
    if (!editing) {
      void act(async () => { await controller.add(draft); close(); }, 'Host added.');
      return;
    }
    let plan;
    try { plan = planEdit(editing, draft, unsent(editing)); }
    catch (failure) { setNotice({ text: errorText(failure), failed: true }); return; }
    const { changes, warning } = plan;
    const commit = () => void act(async () => { await controller.edit(editing.uuid, changes); close(); }, 'Host saved.');
    if (!warning) { commit(); return; }
    Alert.alert('Change the server address?', warning, [
      { text: 'Cancel', style: 'cancel' },
      { text: 'Change address', onPress: commit },
    ]);
  }

  function remove(host: HostProfile) {
    Alert.alert('Delete ' + host.name + '?', deleteWarning(host, unsent(host)), [
      { text: 'Cancel', style: 'cancel' },
      { text: 'Delete host', style: 'destructive', onPress: () => void act(async () => {
        await controller.remove(host.uuid);
        if (editing?.uuid === host.uuid) close();
      }, 'Host deleted.') },
    ]);
  }

  const locked = busy || switchingTo !== undefined;
  return <>
    {!!state.pendingCleanup && <>
      <Copy tone="error">Local cleanup pending for {state.pendingCleanup} removed host(s).</Copy>
      <Button label="Retry cleanup" disabled={busy}
        onPress={() => void act(controller.retryCleanup, 'Local cleanup complete.')} />
    </>}
    {!profiles.length && <Copy tone="muted">No hosts yet. Add one to connect.</Copy>}
    {profiles.map(host => <ListRow key={host.uuid} title={host.name}>
      <Copy tone="muted">{host.url}</Copy>
      <Metric label="Last connected" value={host.lastConnectedAt === null ? 'Never'
        : formatAge(host.lastConnectedAt, Date.now()) ?? 'Unknown'} />
      <View style={styles.row}>
        <Button label={isActive(host) ? 'Active' : 'Switch'} selected={isActive(host)} disabled={locked || isActive(host)}
          onPress={() => void act(() => controller.switchTo(host.uuid), 'Switched to ' + host.name + '.')} />
        <Button label="Edit" disabled={locked} onPress={() => open(host)} />
        <Button label="Delete" disabled={locked} onPress={() => remove(host)} />
      </View>
    </ListRow>)}
    {editing === undefined ? <Button label="Add host" disabled={locked} onPress={() => open(null)} />
      : <ListRow title={editing ? 'Edit ' + editing.name : 'Add host'}>
        <Field label="Name" value={draft.name} editable={!busy} placeholder="Studio PC"
          onChangeText={name => set({ name })} />
        <Field label="Server URL" value={draft.url} editable={!busy} keyboardType="url"
          autoComplete="off" placeholder="https://orbis.example.org"
          onChangeText={url => set({ url })} />
        <Field label={editing ? 'Bearer token (blank keeps the saved one)' : 'Bearer token'}
          value={draft.token} editable={!busy} secureTextEntry autoComplete="off"
          autoCorrect={false} onChangeText={token => set({ token })} />
        <View style={styles.row}>
          <Switch accessibilityLabel="Allow private HTTP" accessibilityRole="switch"
            value={draft.allowPrivateHttp} disabled={busy}
            trackColor={{ false: colors.line, true: colors.accent }}
            thumbColor={draft.allowPrivateHttp ? colors.onAccent : colors.card}
            ios_backgroundColor={colors.line}
            onValueChange={allowPrivateHttp => set({ allowPrivateHttp })} />
          <Copy>Allow private HTTP</Copy>
        </View>
        <Copy tone={draft.allowPrivateHttp ? 'error' : 'muted'}>
          HTTP sends your bearer token without TLS. Use it only on a network you trust.
        </Copy>
        <View style={styles.row}>
          <Button label="Test connection" disabled={locked} onPress={() => void act(async () => {
            await test(await testTarget(draft, editing ?? undefined, !!editing && isActive(editing), loadSaved));
          }, 'Connected to the daemon.')} />
          <Button label={editing ? 'Save host' : 'Add host'} selected disabled={locked} onPress={save} />
          {!!profiles.length && <Button label="Cancel" disabled={busy} onPress={close} />}
        </View>
      </ListRow>}
    {notice && <Copy tone={notice.failed ? 'error' : undefined}>{notice.text}</Copy>}
  </>;
}
