// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import { isChunkFailure, recoverFromChunkFailure, type RecoveryHost } from "./chunkLoadRecovery";

const page = (src: string) => `<script type="module" src="${src}"></script>`;

function host(overrides: Partial<RecoveryHost> = {}): RecoveryHost {
  const seen = new Map<string, string>();
  return {
    online: true,
    tauri: false,
    baseUrl: "http://127.0.0.1:1/ui/",
    storage: { getItem: key => seen.get(key) ?? null, setItem: (key, value) => void seen.set(key, value) },
    currentEntry: () => "http://127.0.0.1:1/ui/assets/index-a.js",
    fetchIndex: async () => page("./assets/index-b.js"),
    hasUnsentText: () => false,
    confirm: () => true,
    reload: vi.fn(),
    ...overrides,
  };
}

describe("chunk load recovery", () => {
  it("reloads at most once per new build", async () => {
    const h = host();
    expect(await recoverFromChunkFailure(h)).toBe(true);
    expect(await recoverFromChunkFailure(h)).toBe(false);
    expect(h.reload).toHaveBeenCalledTimes(1);
  });

  it("stays put when offline, under Tauri, off HTTP, unchanged, or declined", async () => {
    for (const h of [
      host({ online: false }),
      host({ tauri: true }),
      host({ baseUrl: "file:///app/" }),
      host({ fetchIndex: async () => page("./assets/index-a.js") }),
      host({ hasUnsentText: () => true, confirm: () => false }),
      host({ storage: { getItem: () => { throw new Error("blocked"); }, setItem: () => {} } }),
    ]) {
      expect(await recoverFromChunkFailure(h)).toBe(false);
      expect(h.reload).not.toHaveBeenCalled();
    }
  });

  it("asks only once per build after a declined reload", async () => {
    const confirm = vi.fn(() => false);
    const h = host({ hasUnsentText: () => true, confirm });
    expect(await recoverFromChunkFailure(h)).toBe(false);
    expect(await recoverFromChunkFailure(h)).toBe(false);
    expect(confirm).toHaveBeenCalledTimes(1);
    expect(h.reload).not.toHaveBeenCalled();
  });

  it("only treats asset import errors as chunk failures", () => {
    expect(isChunkFailure(new TypeError("Failed to fetch dynamically imported module: http://h/assets/x.js"))).toBe(true);
    expect(isChunkFailure(new TypeError("Importing a module script failed."))).toBe(true);
    expect(isChunkFailure(new Error("Failed to fetch"))).toBe(false);
  });
});
