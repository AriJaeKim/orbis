import { useEffect, useMemo, useState } from 'react';
import { fetch } from 'expo/fetch';
import * as SecureStore from 'expo-secure-store';
import { KeyboardAvoidingView, Platform, StatusBar, View } from 'react-native';
import { SafeAreaProvider, SafeAreaView } from 'react-native-safe-area-context';
import { type Connection, validateConnection } from './api/connection';
import { createDaemonClient } from './api/daemonClient';
import { ConsoleScreen } from './screens/ConsoleScreen';
import { FleetScreen } from './screens/FleetScreen';
import { MonitorScreen } from './screens/MonitorScreen';
import { SettingsScreen } from './screens/SettingsScreen';
import { createConnectionStore } from './storage/connectionStore';
import { Button, Copy, NOT_CONNECTED, Page, Theme, errorText, paletteFor, styles, type ThemeName } from './ui';

const KEYCHAIN_OPTIONS: SecureStore.SecureStoreOptions = {
  keychainAccessible: SecureStore.WHEN_UNLOCKED_THIS_DEVICE_ONLY,
};
const store = createConnectionStore(SecureStore, KEYCHAIN_OPTIONS);
const THEME_KEY = 'orbis.theme';
const tabs = ['Monitor', 'Console', 'Fleet', 'Settings'] as const;
const makeClient = (connection: Connection) => createDaemonClient(connection, fetch);

export default function App() {
  const [tab, setTab] = useState<typeof tabs[number]>('Monitor');
  const [theme, setTheme] = useState<ThemeName>('dark');
  const [connection, setConnection] = useState<Connection | null>(null);
  const [connectionVersion, setConnectionVersion] = useState(0);
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState('');
  const colors = paletteFor(theme);
  const client = useMemo(() => connection ? makeClient(connection) : null, [connection]);

  useEffect(() => {
    let mounted = true;
    void Promise.allSettled([
      store.load(),
      SecureStore.getItemAsync(THEME_KEY, KEYCHAIN_OPTIONS),
    ]).then(([saved, appearance]) => {
      if (!mounted) return;
      if (
        appearance.status === 'fulfilled'
        && (appearance.value === 'light'
          || appearance.value === 'dark'
          || appearance.value === 'high-contrast'
          || appearance.value === 'xreal-hud')
      ) {
        setTheme(appearance.value);
      }
      if (saved.status === 'rejected') setError('Could not open the saved connection. Enter your connection in Settings.');
      if (saved.status === 'fulfilled') setConnection(saved.value);
      if (saved.status === 'rejected' || !saved.value) setTab('Settings');
      setLoaded(true);
    });
    return () => { mounted = false; };
  }, []);

  async function save(candidate: Connection) {
    const next = validateConnection(candidate);
    try { await store.save(next); }
    catch { throw new Error('Could not save the connection on this device.'); }
    setConnection(next);
    setConnectionVersion(version => version + 1);
    setError('');
  }

  async function clear() {
    try { await store.clear(); }
    catch { throw new Error('Could not remove the saved connection from this device.'); }
    setConnection(null);
    setError('');
  }

  function changeTheme(value: ThemeName) {
    setTheme(value);
    void SecureStore.setItemAsync(THEME_KEY, value, KEYCHAIN_OPTIONS).catch(() => {
      setError('Could not remember the appearance setting on this device.');
    });
  }

  return <SafeAreaProvider><Theme.Provider value={colors}>
    <SafeAreaView style={[styles.fill, { backgroundColor: colors.bg }]}>
      <StatusBar barStyle={theme === 'light' ? 'dark-content' : 'light-content'} />
      <KeyboardAvoidingView style={styles.fill} behavior={Platform.OS === 'ios' ? 'padding' : undefined}>
        {!loaded ? <Page title="Orbis"><Copy>Opening Orbis…</Copy></Page> : <>
          {!!error && <Copy tone="error">{error}</Copy>}
          <View style={styles.fill}>
            {client && <View key={connectionVersion} style={tab === 'Console' ? styles.fill : styles.hidden}>
              <ConsoleScreen client={client} active={tab === 'Console'} />
            </View>}
            {tab === 'Settings' && <SettingsScreen {...{ connection, client, makeClient, save, clear, theme }}
              setTheme={changeTheme} />}
            {!client && tab !== 'Settings' && <Page title={tab}><Copy>{NOT_CONNECTED}</Copy>
              <Button label="Open Settings" onPress={() => setTab('Settings')} />
            </Page>}
            {client && tab === 'Monitor' && <MonitorScreen client={client} />}
            {client && tab === 'Fleet' && <FleetScreen client={client} />}
          </View>
          <View accessibilityRole="tablist" style={[styles.tabs, { borderColor: colors.line }]}>
            {tabs.map(item => <Button key={item} tab label={item} selected={item === tab}
              onPress={() => setTab(item)} />)}
          </View>
        </>}
      </KeyboardAvoidingView>
    </SafeAreaView>
  </Theme.Provider></SafeAreaProvider>;
}
