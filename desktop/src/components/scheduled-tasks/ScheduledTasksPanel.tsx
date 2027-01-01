import { useOnReshow } from "../../KeepAlive";
import { readView, writeView } from "../../viewCache";
import { useEffect, useId, useRef, useState } from "react";
import type { LoopScheduler } from "./loopsClient";
import { ScheduleForm } from "./ScheduleForm";
import { SchedulerStatus } from "./SchedulerStatus";
import { schedulePatch, type ScheduleClient, type ScheduleInput, type ScheduleList } from "./scheduleClient";
import {
  filterScheduledTasks, readScheduledTasksSnapshot, scheduledTaskFilters, scheduledTaskStatusLabels,
  type ScheduledTask, type ScheduledTaskFilter,
} from "./scheduledTasksModel";
import "./scheduledTasks.css";

export type ScheduledTasksPanelProps =
  | { tasks: readonly ScheduledTask[] | null; onEnabledChange: (id: string, enabled: boolean) => void; client?: never }
  | { client: ScheduleClient };

const dateTime = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" });

function RunTime({ value }: { value: number | null }) {
  if (value === null) return <>Unavailable</>;
  const date = new Date(value);
  return <time dateTime={date.toISOString()}>{dateTime.format(date)}</time>;
}

type Editor = { kind: "create" } | { kind: "edit"; id: string; initial: ScheduleInput };

