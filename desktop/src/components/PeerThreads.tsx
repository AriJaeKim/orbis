import { memo, useEffect, useRef, useState } from "react";
import { V1_ROUTES } from "../generated/v1-client";
import { HostBadge } from "../HostBadge";
import { apiJson } from "../panelWorkbench/panelFeeds";
import type { ThreadFilter } from "../threadsWorkspaceModel";
import { useFleetActivity, type Activity, type Computer } from "./FleetThreads";

const route = V1_ROUTES.postPeers + "?scope=thread_proxy";
type Message = { role: "user" | "assistant"; content: string; truncated?: boolean };
type Selection = { host: Computer; row: Activity };

function Inspector({ host, row, online, close }: Selection & { online: boolean; close: () => void }) {
  const peer_id = host.peer_id ?? host.host_id;
  const { source, thread_id } = row;
  const [page, setPage] = useState<Message[] | null>();
  const [refresh, setRefresh] = useState(0);
  const [draft, setDraft] = useState("");
  const [sending, setSending] = useState(false);
  const [status, setStatus] = useState("");
  const attempt = useRef<{ message: string; client_request_id: string }>();

  // eslint-disable-next-line no-restricted-syntax -- Fetch history only while this specific remote thread is selected.
  useEffect(() => {
    let disposed = false;
    if (!online) return;
    setPage(undefined);
    void apiJson("POST", route, { peer_id, source, thread_id }).then(reply => {
      if (reply.source !== source || reply.thread_id !== thread_id || !Array.isArray(reply.messages)
        || !reply.messages.every(m => m && ["user", "assistant"].includes(m.role) && typeof m.content === "string")) {
        throw new Error("Invalid history");
      }
      if (!disposed) setPage(reply.messages);
    }).catch(() => { if (!disposed) setPage(null); });
    return () => { disposed = true; };
  }, [peer_id, source, thread_id, online, refresh]);

  async function send() {
    const message = draft.trim();
    if (!message || !page || !online || sending || source !== "t3") return;
    setSending(true);
    setStatus("Sending...");
    try {
      // Reuse the journal key after a lost acknowledgement, until the user edits the message.
      if (attempt.current?.message !== message) attempt.current = { message, client_request_id: crypto.randomUUID() };
      const result = await apiJson("POST", route, { peer_id, source, thread_id, ...attempt.current });
      if (result.accepted !== true || result.thread_id !== thread_id || result.source !== source) {
        throw new Error("No receipt");
      }
      attempt.current = undefined;
      setDraft("");
      setStatus("Accepted on " + host.host_name);
      setRefresh(n => n + 1);
    } catch {
      setStatus("Delivery unconfirmed. Check peer access and refresh history before retrying.");
    } finally {
      setSending(false);
    }
  }

  return <section aria-label="Remote conversation" style={{ overflowWrap: "anywhere" }}>
    <button type="button" className="btn" onClick={close}>Back to computers</button>
    <h4><HostBadge name={host.host_name} /> · {row.title || thread_id}</h4>
    <span className="muted">Recent history{source === "daemon" && " · Read-only"}</span>
    <button type="button" className="btn" disabled={!online || sending} onClick={() => setRefresh(n => n + 1)}>Refresh</button>
    {!online ? <p role="status">Offline or access denied.</p>
      : !page ? <p role="status">{page === null ? "History unavailable. Check peer access." : "Loading..."}</p>
      : <div style={{ overflowY: "auto", maxHeight: "26vh", whiteSpace: "pre-wrap" }}>
        {!page.length && <p>No recent text messages.</p>}
        {page.map((item, i) => <p key={i}><strong>{item.role}</strong>{"\n"}{item.content}{item.truncated && "…"}</p>)}
      </div>}
    {source === "t3" && page && online && <>
      <textarea aria-label="Follow-up" placeholder="Follow-up" rows={2} maxLength={4096} style={{ width: "100%" }}
        disabled={sending} value={draft} onChange={e => setDraft(e.target.value)} />
      <button type="button" className="btn" onClick={() => void send()} disabled={sending || !draft.trim()}>
        Send to {host.host_name}
      </button>
    </>}
    {status && <p role="status">{status}</p>}
  </section>;
}

export const PeerThreads = memo(function PeerThreads({ filter, search }: { filter: ThreadFilter; search: string }) {
  const { network, stale } = useFleetActivity();
  const [selection, select] = useState<Selection>();
  const hosts = network?.hosts.filter(h => h.is_local === false) ?? [];
  const query = search.trim().toLowerCase();
  if (selection) {
    const online = !stale && hosts.some(h => h.host_id === selection.host.host_id && h.status === "online");
    return <Inspector {...selection} online={online} close={() => select(undefined)} />;
  }
  if (network === null || network?.links_available === false) return <small>Linked computers unavailable.</small>;
  if (!hosts.length) return null;
  return <div aria-label="Linked computers" role="group" style={{ overflowY: "auto", maxHeight: "32vh" }}>
    {hosts.map(host => {
      const rows = [...(host.threads ?? []), ...(host.recent ?? [])].filter(row =>
        ["t3", "daemon"].includes(row.source) &&
        (filter === "all" || (filter === "active" ? row.status !== "recent" : row.status === "recent")) &&
        [host.host_name, row.title, row.provider, row.model].some(label => label?.toLowerCase().includes(query)));
      return <details key={host.host_id} open>
        <summary title={host.host_id}><HostBadge name={host.host_name} /> · {stale ? "Refreshing" :
          host.status !== "online" ? host.status : host.partial ? "Partial results" : rows.length + " chats"}</summary>
        {!stale && host.status === "online" && rows.map(row =>
          <button type="button" className="btn" key={row.source + ":" + row.thread_id}
            style={{ display: "block", width: "100%", textAlign: "left", overflow: "hidden", textOverflow: "ellipsis" }}
            onClick={() => select({ host, row })}>
            <small>{row.status} · {row.source}</small> {row.title || row.thread_id}
          </button>)}
      </details>;
    })}
  </div>;
});
