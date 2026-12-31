import { useEffect, useState } from 'react';
import { ScrollView, View } from 'react-native';
import { Button, Copy, styles } from '../ui';
import type { ConnectionState, HostController, HostState } from './hostController';
import { AGE_TICK_MS, connectionBanner } from './staleness';

const CONNECTION_LABELS: Record<ConnectionState, string> = {
  live: 'live', connecting: 'connecting', offline: 'offline', paused: 'paused',
};

export function useClock(intervalMs: number, enabled: boolean) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    if (!enabled) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), intervalMs);
    return () => clearInterval(timer);
  }, [intervalMs, enabled]);
  return now;
}

export function HostBar({ state, controller }: { state: HostState; controller: HostController }) {
  const { active, profiles, switchingTo, foreground, error } = state;
  const now = useClock(AGE_TICK_MS, foreground);
  if (!profiles.length) return error ? <Copy tone="error">{error}</Copy> : null;
  const banner = active && connectionBanner({
    connection: active.connection, connectionError: active.connectionError, syncedAt: active.snapshot.lastSyncedAt,
    hasCache: !!(active.snapshot.threads.length || active.snapshot.quotas.length || active.snapshot.peers.length),
  }, now);
  return <View style={styles.bar}>
    <ScrollView horizontal showsHorizontalScrollIndicator={false} contentContainerStyle={styles.hosts}>
      {profiles.map(host => {
        const selected = host.uuid === active?.profile.uuid;
        const status = host.uuid === switchingTo ? 'switching' : selected ? CONNECTION_LABELS[active.connection] : null;
        return <Button key={host.uuid} label={status ? host.name + ' · ' + status : host.name} selected={selected}
          disabled={switchingTo !== undefined}
          onPress={() => { void controller.switchTo(host.uuid).catch(() => { /* Shown below from state.error. */ }); }} />;
      })}
    </ScrollView>
    {banner && <Copy tone={banner.tone}>{banner.text}{banner.detail ? ' ' + banner.detail : ''}</Copy>}
    {!!error && <View style={styles.row}>
      <Copy tone="error">{error}</Copy>
      <Button label="Dismiss" onPress={controller.dismissError} />
    </View>}
  </View>;
}
