import { describe, expect, it, vi } from "vitest";
import { mergeTail, T3ThreadReader, type FetchT3Page, type T3ThreadPage, type T3ThreadView } from "./t3ThreadReader";

const page = (ids: string[], before: string | null = null): T3ThreadPage => ({
  messages: ids.map((id) => ({ message_id: id, role: "assistant", content: `text ${id}`, truncated: false })),
  next_before_id: before,
});
const ids = (view: T3ThreadView | undefined) => view?.page?.messages.map((message) => message.message_id);

function deferred() {
  const requests: { id: string; before: string | null; signal: AbortSignal; resolve: (page: T3ThreadPage) => void; reject: (error: Error) => void }[] = [];
  const fetchPage: FetchT3Page = (id, before, signal) =>
    new Promise((resolve, reject) => requests.push({ id, before, signal, resolve, reject }));
  return { requests, fetchPage };
}

describe("T3ThreadReader", () => {
  it("shows a thread seen before at once and then refreshes it", async () => {
    const { requests, fetchPage } = deferred();
    const reader = new T3ThreadReader(fetchPage);
    const views: T3ThreadView[] = [];
    const show = (view: T3ThreadView) => views.push(view);
    const first = reader.open("a", show);
    expect(views[views.length - 1]).toEqual({ id: "a", page: null, loading: true, failed: false });
    requests[0].resolve(page(["a1"]));
    await first;
    const other = reader.open("b", show);
    requests[1].resolve(page(["b1"]));
    await other;

    const again = reader.open("a", show);
    expect(views[views.length - 1]?.loading).toBe(true);
    expect(ids(views[views.length - 1])).toEqual(["a1"]);
    requests[2].resolve(page(["a1", "a2"]));
    await again;
    expect(ids(views[views.length - 1])).toEqual(["a1", "a2"]);
  });

  it("cancels the read in progress and ignores its late answer or failure", async () => {
    const { requests, fetchPage } = deferred();
    const reader = new T3ThreadReader(fetchPage);
    const views: T3ThreadView[] = [];
    const show = (view: T3ThreadView) => views.push(view);
    const a = reader.open("a", show);
    const b = reader.open("b", show);
    const c = reader.open("c", show);
    expect(requests.map((request) => request.signal.aborted)).toEqual([true, true, false]);
    requests[2].resolve(page(["c1"]));
    await c;
    const count = views.length;
    requests[0].resolve(page(["a1"]));
    requests[1].reject(new Error("late"));
    await Promise.all([a, b]);
    expect(views).toHaveLength(count);
    expect(views[views.length - 1]?.id).toBe("c");
    // The ignored answer was not stored either.
    void reader.open("a", show);
    expect(views[views.length - 1]?.page).toBeNull();
  });

  it("ignores an older answer for the same thread", async () => {
    const { requests, fetchPage } = deferred();
    const reader = new T3ThreadReader(fetchPage);
    const show = vi.fn();
    const old = reader.open("a", show);
    const latest = reader.open("a", show);
    requests[1].resolve(page(["a1", "a2"]));
    await latest;
    requests[0].resolve(page(["a1"]));
    await old;
    expect(ids(show.mock.lastCall?.[0])).toEqual(["a1", "a2"]);
  });

  it("loads earlier pages and keeps them after a refresh", async () => {
    const { requests, fetchPage } = deferred();
    const reader = new T3ThreadReader(fetchPage);
    const show = vi.fn();
    const open = reader.open("a", show);
    requests[0].resolve(page(["3", "4"], "3"));
    await open;
    const earlier = reader.loadEarlier("a", show);
    expect(requests[1].before).toBe("3");
    requests[1].resolve(page(["1", "2"]));
    await earlier;
    expect(ids(show.mock.lastCall?.[0])).toEqual(["1", "2", "3", "4"]);
    await reader.loadEarlier("a", show);
    expect(requests).toHaveLength(2);
    const refresh = reader.open("a", show);
    requests[2].resolve(page(["4", "5"], "4"));
    await refresh;
    expect(show.mock.lastCall?.[0].page).toEqual(page(["1", "2", "3", "4", "5"]));
  });

  it("keeps loaded messages when a refresh fails and forgets the least recent thread", async () => {
    let offline = false;
    const reader = new T3ThreadReader(async (id) => {
      if (offline) throw new Error("offline");
      return page([`${id}1`]);
    }, 2);
    const show = vi.fn();
    for (const id of ["a", "b", "c"]) await reader.open(id, show);
    offline = true;
    await reader.open("b", show);
    expect(show.mock.lastCall?.[0]).toEqual({ id: "b", page: page(["b1"]), loading: false, failed: true });
    await reader.open("a", show);
    expect(show.mock.lastCall?.[0]).toEqual({ id: "a", page: null, loading: false, failed: true });
  });

  it("does not join pages that may have a gap between them", () => {
    expect(mergeTail(page(["1", "2"]), page(["8", "9"], "8"))).toEqual(page(["8", "9"], "8"));
    expect(mergeTail(page(["1", "2"], "1"), page(["1", "2", "3"]))).toEqual(page(["1", "2", "3"], "1"));
  });
});
