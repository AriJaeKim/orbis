import { useEffect, useState, useSyncExternalStore } from 'react';
import { fetch } from 'expo/fetch';
import * as SecureStore from 'expo-secure-store';
import { AppState, KeyboardAvoidingView, Platform, StatusBar, View } from 'react-native';
import { SafeAreaProvider, SafeAreaView } from 'react-native-safe-area-context';
import type { Connection } from './api/connection';
import { createDaemonClient } from './api/daemonClient';
import { HeldPrompts } from './components/HeldPrompts';
import { HostBar } from './components/HostBar';
import { HostController } from './components/hostController';
import { ConsoleScreen } from './screens/ConsoleScreen';
import { FleetScreen } from './screens/FleetScreen';
import { MonitorScreen } from './screens/MonitorScreen';
import { SettingsScreen } from './screens/SettingsScreen';
import { createConnectionStore } from './storage/connectionStore';
import { openMobileStorage } from './storage/native';
import { Button, Copy, NOT_CONNECTED, Page, Theme, paletteFor, styles, type ThemeName } from './ui';

const KEYCHAIN_OPTIONS: SecureStore.SecureStoreOptions = {
  keychainAccessible: SecureStore.WHEN_UNLOCKED_THIS_DEVICE_ONLY,
};
// The active host's saved token, for testing it without typing it again.
const store = createConnectionStore(SecureStore, KEYCHAIN_OPTIONS);
const controller = new HostController(() => openMobileStorage(SecureStore, KEYCHAIN_OPTIONS));
const THEME_KEY = 'orbis.theme';
const tabs = ['Monitor', 'Console', 'Fleet', 'Settings'] as const;
const testConnection = async (connection: Connection) => {
  await createDaemonClient(connection, fetch).fetchStatus();
};

export default function App() {
  const [tab, setTab] = useState<typeof tabs[number]>('Monitor');
  const [theme, setTheme] = useState<ThemeName>('dark');
  const [themeError, setThemeError] = useState('');
  const hosts = useSyncExternalStore(controller.subscribe, controller.snapshot);
  const colors = paletteFor(theme);
  const { active, foreground, status } = hosts;

  useEffect(() => {
    let mounted = true;
    const subscription = AppState.addEventListener('change', state => controller.setForeground(state === 'active'));
    controller.setForeground(AppState.currentState === 'active');
    void controller.start().then(() => {
      if (mounted && !controller.snapshot().active) setTab('Settings');
    });
    void SecureStore.getItemAsync(THEME_KEY, KEYCHAIN_OPTIONS).then(value => {
      if (mounted && (value === 'light' || value === 'dark' || value === 'high-contrast' || value === 'xreal-hud')) {
        setTheme(value);
      }
    }, () => { /* The default appearance still works. */ });
    return () => {
      mounted = false;
      subscription.remove();
      controller.setForeground(false);
    };
  }, []);

  function changeTheme(value: ThemeName) {
    setTheme(value);
    void SecureStore.setItemAsync(THEME_KEY, value, KEYCHAIN_OPTIONS).catch(() => {
      setThemeError('Could not remember the appearance setting on this device.');
    });
  }

  return <SafeAreaProvider><Theme.Provider value={colors}>
    <SafeAreaView style={[styles.fill, { backgroundColor: colors.bg }]}>
      <StatusBar barStyle={theme === 'light' ? 'dark-content' : 'light-content'} />
      <KeyboardAvoidingView style={styles.fill} behavior={Platform.OS === 'ios' ? 'padding' : undefined}>
        {status === 'opening' && <Page title="Orbis"><Copy>Opening Orbis…</Copy></Page>}
        {status === 'failed' && <Page title="Orbis">
          <Copy tone="error">Could not open the saved hosts on this device. {hosts.error}</Copy>
          <Button label="Try again" onPress={() => void controller.start()} />
        </Page>}
        {status === 'ready' && <>
          {!!themeError && <Copy tone="error">{themeError}</Copy>}
          <HostBar state={hosts} controller={controller} />
          {active && <HeldPrompts key={'held:' + active.key} view={active} controller={controller} />}
          <View style={styles.fill}>
            {active && <View key={active.key} style={tab === 'Console' ? styles.fill : styles.hidden}>
              <ConsoleScreen view={active} controller={controller} refreshing={hosts.refreshing}
                active={tab === 'Console' && foreground} />
            </View>}
            {tab === 'Settings' && <SettingsScreen {...{ hosts, controller, theme }} test={testConnection}
              loadSaved={store.load} setTheme={changeTheme} />}
            {!active && tab !== 'Settings' && <Page title={tab}><Copy>{NOT_CONNECTED}</Copy>
              <Button label="Open Settings" onPress={() => setTab('Settings')} />
            </Page>}
            {active && tab === 'Monitor' && <MonitorScreen key={'monitor:' + active.key} view={active}
              controller={controller} active={foreground} />}
            {active && tab === 'Fleet' && <FleetScreen key={'fleet:' + active.key} view={active}
              controller={controller} active={foreground} />}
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