export function ScheduledTasksPanel(props: ScheduledTasksPanelProps) {
  const { client } = props;
  const headingId = useId();
  const [filter, setFilter] = useState<ScheduledTaskFilter>("All");
  const [data, setData] = useState<ScheduleList | null>(() => client ? readView<ScheduleList>(client) : null);
  const [fallbackScheduler, setFallbackScheduler] = useState<LoopScheduler | null>(null);
  const [loading, setLoading] = useState(() => Boolean(client && !readView(client)));
  const [reload, setReload] = useState(0);
  const [editor, setEditor] = useState<Editor | null>(null);
  const [confirmDelete, setConfirmDelete] = useState<string | null>(null);
  const [pending, setPending] = useState<string | null>(null);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const opener = useRef<HTMLButtonElement | null>(null);
  const refreshButton = useRef<HTMLButtonElement | null>(null);
  const saveRevision = useRef(0);

  // eslint-disable-next-line no-restricted-syntax -- read schedules from the daemon and ignore late replies.
  useEffect(() => {
    if (!client) return;
    let current = true;
    const revision = saveRevision.current;
    client.list().then(list => {
      // A list read before a save began must not overwrite that save.
      if (!current || revision !== saveRevision.current) return;
      writeView(client, list);
      setData(list);
    }).catch(async () => {
      if (!current || revision !== saveRevision.current) return;
      writeView(client, null);
      setData(null);
      setFallbackScheduler(null);
      const scheduler = await client.scheduler?.().catch(() => null) ?? null;
      if (current) setFallbackScheduler(scheduler);
    }).finally(() => { if (current) setLoading(false); });
    return () => { current = false; };
  }, [client, reload]);

  // Shown again: keep the list on screen and reconcile it behind.
  useOnReshow(() => { if (client && !pending) setReload(n => n + 1); });

  function refresh() {
    setLoading(true);
    setReload(n => n + 1);
  }

  function closeEditor() {
    setEditor(null);
    requestAnimationFrame(() => {
      const button = opener.current;
      (button?.isConnected && !button.disabled ? button : refreshButton.current)?.focus();
    });
  }

  function showEnabled(id: string, enabled: boolean) {
    setData(list => list?.snapshot ? { ...list, snapshot: { ...list.snapshot,
      tasks: list.snapshot.tasks.map(task => task.id === id ? { ...task, enabled } : task) } } : list);
  }

  async function mutate(key: string, action: () => Promise<unknown>, success: string,
    optimistic?: { apply: () => void; undo: () => void }) {
    if (pending || loading) return;
    saveRevision.current += 1;
    setPending(key);
    setError("");
    setNotice("");
    optimistic?.apply();
    try {
      await action();
      if (editor) closeEditor();
      setConfirmDelete(null);
      setNotice(success);
      refresh();
    } catch {
      optimistic?.undo();
      setError("The daemon could not confirm this action. Refresh schedules to check the result before trying again.");
    } finally {
      setPending(null);
    }
  }

  function save(input: ScheduleInput) {
    if (!client || !editor) return;
    if (editor.kind === "create") {
      void mutate("save", () => client.create(input), "Schedule created.");
    } else {
      const patch = schedulePatch(editor.initial, input);
      if (!Object.keys(patch).length) { closeEditor(); return; }
      void mutate("save", () => client.edit(editor.id, patch), "Schedule updated.");
    }
  }

  const snapshot = props.client ? data?.snapshot : readScheduledTasksSnapshot(props.tasks);
  const visibleTasks = snapshot && filterScheduledTasks(snapshot.tasks, filter);
  const locked = pending !== null || loading || editor !== null;
  return (
    <section className="scheduled-tasks" aria-labelledby={headingId}>
      <div className="scheduled-tasks__heading"><h2 id={headingId}>Scheduled Tasks</h2>
        {client && <div className="scheduled-tasks__actions">
          <button type="button" disabled={locked || !data} onClick={e => {
            opener.current = e.currentTarget; setEditor({ kind: "create" }); setConfirmDelete(null); setError("");
          }}>+ New Schedule</button>
          <button ref={refreshButton} type="button" disabled={locked} onClick={() => {
            setConfirmDelete(null); setError(""); setNotice(""); refresh();
          }}>Refresh</button>
        </div>}
      </div>
      {client && (!loading || data) && <SchedulerStatus scheduler={data ? data.scheduler : fallbackScheduler} />}
      {error && <p role="alert">{error}</p>}
      {notice && <p role="status">{notice}</p>}
      {client && editor && <ScheduleForm key={editor.kind === "edit" ? editor.id : "new"}
        initial={editor.kind === "edit" ? editor.initial : undefined} preview={client.preview}
        busy={pending === "save"} save={save} cancel={closeEditor} />}
      {loading && !data && <p role="status">Loading schedules…</p>}
      {!snapshot || !visibleTasks ? (
        !loading && <p role="status">Scheduled tasks are unavailable.{client && " Check that the daemon is running and supports schedules, then refresh."}</p>
      ) : (
        <>
          <div className="scheduled-tasks__filters" role="group" aria-label="Filter scheduled tasks">
            {scheduledTaskFilters.map(option => (
              <button key={option} type="button" aria-pressed={filter === option}
                onClick={() => { setFilter(option); setConfirmDelete(null); }}>{option}</button>
            ))}
          </div>
          {snapshot.omittedCount > 0 && <p className="scheduled-tasks__notice" role="status">
            {snapshot.omittedCount} {snapshot.omittedCount === 1 ? "record" : "records"} omitted due to invalid or duplicate data. Refresh to reload.
          </p>}
          {visibleTasks.length === 0 ? (
            <p role="status">{filter === "All" ? "No scheduled tasks." : "No tasks match this filter."}</p>
          ) : <ul className="scheduled-tasks__list">
            {visibleTasks.map(task => (
              <li key={task.id} className="scheduled-tasks__task">
                <div className="scheduled-tasks__heading">
                  <h3>{task.title}</h3>
                  <span className="scheduled-tasks__badge" data-status={task.status}>{scheduledTaskStatusLabels[task.status]}</span>
                  {props.client ? <button type="button" disabled={locked || task.completed}
                    onClick={() => void mutate(task.id, () => props.client.edit(task.id, { status: task.enabled ? "paused" : "active" }),
                      task.enabled ? "Schedule paused." : "Schedule resumed.",
                      { apply: () => showEnabled(task.id, !task.enabled), undo: () => showEnabled(task.id, task.enabled) })}>
                    {task.completed ? "Completed" : task.enabled ? "Pause" : "Resume"}
                  </button> : <label>
                    <input type="checkbox" checked={task.enabled} aria-label={`Enabled for ${task.title}`}
                      onChange={e => props.onEnabledChange(task.id, e.currentTarget.checked)} /> Enabled
                  </label>}
                </div>
                <dl className="scheduled-tasks__details">
                  <div><dt>Schedule</dt><dd>{task.scheduleSummary}</dd></div>
                  <div><dt>Next run</dt><dd><RunTime value={task.nextRun} /></dd></div>
                  <div><dt>Last run</dt><dd><RunTime value={task.lastRun} /></dd></div>
                  <div><dt>Run count</dt><dd>{task.runCount ?? "Unavailable"}</dd></div>
                </dl>
                {client && <div className="scheduled-tasks__actions" role="group" aria-label={`Actions for ${task.title}`}>
                  <button type="button" disabled={locked} onClick={() => void mutate("run:" + task.id,
                    () => client.run(task.id), "Run requested.")}>{pending === "run:" + task.id ? "Running…" : "Run Now"}</button>
                  <button type="button" disabled={locked} onClick={e => {
                    const initial = data?.editors.get(task.id);
                    if (initial) { opener.current = e.currentTarget; setEditor({ kind: "edit", id: task.id, initial }); }
                    setConfirmDelete(null); setError("");
                  }}>Edit</button>
                  {confirmDelete === task.id ? <>
                    <span>Delete “{task.title}”?</span>
                    <button type="button" disabled={locked} onClick={() => void mutate(task.id, () => client.remove(task.id), "Schedule deleted.")}>Confirm delete</button>
                    <button type="button" autoFocus disabled={locked} onClick={() => setConfirmDelete(null)}>Cancel</button>
                  </> : <button type="button" disabled={locked} onClick={() => setConfirmDelete(task.id)}>Delete</button>}
                </div>}
              </li>
            ))}
          </ul>}
        </>
      )}
    </section>
  );
}
