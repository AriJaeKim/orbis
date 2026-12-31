import { useState } from "react";
import { V1_CLIENT } from "../generated/v1-client";
import { LiveFeed } from "./LiveFeed";
import { count, object, text } from "./panelFeedModels";
import { apiJson } from "./panelFeeds";

const fields = [
  ["rss_atom_url", "X posts RSS/Atom feed"],
  ["github_atom_url", "GitHub activity Atom"],
  ["github_starred_url", "GitHub starred API"],
] as const;
const accountLabels = new Map([
  ["x_api_v2_missing_user_id", "X API unavailable · missing user ID"],
  ["x_api_v2_secret_unsupported", "X API unavailable · unsupported credential reference"],
  ["x_api_v2_token_missing", "X API unavailable · missing daemon credential"],
]);
const labels = new Map([
  ["active", "Active"], ["disabled", "All accounts disabled"], ["unconfigured", "Not configured"],
  ["awaiting_sanctioned_feed", "Awaiting a sanctioned feed or X API v2 access. X pages are never scraped."],
]);

function source(key: string, raw: unknown) {
  if (raw === null || raw === "") return null;
  if (typeof raw !== "string" || raw.length > 2048 || /\s/.test(raw)) throw new Error("Invalid URL");
  const url = new URL(raw);
  const host = url.hostname.replace(/\.+$/, "");
  if (!["https:", "http:"].includes(url.protocol) || url.username || url.password || url.port
    || !host.includes(".") || /(^|\.)(x\.com|twitter\.com|localhost|local|internal|\d+)$/.test(host)
    || (key === "github_atom_url" && (host !== "github.com" || !url.pathname.endsWith(".atom")))
    || (key === "github_starred_url" && (host !== "api.github.com" || !/^\/users\/[^/]+\/starred$/.test(url.pathname)))) {
    throw new Error("Invalid feed");
  }
  return raw;
}

export function watchState(data: Record<string, unknown>) {
  const status = typeof data.status === "string" && labels.get(data.status);
  const bounds = data.interval_bounds_seconds;
  if (!status || !Array.isArray(data.accounts) || !Array.isArray(bounds) || bounds.length !== 2
    || bounds.some(n => count(n) === null) || bounds[0] < 900 || bounds[1] > 86400 || bounds[0] > bounds[1]) {
    throw new Error("Unknown watch state");
  }
  const accounts = data.accounts.map(raw => {
    const a = object(raw), handle = text(a.handle), seconds = count(a.interval_seconds);
    const x = a.x_status === "active" || a.x_status === "awaiting_sanctioned_feed"
      ? labels.get(a.x_status) : accountLabels.get(text(a.x_status) ?? "");
    if (!handle || !/^@?[A-Za-z0-9_]{1,15}$/.test(handle) || !x || typeof a.enabled !== "boolean"
      || seconds === null || seconds < bounds[0] || seconds > bounds[1]) throw new Error("Invalid account");
    const urls = fields.map(([key]) => source(key, object(a.sources)[key]));
    const results = Object.entries(object(a.last_result)).map(([kind, result]) => {
      const r = object(result);
      return kind + (r.ok === true ? " · " + (count(r.new_count) ?? "unknown") + " new" : " · check failed");
    });
    return { handle, seconds, x, enabled: a.enabled, urls, results,
      last: text(a.last_checked_at), next: text(a.next_check_at),
      posts: count(a.seen_status_count), items: count(a.seen_feed_count) };
  });
  if (data.status === "active" && !accounts.some(a => a.enabled && a.x === labels.get("active"))) {
    throw new Error("Inconsistent watch state");
  }
  return { status, bounds, accounts, target: text(data.target_thread_id) };
}

const load = async () => watchState(await V1_CLIENT.getXWatch(apiJson));

export default function AccountWatch() {
  const [revision, reload] = useState(0);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  async function save(form: HTMLFormElement, handle?: string) {
    const values = new FormData(form);
    setBusy(true);
    setMessage("");
    try {
      const body: Record<string, unknown> = { handle: handle ?? values.get("handle") };
      if (handle) {
        body.enabled = values.has("enabled");
        body.interval_seconds = Number(values.get("seconds"));
        for (const [key] of fields) body[key] = source(key, String(values.get(key)).trim());
      }
      watchState(await V1_CLIENT.patchXWatch((method, path) => apiJson(method, path, body)));
      setMessage("Saved.");
      reload(n => n + 1);
    } catch {
      setMessage("Save unconfirmed. Check the public feed URLs and interval, then refresh.");
    } finally {
      setBusy(false);
    }
  }
  return <section className="monitor-panel">
    <p role="status">{message}</p>
    <fieldset disabled={busy}>
      <LiveFeed key={revision} source="Account Watch" load={load} render={(data, _reload, feedRevision) => data && <>
        <p><strong>{data.status}</strong> · Delivers to {data.target ?? "unknown"}</p>
        {data.accounts.map(a => <form key={`${a.handle}-${feedRevision}`} onSubmit={e => { e.preventDefault(); void save(e.currentTarget, a.handle); }}>
          <h3>@{a.handle.replace(/^@/, "")}</h3>
          <p>{a.enabled ? a.x : "Disabled"} · Last check {a.last ?? "unknown"} · Next {a.next ?? "unknown"}</p>
          <p>Seen posts {a.posts ?? "unknown"} · Feed items {a.items ?? "unknown"}</p>
          <p>{a.results.join(" · ") || "No checks yet"}</p>
          {fields.map(([key, title], i) => <label key={key}>{title}
            <input name={key} type="url" placeholder="Public feed URL" maxLength={2048} defaultValue={a.urls[i] ?? ""} />
          </label>)}
          <label>Interval (seconds)<input name="seconds" type="number" required min={data.bounds[0]}
            max={data.bounds[1]} defaultValue={a.seconds} /></label>
          <label><input name="enabled" type="checkbox" defaultChecked={a.enabled} /> Enabled</label>
          <button>Save</button>
        </form>)}
        <form onSubmit={e => { e.preventDefault(); void save(e.currentTarget); }}>
          <label>Add account handle<input name="handle" required pattern="@?[A-Za-z0-9_]{1,15}" /></label>
          <button>Add account</button>
        </form>
      </>} />
    </fieldset>
  </section>;
}
