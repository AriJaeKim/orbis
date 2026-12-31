import { useId, useState, type ReactNode } from "react";
import type { ProjectPoolsResponse, RefillMode } from "../../generated/v1-contract";
import {
  ANY_HOST, fromDraft, hostSummary, newGuard, newPool, projectSlug, projectSummary, toDraft, unlistedProjects,
  type GuardDraft, type PoolDraft, type PoolSettings,
} from "./projectPoolsModel";
import "./refillHook.css";

interface EditorProps {
  settings: PoolSettings;
  live: ProjectPoolsResponse | null;
  onSave: (next: PoolSettings) => Promise<PoolSettings>;
}

function Field({ label, children }: { label: string; children: ReactNode }) {
  return <label className="rh-field-title">{label}{children}</label>;
}

function NumberInput({ value, placeholder, onChange }: { value: string; placeholder?: string; onChange: (next: string) => void }) {
  return <input className="rh-input" inputMode="numeric" value={value} placeholder={placeholder}
    onChange={(event) => onChange(event.target.value)} />;
}

function Check({ label, checked, onChange }: { label: string; checked: boolean; onChange: (next: boolean) => void }) {
  return <label className="rh-check">
    <input type="checkbox" checked={checked} onChange={(event) => onChange(event.target.checked)} />{label}
  </label>;
}

function PoolCard({ pool, status, onChange, onRemove }: {
  pool: PoolDraft; status?: string; onChange: (next: Partial<PoolDraft>) => void; onRemove: () => void;
}) {
  return <fieldset className="rh-field-card" data-testid={`project-pools-item-${pool.projectId}`}>
    <legend className="rh-code">{pool.projectId}</legend>
    <p className="rh-hint" data-testid={`project-pools-live-${pool.projectId}`}>{status ?? "No live counts yet"}</p>
    <Field label="Label"><input className="rh-input" value={pool.label} onChange={(e) => onChange({ label: e.target.value })} /></Field>
    <div className="rh-input-row">
      <Field label="Minimum workers"><NumberInput value={pool.min} onChange={(min) => onChange({ min })} /></Field>
      <Field label="Maximum workers"><NumberInput value={pool.max} placeholder="Unlimited" onChange={(max) => onChange({ max })} /></Field>
      <Field label="Priority"><NumberInput value={pool.weight} onChange={(weight) => onChange({ weight })} /></Field>
    </div>
    <Field label="Preferred computers">
      <input className="rh-input" value={pool.hosts} placeholder="Any" onChange={(e) => onChange({ hosts: e.target.value })} />
    </Field>
    <Field label="Refill mode">
      <select className="rh-input" value={pool.refillMode}
        onChange={(e) => onChange({ refillMode: e.target.value as RefillMode })}>
        <option value="always">Always</option>
        <option value="burn_until_on_pace">Burn until on pace</option>
      </select>
    </Field>
    <div className="rh-input-row">
      <Check label="Enabled" checked={pool.enabled} onChange={(enabled) => onChange({ enabled })} />
      <Check label="Stretch into idle slots" checked={pool.stretch} onChange={(stretch) => onChange({ stretch })} />
      <button type="button" className="rh-btn" onClick={onRemove}>Remove {pool.projectId}</button>
    </div>
  </fieldset>;
}

function GuardRow({ guard, hostList, onChange, onRemove }: {
  guard: GuardDraft; hostList: string; onChange: (next: Partial<GuardDraft>) => void; onRemove: () => void;
}) {
  return <div className="rh-input-row" data-testid={`project-pools-guard-${guard.host}`}>
    <Field label="Computer"><input className="rh-input" list={hostList} value={guard.host} onChange={(e) => onChange({ host: e.target.value })} /></Field>
    <Field label="CPU limit %"><NumberInput value={guard.cpu} placeholder="Default" onChange={(cpu) => onChange({ cpu })} /></Field>
    <Field label="RAM limit %"><NumberInput value={guard.ram} placeholder="Default" onChange={(ram) => onChange({ ram })} /></Field>
    <button type="button" className="rh-btn" onClick={onRemove}>Remove limit</button>
  </div>;
}

const replace = <T extends { key: number }>(rows: T[], key: number, next: Partial<T>) =>
  rows.map((row) => (row.key === key ? { ...row, ...next } : row));

