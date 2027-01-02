import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import test from 'node:test';
import {
  contrastRatio,
  keyboardAvoidingBehavior,
  paletteFor,
  switchColors,
  THEME_NAMES,
} from '../src/theme';

const WCAG_AA_NORMAL = 4.5;
const WCAG_UI_BOUNDARY = 3.0;

test('M-05: Alabaster and all mobile themes meet WCAG AA >= 4.5:1 link and text contrast', () => {
  assert.equal(contrastRatio('#FFFFFF', '#000000'), 21);
  // Regression canary: old Alabaster inherited #7DC9FC accent on #EDF0F6 bg (1.55:1).
  assert.ok(contrastRatio('#7DC9FC', '#EDF0F6') < 1.6);

  const alabaster = paletteFor('light');
  assert.ok(
    contrastRatio(alabaster.link, alabaster.bg) >= WCAG_AA_NORMAL,
    `Alabaster link vs bg must be >= 4.5:1, got ${contrastRatio(alabaster.link, alabaster.bg).toFixed(2)}`,
  );
  assert.ok(
    contrastRatio(alabaster.link, alabaster.card) >= WCAG_AA_NORMAL,
    `Alabaster link vs card must be >= 4.5:1, got ${contrastRatio(alabaster.link, alabaster.card).toFixed(2)}`,
  );
  assert.ok(contrastRatio(alabaster.line, alabaster.bg) >= WCAG_UI_BOUNDARY);
  assert.ok(contrastRatio(alabaster.line, alabaster.card) >= WCAG_UI_BOUNDARY);

  for (const theme of THEME_NAMES) {
    const p = paletteFor(theme);
    for (const surface of [p.bg, p.card]) {
      for (const token of ['link', 'accent', 'text', 'muted', 'error'] as const) {
        const ratio = contrastRatio(p[token], surface);
        assert.ok(
          ratio >= WCAG_AA_NORMAL,
          `${theme}.${token} (${p[token]}) on ${surface} = ${ratio.toFixed(2)} (< 4.5:1)`,
        );
      }
    }
    const pillRatio = contrastRatio(p.onAccent, p.accent);
    assert.ok(
      pillRatio >= WCAG_AA_NORMAL,
      `${theme}.onAccent (${p.onAccent}) on accent (${p.accent}) = ${pillRatio.toFixed(2)} (< 4.5:1)`,
    );
  }
});

test('M-05: Switch thumb and track meet WCAG 1.4.11 >= 3:1 in both positions in every theme', () => {
  assert.deepEqual([...THEME_NAMES].sort(), ['dark', 'high-contrast', 'light', 'xreal-hud']);
  // Regression canary: the old dark off-state track barely showed against the card (1.15:1).
  assert.ok(contrastRatio('#12151A', '#1E2228') < 1.2);

  for (const theme of THEME_NAMES) {
    const p = paletteFor(theme);
    for (const on of [false, true]) {
      const colors = switchColors(p, on);
      const track = colors.trackColor[on ? 'true' : 'false'];
      for (const [name, foreground, background] of [
        ['thumb vs track', colors.thumbColor, track],
        ['track vs card', track, p.card],
        ['track vs bg', track, p.bg],
      ] as const) {
        const ratio = contrastRatio(foreground, background);
        assert.ok(
          ratio >= WCAG_UI_BOUNDARY,
          `${theme} ${on ? 'on' : 'off'} ${name}: ${foreground} on ${background} = ${ratio.toFixed(2)} (< 3:1)`,
        );
      }
    }
    assert.equal(switchColors(p, false).ios_backgroundColor, switchColors(p, false).trackColor.false);
    assert.notEqual(p.switchOffTrack, p.accent, `${theme} off track must differ from the on track`);
  }
});

test('M-05: Android 15+ edge-to-edge keyboard avoidance, modal safe-area insets, and accessible link wiring', () => {
  assert.equal(keyboardAvoidingBehavior('android'), 'padding');
  assert.equal(keyboardAvoidingBehavior('ios'), 'padding');
  assert.equal(keyboardAvoidingBehavior('web'), undefined);

  const src = (rel: string) => readFileSync(join(__dirname, '../src', rel), 'utf8');

  const app = src('App.tsx');
  assert.match(app, /bindApprovalLifecycle\(approvals,\s*controller\.snapshot,\s*active\?\.key\)/);
  assert.match(app, /SafeAreaProvider initialMetrics=\{initialWindowMetrics\}/);
  assert.match(app, /SafeAreaView edges=\{\['top', 'right', 'bottom', 'left'\]\}/);
  assert.match(app, /StatusBar[\s\S]*translucent/);
  assert.match(app, /behavior=\{keyboardAvoidingBehavior\(Platform\.OS\)\}/);
  assert.match(app, /Keyboard\.addListener\('keyboardDidShow'/);
  assert.match(app, /Keyboard\.addListener\('keyboardDidHide'/);

  const ui = src('ui.tsx');
  assert.match(ui, /minHeight: 44, minWidth: 44/);
  assert.match(ui, /effectiveRole === 'link' \? colors\.link : colors\.text/);
  assert.match(ui, /<Modal transparent animationType="slide" statusBarTranslucent navigationBarTranslucent/);

  const consoleScreen = src('screens/ConsoleScreen.tsx');
  assert.match(consoleScreen, /color: colors\.link[\s\S]*textDecorationLine: 'underline'/);

  const htmlPreview = src('components/HtmlPreviewCard.tsx');
  assert.match(htmlPreview, /label="Open in Orbis Web" role="link"/);
  assert.match(htmlPreview, /accessibilityLabel=\{`\$\{prepared\?\.title \|\| item\.title\}, \$\{statusLine\}`\}/);

  const lightbox = src('components/ImageLightboxModal.tsx');
  assert.match(lightbox, /statusBarTranslucent navigationBarTranslucent/);
  assert.match(lightbox, /<SafeAreaProvider>[\s\S]*<SafeAreaView edges=\{\['top', 'right', 'bottom', 'left'\]\}/);
  assert.match(lightbox, /accessibilityLabel="Zoom out"/);
  assert.match(lightbox, /accessibilityLabel="Zoom in"/);

  const hostManager = src('components/HostManager.tsx');
  assert.match(hostManager, /\{\.\.\.switchColors\(colors, draft\.allowPrivateHttp\)\}/);
  assert.doesNotMatch(hostManager, /trackColor|thumbColor/);
  assert.doesNotMatch(hostManager, /contextMenuHidden/);
});
