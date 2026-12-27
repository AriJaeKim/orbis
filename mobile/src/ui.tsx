import { createContext, useCallback, useContext, useEffect, useImperativeHandle, useRef, useState, type ReactNode } from 'react';
import {
  Pressable, RefreshControl, ScrollView, StyleSheet, Text, TextInput, View,
  type TextInputProps, type ViewProps,
} from 'react-native';

const palettes = {
  dark: {
    bg: '#080A0E', card: '#12151A', text: '#EDF0F6', muted: '#C9D0D9', line: '#1E2228',
    accent: '#7DC9FC', onAccent: '#080A0E', error: '#F9A19E',
  },
  light: {
    bg: '#F2F0EA', card: '#FDFCF9', text: '#10151D', muted: '#3F4550', line: '#EBEAE2',
    accent: '#1159B8', onAccent: '#FDFCF9', error: '#B02429',
  },
  'high-contrast': {
    bg: '#000000', card: '#07090C', text: '#FFFFFF', muted: '#E2E7ED', line: '#171B20',
    accent: '#94DFFD', onAccent: '#000000', error: '#FBAFAE',
  },
  'xreal-hud': {
    bg: '#000000', card: '#040406', text: '#F6FBFC', muted: '#DAE5E7', line: '#57F4EF',
    accent: '#57F4EF', onAccent: '#000000', error: '#FCB8B3',
  },
};
export type ThemeName = keyof typeof palettes;
export const Theme = createContext(palettes.dark);
export const usePalette = () => useContext(Theme);
export const paletteFor = (theme: ThemeName) => palettes[theme];
export const errorText = (error: unknown) => error instanceof Error ? error.message : 'Something went wrong.';
export const NOT_CONNECTED = 'Add a host in Settings.';

export function useReading<T>(read: (signal: AbortSignal) => Promise<T>, intervalMs?: number, enabled = true) {
  const [data, setData] = useState<T>();
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(enabled);
  const active = useRef(false);
  const lifetime = useRef<AbortController | null>(null);
  const refresh = useCallback(async () => {
    const signal = lifetime.current?.signal;
    if (!signal || active.current) return;
    active.current = true;
    setBusy(true);
    try {
      const value = await read(signal);
      if (!signal.aborted) {
        setData(value);
        setError('');
      }
    } catch (failure) {
      if (!signal.aborted) {
        setData(undefined);
        setError(errorText(failure));
      }
    } finally {
      if (!signal.aborted) {
        active.current = false;
        setBusy(false);
      }
    }
  }, [read]);
  useEffect(() => {
    if (!enabled) return;
    lifetime.current = new AbortController();
    void refresh();
    const timer = intervalMs === undefined ? undefined : setInterval(() => void refresh(), intervalMs);
    return () => {
      lifetime.current?.abort();
      lifetime.current = null;
      active.current = false;
      // The aborted read never reports back, so end its spinner here.
      setBusy(false);
      clearInterval(timer);
    };
  }, [refresh, intervalMs, enabled]);
  return { data, error, busy, refresh };
}

export function Page({ title, busy = false, refresh, children, onViewport, shiftScroll }: {
  title: string; busy?: boolean; refresh?: () => void; children: ReactNode;
  onViewport?: (y: number, height: number) => void;
  shiftScroll?: React.Ref<(delta: number) => void>;
}) {
  const colors = usePalette();
  const scroll = useRef<ScrollView>(null);
  const viewport = useRef({ y: 0, height: 0 });
  useImperativeHandle(shiftScroll, () => (delta: number) => {
    const y = Math.max(0, viewport.current.y + delta);
    viewport.current.y = y;
    scroll.current?.scrollTo({ y, animated: false });
    onViewport?.(y, viewport.current.height);
  }, [onViewport]);
  useEffect(() => {
    onViewport?.(viewport.current.y, viewport.current.height);
  }, [onViewport]);
  return <ScrollView ref={scroll} keyboardShouldPersistTaps="handled" contentContainerStyle={styles.page}
    onLayout={onViewport && (event => {
      viewport.current.height = event.nativeEvent.layout.height;
      onViewport(viewport.current.y, viewport.current.height);
    })}
    scrollEventThrottle={64}
    onScroll={onViewport && (event => {
      const { contentOffset, layoutMeasurement } = event.nativeEvent;
      viewport.current = { y: contentOffset.y, height: layoutMeasurement.height };
      onViewport(contentOffset.y, layoutMeasurement.height);
    })}
    refreshControl={refresh && <RefreshControl refreshing={busy} onRefresh={refresh} tintColor={colors.accent} />}>
    <Text accessibilityRole="header" style={[styles.title, { color: colors.text }]}>{title}</Text>
    {children}
  </ScrollView>;
}

