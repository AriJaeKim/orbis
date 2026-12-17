import { describe, expect, it } from "vitest";
import { isCarbon, modelEffort } from "./carbon";

describe("carbon model normalization and effort clamp", () => {
  it("recognizes plain, prefixed, mixed-case, and tagged Carbon model IDs", () => {
    for (const id of [
      "gemini-4-carbon",
      "google/gemini-4-carbon:latest",
      "models/Gemini-4-Carbon",
      "  antigravity/GEMINI-4-CARBON:v1  ",
      "google/GEMINI-4-CARBON-XHIGH:latest",
      "gemini-4-carbon-low",
    ]) {
      expect(isCarbon(id)).toBe(true);
      expect(modelEffort(id, "xhigh")).toBe("high");
      expect(modelEffort(id, "auto")).toBe("high");
      expect(modelEffort(id, "low")).toBe("low");
      expect(modelEffort(id, "medium")).toBe("medium");
      expect(modelEffort(id, "high")).toBe("high");
    }
  });

  it("leaves non-Carbon models unclamped", () => {
    expect(isCarbon("gemini-4-neon:latest")).toBe(false);
    expect(modelEffort("gemini-4-neon:latest", "xhigh")).toBe("xhigh");
    expect(modelEffort("gemini-4-neon:latest", "auto")).toBe("auto");
  });
});
