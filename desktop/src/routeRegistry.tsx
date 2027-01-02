import { Suspense, lazy, useEffect, useRef, useState, type FormEvent } from "react";
import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri } from "./api";
import { browserDaemonFetchJson } from "./browserDaemonTransport";
import { projectFromDaemon, ROUTE_PROJECTS } from "./daemonPersistence";
import { getBrowserStorage } from "./lib/guardsAndStorage";
import type { CreatedProjectPayload } from "./components/project-create";
import {
  createProjectMemory,
  DEFAULT_PROJECT_MEMORY_CATEGORY,
  deleteProjectMemory,
  formatProjectMemoryError,
  listProjectMemory,
  PROJECT_MEMORY_CATEGORIES,
  validateProjectMemoryDraft,
  type ProjectMemoryCategory,
  type ProjectMemoryEntry,
} from "./projectMemoryClient";

export const DESTINATIONS = [
  { id: "home", label: "Now" }, { id: "chats", label: "Chat" },
  { id: "work", label: "Work" }, { id: "system", label: "System" },
] as const;
export type Destination = typeof DESTINATIONS[number]["id"];
export const LEGACY_VIEWS = [
  { id: "overview", label: "Overview", destination: "home", catalog: "Overview" },
  { id: "providers", label: "Usage", destination: "system", catalog: "Timeline" },
  { id: "graph", label: "Orbit", destination: "system", catalog: "Orbit" },
  { id: "flowchart", label: "Flowchart", destination: "work", catalog: "Flowchart" },
  { id: "diagnostics", label: "Safety", destination: "system", catalog: "Safety" },
  { id: "updates", label: "Fleet", destination: "system", catalog: "Fleet" },
  { id: "schedules", label: "Schedules & loops", destination: "work", catalog: "Schedules" },
  { id: "panels", label: "Settings", destination: "system", catalog: "Panels" },
] as const;
const approvals = { id: "approvals", label: "Approvals", destination: "home" } as const;
export const SECTIONS = [...LEGACY_VIEWS, approvals] as const;
export const ROUTE_KEYWORDS: Partial<Record<Route, string[]>> = {
  home: ["overview", "dashboard", "telemetry"], chats: ["prompter"], work: ["projects"],
  providers: ["timeline", "limits", "pacing"], graph: ["fleet", "topology"], flowchart: ["orbis", "dependencies"],
  diagnostics: ["license", "hooks"], updates: ["computers", "services", "mesh", "tailscale"],
  schedules: ["cron", "tasks", "autopilot"],
};

export type Section = typeof SECTIONS[number]["id"] | "work";
const defaults = {
  home: "overview", chats: "overview", work: "work", system: "panels",
  fleet: "updates", usage: "providers", settings: "panels", orbit: "graph",
} as const satisfies Record<string, Section>;
export type Route = keyof typeof defaults | Section;
const LAST_ROUTE = "orbis.desktop.destination";

function hasDefault(name: unknown): name is keyof typeof defaults {
  return typeof name === "string" && Object.prototype.hasOwnProperty.call(defaults, name);
}

export function resolveRoute(name: unknown): Route | undefined {
  if (name === "now") return "home";
  if (name === "chat") return "chats";
  return hasDefault(name) ? name : SECTIONS.find(route => route.id === name)?.id;
}
export function sectionOf(route: Route): Section {
  return hasDefault(route) ? defaults[route] : route;
}
export function destinationOf(section: Section): Destination {
  return SECTIONS.find(view => view.id === section)?.destination ?? "work";
}
export function restoreRoute(): Route {
  try { return resolveRoute(getBrowserStorage()?.getItem(LAST_ROUTE)) ?? "home"; }
  catch { return "home"; }
}
export function rememberRoute(route: Route) {
  try { getBrowserStorage()?.setItem(LAST_ROUTE, route); } catch { /* Storage can be disabled. */ }
}

export const WorkPanel = lazy(async () => {
  const { findWorkbenchPanel, WorkbenchPanelHost } = await import("./panelWorkbench/panelRegistry");
  return { default: ({ id, itemId }: { id: string; itemId?: string }) => {
    const panel = findWorkbenchPanel(id);
    return panel ? <WorkbenchPanelHost panel={panel} itemId={itemId} /> : <p role="status">Panel unavailable</p>;
  } };
});

