import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { ProviderPacingAndInstallPanel } from "./ProviderPacingAndInstallPanel";
import {
  RESERVE_5H_WARN_PCT,
  buildProviderInstallScript,
  createDefaultProviderPacing,
  isProviderPacingDirty,
  providerIds,
  reserve5hWarning,
  validateProviderPacing,
} from "./providerPacingModel";
import { ProviderInstallPreview } from "./ProviderPacingAndInstallPanel";

describe("provider pacing", () => {
  it("defaults every provider to independent, valid unlimited settings", () => {
    const config = createDefaultProviderPacing();
    for (const id of providerIds) {
      expect(config[id].maxParallelStreams).toBeNull();
      expect(validateProviderPacing(config[id])).toEqual([]);
    }
    config.claude.mode = "burn";
    expect(config.codex.mode).toBe("auto");
    expect(createDefaultProviderPacing().claude.mode).toBe("auto");
  });

  it.each([0, -1, 1.5, 65, NaN, Infinity, Number.MAX_SAFE_INTEGER + 1])(
    "rejects %s as a stream limit",
    (maxParallelStreams) => {
      expect(validateProviderPacing({ ...createDefaultProviderPacing().claude, maxParallelStreams }))
        .toContain("Max parallel streams must be a whole number from 1 to 64 or unlimited.");
    },
  );

  it.each([1, 37, 64])("accepts equal caps and %s streams", (maxParallelStreams) => {
    expect(validateProviderPacing({
      mode: "catch_up", reserve5hPct: 50, hardCapPct: 50, maxParallelStreams,
    })).toEqual([]);
  });

  it.each([
    [{ reserve5hPct: 90, hardCapPct: 89 }, "Hard cap must be at least the 5h reserve."],
    [{ reserve5hPct: -1 }, "5h reserve must be between 0% and 100%."],
    [{ reserve5hPct: 101 }, "5h reserve must be between 0% and 100%."],
    [{ reserve5hPct: NaN }, "5h reserve must be between 0% and 100%."],
    [{ hardCapPct: 101 }, "Hard cap must be between 50% and 100%."],
    [{ hardCapPct: 49 }, "Hard cap must be between 50% and 100%."],
  ] as const)("rejects invalid percent settings %o", (patch, message) => {
    expect(validateProviderPacing({ ...createDefaultProviderPacing().claude, ...patch })).toContain(message);
  });

  it("compares pacing values across independent snapshots", () => {
    const saved = createDefaultProviderPacing();
    const draft = createDefaultProviderPacing();
    expect(isProviderPacingDirty(saved, draft)).toBe(false);
    draft.ollama.maxParallelStreams = 1;
    expect(isProviderPacingDirty(saved, draft)).toBe(true);
    draft.ollama.maxParallelStreams = null;
    expect(isProviderPacingDirty(saved, draft)).toBe(false);
  });

  it.each([0, 12, 100])("accepts an edited 5h reserve of %i percent", (reserve5hPct) => {
    const saved = { ...createDefaultProviderPacing().claude, reserve5hPct: 50, hardCapPct: 100 };
    expect(validateProviderPacing({ ...saved, reserve5hPct }, saved)).toEqual([]);
  });

  it("warns only when Keep free (5h) % exceeds 50 and is at most 100", () => {
    expect(RESERVE_5H_WARN_PCT).toBe(50);
    for (const safe of [-1, 0, 12, 50, 101, NaN, Infinity]) {
      expect(reserve5hWarning(safe), String(safe)).toBeNull();
    }
    expect(reserve5hWarning(50.1)).toBe("Keeps 50.1% of the 5h window free. Workers stop at 49.9% used.");
    expect(reserve5hWarning(51)).toBe("Keeps 51% of the 5h window free. Workers stop at 49% used.");
    expect(reserve5hWarning(80)).toBe("Keeps 80% of the 5h window free. Workers stop at 20% used.");
    expect(reserve5hWarning(100)).toBe("Keeps 100% of the 5h window free. Workers stop at 0% used.");
  });
});

