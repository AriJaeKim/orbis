import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import { ConnectorsView } from "./connectors/ConnectorsPanel";
import { connectorsReducer, createInitialState as connectorsState, stateIsDirty as connectorsDirty } from "./connectors/connectorsModel";
import { PreToolSettingsView } from "./pretool-settings/PreToolSettingsPanel";
import {
  createInitialState as rulesState, preToolSettingsReducer, stateIsDirty as rulesDirty,
} from "./pretool-settings/preToolSettingsModel";

/// The two settings panels show a host save's progress and result, and only a confirmed save moves the baseline.

const failed = { ok: false, message: "The daemon could not save. Changes are not saved." };

describe("connectors apply status", () => {
  const edited = connectorsReducer(connectorsState(), {
    type: "patch", id: "builtin-slack", patch: { credentialEnv: "FW_SLACK_ENV" },
  });
  const view = (saving: boolean, applyStatus: typeof failed | null) => renderToStaticMarkup(
    <ConnectorsView state={edited} dispatch={() => {}} samplePayload="" onSamplePayload={() => {}} onApply={() => {}}
      saving={saving} applyStatus={applyStatus} />,
  );

  it("shows saving, then a failed save as an error while the changes stay unsaved", () => {
    expect(view(true, null)).toContain("Saving…");
    const html = view(false, failed);
    expect(html).toContain(failed.message);
    expect(html).toContain("cn-bad");
    expect(connectorsDirty(edited)).toBe(true);
  });

  it("moves the baseline to exactly what the daemon confirmed", () => {
    const confirmed = edited.draft;
    const later = connectorsReducer(edited, { type: "patch", id: "builtin-slack", patch: { target: "#later" } });
    const saved = connectorsReducer(later, { type: "applied", connectors: confirmed });
    expect(connectorsDirty(saved)).toBe(true);
    expect(connectorsDirty(connectorsReducer(edited, { type: "applied", connectors: confirmed }))).toBe(false);
  });
});

describe("pre-tool rules apply status", () => {
  const edited = preToolSettingsReducer(rulesState(), { type: "patch", id: "secret-guard", patch: { enabled: false } });
  const view = (saving: boolean, applyStatus: typeof failed | null) => renderToStaticMarkup(
    <PreToolSettingsView state={edited} dispatch={() => {}} dryTool="Bash" dryInput="" onDryTool={() => {}}
      onDryInput={() => {}} onApply={() => {}} saving={saving} applyStatus={applyStatus} />,
  );

  it("shows saving, then a failed save as an error while the changes stay unsaved", () => {
    expect(view(true, null)).toContain("Saving…");
    const html = view(false, failed);
    expect(html).toContain(failed.message);
    expect(html).toContain("pt-bar-bad");
    expect(rulesDirty(edited)).toBe(true);
  });

  it("moves the baseline to exactly what the daemon confirmed", () => {
    const confirmed = edited.draft;
    const later = preToolSettingsReducer(edited, { type: "patch", id: "secret-guard", patch: { action: "warn" } });
    expect(rulesDirty(preToolSettingsReducer(later, { type: "applied", rules: confirmed }))).toBe(true);
    expect(rulesDirty(preToolSettingsReducer(edited, { type: "applied", rules: confirmed }))).toBe(false);
  });
});