/** Requests that wait for the owner in T3. Loaded late to keep the first bundle small. */
const T3Pending = lazy(async () => {
  const { ownerPendingLabel, useInteractions } = await import("./components/approval-inbox/useInteractions");
  return { default: () => <>{ownerPendingLabel(useInteractions())}</> };
});

export function SectionLinks({ section, select }: { section: Section; select: (route: Route) => void }) {
  const destination = destinationOf(section);
  const links: { id: Section; label: string }[] = SECTIONS.filter(view => view.destination === destination);
  if (destination === "work") links.unshift({ id: "work", label: "Projects" });
  if (links.length < 2) return null;
  return <nav className="head-actions section-links" aria-label={destination + " sections"}>
    {links.map(link => <button type="button" key={link.id} className="btn"
      aria-current={link.id === section ? "page" : undefined} onClick={() => select(link.id)}>{link.label}</button>)}
  </nav>;
}

// Keep the extra project metadata alongside its daemon id. Only launch fields
// survive the shell's CreatedProjectPayload projection.
function labels(rows: unknown, fields: string[]): string[] {
  if (!Array.isArray(rows)) return [];
  return rows.flatMap(row => {
    if (!row || typeof row !== "object" || row.archived || row.deleted) return [];
    const parts = fields.map(field => row[field]).filter(value => typeof value === "string" && value);
    if (row.enabled === false) parts.push("Disabled");
    return parts.length ? [parts.join(" · ")] : [];
  });
}

export function projectDetails(row: Record<string, unknown>) {
  return {
    Milestones: labels(row.timeline, ["title", "date", "status"]),
    Docs: labels(row.docs, ["title", "ref"]),
    Rules: labels(row.rules, ["scope", "text"]),
  };
}

async function readProjects() {
  const reply = isLiveTauri() ? await invoke<{ projects: unknown[] }>("daemon_list_projects")
    : await browserDaemonFetchJson({ method: "GET", path: ROUTE_PROJECTS, requireSchemaVersion: false });
  if (!Array.isArray(reply.projects)) throw new Error("Projects unavailable");
  return reply.projects.flatMap((row: unknown) => {
    const project = projectFromDaemon(row);
    const record = row as Record<string, unknown>;
    return project && !record.archived ? [{ project, pinned: record.pinnedOverview === true, record }] : [];
  });
}

export function HomeActivity({ live, running, onProject, now }: {
  live: boolean; running: number | null; onProject: (id: string) => void; now: number;
}) {
  const [pending, setPending] = useState<number | null>(null);
  const [pins, setPins] = useState<CreatedProjectPayload[] | null>(null);
  // eslint-disable-next-line no-restricted-syntax -- refresh read-only summaries on the shell's visible clock.
  useEffect(() => {
    if (!live) return;
    let current = true;
    void import("./panelWorkbench/panelFeeds").then(({ loadApprovals }) => loadApprovals())
      .then(rows => { if (current) setPending(rows.filter(row => row.state === "waiting_for_input").length); },
        () => { if (current) setPending(null); });
    void readProjects().then(rows => {
      if (current) setPins(rows.filter(row => row.pinned).map(row => row.project));
    }, () => { if (current) setPins(null); });
    return () => { current = false; };
  }, [live, now]);
  return <div className="summary">
    <div className="stat">Pending decisions <strong>{live ? pending ?? "Unknown" : "Unknown"}</strong></div>
    <div className="stat">T3 requests <strong>{live
      ? <Suspense fallback="Unknown"><T3Pending /></Suspense> : "Unknown"}</strong></div>
    <div className="stat">Running jobs <strong>{live ? running ?? "Unknown" : "Unknown"}</strong></div>
    <div className="stat">Pinned projects {live && pins ? pins.length ? pins.map(project =>
      <button type="button" className="btn" key={project.id} onClick={() => onProject(project.id)}>{project.name}</button>
    ) : "None" : "Unknown"}</div>
  </div>;
}

export function ProjectScope({ projects, value, onChange }: {
  projects: readonly CreatedProjectPayload[]; value: string; onChange: (id: string) => void;
}) {
  return <label>Project <select value={value} onChange={event => onChange(event.currentTarget.value)}>
    <option value="">All projects</option>
    {projects.map(project => <option key={project.id} value={project.id}>{project.name}</option>)}
  </select></label>;
}

