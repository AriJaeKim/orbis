// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, expect, it, vi } from "vitest";
import type { DoctorResponse } from "../../generated/v1-contract";
import { V1_ROUTES } from "../../generated/v1-client";
import { projectToDaemon } from "../../daemonPersistence";
import { CheckComputerCard, FirstProjectCard } from "./ReadinessCards";
import { firstProjectPayload, gib, readinessRows } from "./readinessModel";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const GIB = 1024 ** 3;
const DOCTOR: DoctorResponse = {
  schema_version: 1,
  os: "windows",
  daemon: { status: "connected", version: "0.4.0", environment: "dev", snapshot: "ready" },
  provider_clis: [
    { id: "claude", label: "Claude Code", status: "found" },
    { id: "codex", label: "Codex", status: "missing" },
    { id: "gemini", label: "Gemini", status: "unknown" },
  ],
  memory: { status: "ok", level: "ok", total_bytes: 32 * GIB, available_bytes: 8 * GIB, used_percent: 75 },
  disk: { status: "unknown", level: "unknown", total_bytes: null, available_bytes: null, used_percent: null },
  audit_chain: { estop: "verified", operator: "absent" },
};

let root: Root | null = null;
let host: HTMLDivElement | null = null;
afterEach(() => {
  act(() => root?.unmount());
  host?.remove();
  root = null;
  host = null;
});

async function mount(node: React.ReactNode) {
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
  await act(async () => { root!.render(node); });
  return host;
}

const value = (rows: ReturnType<typeof readinessRows>, id: string) => rows.find((row) => row.id === id)?.value;

it("reads the doctor route from the generated contract", () => {
  expect(V1_ROUTES.getDoctor).toMatch(/doctor$/);
});

it("reports what the daemon did not say as unknown, never zero", () => {
  const rows = readinessRows(DOCTOR, "connected");
  expect(value(rows, "daemon")).toBe("connected · v0.4.0");
  expect(value(rows, "cli-claude")).toBe("installed");
  expect(value(rows, "cli-codex")).toBe("not installed");
  expect(value(rows, "cli-gemini")).toBe("unknown");
  expect(value(rows, "memory")).toBe("ok · 8.0 GB free of 32.0 GB");
  expect(value(rows, "disk")).toBe("unknown");
  expect(gib(null)).toBe("unknown");
  for (const reach of ["locked", "unreachable"] as const) {
    const blind = readinessRows(DOCTOR, reach);
    for (const id of ["cli-claude", "cli-codex", "cli-gemini", "memory", "disk"]) expect(value(blind, id)).toBe("unknown");
  }
  expect(value(readinessRows(null, "unreachable"), "daemon")).toBe("not reachable");
  expect(value(readinessRows(null, "locked"), "daemon")).toMatch(/^connected · sign in/);
});

it("Check this computer shows the doctor rows and re-checks on demand", async () => {
  const load = vi.fn(async () => ({ reach: "connected" as const, doctor: DOCTOR }));
  const el = await mount(<CheckComputerCard load={load} />);
  expect(el.textContent).toContain("Check this computer");
  expect(el.querySelector('[data-check="cli-codex"]')?.textContent).toContain("not installed");
  expect(el.querySelector('[data-check="disk"]')?.textContent).toContain("unknown");
  await act(async () => { el.querySelector("button")!.click(); });
  expect(load).toHaveBeenCalledTimes(2);
});

it("Pick a project folder & start sends the picked folder and shows a save error", async () => {
  const onStart = vi.fn(async () => "Project was not saved: daemon said no" as string | null);
  const el = await mount(<FirstProjectCard onStart={onStart} loadRoots={async () => ["C:/code/shop", "C:/code/blog"]} />);
  expect(el.textContent).toContain("Pick a project folder & start");
  const select = el.querySelector("select")!;
  expect(select.value).toBe("C:/code/shop");
  await act(async () => {
    select.value = "C:/code/blog";
    select.dispatchEvent(new Event("change", { bubbles: true }));
  });
  await act(async () => { (el.querySelector("button.primary") as HTMLButtonElement).click(); });
  expect(onStart).toHaveBeenCalledWith("C:/code/blog");
  expect(el.querySelector('[role="status"]')?.textContent).toBe("Project was not saved: daemon said no");
});

it("the first project carries its folder to the daemon", () => {
  const project = firstProjectPayload("C:\\code\\blog", "proj-1");
  expect(project.name).toBe("blog");
  expect(projectToDaemon(project)).toMatchObject({ id: "proj-1", name: "blog", workspace: "C:\\code\\blog" });
  expect(projectToDaemon(firstProjectPayload("", "proj-2"))).not.toHaveProperty("workspace");
  expect(firstProjectPayload("", "proj-2").name).toBe("My first project");
});
