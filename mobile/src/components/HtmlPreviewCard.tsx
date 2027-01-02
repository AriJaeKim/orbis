import { useEffect, useState } from 'react';
import { Linking, Pressable, ScrollView, Share, StyleSheet, Text, View } from 'react-native';
import { DaemonError, type DaemonClient } from '../api/daemonClient';
import {
  formatByteSize, type HtmlPreviewPrepared, type HtmlPreviewRef, isSafeExternalUrl,
  mediaRefusalMessage,
} from '../api/threadMedia';
import { Button, Copy, usePalette } from '../ui';

const MAX_SOURCE_RENDER_CHARS = 24_000;

export function HtmlPreviewCard({ item, client, threadId }: {
  item: HtmlPreviewRef;
  client: DaemonClient;
  threadId: string;
}) {
  const colors = usePalette();
  const [expanded, setExpanded] = useState(false);
  const [busy, setBusy] = useState(false);
  const [prepared, setPrepared] = useState<HtmlPreviewPrepared | null>(null);
  const [refusal, setRefusal] = useState('');
  const [openError, setOpenError] = useState('');
  const [showSource, setShowSource] = useState(true);
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    if (!expanded) return;
    const controller = new AbortController();
    setBusy(true);
    setRefusal('');
    const request = item.path
      ? { path: item.path, title: item.title }
      : { html: item.html ?? '', title: item.title };
    void client.prepareHtmlPreview(request, controller.signal).then(
      result => {
        if (!controller.signal.aborted) {
          setPrepared(result);
          setBusy(false);
        }
      },
      failure => {
        if (controller.signal.aborted) return;
        const code = failure instanceof DaemonError ? failure.code : null;
        const status = failure instanceof DaemonError ? failure.status : undefined;
        setPrepared(null);
        setRefusal(mediaRefusalMessage(code, status));
        setBusy(false);
      },
    );
    return () => controller.abort();
  }, [expanded, client, item.html, item.path, item.title, attempt]);

  async function openSandboxedWeb() {
    setOpenError('');
    const webUrl = client.webThreadUrl(threadId);
    const safe = webUrl ? isSafeExternalUrl(webUrl) : null;
    if (!safe) {
      setOpenError('Host web address is unavailable.');
      return;
    }
    try {
      await Linking.openURL(safe);
    } catch {
      setOpenError('Could not open Orbis Web on this device.');
    }
  }

  async function shareSource() {
    const text = prepared?.source ?? item.html ?? '';
    if (!text) return;
    try {
      await Share.share({
        title: prepared?.title || item.title,
        message: text.slice(0, MAX_SOURCE_RENDER_CHARS),
      });
    } catch {
      setOpenError('Could not open share sheet.');
    }
  }

  const displaySource = prepared?.source ?? item.html ?? '';
  const truncatedSource = displaySource.length > MAX_SOURCE_RENDER_CHARS
    ? displaySource.slice(0, MAX_SOURCE_RENDER_CHARS) + '\n[Source preview truncated]'
    : displaySource;

  const statusLine = busy
    ? 'Validating through daemon…'
    : refusal
      ? 'Refused by daemon'
      : prepared
        ? `Validated · ${formatByteSize(prepared.byteLen)}`
        : item.path ? 'Workspace HTML · Tap to validate' : 'Inline HTML · Tap to validate';

  return (
    <View style={[localStyles.card, { borderColor: colors.line, backgroundColor: colors.bg }]}>
      <Pressable
        accessibilityRole="button"
        accessibilityLabel={`${prepared?.title || item.title}, ${statusLine}`}
        accessibilityState={{ expanded }}
        onPress={() => setExpanded(prev => !prev)}
        style={localStyles.header}
      >
        <View style={[localStyles.pill, { backgroundColor: colors.accent }]}>
          <Text style={[localStyles.pillText, { color: colors.onAccent }]}>HTML</Text>
        </View>
        <View style={localStyles.headerText}>
          <Text numberOfLines={1} style={[localStyles.title, { color: colors.text }]}>
            {prepared?.title || item.title}
          </Text>
          <Text numberOfLines={1} style={[localStyles.meta, { color: refusal ? colors.error : colors.muted }]}>
            {statusLine}
          </Text>
        </View>
        <Text style={[localStyles.chevron, { color: colors.muted }]}>{expanded ? '▲' : '▼'}</Text>
      </Pressable>

      {expanded && (
        <View style={[localStyles.body, { borderColor: colors.line }]}>
          {busy && <Copy tone="muted">Validating HTML preview through daemon…</Copy>}
          {!!refusal && <Copy tone="error">{refusal}</Copy>}
          {prepared && (
            <Copy tone="muted">
              {`Sandboxed (${prepared.sandbox}) · ${formatByteSize(prepared.byteLen)} · Mobile renders source only.`}
            </Copy>
          )}
          {prepared?.warnings.map((warning, idx) => (
            <Copy key={idx} tone="muted">{warning}</Copy>
          ))}
          {!!openError && <Copy tone="error">{openError}</Copy>}

          <View style={localStyles.actions}>
            <Button label="Open in Orbis Web" role="link" selected onPress={() => void openSandboxedWeb()} />
            {!!displaySource && (
              <Button label={showSource ? 'Hide source' : 'View source'}
                onPress={() => setShowSource(prev => !prev)} />
            )}
            {!!displaySource && <Button label="Share source" onPress={() => void shareSource()} />}
            {!!refusal && <Button label="Retry" onPress={() => setAttempt(value => value + 1)} />}
          </View>

          {showSource && !!displaySource && (
            <ScrollView nestedScrollEnabled style={[localStyles.sourceBox, { borderColor: colors.line }]}>
              <ScrollView horizontal nestedScrollEnabled>
                <Text selectable style={[localStyles.sourceText, { color: colors.text }]}>
                  {truncatedSource}
                </Text>
              </ScrollView>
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
  actions: { flexDirection: 'row', flexWrap: 'wrap', gap: 8 },
  sourceBox: { maxHeight: 260, borderWidth: StyleSheet.hairlineWidth, borderRadius: 8, padding: 8 },
  sourceText: { fontFamily: 'monospace', fontSize: 12, lineHeight: 17 },
});
