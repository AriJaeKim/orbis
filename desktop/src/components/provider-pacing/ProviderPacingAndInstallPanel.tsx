import { useEffect, useId, useRef, useState } from "react";
import {
  MAX_PARALLEL_STREAMS,
  buildProviderInstallScript,
  createDefaultProviderPacing,
  createDefaultProviderPacingEntry,
  isBuiltInProviderId,
  isProviderPacingDirty,
  paceModes,
  pacingProviderIds,
  providerDisplayName,
  providerNames,
  reserve5hWarning,
  validateProviderPacing,
  type InstallPlatform,
  type ProviderId,
  type ProviderPacing,
  type ProviderPacingConfig,
} from "./providerPacingModel";
import { InlineSparkline } from "../TufteMicroCharts";
import "./providerPacing.css";

const platforms = { windows: ".ps1", unix: ".sh" } as const;
const modes = Object.keys(paceModes) as ProviderPacing["mode"][];
const displayNumber = (value: number) => Number.isFinite(value) ? value : "";

export function ProviderInstallPreview({ providerId, platform }: {
  providerId: ProviderId;
  platform: InstallPlatform;
}) {
  const script = buildProviderInstallScript(providerId, platform);

  function download() {
    const url = URL.createObjectURL(new Blob([script.lines.join("\n") + "\n"], { type: "text/plain" }));
    const link = document.createElement("a");
    link.href = url;
    link.download = script.filename;
    link.click();
    window.setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  return (
    <>
      <ol className="provider-pacing-script" aria-label={script.filename}>
        {script.lines.map((line, index) => <li key={index}><code>{line}</code></li>)}
      </ol>
      <button type="button" onClick={download}>Download Script</button>
    </>
  );
}

function InstallDialog({ providerId, initialPlatform, onClose }: {
  providerId: ProviderId;
  initialPlatform: InstallPlatform;
  onClose: () => void;
}) {
  const [platform, setPlatform] = useState(initialPlatform);
  const dialog = useRef<HTMLDialogElement>(null);
  const title = useId();
  const preview = useId();

  // eslint-disable-next-line no-restricted-syntax -- open the native dialog on mount.
  useEffect(() => {
    if (!dialog.current?.open) dialog.current?.showModal();
  }, []);

  return (
    <dialog ref={dialog} aria-labelledby={title} onClose={onClose}>
      <h3 id={title}>{providerNames[providerId]} setup script</h3>
      <div role="tablist" aria-label="Script format" className="provider-pacing-pills">
        {(["windows", "unix"] as const).map((option) => (
          <button key={option} type="button" role="tab" id={`${preview}-${option}`}
            aria-selected={platform === option} aria-controls={preview}
            tabIndex={platform === option ? 0 : -1} onClick={() => setPlatform(option)}
            onKeyDown={(event) => {
              if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
              event.preventDefault();
              const next = event.key === "Home" ? "windows" : event.key === "End" ? "unix"
                : option === "windows" ? "unix" : "windows";
              setPlatform(next);
              document.getElementById(`${preview}-${next}`)?.focus();
            }}>
            {platforms[option]}
          </button>
        ))}
      </div>
      <div id={preview} role="tabpanel" aria-labelledby={`${preview}-${platform}`}>
        <ProviderInstallPreview providerId={providerId} platform={platform} />
      </div>
      <form method="dialog"><button>Close</button></form>
    </dialog>
  );
}

export interface ProviderPacingAndInstallPanelProps {
  value?: ProviderPacingConfig;
  draft?: ProviderPacingConfig;
  onDraftChange?: (draft: ProviderPacingConfig) => void;
  onApply?: (value: ProviderPacingConfig) => void;
  platform?: InstallPlatform;
  /// Used % per provider, oldest first. A provider without real readings shows `—`.
  usageHistory?: Readonly<Record<string, readonly (number | null)[] | undefined>>;
}

export function ProviderPacingAndInstallPanel({
  value, draft: suppliedDraft, onDraftChange, onApply, platform = "windows", usageHistory,
}: ProviderPacingAndInstallPanelProps) {
  const [localValue, setLocalValue] = useState(createDefaultProviderPacing);
  const [localDraft, setLocalDraft] = useState<ProviderPacingConfig>();
  const [dialogProvider, setDialogProvider] = useState<ProviderId>();
  const [copyStatus, setCopyStatus] = useState<{ id: ProviderId; message: string }>();
  const heading = useId();
  const saved = value ?? localValue;
  const draft = suppliedDraft ?? localDraft ?? saved;
  const rowIds = pacingProviderIds(saved, draft);
  const dirty = isProviderPacingDirty(saved, draft);
  const valid = rowIds.every((id) => validateProviderPacing(draft[id] ?? createDefaultProviderPacingEntry(), saved[id]).length === 0);

  function setDraft(next: ProviderPacingConfig) {
    setLocalDraft(next);
    onDraftChange?.(next);
  }

  async function copy(id: ProviderId, command: string) {
    try {
      await navigator.clipboard.writeText(command);
      setCopyStatus({ id, message: "Copied." });
    } catch {
      setCopyStatus({ id, message: "Clipboard unavailable. Select the command to copy it." });
    }
  }

  return (
    <section className="provider-pacing" aria-labelledby={heading}>
      <h2 id={heading}>Provider pacing and setup</h2>
      {rowIds.map((id) => {
        const pacing = draft[id] ?? createDefaultProviderPacingEntry();
        const reserveWarning = reserve5hWarning(pacing.reserve5hPct);
        const reserveWarnId = `${heading}-${id}-reserve-warn`;
        const errors = validateProviderPacing(pacing, saved[id]);
        const builtIn = isBuiltInProviderId(id);
        const command = builtIn ? buildProviderInstallScript(id, platform).command : null;
        const update = (patch: Partial<ProviderPacing>) => setDraft({ ...draft, [id]: { ...pacing, ...patch } });
        return (
          <fieldset key={id} data-provider-id={id}>
            <legend>{providerDisplayName(id)}</legend>
            <div className="provider-pacing-history">
              <span>Usage history </span>
              <InlineSparkline values={usageHistory?.[id]} max={100}
                label={`${providerDisplayName(id)} usage history`} unknownReason="No usage history available" />
            </div>
            <div className="provider-pacing-controls">
              <div>
                <span id={`${heading}-${id}-mode`}>Pace mode</span>
                <div role="group" aria-labelledby={`${heading}-${id}-mode`} className="provider-pacing-pills">
                  {modes.map((mode) => (
                    <button key={mode} type="button" aria-pressed={mode === pacing.mode}
                      onClick={() => update({ mode })}>{paceModes[mode]}</button>
                  ))}
                </div>
              </div>
              <label>Keep free (5h) %
                <input type="number" min={0} max={100} step="any"
                  aria-describedby={reserveWarning ? reserveWarnId : undefined}
                  value={displayNumber(pacing.reserve5hPct)}
                  onChange={(event) => update({ reserve5hPct: event.currentTarget.valueAsNumber })} />
              </label>
              <label>Hard Cap %
                <input type="number" min={50} max={100} step="any" value={displayNumber(pacing.hardCapPct)}
                  onChange={(event) => update({ hardCapPct: event.currentTarget.valueAsNumber })} />
              </label>
              <div>
                <label>Max Parallel Streams
                  <input type="number" min={1} max={MAX_PARALLEL_STREAMS} step={1} disabled={pacing.maxParallelStreams === null}
                    value={pacing.maxParallelStreams === null ? "" : displayNumber(pacing.maxParallelStreams)}
                    onChange={(event) => update({ maxParallelStreams: event.currentTarget.valueAsNumber })} />
                </label>
                <label className="provider-pacing-unlimited">
                  <input type="checkbox" checked={pacing.maxParallelStreams === null}
                    onChange={(event) => update({ maxParallelStreams: event.currentTarget.checked ? null : 1 })} />
                  ∞ Unlimited
                </label>
              </div>
            </div>
            {reserveWarning && (
              <p id={reserveWarnId} className="provider-pacing-reserve-warn" role="status" data-testid={`reserve-5h-warn-${id}`}>
                {reserveWarning}
              </p>
            )}
            {errors.length > 0 && <ul className="provider-pacing-errors">{errors.map((error) => <li key={error}>{error}</li>)}</ul>}
            {builtIn && command && (
              <div className="provider-pacing-install">
                <span>{id === "bonsai" ? "Run MCP harness" : "Install CLI"}</span>
                <code>{command}</code>
                <button type="button" onClick={() => void copy(id, command)}>Copy</button>
                <button type="button" onClick={() => setDialogProvider(id)}>Run as Script</button>
                {copyStatus?.id === id && <span role="status">{copyStatus.message}</span>}
              </div>
            )}
          </fieldset>
        );
      })}
      {dirty && (
        <div className="provider-pacing-actions">
          <button type="button" disabled={!valid} onClick={() => {
            onApply?.(draft);
            setLocalValue(draft);
            setLocalDraft(undefined);
          }}>Apply</button>
          <button type="button" onClick={() => setDraft(saved)}>Reset</button>
        </div>
      )}
      {dialogProvider && <InstallDialog providerId={dialogProvider} initialPlatform={platform}
        onClose={() => setDialogProvider(undefined)} />}
    </section>
  );
}
