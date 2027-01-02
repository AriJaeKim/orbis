import { createContext, useCallback, useContext, useEffect, useImperativeHandle, useRef, useState, type ReactNode } from 'react';
import {
  Modal, Pressable, RefreshControl, ScrollView, StyleSheet, Text, TextInput, View,
  type TextInputProps, type ViewProps,
} from 'react-native';
import { SafeAreaProvider, SafeAreaView } from 'react-native-safe-area-context';
import {
  keyboardAvoidingBehavior,
  paletteFor,
  palettes,
  type Palette,
  type ThemeName,
} from './theme';

export { keyboardAvoidingBehavior, paletteFor, type Palette, type ThemeName };
export const Theme = createContext<Palette>(palettes.dark);
export const usePalette = () => useContext(Theme);
export const errorText = (error: unknown) => error instanceof Error ? error.message : 'Something went wrong.';
export const NOT_CONNECTED = 'Add a host in System under Hosts & Appearance.';

export function useReading<T>(read: (signal: AbortSignal) => Promise<T>, intervalMs?: number, enabled = true) {
  const [state, setState] = useState<{ read: typeof read; data?: T; error: string }>(() => ({ read, error: '' }));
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
        setState({ read, data: value, error: '' });
      }
    } catch (failure) {
      if (!signal.aborted) {
        setState({ read, data: undefined, error: errorText(failure) });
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
  const current = state.read === read;
  return { data: current ? state.data : undefined, error: current ? state.error : '', busy, refresh };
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

export function ListRow({ title, children }: { title: string; children: ReactNode }) {
  const colors = usePalette();
  return <View style={[styles.listRow, { borderColor: colors.line }]}>
    <Text accessibilityRole="header" style={[styles.heading, { color: colors.text }]}>{title}</Text>
    {children}
  </View>;
}

export function Pill({ label, status, onPress }: { label: string; status?: string; onPress: () => void }) {
  const colors = usePalette();
  return <Pressable accessibilityRole="button" accessibilityLabel={[label, status].filter(Boolean).join(', ')}
    onPress={onPress} hitSlop={4} style={[styles.pill, { backgroundColor: colors.card }]}>
    <Text numberOfLines={1} style={{ flexShrink: 1, color: colors.text }}>{label}</Text>
    <Text style={{ color: colors.muted }}>{status ? ' · ' + status : ''} ▾</Text>
  </Pressable>;
}

export function Sheet({ title, open, onClose, children }: {
  title: string; open: boolean; onClose: () => void; children: ReactNode;
}) {
  const colors = usePalette();
  if (!open) return null;
  return <Modal transparent animationType="slide" statusBarTranslucent navigationBarTranslucent onRequestClose={onClose}>
    <SafeAreaProvider>
      <View style={styles.backdrop}>
        <Pressable accessible={false} style={StyleSheet.absoluteFill} onPress={onClose} />
        <SafeAreaView edges={['bottom', 'left', 'right']} accessibilityViewIsModal
          style={[styles.sheet, { backgroundColor: colors.bg }]}>
          <View style={styles.row}>
            <Text accessibilityRole="header" style={[styles.fill, styles.heading, { color: colors.text }]}>{title}</Text>
            <Button label="Close" onPress={onClose} />
          </View>
          <ScrollView keyboardShouldPersistTaps="handled" contentContainerStyle={styles.sheetContent}>
            {children}
          </ScrollView>
        </SafeAreaView>
      </View>
    </SafeAreaProvider>
  </Modal>;
}

export function DisclosureRow({ title, children, initiallyOpen = false, keepMounted = false }: {
  title: string; children: ReactNode; initiallyOpen?: boolean; keepMounted?: boolean;
}) {
  const colors = usePalette();
  const [expanded, setExpanded] = useState(initiallyOpen);
  const [visited, setVisited] = useState(initiallyOpen);
  return <View style={{ borderBottomWidth: StyleSheet.hairlineWidth, borderColor: colors.line }}>
    <Pressable accessibilityRole="button" accessibilityLabel={title} accessibilityState={{ expanded }}
      style={styles.disclosure} onPress={() => { setVisited(true); setExpanded(!expanded); }}>
      <Text style={[styles.fill, styles.heading, { color: colors.text }]}>{title}</Text>
      <Text style={{ color: colors.muted }}>{expanded ? '▴' : '▾'}</Text>
    </Pressable>
    {(expanded || (keepMounted && visited)) &&
      <View style={expanded ? styles.section : styles.hidden}>{children}</View>}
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

export function Button({
  label,
  onPress,
  disabled = false,
  selected = false,
  tab = false,
  role,
  accessibilityLabel,
}: {
  label: string;
  onPress: () => void;
  disabled?: boolean;
  selected?: boolean;
  tab?: boolean;
  role?: 'button' | 'link';
  accessibilityLabel?: string;
}) {
  const colors = usePalette();
  const a11yLabel = accessibilityLabel ?? label;
  if (tab) return <Pressable accessibilityRole="tab" accessibilityLabel={a11yLabel}
    accessibilityState={{ selected, disabled }} disabled={disabled} onPress={onPress} style={styles.tab}>
    <Text numberOfLines={1} adjustsFontSizeToFit style={[styles.indicator, {
      backgroundColor: selected ? colors.accent : 'transparent', color: selected ? colors.onAccent : colors.text,
    }]}>{label}</Text>
  </Pressable>;
  const effectiveRole = role ?? 'button';
  const fg = selected ? colors.onAccent : effectiveRole === 'link' ? colors.link : colors.text;
  return <Pressable accessibilityRole={effectiveRole} accessibilityLabel={a11yLabel}
    accessibilityState={effectiveRole === 'link' ? { disabled } : { disabled, selected }}
    disabled={disabled} onPress={onPress} style={({ pressed }) => [
      styles.button, { backgroundColor: selected ? colors.accent : colors.card, borderColor: colors.line,
        opacity: disabled || pressed ? 0.6 : 1 },
    ]}>
    <Text style={{
      color: fg,
      fontWeight: '600',
      textDecorationLine: !selected && effectiveRole === 'link' ? 'underline' : 'none',
    }}>{label}</Text>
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
  metricValue: { flexShrink: 1, maxWidth: '70%', textAlign: 'right',
    fontSize: 15, fontWeight: '600', fontVariant: ['tabular-nums'] },
  button: { minHeight: 44, minWidth: 44, paddingHorizontal: 10, paddingVertical: 8, borderRadius: 9,
    alignItems: 'center', justifyContent: 'center', borderWidth: StyleSheet.hairlineWidth },
  row: { flexDirection: 'row', flexWrap: 'wrap', gap: 8, alignItems: 'center' },
  field: { gap: 6 },
  bar: { paddingHorizontal: 18, paddingTop: 8, gap: 8 },
  listRow: { gap: 8, paddingVertical: 10, borderBottomWidth: StyleSheet.hairlineWidth },
  pill: { height: 40, maxWidth: '100%', alignSelf: 'flex-start', flexDirection: 'row',
    alignItems: 'center', paddingHorizontal: 16, borderRadius: 20 },
  backdrop: { flex: 1, justifyContent: 'flex-end', backgroundColor: 'rgba(0,0,0,0.5)' },
  sheet: { maxHeight: '80%', paddingHorizontal: 18, paddingTop: 12, borderTopLeftRadius: 22, borderTopRightRadius: 22 },
  sheetContent: { paddingVertical: 12, gap: 8 },
  disclosure: { minHeight: 52, flexDirection: 'row', alignItems: 'center', gap: 8 },
  section: { paddingBottom: 14, gap: 10 },
  input: { borderWidth: 1, borderRadius: 9, minHeight: 46, padding: 10, fontSize: 16 },
  editor: { minHeight: 120, textAlignVertical: 'top' },
  tabs: { flexDirection: 'row', borderTopWidth: StyleSheet.hairlineWidth },
  tab: { flex: 1, minHeight: 52, alignItems: 'center', justifyContent: 'center' },
  indicator: { maxWidth: '100%', paddingHorizontal: 10, paddingVertical: 7, borderRadius: 20, overflow: 'hidden', fontWeight: '600' },
});
