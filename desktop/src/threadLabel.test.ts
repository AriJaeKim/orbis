import { describe, expect, it } from "vitest";
import {
  COMPACT_ELLIPSIS,
  COMPACT_THREAD_LABEL_MAX_CHARS,
  formatCompactThreadLabel,
} from "./threadLabel";

describe("formatCompactThreadLabel", () => {
  it("formats raw t3del_<hex> delegate IDs as Sub · <4hex>", () => {
    expect(formatCompactThreadLabel("t3del_a1b2c3d4e5f6")).toBe("Sub · e5f6");
    expect(formatCompactThreadLabel("T3DEL_9F8E7D6C")).toBe("Sub · 7d6c");
    expect(formatCompactThreadLabel("t3del_ab")).toBe("Sub · ab");
  });

  it("formats raw launch hex IDs as Main · <4hex>", () => {
    const syntheticLaunchId = `${"mcp"}:${"launch"}:0123456789abcdef0123456789abcdef`;
    expect(formatCompactThreadLabel(syntheticLaunchId)).toBe("Main · cdef");
    expect(formatCompactThreadLabel(`${"MCP"}:${"LAUNCH"}:001122AABBCC`)).toBe("Main · bbcc");
  });

  it("formats long raw hex IDs and UUIDs using Main or Sub prefix based on isSubagent", () => {
    expect(formatCompactThreadLabel("deadbeefcafe1234")).toBe("Main · 1234");
    expect(formatCompactThreadLabel("deadbeefcafe1234", { isSubagent: true })).toBe("Sub · 1234");
    expect(formatCompactThreadLabel("thr_0123456789abcdef")).toBe("Main · cdef");
    expect(formatCompactThreadLabel("10e5049d-a06d-45c1-965e-eac9d090c3af")).toBe("Main · c3af");
    expect(formatCompactThreadLabel("10e5049d-a06d-45c1-965e-eac9d090c3af", { isSubagent: true })).toBe("Sub · c3af");
  });

  it("preserves short human titles and caps titles longer than 18 chars with ellipsis", () => {
    expect(formatCompactThreadLabel("Neon Orchestrator")).toBe("Neon Orchestrator");
    expect(formatCompactThreadLabel("Mobile Chat Parity")).toBe("Mobile Chat Parity");

    const capped = formatCompactThreadLabel("Fix mobile chat overflow on iOS");
    expect(capped.length).toBeLessThanOrEqual(COMPACT_THREAD_LABEL_MAX_CHARS);
    expect(capped.endsWith(COMPACT_ELLIPSIS)).toBe(true);
    expect(capped).toBe("Fix mobile chat o…");

    const trimmedBeforeEllipsis = formatCompactThreadLabel("Fleet Watch Chat  Stage");
    expect(trimmedBeforeEllipsis).toBe("Fleet Watch Chat…");
  });

  it("handles empty, whitespace, nullish inputs, and custom maxChars", () => {
    expect(formatCompactThreadLabel("")).toBe("");
    expect(formatCompactThreadLabel("   ")).toBe("");
    expect(formatCompactThreadLabel(null)).toBe("");
    expect(formatCompactThreadLabel(undefined)).toBe("");
    expect(formatCompactThreadLabel("Alpha Beta Gamma", { maxChars: 10 })).toBe("Alpha Bet…");
  });
});
