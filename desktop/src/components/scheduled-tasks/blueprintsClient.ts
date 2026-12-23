import { V1_ROUTES } from "../../generated/v1-client";
import { apiJson } from "../../panelWorkbench/panelFeeds";

export type BlueprintFieldType = "text" | "enum" | "weekdays" | "time";
export interface BlueprintField {
  name: string;
  label: string;
  type: BlueprintFieldType;
  options: string[];
  default?: string | string[];
}
export interface Blueprint {
  key: string;
  title: string;
  description: string;
  fields: BlueprintField[];
}
export type SlotValue = string | string[];

export const WEEKDAYS = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"] as const;
const TYPES: readonly BlueprintFieldType[] = ["text", "enum", "weekdays", "time"];

function record(value: unknown): Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) throw new Error("Invalid blueprint list");
  return value as Record<string, unknown>;
}

const isStrings = (value: unknown): value is string[] => Array.isArray(value) && value.every(item => typeof item === "string");

function readField(value: unknown): BlueprintField {
  const raw = record(value);
  const type = TYPES.find(known => known === raw.type);
  const options = raw.options ?? [];
  if (typeof raw.name !== "string" || typeof raw.label !== "string" || !type || !isStrings(options)) {
    throw new Error("Invalid blueprint list");
  }
  const fallback = typeof raw.default === "string" || isStrings(raw.default) ? raw.default : undefined;
  return { name: raw.name, label: raw.label, type, options, ...(fallback !== undefined && { default: fallback }) };
}

export function parseBlueprints(reply: unknown): { blueprints: Blueprint[]; customUnavailable: boolean } {
  const { blueprints, custom_status } = record(reply);
  if (!Array.isArray(blueprints)) throw new Error("Invalid blueprint list");
  return {
    customUnavailable: custom_status !== "ok",
    blueprints: blueprints.map(value => {
      const { key, title, description, fields } = record(value);
      if (typeof key !== "string" || !/^[a-z0-9][a-z0-9_-]{0,63}$/.test(key) || typeof title !== "string" || !Array.isArray(fields)) {
        throw new Error("Invalid blueprint list");
      }
      return { key, title, description: typeof description === "string" ? description : "", fields: fields.map(readField) };
    }),
  };
}

/** Blank optional inputs are left out so the daemon applies the blueprint's defaults. */
export function slotValues(entries: ReadonlyArray<readonly [string, SlotValue]>): Record<string, SlotValue> {
  return Object.fromEntries(entries.filter(([, value]) => value.length > 0));
}

export const blueprintsClient = {
  list: async () => parseBlueprints(await apiJson("GET", V1_ROUTES.getSchedulesBlueprints)),
  async instantiate(key: string, client_request_id: string, values: Record<string, SlotValue>): Promise<void> {
    const route = V1_ROUTES.postSchedulesBlueprintsIdInstantiate.replace("{id}", encodeURIComponent(key));
    const reply = record(await apiJson("POST", route, { client_request_id, values }));
    if (!reply.schedule) throw new Error("The daemon did not return a schedule");
  },
};
export type BlueprintsClient = typeof blueprintsClient;
