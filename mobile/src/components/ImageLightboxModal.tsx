import { useEffect, useMemo, useRef, useState } from 'react';
import {
  Image, Modal, PanResponder, Platform, Pressable, ScrollView, Share, StyleSheet, Text, View,
  type LayoutChangeEvent,
} from 'react-native';
import { SafeAreaProvider, SafeAreaView } from 'react-native-safe-area-context';
import { UNKNOWN } from '../api/formatters';
import { LOCAL_MEDIA_PREFIX, mediaBasename } from '../api/threadImages';
import { formatByteSize, type MediaProbeResult } from '../api/threadMedia';
import { Button, Copy, usePalette } from '../ui';

const ZOOM_STEPS = [1, 1.5, 2, 3, 4] as const;
const DOUBLE_TAP_WINDOW_MS = 300;
const MAX_SHARE_REF_CHARS = 200;

export interface LightboxItem {
  reference: string;
  uri?: string;
  label: string;
  failed?: boolean;
}

export interface ImageLightboxModalProps {
  visible: boolean;
  items: readonly LightboxItem[];
  index: number;
  onIndexChange: (nextIndex: number) => void;
  onClose: () => void;
  onRetry?: (reference: string) => void;
  probe?: MediaProbeResult | null;
}

function clampOffset(value: number, limit: number): number {
  return Math.max(-limit, Math.min(limit, value));
}

