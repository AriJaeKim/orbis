import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { V1_ROUTES } from "./generated/v1-client";
import type { ShellError } from "./types";

const tauriMocks = vi.hoisted(() => ({
  isTauri: vi.fn<() => boolean>(() => false),
  invoke: vi.fn<(cmd: string, args?: unknown) => Promise<unknown>>(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: tauriMocks.isTauri,
  invoke: tauriMocks.invoke,
}));

import { OFFLINE } from "./api";
import { CheckResult, UpdatesView, type UpdatesViewProps } from "./UpdatesPanel";
import {
  classifySource,
  daemonUpdater,
  DEFAULT_AIRGAP,
  DEFAULT_CHANNEL,
  demoUpdateCheck,
  demoUpdateStatus,
  loadUpdateStatus,
  MAX_SOURCE_CHARS,
  REASON_TEXT,
  refusedCheck,
  ROLLBACK_COMMAND,
  runUpdateCheck,
  type StatusState,
  UPDATE_COMMAND,
  type UpdateCheck,
  type UpdateStatus,
  VERDICT_LABEL,
} from "./updatesApi";

const LIVE_STATUS: UpdateStatus = {
  demo: false,
  installed: "0.2.0",
  key_fingerprint: "0123456789abcdef",
  network_checks: false,
  last_check: "2026-12-01T00:00:00Z",
  last_status: "up-to-date",
  backups: [{ name: "0.1.0-20261201-120000", from_version: "0.1.0" }],
  rollback_available: true,
  rollback_target: "0.1.0",
  rollback_command: ROLLBACK_COMMAND,
};

const SHA = "c".repeat(64);
const LIVE_CHECK: UpdateCheck = {
  ...refusedCheck("update_available", "stable", true),
  signature_verified: true,
  installed: "0.2.0",
  latest: "0.3.0",
  min_supported: "0.1.0",
  channel: "stable",
  required: true,
  rollback_sha: "0123456789abcdef0123456789abcdef01234567",
  artifact: { kind: "full", file: "claude-usage-watch-0.3.0.zip", sha256: SHA, size: 2048 },
  published: "2026-12-02",
  notes_summary: "Live notes.",
  update_command: UPDATE_COMMAND,
};

const LIVE_ERROR: ShellError = { code: "command_failed", message: "The Fleet Watch command failed." };
const WIN_PATH = "C:\\releases\\manifest.json";

beforeEach(() => {
  tauriMocks.isTauri.mockReset().mockReturnValue(false);
  tauriMocks.invoke.mockReset();
});

describe("classifySource", () => {
  it("refuses URLs in both modes with mode-specific reasons", () => {
    for (const url of ["https://example.invalid/m.json", "http://" + "10.0.0.1/m.json", "file:///C:/m.json", "file:C:/m.json"]) {
      expect(classifySource(url, true)).toBe("url_refused_airgap");
      expect(classifySource(url, false)).toBe("url_not_supported");
    }
  });

  it("always refuses UNC shares", () => {
    for (const unc of ["\\\\server\\share\\m.json", "//server/share/m.json", "\\/server/m.json"]) {
      expect(classifySource(unc, true)).toBe("unc_refused_airgap");
      expect(classifySource(unc, false)).toBe("unc_refused_airgap");
    }
    expect(REASON_TEXT.unc_refused_airgap).not.toMatch(/airgap/i);
  });

  it("always refuses device and verbatim paths", () => {
    for (const p of ["\\\\?\\C:\\m.json", "\\\\.\\pipe\\m.json", "//?/C:/m.json", "\\\\?\\UNC\\s\\m.json"]) {
      expect(classifySource(p, true)).toBe("device_path_refused");
      expect(classifySource(p, false)).toBe("device_path_refused");
    }
  });

  it("refuses empty, oversized, control-character, relative and non-json input", () => {
    expect(classifySource("", true)).toBe("path_invalid");
    expect(classifySource("   ", true)).toBe("path_invalid");
    expect(classifySource("C:\\a\u0000.json", true)).toBe("path_invalid");
    expect(classifySource(`C:\\${"a".repeat(MAX_SOURCE_CHARS)}.json`, true)).toBe("path_invalid");
    expect(classifySource("manifest.json", true)).toBe("path_not_absolute");
    expect(classifySource("C:manifest.json", true)).toBe("path_not_absolute");
    expect(classifySource("C:\\releases\\m.zip", true)).toBe("not_json_file");
  });

  it("accepts local absolute json paths, trimmed and case-insensitive", () => {
    expect(classifySource(WIN_PATH, true)).toBeNull();
    expect(classifySource("  D:/rel/MANIFEST.JSON ", true)).toBeNull();
    expect(classifySource("/opt/releases/manifest.json", true)).toBeNull();
  });
});

describe("runUpdateCheck", () => {
  it("never invokes Rust for refused input", async () => {
    tauriMocks.isTauri.mockReturnValue(true);
    const r = await runUpdateCheck("https://example.invalid/m.json", "stable", true, false);
    expect(r.check?.verdict).toBe("refused");
    expect(r.check?.reason).toBe("url_refused_airgap");
    expect(r.check?.demo).toBe(false);
    const c = await runUpdateCheck(WIN_PATH, "nightly", true, false);
    expect(c.check?.reason).toBe("channel_invalid");
    expect(c.check?.selected_channel).toBe(DEFAULT_CHANNEL);
    expect(tauriMocks.invoke).not.toHaveBeenCalled();
  });

  it("passes the trimmed path, channel and airgap flag to the Rust command", async () => {
    tauriMocks.isTauri.mockReturnValue(true);
    tauriMocks.invoke.mockResolvedValue(LIVE_CHECK);
    const r = await runUpdateCheck(`  ${WIN_PATH} `, "beta", false, false);
    expect(tauriMocks.invoke).toHaveBeenCalledWith("check_update_manifest", { path: WIN_PATH, channel: "beta", airgap: false });
    expect(r).toEqual({ check: LIVE_CHECK, error: null, errorCode: null });
  });

  it("uses deterministic demo data only outside Tauri", async () => {
    const r = await runUpdateCheck(WIN_PATH, "beta", true, true);
    expect(r.check).toEqual(demoUpdateCheck("beta", true));
    expect(r.check?.demo).toBe(true);
    expect(demoUpdateCheck("beta", true)).toEqual(demoUpdateCheck("beta", true));
    expect(tauriMocks.invoke).not.toHaveBeenCalled();
  });

  it("never falls back to demo on a real Tauri error", async () => {
    tauriMocks.isTauri.mockReturnValue(true);
    tauriMocks.invoke.mockRejectedValue(LIVE_ERROR);
    const r = await runUpdateCheck(WIN_PATH, "stable", true, false);
    expect(r).toEqual({ check: null, error: LIVE_ERROR.message, errorCode: "command_failed" });
    // Even an "offline"-coded rejection inside the live window is an error, not demo data.
    tauriMocks.invoke.mockRejectedValue(OFFLINE);
    const o = await runUpdateCheck(WIN_PATH, "stable", true, false);
    expect(o.check).toBeNull();
    expect(o.error).toBe(OFFLINE.message);
  });
});

describe("loadUpdateStatus", () => {
  it("loads live status", async () => {
    tauriMocks.isTauri.mockReturnValue(true);
    tauriMocks.invoke.mockResolvedValue(LIVE_STATUS);
    expect(await loadUpdateStatus(null, false)).toEqual({ data: LIVE_STATUS, offline: null, error: null, errorCode: null });
    expect(tauriMocks.invoke).toHaveBeenCalledWith("get_update_status");
  });

  it("shows demo status only offline", async () => {
    const s = await loadUpdateStatus(null, true);
    expect(s.data).toEqual(demoUpdateStatus());
    expect(s.data?.demo).toBe(true);
    expect(s.offline).toBe(OFFLINE.message);
  });

  it("keeps the last live status on a live error and never substitutes demo", async () => {
    tauriMocks.isTauri.mockReturnValue(true);
    tauriMocks.invoke.mockRejectedValue(LIVE_ERROR);
    const previous: StatusState = { data: LIVE_STATUS, offline: null, error: null, errorCode: null };
    expect(await loadUpdateStatus(previous, false)).toEqual({
      data: LIVE_STATUS, offline: null, error: LIVE_ERROR.message, errorCode: "command_failed",
    });
    const fresh = await loadUpdateStatus(null, false);
    expect(fresh.data).toBeNull();
    const fromDemo = await loadUpdateStatus({ data: demoUpdateStatus(), offline: "x", error: null, errorCode: null }, false);
    expect(fromDemo.data).toBeNull();
  });
});

function view(overrides: Partial<UpdatesViewProps> = {}): string {
  return renderToStaticMarkup(
    <UpdatesView
      status={{ data: LIVE_STATUS, offline: null, error: null, errorCode: null }}
      path=""
      channel={DEFAULT_CHANNEL}
      airgap={DEFAULT_AIRGAP}
      checking={false}
      result={null}
      {...overrides}
    />,
  );
}

describe("Daemon auto-updater", () => {
  it("keeps managed checks disabled after restore and rejects contradictory state", async () => {
    tauriMocks.isTauri.mockReturnValue(true);
    const disabled = { enabled: false, removed: false };
    tauriMocks.invoke.mockResolvedValueOnce(disabled)
      .mockResolvedValueOnce({ ...disabled, ok: true })
      .mockResolvedValueOnce({ enabled: true, removed: true });
    expect(await daemonUpdater()).toMatchObject(disabled);
    expect(await daemonUpdater("restore")).toMatchObject(disabled);
    await expect(daemonUpdater()).rejects.toThrow();
  });

  it("uses empty action bodies and displays only acknowledged rollback state", async () => {
    tauriMocks.isTauri.mockReturnValue(true);
    const state = { enabled: true, removed: false, rollback_sha: "abc123", rollback_binary_sha256: "digest" };
    tauriMocks.invoke.mockResolvedValueOnce(state)
      .mockResolvedValueOnce({ ...state, ok: true, enabled: false, removed: true, cleared_schedules: 2 })
      .mockResolvedValueOnce({ ...state, ok: true });
    expect(await daemonUpdater()).toMatchObject({ removed: false, rollbackSha: "abc123", binarySha: "digest" });
    expect(await daemonUpdater("remove")).toMatchObject({ removed: true, cleared: 2 });
    expect(await daemonUpdater("restore")).toMatchObject({ removed: false });
    for (const route of [V1_ROUTES.postUpdaterRemove, V1_ROUTES.postUpdaterRestore]) {
      expect(tauriMocks.invoke).toHaveBeenCalledWith("daemon_panel_request", {
        request: { method: "POST", route, body: {} },
      });
    }
    tauriMocks.invoke.mockResolvedValueOnce({ ...state, ok: true });
    await expect(daemonUpdater("remove")).rejects.toThrow();
  });
});

describe("UpdatesView", () => {
  it("defaults to the stable channel with airgap mode on", () => {
    expect(DEFAULT_CHANNEL).toBe("stable");
    expect(DEFAULT_AIRGAP).toBe(true);
    const html = view();
    expect(html).toMatch(/<option value="stable" selected="">stable<\/option>/);
    expect(html).toMatch(/type="checkbox" aria-label="Airgap mode" checked=""/);
    expect(html).toContain("Check Update");
  });

  it("shows installed version, key fingerprint and rollback status without running anything", () => {
    const html = view();
    expect(html).toContain("0.2.0");
    expect(html).toContain("0123456789abcdef…");
    expect(html).toContain("Available");
    expect(html).toContain("0.1.0-20261201-120000");
    expect(html).toContain(ROLLBACK_COMMAND);
    expect(html).toContain("manual rollback");
    expect(html).toContain("Daemon auto-updater");
  });

  it("marks demo status and live load errors", () => {
    expect(view({ status: { data: demoUpdateStatus(), offline: "Not running", error: null, errorCode: null } })).toContain("Demo data.");
    const err = view({ status: { data: null, offline: null, error: "boom", errorCode: "timeout" } });
    expect(err).toContain("Could not load update status.");
    expect(err).not.toContain("Demo");
  });

  it("renders a live update verdict with every manifest field", () => {
    const html = view({ result: { check: LIVE_CHECK, error: null, errorCode: null } });
    expect(html).toContain(VERDICT_LABEL.update);
    expect(html).toContain("Required");
    expect(html).toContain("Signature verified");
    expect(html).toContain("0.3.0");
    expect(html).toContain(SHA);
    expect(html).toContain("0123456789abcdef0123456789abcdef01234567");
    expect(html).toContain("claude-usage-watch-0.3.0.zip");
    expect(html).toContain("Live notes.");
    expect(html).toContain("Nothing was downloaded or installed");
    expect(html).toContain(UPDATE_COMMAND);
    expect(html).not.toContain(">Demo<");
  });

  it("renders stay, warn and refused verdicts without manifest details or commands", () => {
    const stay = renderToStaticMarkup(<CheckResult check={{ ...LIVE_CHECK, ...refusedCheck("downgrade_refused", "stable", true), signature_verified: true }} />);
    expect(stay).toContain(VERDICT_LABEL.stay);
    expect(stay).toContain(REASON_TEXT.downgrade_refused);
    expect(stay).not.toContain(UPDATE_COMMAND);
    const warn = renderToStaticMarkup(<CheckResult check={refusedCheck("signature_invalid", "stable", true)} />);
    expect(warn).toContain(VERDICT_LABEL.warn);
    expect(warn).toContain("Not verified");
    expect(warn).not.toContain("Artifact SHA-256");
    const refused = renderToStaticMarkup(<CheckResult check={refusedCheck("unc_refused_airgap", "stable", true)} />);
    expect(refused).toContain(VERDICT_LABEL.refused);
    expect(refused).toContain(REASON_TEXT.unc_refused_airgap);
  });

  it("shows a live check error with no verdict", () => {
    const html = view({ result: { check: null, error: "The Fleet Watch command failed.", errorCode: "command_failed" } });
    expect(html).toContain("Check failed.");
    expect(html).not.toContain("update-result");
  });

  it("labels demo verdicts", () => {
    expect(view({ result: { check: demoUpdateCheck("stable", true), error: null, errorCode: null } })).toContain(">Demo<");
  });
});
