// Guided First-Run Onboarding Modal:
// - Step 1: Experience level cards (New / Vibe Coder / Pro) + "Skip -> Vibe Coder" (or Cancel/Close when reopened)
// - Step 2 (Pro): Operator Envelope Preview (Granular Hooks with "Involves: <commands>",
//   Hardware RAM/CPU/Storage gates, Max Parallel Test & Build Runs + Open PR / Queue Cap
//   with raw draft-text numeric inputs that clamp/commit on blur or submit + instant presets,
//   and Tailscale Envs).
import { useEffect, useReducer, useRef, useState, type FormEvent, type RefObject } from "react";
import {
  clampInt, countActiveHooks, CPU_GATE_PRESETS, DISK_GATE_PRESETS, EXPERIENCE_MODES, MODE_LABELS, MODE_META,
  OPEN_PR_CAP_PRESETS, PARALLEL_RUNS_PRESETS, PRO_HOOK_DEFS, RAM_GATE_PRESETS,
  type ExperienceMode, type ProHookKey, type ProOperatorEnvelope,
} from "./shellState";
import { CheckComputerCard, FirstProjectCard } from "./components/onboarding/ReadinessCards";

export type GateField = "ramGatePct" | "cpuGatePct" | "diskFreeGb" | "maxParallelRuns" | "openPrQueueCap";
export type GateDrafts = Record<GateField, string>;

export interface GateEditorState {
  envelope: ProOperatorEnvelope;
  drafts: GateDrafts;
}

export type GateEditorAction =
  | { type: "reset"; envelope: ProOperatorEnvelope }
  | { type: "draft"; field: GateField; raw: string }
  | { type: "commit"; field: GateField }
  | { type: "commitAll" }
  | { type: "preset"; field: "ramGatePct"; value: number }
  | { type: "preset"; field: "cpuGatePct"; value: number | "off" }
  | { type: "preset"; field: "diskFreeGb"; value: number | "auto" }
  | { type: "preset"; field: "maxParallelRuns"; value: number | "auto" }
  | { type: "preset"; field: "openPrQueueCap"; value: number | "unlimited" }
  | { type: "toggleHook"; key: ProHookKey }
  | { type: "toggleAllHooks" }
  | { type: "setTailscaleEnabled"; value: boolean }
  | { type: "setTailscaleHosts"; value: string }
  | { type: "setTailscalePhoneBridge"; value: boolean };

const ALL_GATE_FIELDS: readonly GateField[] = [
  "ramGatePct",
  "cpuGatePct",
  "diskFreeGb",
  "maxParallelRuns",
  "openPrQueueCap",
];

export function draftsFromEnvelope(env: ProOperatorEnvelope): GateDrafts {
  return {
    ramGatePct: String(env.ramGatePct),
    cpuGatePct: env.cpuGatePct === "off" ? "" : String(env.cpuGatePct),
    diskFreeGb: env.diskFreeGb === "auto" ? "" : String(env.diskFreeGb),
    maxParallelRuns: env.maxParallelRuns === "auto" ? "" : String(env.maxParallelRuns),
    openPrQueueCap: env.openPrQueueCap === "unlimited" ? "" : String(env.openPrQueueCap),
  };
}

export function createGateEditorState(envelope: ProOperatorEnvelope): GateEditorState {
  return { envelope, drafts: draftsFromEnvelope(envelope) };
}

