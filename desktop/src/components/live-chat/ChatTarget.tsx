import { redactLogStream } from "./redactLogStream";
import { useContext } from "react";
import { HostBadge } from "../../HostBadge";
import { WorkbenchChatContext } from "./WorkbenchChatContext";
import "./chatTarget.css";

type Target = {
  id?: string | null;
  title?: string | null;
  host?: string | null;
  route?: string;
};

export function ChatRoute({ host, route }: Pick<Target, "host" | "route">) {
  return <>
    <span className="fw-mono-meta">{redactLogStream(route || "Route unknown")}</span>
    <HostBadge name={redactLogStream(host ?? "")} />
  </>;
}

/** Inspect the current destination without moving focus to a different conversation. */
export function ChatTarget({ id, title, host, route }: Target) {
  const label = redactLogStream(title || id || "New chat");
  return <details className="chat-target" aria-label="Chat target">
    <summary>
      <span>To</span>
      <strong title={label}>{label}</strong>
      <HostBadge name={redactLogStream(host ?? "")} />
    </summary>
    <div>
      {id && <span>Thread · {redactLogStream(id)}</span>}
      <ChatRoute route={route} />
    </div>
  </details>;
}

export function LiveTarget({ id, recorded, route }: { id: string; recorded?: boolean; route: string }) {
  const { thread } = useContext(WorkbenchChatContext);
  const target = recorded && thread?.id === id ? thread : null;
  return <ChatTarget id={id} title={target?.title || (recorded && !id ? "No thread selected" : undefined)} host={target?.host_name}
    route={recorded ? [target?.provider, target?.model, target?.effort].filter(Boolean).join(" · ") : route} />;
}