function sanitizeSharePath(reference: string): string {
  let clean = reference.trim();
  if (clean.startsWith(LOCAL_MEDIA_PREFIX)) {
    const raw = clean.slice(LOCAL_MEDIA_PREFIX.length).split('&')[0];
    try { clean = decodeURIComponent(raw.replace(/\+/g, ' ')); } catch { clean = raw; }
  }
  return clean.replace(/[?#].*$/, '').replace(/[\x00-\x1f\x7f]/g, '').slice(0, MAX_SHARE_REF_CHARS);
}

export function ImageLightboxModal({
  visible, items, index, onIndexChange, onClose, onRetry, probe,
}: ImageLightboxModalProps) {
  const colors = usePalette();
  const safeIndex = items.length ? Math.max(0, Math.min(index, items.length - 1)) : 0;
  const current = items[safeIndex];
  const [scale, setScale] = useState<number>(1);
  const [pan, setPan] = useState({ x: 0, y: 0 });
  const [stage, setStage] = useState({ width: 320, height: 320 });
  const [shareError, setShareError] = useState('');
  const scaleRef = useRef(scale);
  const panRef = useRef(pan);
  const stageRef = useRef(stage);
  const dragOrigin = useRef({ x: 0, y: 0 });
  const lastTapMs = useRef(0);

  scaleRef.current = scale;
  panRef.current = pan;
  stageRef.current = stage;

  useEffect(() => {
    setScale(1);
    setPan({ x: 0, y: 0 });
    setShareError('');
  }, [safeIndex, visible]);

  const applyScale = (next: number) => {
    const clamped = Math.max(ZOOM_STEPS[0], Math.min(ZOOM_STEPS[ZOOM_STEPS.length - 1], next));
    setScale(clamped);
    if (clamped <= 1) {
      setPan({ x: 0, y: 0 });
    } else {
      const maxX = ((clamped - 1) * stageRef.current.width) / 2;
      const maxY = ((clamped - 1) * stageRef.current.height) / 2;
      setPan(prev => ({ x: clampOffset(prev.x, maxX), y: clampOffset(prev.y, maxY) }));
    }
  };

  const stepZoom = (direction: -1 | 1) => {
    const currentIdx = ZOOM_STEPS.findIndex(step => step >= scale - 0.01);
    const base = currentIdx < 0 ? ZOOM_STEPS.length - 1 : currentIdx;
    const nextIdx = Math.max(0, Math.min(ZOOM_STEPS.length - 1, base + direction));
    applyScale(ZOOM_STEPS[nextIdx]);
  };

  const handleStageTap = () => {
    const now = Date.now();
    if (now - lastTapMs.current < DOUBLE_TAP_WINDOW_MS) {
      applyScale(scaleRef.current > 1 ? 1 : 2);
      lastTapMs.current = 0;
    } else {
      lastTapMs.current = now;
    }
  };

  const panResponder = useMemo(() => PanResponder.create({
    onMoveShouldSetPanResponderCapture: (_, gesture) =>
      scaleRef.current > 1 && (Math.abs(gesture.dx) > 4 || Math.abs(gesture.dy) > 4),
    onPanResponderTerminationRequest: () => false,
    onPanResponderGrant: () => {
      dragOrigin.current = { ...panRef.current };
    },
    onPanResponderMove: (_, gesture) => {
      const maxX = ((scaleRef.current - 1) * stageRef.current.width) / 2;
      const maxY = ((scaleRef.current - 1) * stageRef.current.height) / 2;
      setPan({
        x: clampOffset(dragOrigin.current.x + gesture.dx, maxX),
        y: clampOffset(dragOrigin.current.y + gesture.dy, maxY),
      });
    },
  }), []);

  const onStageLayout = (event: LayoutChangeEvent) => {
    const { width, height } = event.nativeEvent.layout;
    if (width > 0 && height > 0) setStage({ width, height });
  };

  if (!visible || !current) return null;

  const dims = probe && probe.width && probe.height ? `${probe.width} × ${probe.height}` : null;
  const size = probe ? formatByteSize(probe.bytes) : null;
  const metaParts = [
    items.length > 1 ? `${safeIndex + 1} / ${items.length}` : null,
    dims,
    size && size !== UNKNOWN ? size : null,
  ].filter(Boolean);

  async function handleShare() {
    if (!current) return;
    setShareError('');
    const name = mediaBasename(current.label);
    const safePath = sanitizeSharePath(current.reference);
    const details = [
      name,
      safePath && safePath !== name ? safePath : null,
      probe?.mime ?? null,
      ...metaParts,
    ].filter(Boolean).join('\n');
    try {
      await Share.share({ title: name, message: details });
    } catch {
      setShareError('Could not open share sheet.');
    }
  }

  const imageView = current.uri ? (
    <Pressable onPress={handleStageTap} style={localStyles.imagePressable}
      accessibilityRole="imagebutton" accessibilityLabel={'Zoom ' + mediaBasename(current.label)}>
      <Image
        source={{ uri: current.uri }}
        resizeMode="contain"
        style={[
          localStyles.image,
          { transform: [{ translateX: pan.x }, { translateY: pan.y }, { scale }] },
        ]}
      />
    </Pressable>
  ) : current.failed ? (
    <View style={localStyles.center}>
      <Copy tone="error">Image unavailable.</Copy>
      {onRetry && <Button label="Retry" onPress={() => onRetry(current.reference)} />}
    </View>
  ) : (
    <View style={localStyles.center}><Copy tone="muted">Loading image…</Copy></View>
  );

  return (
    <Modal visible={visible} animationType="fade" presentationStyle="fullScreen"
      statusBarTranslucent navigationBarTranslucent onRequestClose={onClose}>
      <SafeAreaProvider>
        <SafeAreaView edges={['top', 'right', 'bottom', 'left']}
          style={[localStyles.backdrop, { backgroundColor: colors.bg }]}>
          <View style={[localStyles.bar, { borderColor: colors.line, backgroundColor: colors.card }]}>
            <View style={localStyles.titleWrap}>
              <Text numberOfLines={1} style={[localStyles.title, { color: colors.text }]}>
                {mediaBasename(current.label)}
              </Text>
              {metaParts.length > 0 && (
                <Text numberOfLines={1} style={[localStyles.meta, { color: colors.muted }]}>
                  {metaParts.join(' · ')}
                </Text>
              )}
            </View>
            <Button label="Share" accessibilityLabel="Share image details"
              onPress={() => void handleShare()} />
            <Button label="Close" accessibilityLabel="Close image viewer" onPress={onClose} />
          </View>
          {!!shareError && (
            <View style={[localStyles.noticeBar, { backgroundColor: colors.card, borderColor: colors.line }]}>
              <Copy tone="error">{shareError}</Copy>
            </View>
          )}

          <View style={localStyles.stage} onLayout={onStageLayout} {...panResponder.panHandlers}>
            {Platform.OS === 'ios' && scale === 1 && current.uri ? (
              <ScrollView
                style={localStyles.fill}
                contentContainerStyle={localStyles.iosScrollContent}
                maximumZoomScale={4}
                minimumZoomScale={1}
                centerContent
                showsHorizontalScrollIndicator={false}
                showsVerticalScrollIndicator={false}
              >
                {imageView}
              </ScrollView>
            ) : imageView}
          </View>

          <View style={[localStyles.controls, { borderColor: colors.line, backgroundColor: colors.card }]}>
            {items.length > 1 && (
              <Button label="Prev" accessibilityLabel="Previous image"
                disabled={safeIndex <= 0} onPress={() => onIndexChange(safeIndex - 1)} />
            )}
            <Button label="−" accessibilityLabel="Zoom out"
              disabled={scale <= ZOOM_STEPS[0]} onPress={() => stepZoom(-1)} />
            <Button label={`${Math.round(scale * 100)}%`}
              accessibilityLabel={`Reset zoom (${Math.round(scale * 100)}%)`}
              selected={scale > 1} onPress={() => applyScale(1)} />
            <Button label="+" accessibilityLabel="Zoom in"
              disabled={scale >= ZOOM_STEPS[ZOOM_STEPS.length - 1]} onPress={() => stepZoom(1)} />
            {items.length > 1 && (
              <Button label="Next" accessibilityLabel="Next image"
                disabled={safeIndex >= items.length - 1} onPress={() => onIndexChange(safeIndex + 1)} />
            )}
          </View>
        </SafeAreaView>
      </SafeAreaProvider>
    </Modal>
  );
}

const localStyles = StyleSheet.create({
  fill: { flex: 1 },
  backdrop: { flex: 1 },
  bar: {
    flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between',
    gap: 10, paddingHorizontal: 14, paddingVertical: 10, borderBottomWidth: StyleSheet.hairlineWidth,
  },
  noticeBar: { paddingHorizontal: 14, paddingVertical: 6, borderBottomWidth: StyleSheet.hairlineWidth },
  titleWrap: { flex: 1, gap: 2 },
  title: { fontSize: 16, fontWeight: '700' },
  meta: { fontSize: 13 },
  stage: { flex: 1, overflow: 'hidden', justifyContent: 'center', alignItems: 'center' },
  iosScrollContent: { flexGrow: 1, justifyContent: 'center', alignItems: 'center', width: '100%' },
  imagePressable: { width: '100%', height: '100%', justifyContent: 'center', alignItems: 'center' },
  image: { width: '100%', height: '100%' },
  center: { flex: 1, justifyContent: 'center', alignItems: 'center', padding: 20, gap: 10 },
  controls: {
    flexDirection: 'row', flexWrap: 'wrap', justifyContent: 'center', alignItems: 'center',
    gap: 8, paddingHorizontal: 12, paddingVertical: 10, borderTopWidth: StyleSheet.hairlineWidth,
  },
});