export function ScopedProject({ id, live, threads, onOpen }: {
  id: string; live: boolean; threads: { id: string; title: string; project_id?: string | null; archived?: boolean }[];
  onOpen: (id: string) => void;
}) {
  const [detail, setDetail] = useState<ReturnType<typeof projectDetails>>();
  const [memories, setMemories] = useState<ProjectMemoryEntry[] | null>(null);
  const [memoryKey, setMemoryKey] = useState("");
  const [memoryCategory, setMemoryCategory] = useState<ProjectMemoryCategory>(DEFAULT_PROJECT_MEMORY_CATEGORY);
  const [memoryContent, setMemoryContent] = useState("");
  const [memoryPinned, setMemoryPinned] = useState(false);
  const [savingMemory, setSavingMemory] = useState(false);
  const [deletingIds, setDeletingIds] = useState<ReadonlySet<string>>(() => new Set());
  const [memoryError, setMemoryError] = useState<string | null>(null);
  const scopeEpochRef = useRef(0);
  const memoryRevisionRef = useRef(0);
  const memoriesRef = useRef<ProjectMemoryEntry[] | null>(null);
  memoriesRef.current = memories;

  const reloadMemories = (projectId: string, epoch: number) => {
    const readRevision = ++memoryRevisionRef.current;
    void listProjectMemory(projectId).then(entries => {
      if (scopeEpochRef.current === epoch && memoryRevisionRef.current === readRevision) {
        memoriesRef.current = entries;
        setMemories(entries);
      }
    }, () => {
      if (scopeEpochRef.current === epoch && memoryRevisionRef.current === readRevision) {
        memoriesRef.current = null;
        setMemories(null);
      }
    });
  };

  // eslint-disable-next-line no-restricted-syntax -- scoped reads stop publishing when the selected project unmounts.
  useEffect(() => {
    const epoch = ++scopeEpochRef.current;
    memoriesRef.current = null;
    setMemories(null);
    setMemoryError(null);
    setSavingMemory(false);
    setDeletingIds(new Set());
    if (!live) {
      setDetail(undefined);
      return () => { scopeEpochRef.current += 1; };
    }
    setDetail(undefined);
    void readProjects().then(projects => {
      const selected = projects.find(row => row.project.id === id);
      if (scopeEpochRef.current === epoch) setDetail(selected && projectDetails(selected.record));
    }, () => { if (scopeEpochRef.current === epoch) setDetail(undefined); });
    reloadMemories(id, epoch);
    return () => {
      scopeEpochRef.current += 1;
    };
  }, [id, live]);

  const handleSaveMemory = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!live || savingMemory) return;
    const checked = validateProjectMemoryDraft({
      key: memoryKey,
      category: memoryCategory,
      content: memoryContent,
      pinned: memoryPinned,
    });
    if (!checked.ok) {
      setMemoryError(checked.error);
      return;
    }
    const scopeId = id;
    const epoch = scopeEpochRef.current;
    const invalidatedPendingRead = memoriesRef.current === null;
    memoryRevisionRef.current += 1;
    setSavingMemory(true);
    setMemoryError(null);
    try {
      const created = await createProjectMemory(scopeId, {
        key: memoryKey,
        category: memoryCategory,
        content: memoryContent,
        pinned: memoryPinned,
      });
      if (scopeEpochRef.current !== epoch) return;
      memoryRevisionRef.current += 1;
      setMemoryKey("");
      setMemoryContent("");
      setMemoryPinned(false);
      if (memoriesRef.current === null) {
        reloadMemories(scopeId, epoch);
      } else {
        setMemories(prev => {
          if (prev === null) return null;
          const rest = prev.filter(item => item.id !== created.id);
          const next = created.pinned ? [created, ...rest] : [...rest, created];
          memoriesRef.current = next;
          return next;
        });
      }
    } catch (err) {
      if (scopeEpochRef.current === epoch) {
        setMemoryError(formatProjectMemoryError(err, "Unable to save project memory."));
        if (invalidatedPendingRead && memoriesRef.current === null) {
          reloadMemories(scopeId, epoch);
        }
      }
    } finally {
      if (scopeEpochRef.current === epoch) {
        setSavingMemory(false);
      }
    }
  };

  const handleDeleteMemory = async (memoryId: string) => {
    if (!live || deletingIds.has(memoryId)) return;
    const scopeId = id;
    const epoch = scopeEpochRef.current;
    memoryRevisionRef.current += 1;
    setDeletingIds(prev => new Set(prev).add(memoryId));
    setMemoryError(null);
    try {
      await deleteProjectMemory(scopeId, memoryId);
      if (scopeEpochRef.current !== epoch) return;
      memoryRevisionRef.current += 1;
      setMemories(prev => {
        const next = prev ? prev.filter(item => item.id !== memoryId) : null;
        memoriesRef.current = next;
        return next;
      });
    } catch (err) {
      if (scopeEpochRef.current === epoch) {
        setMemoryError(formatProjectMemoryError(err, "Unable to delete project memory."));
      }
    } finally {
      if (scopeEpochRef.current === epoch) {
        setDeletingIds(prev => {
          const next = new Set(prev);
          next.delete(memoryId);
          return next;
        });
      }
    }
  };

  const lanes = threads.filter(thread => thread.project_id === id && !thread.archived);
  return <section aria-label="Project details" className="stack">
    {live && detail ? Object.entries(detail).map(([label, rows]) =>
      <div key={label}><h2>{label}</h2>{rows.length ? rows.map((text, i) => <p key={i}>{text}</p>) : "None"}</div>
    ) : <p>Project details unavailable</p>}
    <div className="stack" data-testid="scoped-project-memory">
      <h2>Memory</h2>
      {live && memories !== null ? (
        memories.length > 0 ? (
          <ul className="stack" aria-label="Project memory entries">
            {memories.map(entry => (
              <li key={entry.id} data-memory-id={entry.id}>
                <div>
                  <strong>{entry.key}</strong> · <span>{entry.category}</span>
                  {entry.pinned ? " · Pinned" : ""}
                </div>
                <p>{entry.content}</p>
                <button
                  type="button"
                  className="btn"
                  disabled={deletingIds.has(entry.id) || savingMemory}
                  aria-label={`Delete memory ${entry.key}`}
                  onClick={() => void handleDeleteMemory(entry.id)}
                >
                  {deletingIds.has(entry.id) ? "Deleting…" : "Delete"}
                </button>
              </li>
            ))}
          </ul>
        ) : "None"
      ) : "Unknown"}
      {live && (
        <form className="stack" aria-label="Add project memory" onSubmit={event => void handleSaveMemory(event)}>
          <div className="head-actions">
            <input
              type="text"
              aria-label="Memory key"
              placeholder="Memory key"
              value={memoryKey}
              disabled={savingMemory}
              onChange={event => setMemoryKey(event.currentTarget.value)}
            />
            <select
              aria-label="Memory category"
              value={memoryCategory}
              disabled={savingMemory}
              onChange={event => setMemoryCategory(event.currentTarget.value as ProjectMemoryCategory)}
            >
              {PROJECT_MEMORY_CATEGORIES.map(cat => <option key={cat} value={cat}>{cat}</option>)}
            </select>
            <label>
              <input
                type="checkbox"
                aria-label="Pin memory"
                checked={memoryPinned}
                disabled={savingMemory}
                onChange={event => setMemoryPinned(event.currentTarget.checked)}
              />{" "}
              Pinned
            </label>
          </div>
          <textarea
            aria-label="Memory content"
            placeholder="Memory content"
            rows={2}
            value={memoryContent}
            disabled={savingMemory}
            onChange={event => setMemoryContent(event.currentTarget.value)}
          />
          {memoryError && <p role="alert">{memoryError}</p>}
          <div className="head-actions">
            <button type="submit" className="btn" disabled={savingMemory}>
              {savingMemory ? "Saving…" : "Save memory"}
            </button>
          </div>
        </form>
      )}
    </div>
    <div><h2>Project lanes</h2>{lanes.length ? lanes.map(thread =>
      <button className="btn" type="button" key={thread.id} onClick={() => onOpen(thread.id)}>{thread.title}</button>
    ) : "No loaded threads"}</div>
  </section>;
}

export function WorkInbox() {
  const [panel, setPanel] = useState<string>();
  return <>
    <div className="head-actions">
      {Object.entries({ "approval-inbox": "Approvals", "queue-bookmarks": "Queue & bookmarks" }).map(([id, label]) =>
        <button type="button" key={id} className="btn" aria-expanded={id === panel}
          onClick={() => setPanel(id === panel ? undefined : id)}>{label}</button>)}
    </div>
    {panel && <WorkPanel key={panel} id={panel} />}
  </>;
}
