import { useEffect, useState } from 'react';
import { View } from 'react-native';
import { Button, Copy, Pill, Sheet, styles } from '../ui';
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
  const [open, setOpen] = useState(false);
  const now = useClock(AGE_TICK_MS, foreground && open);
  if (!profiles.length && !error) return null;
  const target = profiles.find(host => host.uuid === switchingTo);
  const status = target ? 'switching' : active ? CONNECTION_LABELS[active.connection] : 'disconnected';
  const banner = active && connectionBanner({
    connection: active.connection, connectionError: active.connectionError, syncedAt: active.snapshot.lastSyncedAt,
    hasCache: !!(active.snapshot.threads.length || active.snapshot.quotas.length || active.snapshot.peers.length),
  }, now);
  return <View style={styles.bar}>
    <Pill label={target?.name ?? active?.profile.name ?? 'Hosts'} status={error ? status + ' · error' : status}
      onPress={() => setOpen(true)} />
    <Sheet title="Hosts" open={open} onClose={() => setOpen(false)}>
      {banner && <Copy tone={banner.tone}>{banner.text}{banner.detail ? ' ' + banner.detail : ''}</Copy>}
      {!!error && <>
        <Copy tone="error">{error}</Copy>
        <Button label="Dismiss" onPress={controller.dismissError} />
      </>}
      {profiles.map(host => {
        const selected = host.uuid === active?.profile.uuid;
        const detail = host.uuid === switchingTo ? 'switching' : selected ? CONNECTION_LABELS[active.connection] : null;
        return <Button key={host.uuid} label={detail ? host.name + ' · ' + detail : host.name} selected={selected}
          disabled={switchingTo !== undefined}
          onPress={() => {
            void controller.switchTo(host.uuid).then(() => setOpen(false), () => { /* Error shown above. */ });
          }} />;
      })}
    </Sheet>
  </View>;
}
