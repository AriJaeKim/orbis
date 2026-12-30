import { useEffect, useState } from 'react';
import { Linking, Pressable, ScrollView, Share, StyleSheet, Text, View } from 'react-native';
import { DaemonError, type DaemonClient } from '../api/daemonClient';
import { UNKNOWN } from '../api/formatters';
import {
  formatByteSize, formatDurationMs, isSafeExternalUrl, type MediaAttachmentRef,
  type MediaProbeResult, mediaRefusalMessage,
} from '../api/threadMedia';
import { Button, Copy, Metric, usePalette } from '../ui';

const KIND_PILLS: Record<MediaAttachmentRef['kind'], string> = {
  video: 'VID',
  audio: 'AUD',
  pdf: 'PDF',
  svg: 'SVG',
};
const MAX_SVG_DISPLAY_CHARS = 16_000;

export function MediaAttachmentCard({ item, client, threadId }: {
  item: MediaAttachmentRef;
  client: DaemonClient;
  threadId: string;
}) {
  const colors = usePalette();
  const [expanded, setExpanded] = useState(false);
  const [probeBusy, setProbeBusy] = useState(false);
  const [probe, setProbe] = useState<MediaProbeResult | null>(null);
  const [probeError, setProbeError] = useState('');
  const [probeEpoch, setProbeEpoch] = useState(0);
  const [downloadBusy, setDownloadBusy] = useState(false);
  const [downloadNotice, setDownloadNotice] = useState('');
  const [downloadError, setDownloadError] = useState('');
  const [svgSource, setSvgSource] = useState<string | null>(null);
  const [showSvgSource, setShowSvgSource] = useState(false);

  useEffect(() => {
    if (!expanded) return;
    const controller = new AbortController();
    setProbeBusy(true);
    setProbeError('');
    void client.probeMedia(item.path, controller.signal).then(
      result => {
        if (!controller.signal.aborted) {
          setProbe(result);
          setProbeBusy(false);
        }
      },
      failure => {
        if (controller.signal.aborted) return;
        const code = failure instanceof DaemonError ? failure.code : null;
        const status = failure instanceof DaemonError ? failure.status : undefined;
        setProbeError(mediaRefusalMessage(code, status));
        setProbeBusy(false);
      },
    );
    return () => controller.abort();
  }, [expanded, client, item.path, probeEpoch]);

  async function handleAuthenticatedDownload() {
    if (downloadBusy) return;
    setDownloadBusy(true);
    setDownloadError('');
    setDownloadNotice('');
    try {
      const result = await client.downloadMedia(item.path);
      setDownloadNotice(`Verified ${result.filename} (${formatByteSize(result.byteLength)}, ${result.mime}).`);
      if (item.kind === 'svg' || result.mime === 'image/svg+xml') {
        const decoded = new TextDecoder('utf-8', { fatal: false }).decode(result.bytes);
        setSvgSource(decoded);
        setShowSvgSource(true);
      }
    } catch (failure) {
      const code = failure instanceof DaemonError ? failure.code : null;
      const status = failure instanceof DaemonError ? failure.status : undefined;
      setDownloadError(mediaRefusalMessage(code, status));
    } finally {
      setDownloadBusy(false);
    }
  }

  async function handleOpenInWeb() {
    setDownloadError('');
    const webUrl = client.webThreadUrl(threadId);
    const safe = webUrl ? isSafeExternalUrl(webUrl) : null;
    if (!safe) {
      setDownloadError('Host web address is unavailable.');
      return;
    }
    try {
      await Linking.openURL(safe);
    } catch {
      setDownloadError('Could not open Orbis Web on this device.');
    }
  }

  async function handleShareSvg() {
    if (!svgSource) return;
    try {
      await Share.share({
        title: probe?.filename || item.label,
        message: svgSource.slice(0, MAX_SVG_DISPLAY_CHARS),
      });
    } catch {
      setDownloadError('Could not open share sheet.');
    }
  }

  const metaParts: string[] = [];
  if (probe) {
    metaParts.push(formatByteSize(probe.bytes));
    if (probe.durationMs) metaParts.push(formatDurationMs(probe.durationMs));
    if (probe.width && probe.height) metaParts.push(`${probe.width} × ${probe.height}`);
    if (probe.pageCount) metaParts.push(`${probe.pageCount}p`);
  }

  const refusal = probe?.refusalReason ? mediaRefusalMessage(probe.refusalReason) : probeError;

  return (
    <View style={[localStyles.card, { borderColor: colors.line, backgroundColor: colors.bg }]}>
      <Pressable
        accessibilityRole="button"
        accessibilityState={{ expanded }}
        onPress={() => setExpanded(prev => !prev)}
        style={localStyles.header}
      >
        <View style={[localStyles.pill, { backgroundColor: colors.accent }]}>
          <Text style={[localStyles.pillText, { color: colors.onAccent }]}>{KIND_PILLS[item.kind]}</Text>
        </View>
        <View style={localStyles.headerText}>
          <Text numberOfLines={1} style={[localStyles.title, { color: colors.text }]}>
            {probe?.filename || item.label}
          </Text>
          <Text numberOfLines={1} style={[localStyles.meta, { color: colors.muted }]}>
            {metaParts.length ? metaParts.join(' · ') : expanded ? 'Inspecting…' : 'Tap to inspect'}
          </Text>
        </View>
        <Text style={[localStyles.chevron, { color: colors.muted }]}>{expanded ? '▲' : '▼'}</Text>
      </Pressable>

      {expanded && (
        <View style={[localStyles.body, { borderColor: colors.line }]}>
          {probeBusy && !probe && <Copy tone="muted">Probing media metadata…</Copy>}
          {!!refusal && <Copy tone="error">{refusal}</Copy>}
          {probe && (
            <>
              <Metric label="Format" value={probe.mime} />
              <Metric label="Size" value={formatByteSize(probe.bytes)} />
              {(item.kind === 'video' || item.kind === 'audio') && (
                <Metric label="Duration" value={formatDurationMs(probe.durationMs)} />
              )}
              {probe.width && probe.height && (
                <Metric label="Dimensions" value={`${probe.width} × ${probe.height}`} />
              )}
              {item.kind === 'pdf' && (
                <Metric label="Pages" value={probe.pageCount ? String(probe.pageCount) : UNKNOWN} />
              )}
              <Metric label="Streaming" value={probe.rangeSupported ? '206 Range ready' : 'Full read'} />
            </>
          )}
          {!!downloadNotice && <Copy tone="muted">{downloadNotice}</Copy>}
          {!!downloadError && <Copy tone="error">{downloadError}</Copy>}
          <View style={localStyles.actions}>
            <Button
              label={downloadBusy ? 'Downloading…' : 'Authenticated download'}
              disabled={downloadBusy || !!probe?.refusalReason}
              selected
              onPress={() => void handleAuthenticatedDownload()}
            />
            <Button label="Open in Orbis Web" onPress={() => void handleOpenInWeb()} />
            {item.kind === 'svg' && svgSource && (
              <>
                <Button label={showSvgSource ? 'Hide SVG source' : 'SVG source'}
                  onPress={() => setShowSvgSource(prev => !prev)} />
                <Button label="Share SVG" onPress={() => void handleShareSvg()} />
              </>
            )}
            {!!probeError && (
              <Button label="Retry probe" onPress={() => setProbeEpoch(value => value + 1)} />
            )}
          </View>
          {showSvgSource && svgSource && (
            <ScrollView horizontal style={[localStyles.codeWrap, { borderColor: colors.line }]}>
              <Text selectable style={[localStyles.code, { color: colors.text }]}>
                {svgSource.length > MAX_SVG_DISPLAY_CHARS
                  ? svgSource.slice(0, MAX_SVG_DISPLAY_CHARS) + '\n[Truncated]'
                  : svgSource}
              </Text>
            </ScrollView>
          )}
        </View>
      )}
    </View>
  );
}

const localStyles = StyleSheet.create({
  card: { borderWidth: StyleSheet.hairlineWidth, borderRadius: 10, overflow: 'hidden' },
  header: {
    flexDirection: 'row', alignItems: 'center', gap: 10, paddingHorizontal: 12, paddingVertical: 10, minHeight: 48,
  },
  pill: { paddingHorizontal: 7, paddingVertical: 3, borderRadius: 6 },
  pillText: { fontSize: 11, fontWeight: '700' },
  headerText: { flex: 1, gap: 2 },
  title: { fontSize: 14, fontWeight: '600' },
  meta: { fontSize: 12 },
  chevron: { fontSize: 12, fontWeight: '700' },
  body: { borderTopWidth: StyleSheet.hairlineWidth, padding: 12, gap: 8 },
  actions: { flexDirection: 'row', flexWrap: 'wrap', gap: 8, paddingTop: 4 },
  codeWrap: {
    maxHeight: 220, borderWidth: StyleSheet.hairlineWidth, borderRadius: 8, padding: 8,
  },
  code: { fontFamily: 'monospace', fontSize: 12, lineHeight: 17 },
});
