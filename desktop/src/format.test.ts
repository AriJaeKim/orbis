import { describe, expect, it } from "vitest";
import { age, barWidth, bytes, countdown, errorText, millions, paceOf, pct, reasonText, UNKNOWN } from "./format";
import { DEMO_PROVIDERS, DEMO_SNAPSHOT } from "./demo";

describe("format", () => {
  it("never shows unknown as zero", () => {
    expect(pct(null)).toBe(UNKNOWN);
    expect(pct(Number.NaN)).toBe(UNKNOWN);
    expect(pct(0)).toBe("0%");
    expect(millions(undefined)).toBe(UNKNOWN);
    expect(barWidth(null)).toBeNull();
    expect(barWidth(140)).toBe(100);
    expect(barWidth(-3)).toBe(0);
  });

  it("counts down to a reset", () => {
    const now = Date.parse("2026-12-04T17:00:00Z");
    expect(countdown("2026-12-04T19:05:00Z", now)).toBe("2h 05m");
    expect(countdown("2026-12-06T18:00:00Z", now)).toBe("2d 1h");
    expect(countdown("2026-12-04T17:00:30Z", now)).toBe("<1m");
    expect(countdown("2026-12-04T16:00:00Z", now)).toBe("now");
    expect(countdown("not a time", now)).toBe(UNKNOWN);
    expect(countdown(null, now)).toBe(UNKNOWN);
  });

  it("judges pace against the even line", () => {
    expect(paceOf(50, 40)).toBe("over");
    expect(paceOf(41, 40)).toBe("even");
    expect(paceOf(20, 40)).toBe("under");
    expect(paceOf(null, 40)).toBe("unknown");
  });

  it("formats ages, sizes, reasons and errors", () => {
    expect(age(42)).toBe("42s ago");
    expect(age(600)).toBe("10m ago");
    expect(age(-1)).toBe(UNKNOWN);
    expect(bytes(900)).toBe("900 B");
    expect(bytes(2048)).toBe("2.0 KB");
    expect(reasonText("license_valid")).toBe("License valid");
    expect(errorText({ code: "timeout", message: "Fleet Watch did not answer in time." })).toBe(
      "Fleet Watch did not answer in time.",
    );
    expect(errorText("C:/raw/path failure")).toBe("Fleet Watch could not be reached.");
  });

  it("ships a demo that matches the contract and carries no secrets", () => {
    expect(DEMO_SNAPSHOT.schema).toBe(1);
    expect(DEMO_SNAPSHOT.demo).toBe(true);
    const text = JSON.stringify([DEMO_SNAPSHOT, DEMO_PROVIDERS]);
    expect(text).not.toMatch(/[A-Za-z]:\\|\/Users\/|\/home\/|sk-/);
  });
});
