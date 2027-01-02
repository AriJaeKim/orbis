export type Palette = Readonly<{
  bg: string;
  card: string;
  line: string;
  text: string;
  accent: string;
  onAccent: string;
  link: string;
  muted: string;
  error: string;
  switchOffTrack: string;
  switchOffThumb: string;
}>;

const obsidian: Palette = {
  bg: '#080A0E',
  card: '#12151A',
  line: '#1E2228',
  text: '#EDF0F6',
  accent: '#7DC9FC',
  onAccent: '#080A0E',
  link: '#7DC9FC',
  muted: '#C9D0D9',
  error: '#F9A19E',
  switchOffTrack: '#647084',
  switchOffThumb: '#EDF0F6',
};

export const palettes = {
  dark: obsidian,
  light: {
    bg: '#EDF0F6',
    card: '#FFFFFF',
    line: '#647084',
    text: '#080A0E',
    accent: '#0B53AC',
    onAccent: '#FFFFFF',
    link: '#0A4DA2',
    muted: '#2C3440',
    error: '#B02429',
    switchOffTrack: '#647084',
    switchOffThumb: '#FFFFFF',
  },
  'high-contrast': {
    ...obsidian,
    line: obsidian.text,
    muted: obsidian.text,
  },
  'xreal-hud': {
    ...obsidian,
    muted: obsidian.accent,
    line: obsidian.accent,
  },
} as const satisfies Record<string, Palette>;

export type ThemeName = keyof typeof palettes;
export const THEME_NAMES = Object.keys(palettes) as ThemeName[];
export const paletteFor = (theme: ThemeName): Palette => palettes[theme];

// WCAG 1.4.11: in both positions the thumb and the track stay at least 3:1 apart.
export function switchColors(palette: Palette, on: boolean) {
  return {
    trackColor: { false: palette.switchOffTrack, true: palette.accent },
    thumbColor: on ? palette.onAccent : palette.switchOffThumb,
    ios_backgroundColor: palette.switchOffTrack,
  };
}

export function keyboardAvoidingBehavior(os: string): 'padding' | undefined {
  return os === 'ios' || os === 'android' ? 'padding' : undefined;
}

function channelLuminance(byte: number): number {
  const srgb = byte / 255;
  return srgb <= 0.03928 ? srgb / 12.92 : ((srgb + 0.055) / 1.055) ** 2.4;
}

export function relativeLuminance(hex: string): number {
  const match = /^#([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})$/i.exec(hex.trim());
  if (!match) throw new Error('Expected 6-digit hex color: ' + hex);
  const r = channelLuminance(parseInt(match[1], 16));
  const g = channelLuminance(parseInt(match[2], 16));
  const b = channelLuminance(parseInt(match[3], 16));
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

export function contrastRatio(foreground: string, background: string): number {
  const l1 = relativeLuminance(foreground);
  const l2 = relativeLuminance(background);
  return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
}
