import { ESLint } from "eslint";
import { describe, expect, it } from "vitest";

const eslint = new ESLint();
const ruleId = "no-restricted-syntax";

describe("desktop useEffect guard", () => {
  it.each([
    ["src/components/NewPanel.tsx", "useEffect"],
    ["src/components/App.tsx", "React.useEffect"],
    ["src/useNewHook.ts", "useEffect"],
  ])("rejects %s calling %s", async (filePath, hook) => {
    const [result] = await eslint.lintText(`${hook}(() => {}, []);`, { filePath });
    expect(result.errorCount).toBe(1);
    expect(result.messages).toMatchObject([{ ruleId }]);
  });

  it("keeps an existing panel at warning severity", async () => {
    const [result] = await eslint.lintText("useEffect(() => {}, []);", { filePath: "src/LicenseDiagnosticsPanel.tsx" });
    expect(result.errorCount).toBe(0);
    expect(result.warningCount).toBe(1);
    expect(result.messages).toMatchObject([{ ruleId }]);
  });

  it("limits a documented external subscription exception to the next line", async () => {
    const source = [
      "// eslint-disable-next-line no-restricted-syntax -- Subscribe to native focus changes.",
      "useEffect(subscribeToFocus, []);",
      "React.useEffect(updateDerivedState, [value]);",
    ].join("\n");
    const [result] = await eslint.lintText(source, { filePath: "src/NewPanel.tsx" });
    expect(result.errorCount).toBe(1);
    expect(result.messages).toMatchObject([{ ruleId, line: 3 }]);
  });
});
