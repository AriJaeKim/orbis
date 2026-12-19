export const CARBON = { value: "gemini-4-carbon", label: "Gemini 4 Carbon" } as const;

export function isCarbon(model: string): boolean {
  const tail = (model.trim().toLowerCase().split("/").pop() ?? "").split(":")[0];
  return tail.replace(/-(?:low|medium|high|xhigh|max|ultra|persistent|ultrathink)$/, "") === CARBON.value;
}

export function modelEffort<T extends string>(model: string, effort: T): T | "high" {
  return isCarbon(model) && effort !== "low" && effort !== "medium" && effort !== "high" ? "high" : effort;
}
