// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, renderHook, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const tauriMocks = vi.hoisted(() => ({
  isTauri: vi.fn<() => boolean>(() => false),
  invoke: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({ isTauri: tauriMocks.isTauri, invoke: tauriMocks.invoke }));

import { AddProviderModal, type SavedProviderPayload } from "./components/add-provider";
import { NewProjectModal, type CreatedProjectPayload } from "./components/project-create";
import { usePersistedDaemonLists } from "./usePersistedDaemonLists";

const project: CreatedProjectPayload = { id: "proj-1", name: "Launch", goal: "", priority: "p2", orchestrator: "auto" };
const provider: SavedProviderPayload = {
  providerId: "my-lm", name: "My LM", category: "custom", hosts: ["https://lm.example.test/v1"], apiKeyEnvRef: "MY_LM_KEY",
  hasMaskedApiKey: false, defaultModel: "m-1", maxConcurrentSlots: 4, healthEndpoint: null, capabilityReport: null,
};
const describeProject = (p: CreatedProjectPayload) => `Created project "${p.name}".`;

beforeEach(() => {
  tauriMocks.isTauri.mockReturnValue(true);
  tauriMocks.invoke.mockReset();
});
afterEach(cleanup);

describe("dialogs wait for the daemon before closing", () => {
  it("keeps New Project open and shows the real error when the save is rejected", async () => {
    const onClose = vi.fn();
    const onCreate = vi.fn(() => Promise.resolve<string | null>("Project was not saved: A project with that id already exists."));
    render(<NewProjectModal open mode="new" onClose={onClose} onCreate={onCreate} />);
    fireEvent.change(screen.getByLabelText(/Project Name/i), { target: { value: "Launch" } });
    fireEvent.click(screen.getByTestId("create-project-submit"));
    expect((await screen.findByRole("alert")).textContent).toContain("A project with that id already exists.");
    expect(onClose).not.toHaveBeenCalled();
    expect((screen.getByTestId("create-project-submit") as HTMLButtonElement).disabled).toBe(false);
  });

  it("closes New Project once the daemon confirms, and still closes at once for a synchronous handler", async () => {
    const onClose = vi.fn();
    const { rerender } = render(<NewProjectModal open mode="new" onClose={onClose} onCreate={() => Promise.resolve(null)} />);
    fireEvent.change(screen.getByLabelText(/Project Name/i), { target: { value: "Launch" } });
    fireEvent.click(screen.getByTestId("create-project-submit"));
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));

    onClose.mockClear();
    rerender(<NewProjectModal open mode="new" onClose={onClose} onCreate={() => undefined} />);
    fireEvent.change(screen.getByLabelText(/Project Name/i), { target: { value: "Again" } });
    fireEvent.click(screen.getByTestId("create-project-submit"));
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("keeps Add Provider open and shows the daemon rejection", async () => {
    const onClose = vi.fn();
    const onSave = vi.fn(() => Promise.resolve<string | null>("Provider was not saved: raw secrets are not accepted. (raw_secret_forbidden)"));
    render(<AddProviderModal open onClose={onClose} onSave={onSave} />);
    fireEvent.change(screen.getByLabelText("Provider Name"), { target: { value: "My LM" } });
    fireEvent.click(screen.getByRole("button", { name: "Save Provider" }));
    expect((await screen.findByTestId("add-provider-save-error")).textContent).toContain("raw_secret_forbidden");
    expect(onSave).toHaveBeenCalledTimes(1);
    expect(onClose).not.toHaveBeenCalled();
  });
});

