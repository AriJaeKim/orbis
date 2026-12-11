export interface ShippedEntry {
  prNumber: number;
  title: string;
  goal: string;
  feature: string;
  mergedAt: string;
  sha: string;
  url: string | null;
}

export type ShippedDimension = "goal" | "feature";

export function allowShippedUrl(value: unknown): string | null {
  if (typeof value !== "string" || !/^https:\/\/[^/\\\s]/.test(value) ||
      /[\s\\\u0000-\u001f\u007f]/u.test(value)) {
    return null;
  }
  try {
    const url = new URL(value);
    return url.protocol === "https:" && !url.username && !url.password ? url.href : null;
  } catch {
    return null;
  }
}

export function filterShippedEntries(
  entries: readonly ShippedEntry[] | null,
  filters: Partial<Pick<ShippedEntry, ShippedDimension>>,
): ShippedEntry[] | null {
  return entries?.filter(entry =>
    (filters.goal === undefined || filters.goal === entry.goal) &&
    (filters.feature === undefined || filters.feature === entry.feature),
  ) ?? null;
}

export function groupShippedEntries(
  entries: readonly ShippedEntry[] | null,
  dimension: ShippedDimension,
): Map<string, ShippedEntry[]> | null {
  if (!entries) return null;
  const groups = new Map<string, ShippedEntry[]>();
  for (const entry of entries) {
    const group = groups.get(entry[dimension]);
    if (group) group.push(entry);
    else groups.set(entry[dimension], [entry]);
  }
  return groups;
}
