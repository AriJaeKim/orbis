import { useEffect, useMemo, useState } from 'react';
import { Pressable, ScrollView, Share, StyleSheet, Text, View } from 'react-native';
import { DaemonError, type DaemonClient } from '../api/daemonClient';
import {
  type ArtifactKind, type ArtifactRef, COLLAPSE_DEFAULT_LINE_COUNT, formatByteSize,
  formatPrettyJson, MAX_CSV_COLS, MAX_CSV_ROWS, mediaRefusalMessage, parseCsvTable,
  parseDiffLines, parseMarkdownBlocks, type WorkspaceFileResult,
} from '../api/threadMedia';
import { Button, Copy, usePalette } from '../ui';

const KIND_PILLS: Record<ArtifactKind, string> = {
  markdown: 'MD',
  csv: 'CSV',
  json: 'JSON',
  diff: 'DIFF',
  code: 'CODE',
};
const MAX_SHARE_CHARS = 32_000;
const MAX_DIFF_RENDER_LINES = 400;
const MAX_CODE_RENDER_LINES = 400;

function isLightHex(hex: string): boolean {
  const m = /^#([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})$/i.exec(hex);
  if (!m) return false;
  return (parseInt(m[1], 16) * 299 + parseInt(m[2], 16) * 587 + parseInt(m[3], 16) * 114) / 1000 > 140;
}

