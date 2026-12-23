import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({ browser: false, invoke: vi.fn(), fetchJson: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: mocks.invoke }));
vi.mock("../../browserDaemonTransport", async (original) => ({
  ...await original<typeof import("../../browserDaemonTransport")>(),
  browserDaemonFetchJson: mocks.fetchJson,
  shouldUseBrowserDaemonTransport: () => mocks.browser,
}));
vi.mock("../../daemonThreads", () => ({
  listDaemonThreadSummaries: async () => ({ threads: [], has_more: false, next_cursor: null }),
}));
vi.mock("../context-lifecycle/lifecycleClient", () => ({
  defaultLifecycleClient: {
    getProfile: async () => ({ thread_key: "orbis:main-console", bindings: { ml_claude_excluded: false } }),
  },
}));

import { V1_ROUTES } from "../../generated/v1-client";
import { defaultMailboxClient } from "./mailboxClient";
import { parseMailboxDirectorySources } from "./mailboxIsolation";

const DIRECTORY = V1_ROUTES.getDelegates + "?limit=200";

/** A daemon that holds `count` runs and pages them, 100 at a time unless asked. */
function daemon(count: number, limit = 100) {
  const delegates = Array.from({ length: Math.min(count, limit) }, (_, i) => ({ id: "d" + i, provider: "codex", model: "m" }));
  const more = count > limit;
  return { delegates, total: count, has_more: more, next_cursor: more ? "aa" : null };
}

async function verified() {
  const sources = await defaultMailboxClient.loadDirectorySources();
  return parseMailboxDirectorySources(sources, "", "").verified;
}

describe.each([["Tauri IPC", false], ["browser transport", true]])("delegate directory over %s", (_, browser) => {
  let reply: (limit?: number) => unknown;

  beforeEach(() => {
    mocks.browser = browser;
    mocks.invoke.mockImplementation(async (command: string, args?: { limit?: number }) => {
      if (command === "daemon_list_delegate_directory") return reply(args?.limit);
      if (command === "daemon_list_t3_threads") return { threads: [], next_offset: null };
      return {};
    });
    mocks.fetchJson.mockImplementation(async ({ path }: { path: string }) => {
      if (path === DIRECTORY) return reply(200);
      if (path === V1_ROUTES.getIntegrationsT3Threads) return { threads: [], next_offset: null };
      return {};
    });
  });
  afterEach(() => { vi.clearAllMocks(); });

  it("reads 200 rows, so 101 to 200 delegates are a complete directory", async () => {
    reply = limit => daemon(150, limit);
    const sources = await defaultMailboxClient.loadDirectorySources();
    expect(sources.delegatesRes?.delegates).toHaveLength(150);
    expect(await verified()).toBe(true);
  });

  it("fails closed when the daemon has more delegates than it returned", async () => {
    reply = limit => daemon(201, limit);
    const sources = await defaultMailboxClient.loadDirectorySources();
    expect(sources.delegatesRes).toMatchObject({ has_more: true, next_cursor: "aa" });
    expect(await verified()).toBe(false);
    // A page cut at 100 rows is below the cap, so only the paging fields reveal it.
    reply = () => daemon(101);
    expect(await verified()).toBe(false);
  });

  it("fails closed when the directory cannot be read", async () => {
    reply = () => { throw new Error("offline"); };
    expect(await verified()).toBe(false);
    reply = () => null;
    expect(await verified()).toBe(false);
  });
});
