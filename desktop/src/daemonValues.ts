export type Obj = Record<string, unknown>;
export const isObj = (v: unknown): v is Obj => typeof v === "object" && v !== null && !Array.isArray(v);
export const finite = (v: unknown): number | null => (typeof v === "number" && Number.isFinite(v) ? v : null);
export const text = (v: unknown): string | null => (typeof v === "string" && v.length > 0 ? v : null);
