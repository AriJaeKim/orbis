export const CARBON = { value: "gemini-4-carbon", label: "Gemini 4 Carbon" } as const;

export function isCarbon(model: string): boolean {
  const tail = model.trim().toLowerCase().split("/").pop() ?? "";
  return tail.split(":")[0] === CARBON.value;
}

export function modelEffort<T extends string>(model: string, effort: T): T | "high" {
  return isCarbon(model) && (effort === "xhigh" || effort === "auto") ? "high" : effort;
}