export function commitGateField(state: GateEditorState, field: GateField): GateEditorState {
  const raw = state.drafts[field].trim();
  const { envelope, drafts } = state;

  switch (field) {
    case "ramGatePct": {
      const next = raw === "" ? envelope.ramGatePct : clampInt(Number(raw), 50, 98, envelope.ramGatePct);
      return {
        envelope: { ...envelope, ramGatePct: next },
        drafts: { ...drafts, ramGatePct: String(next) },
      };
    }
    case "cpuGatePct": {
      if (raw === "") {
        return {
          envelope: { ...envelope, cpuGatePct: "off" },
          drafts: { ...drafts, cpuGatePct: "" },
        };
      }
      const fallback = envelope.cpuGatePct === "off" ? 85 : envelope.cpuGatePct;
      const next = clampInt(Number(raw), 50, 100, fallback);
      return {
        envelope: { ...envelope, cpuGatePct: next },
        drafts: { ...drafts, cpuGatePct: String(next) },
      };
    }
    case "diskFreeGb": {
      if (raw === "") {
        return {
          envelope: { ...envelope, diskFreeGb: "auto" },
          drafts: { ...drafts, diskFreeGb: "" },
        };
      }
      const fallback = envelope.diskFreeGb === "auto" ? 25 : envelope.diskFreeGb;
      const next = clampInt(Number(raw), 5, 500, fallback);
      return {
        envelope: { ...envelope, diskFreeGb: next },
        drafts: { ...drafts, diskFreeGb: String(next) },
      };
    }
    case "maxParallelRuns": {
      if (raw === "") {
        return {
          envelope: { ...envelope, maxParallelRuns: "auto" },
          drafts: { ...drafts, maxParallelRuns: "" },
        };
      }
      const fallback = envelope.maxParallelRuns === "auto" ? 2 : envelope.maxParallelRuns;
      const next = clampInt(Number(raw), 1, 16, fallback);
      return {
        envelope: { ...envelope, maxParallelRuns: next },
        drafts: { ...drafts, maxParallelRuns: String(next) },
      };
    }
    case "openPrQueueCap": {
      if (raw === "") {
        return {
          envelope: { ...envelope, openPrQueueCap: "unlimited" },
          drafts: { ...drafts, openPrQueueCap: "" },
        };
      }
      const fallback = envelope.openPrQueueCap === "unlimited" ? 10 : envelope.openPrQueueCap;
      const next = clampInt(Number(raw), 1, 50, fallback);
      return {
        envelope: { ...envelope, openPrQueueCap: next },
        drafts: { ...drafts, openPrQueueCap: String(next) },
      };
    }
  }
}

export function commitAllGateDrafts(state: GateEditorState): GateEditorState {
  return ALL_GATE_FIELDS.reduce((acc, field) => commitGateField(acc, field), state);
}

export function gateEditorReducer(state: GateEditorState, action: GateEditorAction): GateEditorState {
  switch (action.type) {
    case "reset":
      return createGateEditorState(action.envelope);
    case "draft":
      return { ...state, drafts: { ...state.drafts, [action.field]: action.raw } };
    case "commit":
      return commitGateField(state, action.field);
    case "commitAll":
      return commitAllGateDrafts(state);
    case "preset": {
      const nextEnv = { ...state.envelope, [action.field]: action.value } as ProOperatorEnvelope;
      return { envelope: nextEnv, drafts: draftsFromEnvelope(nextEnv) };
    }
    case "toggleHook":
      return {
        ...state,
        envelope: {
          ...state.envelope,
          hooks: { ...state.envelope.hooks, [action.key]: !state.envelope.hooks[action.key] },
        },
      };
    case "toggleAllHooks": {
      const nextVal = countActiveHooks(state.envelope.hooks) !== PRO_HOOK_DEFS.length;
      return {
        ...state,
        envelope: {
          ...state.envelope,
          hooks: {
            preToolSafety: nextVal,
            secretRedaction: nextVal,
            quotaPacing: nextVal,
            resourceMeter: nextVal,
            autoCompact: nextVal,
          },
        },
      };
    }
    case "setTailscaleEnabled":
      return { ...state, envelope: { ...state.envelope, tailscaleEnabled: action.value } };
    case "setTailscaleHosts":
      return { ...state, envelope: { ...state.envelope, tailscaleHosts: action.value.slice(0, 240) } };
    case "setTailscalePhoneBridge":
      return { ...state, envelope: { ...state.envelope, tailscalePhoneBridge: action.value } };
  }
}

export const FOCUSABLE_SELECTOR =
  'button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

export interface FocusableElementLike {
  focus: () => void;
  isConnected?: boolean;
}

export interface ModalContainerLike extends FocusableElementLike {
  querySelectorAll(selector: string): Iterable<FocusableElementLike> | ArrayLike<FocusableElementLike>;
  contains?(node: unknown): boolean;
}