describe("provider pacing panel SSR", () => {
  it("renders Keep free (5h) % label and warns only above 50%", () => {
    const config = createDefaultProviderPacing();
    config.claude.reserve5hPct = 50;
    config.codex.reserve5hPct = 51;
    config.gemini.reserve5hPct = 12;
    config.bonsai.reserve5hPct = 80;
    config.ollama.reserve5hPct = 50;
    const html = renderToStaticMarkup(<ProviderPacingAndInstallPanel value={config} />);
    expect(html.match(/Keep free \(5h\) %/g)).toHaveLength(providerIds.length);
    expect(html.match(/Keep free \(5h\) %\s*<input[^>]*min="0"[^>]*max="100"/g)).toHaveLength(providerIds.length);
    expect(html).not.toContain("5h Reserve %");
    expect(html).not.toContain('data-testid="reserve-5h-warn-claude"');
    expect(html).not.toContain('data-testid="reserve-5h-warn-gemini"');
    expect(html).not.toContain('data-testid="reserve-5h-warn-ollama"');
    expect(html).toContain('data-testid="reserve-5h-warn-codex"');
    expect(html).toContain("Keeps 51% of the 5h window free. Workers stop at 49% used.");
    expect(html).toContain('data-testid="reserve-5h-warn-bonsai"');
    expect(html).toContain("Keeps 80% of the 5h window free. Workers stop at 20% used.");
    expect(html).toMatch(/aria-describedby="[^"]+-codex-reserve-warn"/);
    expect(html).toMatch(/role="status"[^>]*data-testid="reserve-5h-warn-codex"/);
  });

  it("renders unlimited for every provider with no apply or reset bar", () => {
    const html = renderToStaticMarkup(<ProviderPacingAndInstallPanel />);
    expect(html.match(/∞ Unlimited/g)).toHaveLength(providerIds.length);
    expect(html.match(/checked=""/g)).toHaveLength(providerIds.length);
    expect(html.match(/disabled=""/g)).toHaveLength(providerIds.length);
    expect(html.match(/Run as Script/g)).toHaveLength(providerIds.length);
    expect(html).not.toContain("provider-pacing-actions");
  });

  it("allows a hold with an edited low reserve and blocks negative reserves", () => {
    const value = createDefaultProviderPacing();
    value.codex.reserve5hPct = 50;
    const draft = structuredClone(value);
    draft.claude.mode = "hold";
    draft.codex.reserve5hPct = 12;
    const html = renderToStaticMarkup(<ProviderPacingAndInstallPanel value={value} draft={draft} />);
    expect(html).toContain('<button type="button">Apply</button>');
    draft.codex.reserve5hPct = -1;
    expect(renderToStaticMarkup(<ProviderPacingAndInstallPanel value={value} draft={draft} />))
      .toContain('<button type="button" disabled="">Apply</button>');
  });

  it("renders Apply and Reset for a valid dirty draft", () => {
    const draft = createDefaultProviderPacing();
    draft.gemini.mode = "burn";
    const html = renderToStaticMarkup(<ProviderPacingAndInstallPanel draft={draft} />);
    expect(html).toContain('class="provider-pacing-actions"');
    expect(html).toContain('<button type="button">Apply</button>');
    expect(html).toContain('<button type="button">Reset</button>');
  });

  it("disables Apply and renders errors for an invalid dirty draft", () => {
    const draft = createDefaultProviderPacing();
    draft.codex.hardCapPct = 79;
    const html = renderToStaticMarkup(<ProviderPacingAndInstallPanel draft={draft} />);
    expect(html).toContain('<button type="button" disabled="">Apply</button>');
    expect(html).toContain("Hard cap must be at least the 5h reserve.");
  });

  it("allows unrelated pacing edits when a saved stream cap exceeds 64, while blocking edits to the cap itself", () => {
    const saved = createDefaultProviderPacing();
    saved.codex.maxParallelStreams = 65;

    const unrelatedDraft = createDefaultProviderPacing();
    unrelatedDraft.codex.maxParallelStreams = 65;
    unrelatedDraft.codex.mode = "burn";
    expect(validateProviderPacing(unrelatedDraft.codex, saved.codex)).toEqual([]);
    const okHtml = renderToStaticMarkup(<ProviderPacingAndInstallPanel value={saved} draft={unrelatedDraft} />);
    expect(okHtml).toContain('<button type="button">Apply</button>');
    expect(okHtml).not.toContain("Max parallel streams must be a whole number from 1 to 64");

    const badCapDraft = createDefaultProviderPacing();
    badCapDraft.codex.maxParallelStreams = 66;
    expect(validateProviderPacing(badCapDraft.codex, saved.codex))
      .toContain("Max parallel streams must be a whole number from 1 to 64 or unlimited.");
    const badHtml = renderToStaticMarkup(<ProviderPacingAndInstallPanel value={saved} draft={badCapDraft} />);
    expect(badHtml).toContain('<button type="button" disabled="">Apply</button>');
  });

  it("renders saved custom provider keys alongside defaults without built-in install chrome", () => {
    const saved = {
      ...createDefaultProviderPacing(),
      openrouter: { mode: "slow" as const, reserve5hPct: 70, hardCapPct: 90, maxParallelStreams: 4 },
    };
    const draft = {
      ...saved,
      openrouter: { ...saved.openrouter, mode: "burn" as const },
    };
    expect(isProviderPacingDirty(saved, draft)).toBe(true);
    const html = renderToStaticMarkup(<ProviderPacingAndInstallPanel value={saved} draft={draft} />);
    expect(html).toContain('data-provider-id="openrouter"');
    expect(html).toContain("<legend>openrouter</legend>");
    expect(html.match(/Run as Script/g)).toHaveLength(providerIds.length);
    expect(html).toContain('<button type="button">Apply</button>');
  });
});

