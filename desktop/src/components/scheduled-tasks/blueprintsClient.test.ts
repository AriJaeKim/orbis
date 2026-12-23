import { describe, expect, it } from "vitest";
import { parseBlueprints, slotValues } from "./blueprintsClient";

describe("blueprints client", () => {
  it("reads typed fields and fails closed on an unknown type", () => {
    const field = { name: "days", label: "Days", type: "weekdays", default: ["mon"] };
    const reply = { custom_status: "ok", blueprints: [{ key: "a-b", title: "A", fields: [field] }] };
    expect(parseBlueprints(reply).blueprints[0]!.fields[0]!.default).toEqual(["mon"]);
    expect(() => parseBlueprints({ blueprints: [{ key: "a", title: "A", fields: [{ ...field, type: "file" }] }] })).toThrow();
  });

  it("leaves blank inputs to the daemon defaults", () => {
    expect(slotValues([["a", ""], ["b", []], ["c", "x"]])).toEqual({ c: "x" });
  });
});
