export const UNKNOWN = '—';
const MS_PER_SECOND = 1_000;
const SECONDS_PER_MINUTE = 60;
const MINUTES_PER_HOUR = 60;
const HOURS_PER_DAY = 24;
const BYTES_PER_MIB = 1024 ** 2;

export const finite = (value: unknown): number | null =>
  typeof value === 'number' && Number.isFinite(value) ? value : null;

export function formatPercent(value: unknown): string {
  const number = finite(value);
  return number === null ? UNKNOWN : number.toLocaleString('en-US', { maximumFractionDigits: 1 }) + '%';
}

export function formatMemory(value: unknown): string {
  const bytes = finite(value);
  return bytes === null ? UNKNOWN : (bytes / BYTES_PER_MIB).toFixed(1) + ' MiB';
}

export function formatReset(epochSeconds: unknown, now: number): string {
  const epoch = finite(epochSeconds);
  if (epoch === null || epoch <= 0) return UNKNOWN;
  const remaining = epoch - now / MS_PER_SECOND;
  if (remaining <= 0) return 'Reset time passed';
  const minutes = Math.ceil(remaining / SECONDS_PER_MINUTE);
  const hours = Math.floor(minutes / MINUTES_PER_HOUR);
  const days = Math.floor(hours / HOURS_PER_DAY);
  if (days) return days + 'd ' + (hours % HOURS_PER_DAY) + 'h';
  if (hours) return hours + 'h ' + (minutes % MINUTES_PER_HOUR) + 'm';
  return minutes + 'm';
}

export function formatListTruncation(shown: number, total: number | null | undefined): string | null {
  const count = finite(total);
  const visible = finite(shown);
  return visible !== null && visible >= 0 && count !== null && count > visible ? 'Showing ' + visible + ' of ' + count : null;
}

export function formatCapabilities(capabilities: readonly string[] | null | undefined): string {
  if (capabilities == null) return UNKNOWN;
  return capabilities.length ? capabilities.join(', ') : 'None';
}

export function formatCount(value: number | null | undefined): string {
  return finite(value)?.toString() ?? UNKNOWN;
}
