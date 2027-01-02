import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import { fetch } from 'expo/fetch';
import { randomUUID } from 'expo-crypto';
import { requireOptionalNativeModule } from 'expo';
import { humanApprovals, type OwnerTransport } from './api/humanApprovals';
import { bindApprovalLifecycle, createApprovalSessions } from './api/approvalController';
import * as SecureStore from 'expo-secure-store';
import preferences from 'expo-sqlite/kv-store';
import { createLegacyConnectionStore } from './storage/legacyConnection';
import { Alert, AppState, Keyboard, KeyboardAvoidingView, Platform, StatusBar, View } from 'react-native';
import { initialWindowMetrics, SafeAreaProvider, SafeAreaView } from 'react-native-safe-area-context';
import type { Connection } from './api/connection';
import { createDaemonClient } from './api/daemonClient';
import { HeldPrompts } from './components/HeldPrompts';
import { HostBar } from './components/HostBar';
import { HostController } from './components/hostController';
import { destinationReads, restoreDestination, tabs, type Destination } from './routeRegistry';
import { ConsoleScreen, WorkScreen } from './screens/ConsoleScreen';
import { NowScreen } from './screens/NowScreen';
import { SettingsScreen } from './screens/SettingsScreen';
import { createConnectionStore } from './storage/connectionStore';
import { openMobileStorage } from './storage/native';
import {
  Button, Copy, keyboardAvoidingBehavior, NOT_CONNECTED, Page,
  paletteFor, styles, Theme, type ThemeName,
} from './ui';

const KEYCHAIN_OPTIONS: SecureStore.SecureStoreOptions = {
  keychainAccessible: SecureStore.WHEN_UNLOCKED_THIS_DEVICE_ONLY,
};
// The active host's saved token, for testing it without typing it again.
const store = createConnectionStore(SecureStore, KEYCHAIN_OPTIONS);
const controller = new HostController(() => openMobileStorage(SecureStore, KEYCHAIN_OPTIONS));
const approvalSession = createApprovalSessions();
const owner = requireOptionalNativeModule<OwnerTransport>('orbis-owner');
const THEME_KEY = 'orbis.theme';
const ROUTE_KEY = 'orbis.destination';
const testConnection = async (connection: Connection) => {
  await createDaemonClient(connection, fetch).fetchStatus();
};

