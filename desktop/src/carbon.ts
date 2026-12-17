export const CARBON = { value: "gemini-4-carbon", label: "Gemini 4 Carbon" } as const;

export function isCarbon(model: string): boolean {
  return model.trim().toLowerCase().split("/").pop() === CARBON.value;
}

export function modelEffort<T extends string>(model: string, effort: T): T | "high" {
  return isCarbon(model) && (effort === "xhigh" || effort === "auto") ? "high" : effort;
}