export function getFocusableElements(container: ModalContainerLike | null): FocusableElementLike[] {
  if (!container) return [];
  return Array.from(container.querySelectorAll(FOCUSABLE_SELECTOR));
}

export function focusModalOnOpen(container: ModalContainerLike | null): FocusableElementLike | null {
  if (!container) return null;
  const focusables = getFocusableElements(container);
  const target = focusables[0] ?? container;
  target.focus();
  return target;
}

export function restoreModalFocus(
  returnFocusEl: FocusableElementLike | null,
  fallbackEl: FocusableElementLike | null,
): FocusableElementLike | null {
  const target = returnFocusEl && returnFocusEl.isConnected !== false
    ? returnFocusEl
    : fallbackEl && fallbackEl.isConnected !== false
      ? fallbackEl
      : null;
  if (target) target.focus();
  return target;
}

export function handleModalKeyDown(
  e: { key: string; shiftKey?: boolean; preventDefault: () => void },
  container: ModalContainerLike | null,
  activeElement: unknown,
  onClose: () => void,
): "escape" | "trap" | "none" {
  if (e.key === "Escape") {
    e.preventDefault();
    onClose();
    return "escape";
  }
  if (e.key !== "Tab" || !container) return "none";
  const focusables = getFocusableElements(container);
  if (focusables.length === 0) {
    e.preventDefault();
    container.focus();
    return "trap";
  }
  const first = focusables[0];
  const last = focusables[focusables.length - 1];
  const inside = container.contains
    ? container.contains(activeElement)
    : focusables.includes(activeElement as FocusableElementLike);
  if (e.shiftKey) {
    if (!inside || activeElement === first) {
      e.preventDefault();
      last.focus();
      return "trap";
    }
  } else if (!inside || activeElement === last) {
    e.preventDefault();
    first.focus();
    return "trap";
  }
  return "none";
}

export interface OnboardingModalProps {
  open: boolean;
  isReopen?: boolean;
  initialMode: ExperienceMode;
  initialEnvelope: ProOperatorEnvelope;
  initialStep?: 1 | 2;
  returnFocusRef?: RefObject<HTMLButtonElement>;
  onComplete: (mode: ExperienceMode, proEnvelope: ProOperatorEnvelope) => void;
  onSkip: () => void;
  onCancel?: () => void;
  /** Saves a first project in the picked folder and opens its thread; resolves to an error line or null. */
  onStartProject?: (workspace: string) => Promise<string | null>;
}