export function Card({ title, children, onLayout }: {
  title: string; children: ReactNode; onLayout?: ViewProps['onLayout'];
}) {
  const colors = usePalette();
  return <View onLayout={onLayout} style={[styles.card, { backgroundColor: colors.card, borderColor: colors.line }]}>
    <Text accessibilityRole="header" style={[styles.heading, { color: colors.text }]}>{title}</Text>
    {children}
  </View>;
}

export function Copy({ children, tone, lines }: { children: ReactNode; tone?: 'error' | 'muted'; lines?: number }) {
  const colors = usePalette();
  return <Text accessibilityRole={tone === 'error' ? 'alert' : undefined} numberOfLines={lines}
    style={[styles.copy, { color: tone ? colors[tone] : colors.text }]}>{children}</Text>;
}

export function Metric({ label, value }: { label: string; value: string }) {
  const colors = usePalette();
  return <View style={styles.metric}>
    <Text style={[styles.metricLabel, { color: colors.muted }]}>{label}</Text>
    <Text style={[styles.metricValue, { color: colors.text }]}>{value}</Text>
  </View>;
}

export function Button({ label, onPress, disabled = false, selected = false, tab = false }: {
  label: string; onPress: () => void; disabled?: boolean; selected?: boolean; tab?: boolean;
}) {
  const colors = usePalette();
  return <Pressable accessibilityRole={tab ? 'tab' : 'button'} accessibilityState={{ disabled, selected }}
    disabled={disabled} onPress={onPress} style={({ pressed }) => [
      styles.button, { backgroundColor: selected ? colors.accent : colors.card, borderColor: colors.line,
        opacity: disabled || pressed ? 0.6 : 1 },
    ]}>
    <Text style={{ color: selected ? colors.onAccent : colors.text, fontWeight: '600' }}>{label}</Text>
  </Pressable>;
}

export function Field({ label, ...props }: TextInputProps & { label: string }) {
  const colors = usePalette();
  return <View style={styles.field}>
    <Text style={{ color: colors.muted }}>{label}</Text>
    <TextInput accessibilityLabel={label} autoCorrect={false} autoCapitalize="none"
      {...props} placeholderTextColor={colors.muted}
      style={[styles.input, { color: colors.text, borderColor: colors.line }, props.style]} />
  </View>;
}

export const styles = StyleSheet.create({
  fill: { flex: 1 },
  hidden: { display: 'none' },
  page: { padding: 18, gap: 14, flexGrow: 1 },
  title: { fontSize: 30, fontWeight: '700', marginBottom: 4 },
  heading: { fontSize: 17, fontWeight: '700' },
  card: { padding: 14, borderRadius: 14, borderWidth: StyleSheet.hairlineWidth, gap: 9 },
  copy: { fontSize: 15, lineHeight: 22 },
  metric: { flexDirection: 'row', justifyContent: 'space-between', gap: 12 },
  metricLabel: { flex: 1, fontSize: 15 },
  metricValue: { fontSize: 15, fontWeight: '600', fontVariant: ['tabular-nums'] },
  button: { minHeight: 44, paddingHorizontal: 10, paddingVertical: 8, borderRadius: 9,
    alignItems: 'center', justifyContent: 'center', borderWidth: StyleSheet.hairlineWidth },
  row: { flexDirection: 'row', flexWrap: 'wrap', gap: 8, alignItems: 'center' },
  field: { gap: 6 },
  bar: { paddingHorizontal: 18, paddingTop: 8, gap: 8 },
  hosts: { gap: 8 },
  input: { borderWidth: 1, borderRadius: 9, minHeight: 46, padding: 10, fontSize: 16 },
  editor: { minHeight: 120, textAlignVertical: 'top' },
  tabs: { flexDirection: 'row', justifyContent: 'space-evenly', paddingVertical: 8,
    gap: 4, flexWrap: 'wrap', borderTopWidth: StyleSheet.hairlineWidth },
});
