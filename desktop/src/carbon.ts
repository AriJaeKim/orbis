export const CARBON = { value: "gemini-4-carbon", label: "Gemini 4 Carbon" } as const;

export function isCarbon(model: string): boolean {
  const tail = (model.trim().toLowerCase().split("/").pop() ?? "").split(":")[0];
  return tail.replace(/-(?:low|medium|high|xhigh|max)$/, "") === CARBON.value;
}

export function modelEffort<T extends string>(model: string, effort: T): T | "high" {
  return isCarbon(model) && (effort === "xhigh" || effort === "auto") ? "high" : effort;
}