export function OnboardingModal({
  open, isReopen = false, initialMode, initialEnvelope, initialStep = 1,
  returnFocusRef, onComplete, onSkip, onCancel, onStartProject,
}: OnboardingModalProps) {
  const [selectedMode, setSelectedMode] = useState<ExperienceMode>(initialMode);
  const [step, setStep] = useState<1 | 2>(initialStep);
  const [gateState, rawDispatch] = useReducer(gateEditorReducer, initialEnvelope, createGateEditorState);
  const { envelope, drafts } = gateState;
  const dirtyRef = useRef(false);
  const dispatch = (action: GateEditorAction) => {
    dirtyRef.current = action.type !== "reset";
    rawDispatch(action);
  };

  const modalRef = useRef<HTMLDivElement | null>(null);
  const previousFocusRef = useRef<FocusableElementLike | null>(null);
  const wasOpenRef = useRef<boolean>(false);

  const handleCancel = onCancel ?? onSkip;
  const cancelRef = useRef(handleCancel);
  cancelRef.current = handleCancel;

  // Sync draft state when opening (or when daemon hydration lands before editing), and manage focus.
  useEffect(() => {
    if (open && !wasOpenRef.current) {
      setSelectedMode(initialMode);
      setStep(initialStep);
      dirtyRef.current = false;
      rawDispatch({ type: "reset", envelope: initialEnvelope });
      if (typeof document !== "undefined") {
        previousFocusRef.current = document.activeElement as FocusableElementLike | null;
      }
      focusModalOnOpen(modalRef.current);
    } else if (open && wasOpenRef.current && !dirtyRef.current) {
      rawDispatch({ type: "reset", envelope: initialEnvelope });
    } else if (!open && wasOpenRef.current) {
      restoreModalFocus(returnFocusRef?.current ?? null, previousFocusRef.current);
      previousFocusRef.current = null;
    }
    wasOpenRef.current = open;
  }, [open, initialMode, initialStep, initialEnvelope, returnFocusRef]);

  // Escape-to-close and Tab focus containment while open.
  useEffect(() => {
    if (!open || typeof document === "undefined") return undefined;
    const onKeyDown = (e: KeyboardEvent) => {
      handleModalKeyDown(e, modalRef.current, document.activeElement, () => cancelRef.current());
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [open]);

  if (!open) return null;

  const activeHookCount = countActiveHooks(envelope.hooks);
  const allHooksOn = activeHookCount === PRO_HOOK_DEFS.length;

  const handlePrimary = () => {
    if (step === 1 && selectedMode === "pro") {
      setStep(2);
      return;
    }
    const committed = commitAllGateDrafts(gateState);
    dispatch({ type: "commitAll" });
    onComplete(selectedMode, committed.envelope);
  };

  const handleSubmit = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    handlePrimary();
  };

  const stepLabel = step === 1 ? "Step 1 of 2" : "Step 2 of 2 · Pro";
  const heading = step === 1 ? "Choose your experience level" : "Pro operator envelope preview";
  const subtitle = step === 1
    ? "Pick how much telemetry and control you want. You can switch modes anytime from the header."
    : "Review granular hooks, hardware gates, parallel caps, and Tailscale envs before entering Pro mode.";

  const primaryLabel = step === 1
    ? selectedMode === "pro"
      ? "Continue \u2192"
      : `Start in ${MODE_LABELS[selectedMode]}`
    : "Finish Setup";

  return (
    <div className="onboarding-backdrop" role="dialog" aria-modal="true" aria-labelledby="onboarding-title">
      <div className="onboarding-modal" ref={modalRef} tabIndex={-1}>
        <form className="onboarding-form" onSubmit={handleSubmit}>
          <header className="onboarding-head">
            <div className="onboarding-head-top">
              <div className="onboarding-eyebrow">
                <span className="chip ok mono">{stepLabel}</span>
                <span className="chip mono">100% Local</span>
              </div>
              {isReopen && (
                <button
                  type="button"
                  className="fw-icon-btn onboarding-close"
                  aria-label="Close onboarding"
                  title="Close"
                  onClick={handleCancel}
                >
                  {"\u00d7"}
                </button>
              )}
            </div>
            <h2 className="onboarding-title" id="onboarding-title">{heading}</h2>
            <p className="onboarding-sub">{subtitle}</p>
          </header>

          <div className="onboarding-body">
            {step === 1 && (
              <div className="ob-mode-grid" role="radiogroup" aria-label="Choose your experience level">
                {EXPERIENCE_MODES.map((m) => {
                  const meta = MODE_META[m];
                  const selected = selectedMode === m;
                  return (
                    <button
                      key={m}
                      type="button"
                      role="radio"
                      aria-checked={selected}
                      className={`ob-mode-card${selected ? " is-selected" : ""}`}
                      data-ob-mode={m}
                      onClick={() => setSelectedMode(m)}
                    >
                      <div className="ob-mode-card-top">
                        <span className="ob-mode-title-group">
                          <span className="ob-mode-title">{meta.label}</span>
                          <span className={`chip${m === "new" ? " ok" : m === "pro" ? " burn-highest" : ""}`}>
                            {meta.badge}
                          </span>
                        </span>
                        <span className="ob-mode-radio" aria-hidden="true" />
                      </div>
                      <p className="ob-mode-desc">{meta.cardDesc}</p>
                    </button>
                  );
                })}
              </div>
            )}
            {step === 1 && (
              <div className="ob-pro-stack">
                <CheckComputerCard />
                {onStartProject && <FirstProjectCard onStart={onStartProject} />}
              </div>
            )}

            {step === 2 && (
              <div className="ob-pro-stack">
                {/* 1. Granular Hooks & Pre-Tools */}
                <section className="ob-section" aria-label="Granular Hooks and Pre-Tools">
                  <div className="ob-section-head">
                    <h3 className="ob-section-title">Granular Hooks &amp; Pre-Tools</h3>
                    <span className="chip ok mono">{activeHookCount}/{PRO_HOOK_DEFS.length} Hooks Configured</span>
                  </div>
                  <div className="ob-option-row">
                    <div>
                      <div className="ob-option-name">Master Pre-Tool &amp; Safety Hooks</div>
                      <div className="ob-option-sub">Toggle all automatic pre-tool interceptors together.</div>
                    </div>
                    <button
                      type="button"
                      role="switch"
                      aria-checked={allHooksOn}
                      aria-label="Toggle master hooks"
                      className={`fw-switch${allHooksOn ? " is-on" : ""}`}
                      onClick={() => dispatch({ type: "toggleAllHooks" })}
                    />
                  </div>
                  <div className="ob-hook-list">
                    {PRO_HOOK_DEFS.map((hook) => {
                      const checked = envelope.hooks[hook.key];
                      return (
                        <div key={hook.key} className="ob-hook-item">
                          <div className="ob-hook-main">
                            <div className="ob-option-name">{hook.label}</div>
                            <div className="ob-option-sub">{hook.description}</div>
                            <div className="ob-hook-involves">
                              <span className="ob-hook-involves-lbl">Involves:</span> {hook.involves}
                            </div>
                          </div>
                          <button
                            type="button"
                            role="switch"
                            aria-checked={checked}
                            aria-label={hook.label}
                            className={`fw-switch${checked ? " is-on" : ""}`}
                            onClick={() => dispatch({ type: "toggleHook", key: hook.key })}
                          />
                        </div>
                      );
                    })}
                  </div>
                </section>

                {/* 2. Hardware & Resource Gates */}
                <section className="ob-section" aria-label="Hardware and Resource Gates">
                  <div className="ob-section-head">
                    <h3 className="ob-section-title">Hardware &amp; Resource Gates</h3>
                    <span className="chip mono">
                      RAM {envelope.ramGatePct}% · CPU {envelope.cpuGatePct === "off" ? "Off" : `${envelope.cpuGatePct}%`} · Disk{" "}
                      {envelope.diskFreeGb === "auto" ? "Auto" : `${envelope.diskFreeGb}GB`}
                    </span>
                  </div>

                  <div className="ob-gate-grid">
                    {/* RAM Gate */}
                    <div className="ob-gate-block">
                      <div className="ob-gate-head">
                        <label htmlFor="ob-ram-gate" className="ob-gate-label">RAM Gate %</label>
                        <span className="chip mono">{envelope.ramGatePct}%</span>
                      </div>
                      <div className="ob-num-row">
                        <input
                          id="ob-ram-gate"
                          className="ob-num-input mono"
                          type="number"
                          min={50}
                          max={98}
                          value={drafts.ramGatePct}
                          onChange={(e) => dispatch({ type: "draft", field: "ramGatePct", raw: e.target.value })}
                          onBlur={() => dispatch({ type: "commit", field: "ramGatePct" })}
                        />
                        <div className="ob-presets" role="group" aria-label="RAM gate presets">
                          {RAM_GATE_PRESETS.map((v) => (
                            <button
                              key={v}
                              type="button"
                              className={`ob-preset-btn${envelope.ramGatePct === v ? " is-active" : ""}`}
                              onClick={() => dispatch({ type: "preset", field: "ramGatePct", value: v })}
                            >
                              {v}%
                            </button>
                          ))}
                        </div>
                      </div>
                    </div>

                    {/* CPU Gate */}
                    <div className="ob-gate-block">
                      <div className="ob-gate-head">
                        <label htmlFor="ob-cpu-gate" className="ob-gate-label">CPU Gate %</label>
                        <span className="chip mono">{envelope.cpuGatePct === "off" ? "Off" : `${envelope.cpuGatePct}%`}</span>
                      </div>
                      <div className="ob-num-row">
                        <input
                          id="ob-cpu-gate"
                          className="ob-num-input mono"
                          type="number"
                          min={50}
                          max={100}
                          value={drafts.cpuGatePct}
                          placeholder="Off"
                          onChange={(e) => dispatch({ type: "draft", field: "cpuGatePct", raw: e.target.value })}
                          onBlur={() => dispatch({ type: "commit", field: "cpuGatePct" })}
                        />
                        <div className="ob-presets" role="group" aria-label="CPU gate presets">
                          {CPU_GATE_PRESETS.map((v) => (
                            <button
                              key={String(v)}
                              type="button"
                              className={`ob-preset-btn${envelope.cpuGatePct === v ? " is-active" : ""}`}
                              onClick={() => dispatch({ type: "preset", field: "cpuGatePct", value: v })}
                            >
                              {v === "off" ? "Off" : `${v}%`}
                            </button>
                          ))}
                        </div>
                      </div>
                    </div>

                    {/* Storage / Disk Free Gate */}
                    <div className="ob-gate-block">
                      <div className="ob-gate-head">
                        <label htmlFor="ob-disk-gate" className="ob-gate-label">Storage / Disk Free Gate</label>
                        <span className="chip mono">{envelope.diskFreeGb === "auto" ? "Auto" : `${envelope.diskFreeGb} GB min`}</span>
                      </div>
                      <div className="ob-num-row">
                        <input
                          id="ob-disk-gate"
                          className="ob-num-input mono"
                          type="number"
                          min={5}
                          max={500}
                          value={drafts.diskFreeGb}
                          placeholder="Auto"
                          onChange={(e) => dispatch({ type: "draft", field: "diskFreeGb", raw: e.target.value })}
                          onBlur={() => dispatch({ type: "commit", field: "diskFreeGb" })}
                        />
                        <div className="ob-presets" role="group" aria-label="Storage gate presets">
                          {DISK_GATE_PRESETS.map((v) => (
                            <button
                              key={String(v)}
                              type="button"
                              className={`ob-preset-btn${envelope.diskFreeGb === v ? " is-active" : ""}`}
                              onClick={() => dispatch({ type: "preset", field: "diskFreeGb", value: v })}
                            >
                              {v === "auto" ? "Auto" : `${v} GB`}
                            </button>
                          ))}
                        </div>
                      </div>
                    </div>

                    {/* Max Parallel Test & Build Runs */}
                    <div className="ob-gate-block">
                      <div className="ob-gate-head">
                        <label htmlFor="ob-parallel-runs" className="ob-gate-label">Max Parallel Test &amp; Build Runs</label>
                        <span className="chip mono">
                          {envelope.maxParallelRuns === "auto" ? "Auto" : `${envelope.maxParallelRuns} runs`}
                        </span>
                      </div>
                      <div className="ob-num-row">
                        <input
                          id="ob-parallel-runs"
                          className="ob-num-input mono"
                          type="number"
                          min={1}
                          max={16}
                          value={drafts.maxParallelRuns}
                          placeholder="Auto"
                          onChange={(e) => dispatch({ type: "draft", field: "maxParallelRuns", raw: e.target.value })}
                          onBlur={() => dispatch({ type: "commit", field: "maxParallelRuns" })}
                        />
                        <div className="ob-presets" role="group" aria-label="Max parallel test and build runs presets">
                          {PARALLEL_RUNS_PRESETS.map((v) => (
                            <button
                              key={String(v)}
                              type="button"
                              className={`ob-preset-btn${envelope.maxParallelRuns === v ? " is-active" : ""}`}
                              onClick={() => dispatch({ type: "preset", field: "maxParallelRuns", value: v })}
                            >
                              {v === "auto" ? "Auto" : String(v)}
                            </button>
                          ))}
                        </div>
                      </div>
                    </div>

                    {/* Open PR / Queue Cap */}
                    <div className="ob-gate-block">
                      <div className="ob-gate-head">
                        <label htmlFor="ob-pr-cap" className="ob-gate-label">Open PR / Queue Cap</label>
                        <span className="chip mono">
                          {envelope.openPrQueueCap === "unlimited" ? "Unlimited" : `${envelope.openPrQueueCap} PRs`}
                        </span>
                      </div>
                      <div className="ob-num-row">
                        <input
                          id="ob-pr-cap"
                          className="ob-num-input mono"
                          type="number"
                          min={1}
                          max={50}
                          value={drafts.openPrQueueCap}
                          placeholder="Unlimited"
                          onChange={(e) => dispatch({ type: "draft", field: "openPrQueueCap", raw: e.target.value })}
                          onBlur={() => dispatch({ type: "commit", field: "openPrQueueCap" })}
                        />
                        <div className="ob-presets" role="group" aria-label="Open PR and queue cap presets">
                          {OPEN_PR_CAP_PRESETS.map((v) => (
                            <button
                              key={String(v)}
                              type="button"
                              className={`ob-preset-btn${envelope.openPrQueueCap === v ? " is-active" : ""}`}
                              onClick={() => dispatch({ type: "preset", field: "openPrQueueCap", value: v })}
                            >
                              {v === "unlimited" ? "Unlimited" : String(v)}
                            </button>
                          ))}
                        </div>
                      </div>
                    </div>
                  </div>
                </section>

                {/* 3. Tailscale Envs */}
                <section className="ob-section" aria-label="Tailscale Envs">
                  <div className="ob-section-head">
                    <h3 className="ob-section-title">Tailscale Envs</h3>
                    <span className={`chip mono${envelope.tailscaleEnabled ? " ok" : ""}`}>
                      {envelope.tailscaleEnabled ? "Mesh ON" : "Mesh OFF"}
                    </span>
                  </div>
                  <div className="ob-option-row">
                    <div>
                      <div className="ob-option-name">Tailscale Mesh Enabled</div>
                      <div className="ob-option-sub">Routes remote workers and mobile telemetry over your private tailnet.</div>
                    </div>
                    <button
                      type="button"
                      role="switch"
                      aria-checked={envelope.tailscaleEnabled}
                      aria-label="Tailscale Mesh Enabled"
                      className={`fw-switch${envelope.tailscaleEnabled ? " is-on" : ""}`}
                      onClick={() => dispatch({ type: "setTailscaleEnabled", value: !envelope.tailscaleEnabled })}
                    />
                  </div>
                  <div className="field">
                    <label htmlFor="ob-tailscale-hosts">Tailnet Hosts / MagicDNS</label>
                    <input
                      id="ob-tailscale-hosts"
                      type="text"
                      maxLength={240}
                      value={envelope.tailscaleHosts}
                      placeholder="workstation.tailnet.example, ci-node.tailnet.example"
                      onChange={(e) => dispatch({ type: "setTailscaleHosts", value: e.target.value })}
                    />
                  </div>
                  <div className="ob-option-row">
                    <div>
                      <div className="ob-option-name">Private Phone HTTPS Bridge</div>
                      <div className="ob-option-sub">Exposes TLS-pinned mobile approval dashboard over Tailscale Serve.</div>
                    </div>
                    <button
                      type="button"
                      role="switch"
                      aria-checked={envelope.tailscalePhoneBridge}
                      aria-label="Private Phone HTTPS Bridge"
                      className={`fw-switch${envelope.tailscalePhoneBridge ? " is-on" : ""}`}
                      onClick={() => dispatch({ type: "setTailscalePhoneBridge", value: !envelope.tailscalePhoneBridge })}
                    />
                  </div>
                </section>
              </div>
            )}
          </div>

          <footer className="onboarding-foot">
            {isReopen ? (
              <button type="button" className="btn" onClick={handleCancel}>
                Cancel
              </button>
            ) : (
              <button type="button" className="btn" onClick={onSkip}>
                Skip {"\u2192"} Vibe Coder
              </button>
            )}
            <div className="onboarding-foot-right">
              {step === 2 && (
                <button type="button" className="btn" onClick={() => setStep(1)}>
                  {"\u2190"} Back
                </button>
              )}
              <button type="submit" className="btn primary">
                {primaryLabel}
              </button>
            </div>
          </footer>
        </form>
      </div>
    </div>
  );
}