describe("usePersistedDaemonLists", () => {
  it.each(["success", "error"])("preserves confirmed saves and notices across late rehydration (%s)", async (status) => {
    let release!: () => void;
    const gate = new Promise<void>((resolve) => { release = resolve; });
    tauriMocks.invoke.mockImplementation(async (command: string) => {
      if (command === "daemon_save_project") return { project: { ...project, priority: 2 } };
      if (command === "daemon_save_custom_provider") {
        return { provider: { id: provider.providerId, display_name: provider.name, base_url: provider.hosts[0] } };
      }
      await gate;
      if (status === "error") throw { code: "unreachable", message: "stale error" };
      if (command === "daemon_list_projects") return {
        projects: [{ id: project.id, name: "Old" }, { id: "another", name: "Other" }],
      };
      return { providers: [{ id: "another", display_name: "Other", base_url: "https://other.example.test" }] };
    });
    const { result } = renderHook(() => usePersistedDaemonLists(describeProject));
    const loading = result.current.rehydrate();
    await act(async () => {
      expect(await result.current.createProject(project)).toBeNull();
      expect(await result.current.saveProvider(provider)).toBeNull();
    });
    await act(async () => { release(); await loading; });
    const others = status === "success" ? ["Other"] : [];
    expect(result.current.createdProjects.map((p) => p.name)).toEqual([project.name, ...others]);
    expect(result.current.savedProviders.map((p) => p.name)).toEqual([...others, provider.name]);
    expect(result.current.projectNotice).toBe(describeProject(project));
    expect(result.current.savedProviderNotice).toContain('Saved provider "My LM"');
  });

  it("lets a newer reload replace the list and ignores an older reload's errors", async () => {
    let reject!: (reason: Error) => void;
    const stale = new Promise<never>((_, fail) => { reject = fail; });
    tauriMocks.invoke.mockReturnValueOnce(stale).mockReturnValueOnce(stale)
      .mockResolvedValueOnce({ projects: [project] }).mockResolvedValueOnce({ providers: [] });
    const { result } = renderHook(() => usePersistedDaemonLists(describeProject));
    const first = result.current.rehydrate();
    await act(async () => { await result.current.rehydrate(); });
    await act(async () => { reject(new Error("stale")); await first; });
    expect(result.current.createdProjects.map((p) => p.id)).toEqual([project.id]);
    expect(result.current.projectNotice).toBeNull();
    expect(result.current.savedProviderNotice).toBeNull();
  });

  it("adds a project to the list only after the daemon saved it", async () => {
    tauriMocks.invoke.mockResolvedValueOnce({ project: { id: "proj-1", name: "Launch", priority: 2 } });
    const { result } = renderHook(() => usePersistedDaemonLists(describeProject));
    let outcome: string | null | undefined;
    await act(async () => { outcome = await result.current.createProject(project); });
    expect(outcome).toBeNull();
    expect(result.current.createdProjects.map((p) => p.id)).toEqual(["proj-1"]);
    expect(result.current.projectNotice).toBe('Created project "Launch".');
  });

  it("reports a rejected project save and leaves the list and notice untouched", async () => {
    tauriMocks.invoke.mockRejectedValueOnce({ code: "daemon_rejected", daemon_code: "workspace_denied", message: "That workspace is not allowed." });
    const { result } = renderHook(() => usePersistedDaemonLists(describeProject));
    let outcome: string | null | undefined;
    await act(async () => { outcome = await result.current.createProject(project); });
    expect(outcome).toBe("Project was not saved: That workspace is not allowed. (workspace_denied)");
    expect(result.current.createdProjects).toEqual([]);
    expect(result.current.projectNotice).toBeNull();
  });

  it("reports a rejected provider save without recording a saved provider", async () => {
    tauriMocks.invoke.mockRejectedValueOnce({ code: "daemon_rejected", daemon_code: "custom_provider_limit_reached", message: "Too many custom providers." });
    const { result } = renderHook(() => usePersistedDaemonLists(describeProject));
    let outcome: string | null | undefined;
    await act(async () => { outcome = await result.current.saveProvider(provider); });
    expect(outcome).toBe("Provider was not saved: Too many custom providers. (custom_provider_limit_reached)");
    expect(result.current.savedProviders).toEqual([]);
    expect(result.current.savedProviderNotice).toBeNull();
  });

  it("rehydrates both lists from the daemon (a restart)", async () => {
    tauriMocks.invoke.mockImplementation((command: string) => {
      if (command === "daemon_list_projects") return Promise.resolve({ projects: [{ id: "proj-9", name: "Kept", priority: 4 }], roots: [] });
      if (command === "daemon_list_custom_providers") {
        return Promise.resolve({ providers: [{ id: "my-lm", display_name: "My LM", base_url: "https://lm.example.test/v1" }] });
      }
      return Promise.reject(new Error(`unexpected ${command}`));
    });
    const { result } = renderHook(() => usePersistedDaemonLists(describeProject));
    await act(async () => { await result.current.rehydrate(); });
    expect(result.current.createdProjects).toEqual([{ id: "proj-9", name: "Kept", goal: "", priority: "p4", orchestrator: "auto" }]);
    expect(result.current.savedProviders.map((p) => p.providerId)).toEqual(["my-lm"]);
  });

  it("shows a real load failure but stays quiet when there is no daemon at all", async () => {
    tauriMocks.invoke.mockRejectedValue({ code: "unreachable", message: "The Fleet Watch daemon did not answer." });
    const failing = renderHook(() => usePersistedDaemonLists(describeProject));
    await act(async () => { await failing.result.current.rehydrate(); });
    expect(failing.result.current.projectNotice).toBe("Could not load saved projects: The Fleet Watch daemon did not answer.");
    expect(failing.result.current.savedProviderNotice).toContain("Could not load saved providers");

    tauriMocks.isTauri.mockReturnValue(false);
    tauriMocks.invoke.mockClear();
    const offline = renderHook(() => usePersistedDaemonLists(describeProject));
    await act(async () => { await offline.result.current.rehydrate(); });
    expect(tauriMocks.invoke).not.toHaveBeenCalled();
    expect(offline.result.current.projectNotice).toBeNull();
  });

  it("keeps the offline demo session-local and labels it as not saved", () => {
    tauriMocks.isTauri.mockReturnValue(false);
    const { result } = renderHook(() => usePersistedDaemonLists(describeProject));
    let outcome: unknown;
    act(() => { outcome = result.current.createProject(project); });
    expect(outcome).toBeUndefined();
    expect(result.current.createdProjects).toHaveLength(1);
    expect(result.current.projectNotice).toContain("Demo only — not saved to the daemon.");
    act(() => { void result.current.saveProvider(provider); });
    expect(result.current.savedProviderNotice).toContain("demo only, not saved to the daemon");
    expect(tauriMocks.invoke).not.toHaveBeenCalled();
  });
});
