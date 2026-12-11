import { createContext, useCallback, useContext, useEffect, useRef, useState, type ReactNode } from 'react';
import {
  Pressable, RefreshControl, ScrollView, StyleSheet, Text, TextInput, View,
  type TextInputProps,
} from 'react-native';

const palettes = {
  dark: { bg: '#0d0f14', card: '#171b25', text: '#f1f3fa', muted: '#aeb8ce', line: '#343c4f',
    accent: '#b9c7ff', onAccent: '#111a36', error: '#ffb6ba' },
  light: { bg: '#f6f3ed', card: '#fffcf7', text: '#222539', muted: '#4d566b', line: '#c9cbd2',
    accent: '#334b9b', onAccent: '#ffffff', error: '#94232d' },
};
export type ThemeName = keyof typeof palettes;
export const Theme = createContext(palettes.dark);
export const usePalette = () => useContext(Theme);
export const paletteFor = (theme: ThemeName) => palettes[theme];
export const errorText = (error: unknown) => error instanceof Error ? error.message : 'Something went wrong.';
export const NOT_CONNECTED = 'Set up a daemon connection in Settings.';

export function useReading<T>(read: () => Promise<T>, intervalMs?: number) {
  const [data, setData] = useState<T>();
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(true);
  const active = useRef(false);
  const generation = useRef(0);
  const refresh = useCallback(async () => {
    if (active.current) return;
    const version = generation.current;
    active.current = true;
    setBusy(true);
    try {
      const value = await read();
      if (version === generation.current) {
        setData(value);
        setError('');
      }
    } catch (failure) {
      if (version === generation.current) {
        setData(undefined);
        setError(errorText(failure));
      }
    } finally {
      if (version === generation.current) {
        active.current = false;
        setBusy(false);
      }
    }
  }, [read]);
  useEffect(() => {
    void refresh();
    const timer = intervalMs === undefined ? undefined : setInterval(() => void refresh(), intervalMs);
    return () => {
      generation.current += 1;
      active.current = false;
      clearInterval(timer);
    };
  }, [refresh, intervalMs]);
  return { data, error, busy, refresh };
}

export function Page({ title, busy = false, refresh, children }: {
  title: string; busy?: boolean; refresh?: () => void; children: ReactNode;
}) {
  const colors = usePalette();
  return <ScrollView keyboardShouldPersistTaps="handled" contentContainerStyle={styles.page}
    refreshControl={refresh && <RefreshControl refreshing={busy} onRefresh={refresh} tintColor={colors.accent} />}>
    <Text accessibilityRole="header" style={[styles.title, { color: colors.text }]}>{title}</Text>
    {children}
  </ScrollView>;
}

export function Card({ title, children }: { title: string; children: ReactNode }) {
  const colors = usePalette();
  return <View style={[styles.card, { backgroundColor: colors.card, borderColor: colors.line }]}>
    <Text accessibilityRole="header" style={[styles.heading, { color: colors.text }]}>{title}</Text>
    {children}
  </View>;
}

export function Copy({ children, tone }: { children: ReactNode; tone?: 'error' | 'muted' }) {
  const colors = usePalette();
  return <Text accessibilityRole={tone === 'error' ? 'alert' : undefined}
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
  input: { borderWidth: 1, borderRadius: 9, minHeight: 46, padding: 10, fontSize: 16 },
  editor: { minHeight: 120, textAlignVertical: 'top' },
  tabs: { flexDirection: 'row', justifyContent: 'space-evenly', paddingVertical: 8,
    gap: 4, flexWrap: 'wrap', borderTopWidth: StyleSheet.hairlineWidth },
});
