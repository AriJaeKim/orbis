import { describe, expect, it } from "vitest";
import { createPressureTracker, worstPressure } from "./MemoryPressureBanner";

describe("memory pressure", () => {
  it("picks the worst known reading and ignores unknown", () => {
    expect(worstPressure({ memory: { level: "warning" }, disk: { level: "critical" } })?.kind).toBe("disk");
    expect(worstPressure({ memory: { level: "warning" }, disk: { level: "warning" } })?.kind).toBe("memory");
    expect(worstPressure({ memory: { level: "unknown" }, disk: { level: "ok" } })).toBeNull();
  });

  it("needs two agreeing samples", () => {
    const sample = createPressureTracker();
    const low = { memory: { level: "critical" }, daemon: { started_at_ms: 7 } };
    expect(sample(low)).toBeNull();
    expect(sample(low)?.key).toBe("memory:critical:7");
    expect(sample(null)?.key).toBe("memory:critical:7");
    expect(sample(null)).toBeNull();
  });
});