export default function App() {
  const [tab, setTab] = useState<Destination>('Now');
  const [scope, setScope] = useState({ host: '', id: '' });
  const navigated = useRef(false);
  const saving = useRef(Promise.resolve());
  function navigate(next: Destination) {
    navigated.current = true;
    setTab(next);
    saving.current = saving.current.then(() => SecureStore.setItemAsync(ROUTE_KEY, next, KEYCHAIN_OPTIONS))
      .catch(() => { /* Navigation still works if storage is unavailable. */ });
  }
  const [theme, setTheme] = useState<ThemeName>('dark');
  const [themeError, setThemeError] = useState('');
  const [keyboardOpen, setKeyboardOpen] = useState(() => Keyboard.isVisible());
  const hosts = useSyncExternalStore(controller.subscribe, controller.snapshot);
  const colors = paletteFor(theme);
  const { active, foreground, status } = hosts;
  const approvals = useMemo(() => active && approvalSession(active.profile,
    humanApprovals(active.profile.url, owner), randomUUID), [active?.key, active?.profile.url]);
  useEffect(() => {
    if (!approvals) return;
    const lifecycle = bindApprovalLifecycle(approvals, controller.snapshot, active?.key);
    const unsubscribe = controller.subscribe(lifecycle.sync);
    lifecycle.sync();
    return () => { unsubscribe(); lifecycle.dispose(); };
  }, [approvals, active?.key]);
  useEffect(() => {
    if (tab === 'Now' || tab === 'Chat') void approvals?.refresh();
  }, [tab, approvals]);
  const reads = useMemo(() => {
    if (!active) return;
    const { key, profile } = active;
    return destinationReads(store.load, fetch, profile.url, () => {
      const host = controller.snapshot();
      return host.active?.key === key && !host.switchingTo;
    });
  }, [active?.key, active?.profile.url]);

  useEffect(() => {
    let mounted = true;
    const subscription = AppState.addEventListener('change', state => controller.setForeground(state === 'active'));
    const kbShow = Platform.OS === 'ios'
      ? null
      : Keyboard.addListener('keyboardDidShow', () => setKeyboardOpen(true));
    const kbHide = Platform.OS === 'ios'
      ? null
      : Keyboard.addListener('keyboardDidHide', () => setKeyboardOpen(false));
    controller.setForeground(AppState.currentState === 'active');
    void controller.start();
    void SecureStore.getItemAsync(ROUTE_KEY, KEYCHAIN_OPTIONS).then(value => {
      if (mounted && !navigated.current) setTab(restoreDestination(value));
    }, () => { /* First visit opens Now. */ });
    void preferences.getItem(THEME_KEY).then(async saved => {
      if (saved !== null) return saved;
      const legacy = await SecureStore.getItemAsync(THEME_KEY, KEYCHAIN_OPTIONS);
      if (legacy !== null) await preferences.setItem(THEME_KEY, legacy);
      return legacy;
    }).then(value => {
      if (mounted && (value === 'light' || value === 'dark' || value === 'high-contrast' || value === 'xreal-hud')) {
        setTheme(value);
      }
    }, () => { /* The default appearance still works. */ });
    return () => {
      mounted = false;
      subscription.remove();
      kbShow?.remove();
      kbHide?.remove();
      controller.setForeground(false);
    };
  }, []);

  function changeTheme(value: ThemeName) {
    setTheme(value);
    void preferences.setItem(THEME_KEY, value).catch(() => {
      setThemeError('Could not remember the appearance setting on this device.');
    });
  }

  return <SafeAreaProvider initialMetrics={initialWindowMetrics}><Theme.Provider value={colors}>
    <SafeAreaView edges={['top', 'right', 'bottom', 'left']} style={[styles.fill, { backgroundColor: colors.bg }]}>
      <StatusBar barStyle={theme === 'light' ? 'dark-content' : 'light-content'}
        backgroundColor="transparent" translucent />
      <KeyboardAvoidingView style={styles.fill}
        behavior={keyboardAvoidingBehavior(Platform.OS)}
        enabled={Platform.OS === 'ios' || keyboardOpen}>
        {status === 'opening' && <Page title="Orbis"><Copy>Opening Orbis…</Copy></Page>}
        {status === 'failed' && <Page title="Orbis">
          <Copy tone="error">Could not open the saved hosts on this device. {hosts.error}</Copy>
          <Button label="Try again" onPress={() => void controller.start()} />
          <Button label="Forget legacy connection" onPress={() => Alert.alert('Forget legacy connection?',
            'Remove old single-host credentials from this device. Saved host profiles stay intact.', [
              { text: 'Cancel', style: 'cancel' },
              { text: 'Forget', style: 'destructive', onPress: () => {
                void createLegacyConnectionStore(SecureStore, KEYCHAIN_OPTIONS).clear()
                  .then(controller.start, () => Alert.alert('Could not clear the saved connection. Try again.'));
              } },
            ])} />
        </Page>}
        {status === 'ready' && <>
          {!!themeError && <Copy tone="error">{themeError}</Copy>}
          <HostBar state={hosts} controller={controller} />
          {active && <HeldPrompts key={'held:' + active.key} view={active} controller={controller} />}
          <View style={styles.fill}>
            {active && <View key={'chats:' + active.key} style={tab === 'Chat' ? styles.fill : styles.hidden}>
              <ConsoleScreen view={active} controller={controller} refreshing={hosts.refreshing} approvals={approvals}
                active={tab === 'Chat' && foreground} shown={tab === 'Chat'} />
            </View>}
            {tab === 'System' && <SettingsScreen {...{ hosts, controller, theme }} test={testConnection}
              loadSaved={store.load} setTheme={changeTheme} />}
            {!active && tab !== 'System' && <Page title={tab}><Copy>{NOT_CONNECTED}</Copy>
              <Button label="Open System" onPress={() => navigate('System')} />
            </Page>}
            {active && reads && approvals && tab === 'Now' && <NowScreen key={active.key}
              view={active} reads={reads} approvals={approvals} controller={controller}
              active={foreground} onProject={id => { setScope({ host: active.key, id }); navigate('Work'); }} />}
            {active && reads && <View key={'work:' + active.key} style={tab === 'Work' ? styles.fill : styles.hidden}>
              <WorkScreen view={active} controller={controller} reads={reads} active={foreground && tab === 'Work'}
                scope={scope.host === active.key ? scope.id : ''} setScope={id => setScope({ host: active.key, id })}
                openChat={id => { void controller.select(id); navigate('Chat'); }} />
            </View>}
          </View>
          <View accessibilityRole="tablist" style={[styles.tabs, { borderColor: colors.line }]}>
            {tabs.map(item => <Button key={item} tab label={item} selected={item === tab}
              onPress={() => navigate(item)} />)}
          </View>
        </>}
      </KeyboardAvoidingView>
    </SafeAreaView>
  </Theme.Provider></SafeAreaProvider>;
}
