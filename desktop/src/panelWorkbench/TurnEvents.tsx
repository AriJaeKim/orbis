import { useCallback, useState } from "react";
import { V1_CLIENT } from "../generated/v1-client";
import { LiveFeed } from "./LiveFeed";
import { count, object, text } from "./panelFeedModels";
import { apiJson } from "./panelFeeds";

const states = new Map([
  ["settled", "Settled"], ["waiting_for_dependencies", "Waiting for dependencies"],
  ["waiting_for_input", "Waiting for input"],
]);

export function settlement(data: Record<string, unknown>, thread: string) {
  const state = states.get(String(data.state));
  if (!state || data.thread_id !== thread || !Array.isArray(data.dependencies)
    || !Array.isArray(data.waiting_runtime_requests) || typeof data.truncated !== "boolean") {
    throw new Error("Invalid settlement");
  }
  const open = data.dependencies.filter(dep => {
    const status = object(dep).status;
    if (typeof status !== "string" || !["pending", "delivered", "consumed", "cancelled", "lost"].includes(status)) {
      throw new Error("Invalid dependency");
    }
    return status === "pending" || status === "delivered";
  });
  return [state, open.length + (data.truncated ? "+ open dependencies (truncated)" : " open dependencies"),
    data.waiting_runtime_requests.length + " waiting requests"].join(" · ");
}

async function page(thread: string, after: number) {
  // The daemon accepts literal colons in thread IDs, not percent escapes.
  if (!/^[A-Za-z0-9_.:-]{0,128}$/.test(thread)) throw new Error("Invalid thread");
  const query = "?after_seq=" + after + "&limit=100" + (thread ? "&thread_id=" + thread : "");
  const data = await V1_CLIENT.getTurnsEvents((method, path) => apiJson(method, path + query));
  const next = count(data.next_after_seq);
  if (!Array.isArray(data.events) || next === null || next < after || typeof data.has_more !== "boolean"
    || (data.has_more && next === after)) throw new Error("Invalid page");
  let previous = after;
  const rows = data.events.map(raw => {
    const event = object(raw), seq = count(event.seq), kind = text(event.kind), payload = object(event.payload);
    if (seq === null || seq <= previous || seq > next || !kind || (thread && event.thread_id !== thread)) {
      throw new Error("Invalid event");
    }
    previous = seq;
    const details = [event.created_at, event.thread_id, event.prompt_id, payload.provider, payload.reason, payload.error]
      .map(text).filter(Boolean).join(" · ");
    return { seq, kind, details };
  });
  return { rows, next, more: data.has_more };
}

export default function TurnEvents() {
  const [{ thread, cursors }, setScope] = useState({ thread: "", cursors: [0] });
  const load = useCallback(() => page(thread, cursors[cursors.length - 1]), [thread, cursors]);
  const inspect = useCallback(async () => settlement(await V1_CLIENT.getTurnsSettlement(
    (method, path) => apiJson(method, path + "?thread_id=" + thread)), thread), [thread]);
  return <section className="monitor-panel">
    <form onSubmit={event => {
      event.preventDefault();
      setScope({ thread: String(new FormData(event.currentTarget).get("thread")).trim(), cursors: [0] });
    }}>
      <label>Thread ID<input name="thread" placeholder="All threads" maxLength={128} pattern="[A-Za-z0-9_.:\-]*" /></label>
      <button>Apply filter</button>
    </form>
    {thread && <LiveFeed key={"status" + thread + "/" + cursors.length} source="Settlement" load={inspect}
      render={value => value && <p><strong>{thread}</strong> · {value}</p>} />}
    <LiveFeed key={thread + "/" + cursors.length} source="Turn events" load={load} render={data => data && <>
      <p>Page {cursors.length} · {data.rows.length ? "Through sequence " + data.next : "No events"}</p>
      <ol>{data.rows.map(row => <li key={row.seq}><strong>#{row.seq} {row.kind}</strong> {row.details}</li>)}</ol>
      <button disabled={cursors.length === 1} onClick={() => setScope({ thread, cursors: cursors.slice(0, -1) })}>Previous</button>
      <button disabled={!data.more} onClick={() => setScope({ thread, cursors: [...cursors, data.next] })}>Next 100</button>
    </>} />
  </section>;
}