export function ProjectPoolsSection({ settings, live, onSave }: EditorProps) {
  const [saved, setSaved] = useState(settings);
  const [draft, setDraft] = useState(() => toDraft(settings));
  const [name, setName] = useState("");
  const [message, setMessage] = useState<{ error: boolean; text: string } | null>(null);
  const [saving, setSaving] = useState(false);
  const hostList = useId();
  const { pools, guards } = draft;
  const status = (id: string) => {
    const project = live?.projects.find((row) => row.settings.project_id === id);
    return project && projectSummary(project);
  };
  const add = (id: string, label?: string) => {
    if (id && !pools.some((pool) => pool.projectId === id)) setDraft({ ...draft, pools: [...pools, newPool(id, label)] });
  };

  async function save() {
    setMessage(null);
    try {
      const next = fromDraft(draft);
      setSaving(true);
      const confirmed = await onSave(next);
      setSaved(confirmed);
      setDraft(toDraft(confirmed));
      setMessage({ error: false, text: "Saved." });
    } catch (error) {
      setMessage({ error: true, text: error instanceof Error ? error.message : "Could not confirm the save. Refresh to check." });
    } finally {
      setSaving(false);
    }
  }

  return <section className="rh-root" data-testid="project-pools" aria-label="Multi-Project Elastic Pools">
    <header className="rh-header">
      <div className="rh-title-block">
        <h3 className="rh-title">Multi-Project Elastic Pools</h3>
        <p className="rh-subtitle">
          Projects share worker slots. A busy project borrows idle slots and gives them back as its workers finish.
          {live?.pools_configured === false && " Add a project to start sharing. Until then, refill uses its normal target."}
        </p>
      </div>
      {live && <div className="rh-badges" data-testid="project-pools-totals">
        <span className="rh-pill">{live.active_workers} of {live.max_active_streams} workers</span>
        <span className="rh-pill">{live.global_available_slots} free</span>
        {live.ram_gated && <span className="rh-pill">RAM limit reached or unknown</span>}
        {live.cpu_gated && <span className="rh-pill">CPU limit reached or unknown</span>}
        {live.empty_backlog_paused && <span className="rh-pill rh-pill-off" data-testid="project-pools-empty-backlog">Empty backlog — refill paused</span>}
        {!live.refill_enabled && <span className="rh-pill rh-pill-off">Automatic refill is off</span>}
      </div>}
    </header>
    <fieldset disabled={saving} className="rh-card">
      <div className="rh-grid">
        {pools.map((pool) => <PoolCard key={pool.key} pool={pool} status={status(pool.projectId)}
          onChange={(next) => setDraft({ ...draft, pools: replace(pools, pool.key, next) })}
          onRemove={() => setDraft({ ...draft, pools: pools.filter((row) => row !== pool) })} />)}
      </div>
      {unlistedProjects(live, draft).map((project) => <div className="rh-input-row" key={project.settings.project_id}>
        <span className="rh-code">{project.settings.project_id}</span>
        <span className="rh-hint">{projectSummary(project)}</span>
        <button type="button" className="rh-btn" onClick={() => add(project.settings.project_id)}>Set limits for {project.settings.project_id}</button>
      </div>)}
      <div className="rh-input-row">
        <Field label="Add a project by repository name">
          <input className="rh-input" value={name} placeholder="orbis" onChange={(e) => setName(e.target.value)} />
        </Field>
        <button type="button" className="rh-btn" disabled={!projectSlug(name)}
          onClick={() => { add(projectSlug(name), name.trim()); setName(""); }}>Add project</button>
      </div>
      <p className="rh-hint">
        Leave the maximum empty for unlimited stretching up to Max Active Streams. Set that maximum above to use more slots.
        Automatic refill starts work only on this computer. Other computers receive work through dispatch.
      </p>
    </fieldset>
    <fieldset disabled={saving} className="rh-card" data-testid="project-pools-hosts">
      <legend className="rh-field-title">Computer limits</legend>
      {live?.hosts.map((host) => <p className="rh-hint" key={host.host_id}>
        <strong>{host.host_id === "local" ? `${host.label} (this computer)` : host.label}</strong>: {hostSummary(host)}
      </p>)}
      {guards.map((guard) => <GuardRow key={guard.key} guard={guard} hostList={hostList}
        onChange={(next) => setDraft({ ...draft, guards: replace(guards, guard.key, next) })}
        onRemove={() => setDraft({ ...draft, guards: guards.filter((row) => row !== guard) })} />)}
      <datalist id={hostList}>
        <option value={ANY_HOST}>Any other computer</option>
        {live?.hosts.map((host) => <option key={host.host_id} value={host.host_id === "local" ? host.label : host.host_id} />)}
      </datalist>
      <div className="rh-input-row">
        <button type="button" className="rh-btn" onClick={() => setDraft({ ...draft, guards: [...guards, newGuard()] })}>Add computer limit</button>
        {!guards.some((guard) => guard.host === ANY_HOST) && <button type="button" className="rh-btn"
          onClick={() => setDraft({ ...draft, guards: [...guards, newGuard(ANY_HOST, "85")] })}>Set default for any computer</button>}
      </div>
      <p className="rh-hint">A computer stops taking new work at its CPU or RAM limit. Running workers continue. Use * for any computer without its own limit.</p>
    </fieldset>
    <div className="rh-bar">
      {message && <span className={message.error ? "rh-error" : "rh-bar-msg"} role={message.error ? "alert" : "status"}>{message.text}</span>}
      <button type="button" className="rh-btn" disabled={saving} onClick={() => { setDraft(toDraft(saved)); setMessage(null); }}>Discard</button>
      <button type="button" className="rh-btn rh-btn-primary" disabled={saving} onClick={() => void save()}>{saving ? "Saving…" : "Save pools"}</button>
    </div>
  </section>;
}