export function ArtifactCard({ item, client }: { item: ArtifactRef; client: DaemonClient }) {
  const colors = usePalette();
  const diffAddColor = isLightHex(colors.bg) ? '#146C2E' : '#4ADE80';
  const initialExpanded = Boolean(
    item.inlineContent && item.inlineContent.split('\n').length <= COLLAPSE_DEFAULT_LINE_COUNT,
  );
  const [expanded, setExpanded] = useState(initialExpanded);
  const [mode, setMode] = useState<'rendered' | 'raw'>('rendered');
  const [busy, setBusy] = useState(false);
  const [fileData, setFileData] = useState<WorkspaceFileResult | null>(null);
  const [error, setError] = useState('');
  const [shareError, setShareError] = useState('');
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    if (!expanded || !item.path || item.inlineContent !== undefined) return;
    const controller = new AbortController();
    setBusy(true);
    setError('');
    void client.fetchWorkspaceFile(item.path, item.root, controller.signal).then(
      result => {
        if (!controller.signal.aborted) {
          setFileData(result);
          setBusy(false);
        }
      },
      failure => {
        if (controller.signal.aborted) return;
        const code = failure instanceof DaemonError ? failure.code : null;
        const status = failure instanceof DaemonError ? failure.status : undefined;
        setError(mediaRefusalMessage(code, status));
        setBusy(false);
      },
    );
    return () => controller.abort();
  }, [expanded, client, item.path, item.root, item.inlineContent, attempt]);

  const content = item.inlineContent ?? fileData?.content ?? '';
  const isTsv = Boolean(item.path?.toLowerCase().endsWith('.tsv') || item.title.toUpperCase().startsWith('TSV'));

  const csvTable = useMemo(() => (
    expanded && item.kind === 'csv' && mode === 'rendered' && content
      ? parseCsvTable(content, isTsv ? '\t' : ',', MAX_CSV_ROWS, MAX_CSV_COLS)
      : null
  ), [expanded, item.kind, mode, content, isTsv]);

  const prettyJson = useMemo(() => (
    expanded && item.kind === 'json' && mode === 'rendered' && content
      ? formatPrettyJson(content)
      : null
  ), [expanded, item.kind, mode, content]);

  const diffLines = useMemo(() => (
    expanded && item.kind === 'diff' && mode === 'rendered' && content
      ? parseDiffLines(content)
      : null
  ), [expanded, item.kind, mode, content]);

  const mdBlocks = useMemo(() => (
    expanded && item.kind === 'markdown' && mode === 'rendered' && content
      ? parseMarkdownBlocks(content)
      : null
  ), [expanded, item.kind, mode, content]);

  async function handleShare() {
    if (!content) return;
    setShareError('');
    try {
      await Share.share({ title: item.title, message: content.slice(0, MAX_SHARE_CHARS) });
    } catch {
      setShareError('Could not open share sheet.');
    }
  }

  const metaParts = [
    item.line ? `L${item.line}` : null,
    fileData ? formatByteSize(fileData.size) : item.inlineContent ? formatByteSize(item.inlineContent.length) : null,
    fileData?.truncated ? 'Truncated' : null,
  ].filter(Boolean);

  const supportsRenderedToggle = item.kind === 'markdown' || item.kind === 'csv' || item.kind === 'json';

  function renderBody() {
    if (busy && !fileData) return <Copy tone="muted">Loading artifact…</Copy>;
    if (error) return <Copy tone="error">{error}</Copy>;
    if (fileData?.binary) return <Copy tone="muted">Binary file cannot be rendered as text.</Copy>;
    if (!content) return <Copy tone="muted">Empty artifact.</Copy>;

    if (mode === 'rendered' && mdBlocks) {
      return (
        <View style={localStyles.mdWrap}>
          {mdBlocks.map((block, idx) => {
            if (block.type === 'heading') {
              const fontSize = block.level === 1 ? 18 : block.level === 2 ? 16 : 15;
              return <Text key={idx} style={[localStyles.mdHeading, { color: colors.text, fontSize }]}>{block.text}</Text>;
            }
            if (block.type === 'code') {
              return (
                <ScrollView key={idx} nestedScrollEnabled style={[localStyles.codeBox, { borderColor: colors.line }]}>
                  <ScrollView horizontal nestedScrollEnabled>
                    <Text selectable style={[localStyles.mono, { color: colors.text }]}>{block.text}</Text>
                  </ScrollView>
                </ScrollView>
              );
            }
            if (block.type === 'list') {
              return (
                <View key={idx} style={localStyles.listWrap}>
                  {block.items.map((entry, itemIdx) => (
                    <Text key={itemIdx} style={[localStyles.mdText, { color: colors.text }]}>{'• ' + entry}</Text>
                  ))}
                </View>
              );
            }
            return <Text key={idx} selectable style={[localStyles.mdText, { color: colors.text }]}>{block.text}</Text>;
          })}
        </View>
      );
    }

    if (mode === 'rendered' && csvTable) {
      return (
        <View style={localStyles.section}>
          {(csvTable.truncatedRows || csvTable.truncatedCols) && (
            <Copy tone="muted">{`Bounded to ${MAX_CSV_ROWS} rows × ${MAX_CSV_COLS} cols.`}</Copy>
          )}
          <ScrollView nestedScrollEnabled style={[localStyles.tableScroll, { borderColor: colors.line }]}>
            <ScrollView horizontal nestedScrollEnabled>
              <View>
                <View style={[localStyles.tableRow, { borderColor: colors.line, backgroundColor: colors.card }]}>
                  {csvTable.headers.map((header, colIdx) => (
                    <Text key={colIdx} numberOfLines={2} style={[localStyles.tableHeader, { color: colors.text }]}>
                      {header}
                    </Text>
                  ))}
                </View>
                {csvTable.rows.map((row, rowIdx) => (
                  <View key={rowIdx} style={[localStyles.tableRow, { borderColor: colors.line }]}>
                    {csvTable.headers.map((_, colIdx) => (
                      <Text key={colIdx} numberOfLines={3} style={[localStyles.tableCell, { color: colors.text }]}>
                        {row[colIdx] ?? ''}
                      </Text>
                    ))}
                  </View>
                ))}
              </View>
            </ScrollView>
          </ScrollView>
        </View>
      );
    }

    if (mode === 'rendered' && prettyJson) {
      const jsonLines = prettyJson.formatted.split('\n');
      const shownJson = jsonLines.slice(0, MAX_CODE_RENDER_LINES).join('\n');
      return (
        <View style={localStyles.section}>
          {!prettyJson.valid && <Copy tone="muted">Invalid JSON; showing raw text.</Copy>}
          <ScrollView nestedScrollEnabled style={[localStyles.codeBox, { borderColor: colors.line }]}>
            <ScrollView horizontal nestedScrollEnabled>
              <Text selectable style={[localStyles.mono, { color: colors.text }]}>{shownJson}</Text>
            </ScrollView>
          </ScrollView>
          {jsonLines.length > MAX_CODE_RENDER_LINES && (
            <Copy tone="muted">{`Showing first ${MAX_CODE_RENDER_LINES} of ${jsonLines.length} lines.`}</Copy>
          )}
        </View>
      );
    }

    if (mode === 'rendered' && diffLines) {
      const shown = diffLines.slice(0, MAX_DIFF_RENDER_LINES);
      return (
        <View style={localStyles.section}>
          <ScrollView nestedScrollEnabled style={[localStyles.codeBox, { borderColor: colors.line }]}>
            <ScrollView horizontal nestedScrollEnabled>
              <View>
                {shown.map((line, idx) => {
                  const color = line.kind === 'add' ? diffAddColor
                    : line.kind === 'remove' ? colors.error
                      : line.kind === 'hunk' ? colors.accent
                        : line.kind === 'meta' ? colors.muted : colors.text;
                  return (
                    <Text key={idx} selectable style={[localStyles.mono, { color }]}>{line.text || ' '}</Text>
                  );
                })}
              </View>
            </ScrollView>
          </ScrollView>
          {diffLines.length > MAX_DIFF_RENDER_LINES && (
            <Copy tone="muted">{`Showing first ${MAX_DIFF_RENDER_LINES} of ${diffLines.length} diff lines.`}</Copy>
          )}
        </View>
      );
    }

    const lines = content.split('\n');
    const highlightIdx = item.line && item.line >= 1 && item.line <= lines.length ? item.line - 1 : -1;
    const startIdx = highlightIdx >= MAX_CODE_RENDER_LINES
      ? Math.max(0, Math.min(lines.length - MAX_CODE_RENDER_LINES, highlightIdx - Math.floor(MAX_CODE_RENDER_LINES / 2)))
      : 0;
    const shownLines = lines.slice(startIdx, startIdx + MAX_CODE_RENDER_LINES);
    return (
      <View style={localStyles.section}>
        {item.line && highlightIdx < 0 && <Copy tone="muted">{`Line ${item.line} is outside preview.`}</Copy>}
        <ScrollView nestedScrollEnabled style={[localStyles.codeBox, { borderColor: colors.line }]}>
          <ScrollView horizontal nestedScrollEnabled>
            <View>
              {shownLines.map((line, offset) => {
                const idx = startIdx + offset;
                return (
                  <Text
                    key={idx}
                    selectable
                    style={[
                      localStyles.mono,
                      { color: idx === highlightIdx ? colors.onAccent : colors.text },
                      idx === highlightIdx && { backgroundColor: colors.accent },
                    ]}
                  >
                    {line || ' '}
                  </Text>
                );
              })}
            </View>
          </ScrollView>
        </ScrollView>
        {lines.length > MAX_CODE_RENDER_LINES && (
          <Copy tone="muted">{`Showing lines ${startIdx + 1}–${startIdx + shownLines.length} of ${lines.length}.`}</Copy>
        )}
        {fileData?.truncated && <Copy tone="muted">[Preview truncated at daemon limit]</Copy>}
      </View>
    );
  }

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
          <Text numberOfLines={1} style={[localStyles.title, { color: colors.text }]}>{item.title}</Text>
          <Text numberOfLines={1} style={[localStyles.meta, { color: colors.muted }]}>
            {metaParts.length ? metaParts.join(' · ') : 'Tap to view artifact'}
          </Text>
        </View>
        <Text style={[localStyles.chevron, { color: colors.muted }]}>{expanded ? '▲' : '▼'}</Text>
      </Pressable>

      {expanded && (
        <View style={[localStyles.body, { borderColor: colors.line }]}>
          <View style={localStyles.actions}>
            {supportsRenderedToggle && (
              <Button
                label={mode === 'rendered' ? 'Raw' : 'Rendered'}
                onPress={() => setMode(prev => prev === 'rendered' ? 'raw' : 'rendered')}
              />
            )}
            {!!content && <Button label="Share / Copy" onPress={() => void handleShare()} />}
            {!!error && <Button label="Retry" onPress={() => setAttempt(value => value + 1)} />}
          </View>
          {!!shareError && <Copy tone="error">{shareError}</Copy>}
          {renderBody()}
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
  section: { gap: 6 },
  mdWrap: { gap: 6 },
  mdHeading: { fontWeight: '700' },
  mdText: { fontSize: 14, lineHeight: 20 },
  listWrap: { gap: 4, paddingLeft: 6 },
  codeBox: { maxHeight: 280, borderWidth: StyleSheet.hairlineWidth, borderRadius: 8, padding: 8 },
  mono: { fontFamily: 'monospace', fontSize: 12, lineHeight: 17 },
  tableScroll: { maxHeight: 300, borderWidth: StyleSheet.hairlineWidth, borderRadius: 8 },
  tableRow: { flexDirection: 'row', borderBottomWidth: StyleSheet.hairlineWidth },
  tableHeader: { width: 120, padding: 6, fontSize: 12, fontWeight: '700' },
  tableCell: { width: 120, padding: 6, fontSize: 12 },
});