describe("provider setup scripts", () => {
  it.each([
    ["claude", "npm.cmd install -g @anthropic-ai/claude-code", "npm install -g @anthropic-ai/claude-code"],
    ["codex", "npm.cmd install -g @openai/codex", "npm install -g @openai/codex"],
    ["gemini", "npm.cmd install -g @google/gemini-cli", "npm install -g @google/gemini-cli"],
    ["bonsai", "python bonsai_mcp_server.py", "python3 bonsai_mcp_server.py"],
    ["ollama", "winget install --id Ollama.Ollama --exact", "brew install ollama"],
  ] as const)("builds both scripts for %s", (id, windowsCommand, unixCommand) => {
    const windows = buildProviderInstallScript(id, "windows");
    expect(windows).toMatchObject({ filename: `${id}-setup.ps1`, command: windowsCommand });
    expect(windows.lines).toContain(windows.command);
    expect(windows.lines.join("\n")).toContain(
      `powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\\${windows.filename}`,
    );
    expect(windows.lines[windows.lines.length - 1]).toBe("exit $LASTEXITCODE");

    const unix = buildProviderInstallScript(id, "unix");
    expect(unix).toMatchObject({ filename: `${id}-setup.sh`, command: unixCommand });
    expect(unix.lines[0]).toBe("#!/bin/sh");
    expect(unix.lines).toContain(`exec ${unix.command}`);
  });

  it.each(["windows", "unix"] as const)("renders every %s script line in an ordered list", (platform) => {
    const script = buildProviderInstallScript("codex", platform);
    const html = renderToStaticMarkup(<ProviderInstallPreview providerId="codex" platform={platform} />);
    expect(html).toContain(`aria-label="${script.filename}"`);
    expect(html.match(/<li>/g)).toHaveLength(script.lines.length);
    expect(html).toContain(script.command);
    expect(html).toContain("Download Script");
  });
});
