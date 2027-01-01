import { ChatTarget } from "../live-chat/ChatTarget";
import { PromptInput, attachmentEvents } from "./PromptInput";
import { usePromptQueue } from "./usePromptQueue";
import { ThreadContextActions } from "../context-lifecycle/ThreadContextActions";
import { ThreadRouteFields, type RouteChoice } from "./ThreadRouteFields";
import { useThreadEffort } from "./useThreadEffort";
import { type ReplyToggle, useReplyDisclosure } from "../ReplyDisclosure";
import { memo, useEffect, useLayoutEffect, useRef, useState, type RefObject } from "react";
import "./orchestratorPage.css";
import type { SendMode } from "../../midTurn";
import { StreamInput, useDelegateSettings } from "../streamSettings";
import { ChatMessageContent } from "../ChatMessageContent";
import {
  AUTOMATIC_ORCHESTRATOR_LABEL,
  isOrchestratorLockedAutomatic,
  type UiComplexityMode,
} from "../../releaseUx";
import { SideChatsStrip, type SideChatItem } from "./SideChatsStrip";
import { DelegateActivityRow } from "./DelegateActivityRow";
import { TailList, useRepin } from "../../chatViewport";
import { HostBadge } from "../../HostBadge";
import { ThreadDensityToggle } from "../../ThreadDensityToggle";
import { resolveThreadDensityPreset, useCustomThreadLayout, useThreadDensity, type CustomThreadLayout, type ThreadDensity } from "../../threadDensity";
import {
  capStream,
  countUnread,
  DELEGATE_MODES,
  DELEGATE_STREAM_OPTIONS,
  deriveExecutionStage,
  escapeAction,
  formatCompactThreadLabel,
  formatStageSummary,
  formatStreamsOption,
  isNearBottom,
  loadStageCollapsed,
  saveStageCollapsed,
  showNewChip,
  type DelegateStreams,
  type ExecutionStageCardData,
  type ThreadPillItem,
  formatClarifyLabel,
  formatDelegateLabel,
  formatStatusPill,
  isReadOnly,
  ORCHESTRATOR_PAGE_CONFIG,
  pageLayout,
  type DelegateMode,
  type OrchestratorState,
  type SendPromptHandler,
  type StreamEntry,
} from "./orchestratorPageModel";

export interface OrchestratorPageViewProps {
  route?: RouteChoice;
  target?: OrchestratorPageProps["routeThread"];
  changeRoute?: (patch: RouteChoice) => void;
  modelPinned?: boolean;
  effortLevels?: readonly string[];
  layout: "fullscreen" | "split";
  state: OrchestratorState;
  entries: readonly StreamEntry[];
  draft: string;
  files?: readonly File[];
  onFilesChange?: (files: readonly File[]) => void;
  clarify: boolean;
  delegateMode: DelegateMode;
  alwaysDelegate?: boolean;
  onAlwaysDelegate?: (on: boolean) => void;
  delegateStreams: DelegateStreams;
  menuOpen?: boolean;
  unread?: number;
  atBottom?: boolean;
  streamRef?: RefObject<HTMLOListElement>;
  readOnly: boolean;
  sending?: boolean;
  notice?: string;
  resume?: () => void;
  failure?: ReturnType<typeof usePromptQueue>["failure"];
  error?: string;
  threadPills?: readonly ThreadPillItem[];
  onSelectThread?: (threadId: string) => void;
  executionStage?: ExecutionStageCardData | null;
  stageCollapsed?: boolean;
  onToggleStageCollapsed?: () => void;
  onBack?: () => void;
  onDraftChange?: (text: string) => void;
  onToggleClarify?: () => void;
  onToggleMenu?: () => void;
  onPickMode?: (m: DelegateMode) => void;
  onPickStreams?: (s: DelegateStreams) => void;
  onStreamScroll?: () => void;
  onJumpToBottom?: () => void;
  onSend?: (mode?: SendMode) => void;
  sideChats?: readonly SideChatItem[];
  /** The computer that runs the open thread. */
  hostName?: string | null;
  contextThreadId?: string;
  activeSideChatId?: string | null;
  onSelectSideChat?: (id: string, item: SideChatItem) => void;
  onInspectSubagents?: () => void;
  /** Active UI mode: Default/Creative/Vibe locks Orchestrator to Automatic without manual picker. */
  experienceMode?: UiComplexityMode;
  density?: ThreadDensity; onDensityChange?: (density: ThreadDensity) => void; customLayout?: CustomThreadLayout; // "text" (default) | "cards" | "custom"
}

export interface OrchestratorPageProps {
  syncDelegation?: boolean;
  routeThread?: { id: string; title?: string; model: string; provider: string; host_name?: string; effort?: string };
  /** Saves a thread's reasoning level. Null restores the default. Absent => the choice stays in this window. */
  onSaveEffort?: (id: string, effort: string | null) => Promise<void>;
  state: OrchestratorState;
  entries: readonly StreamEntry[];
  /** Host-injected write path. Absent => fail-closed read-only. */
  onSendPrompt?: SendPromptHandler;
  onBack?: () => void;
  /** Optional side-chat / subagent thread pills rendered in a compact header strip. */
  threadPills?: readonly ThreadPillItem[];
  onSelectThread?: (threadId: string) => void;
  /** Optional explicit inline execution/trace stage card; omit to derive from delegate entries, pass null to hide. */
  executionStage?: ExecutionStageCardData | null;
  /** Host sets this while a modal is open above the page so Escape never navigates away underneath it. */
  disableEscape?: boolean;
  viewportWidthPx?: number;
  sideChats?: readonly SideChatItem[];
  activeSideChatId?: string | null;
  onSelectSideChat?: (id: string, item: SideChatItem) => void;
  onInspectSubagents?: () => void;
  /** Active UI mode: Default/Creative/Vibe locks Orchestrator to Automatic without manual picker. */
  experienceMode?: UiComplexityMode;
}

/** Stable across live updates: a delegate's `seq` moves whenever messages are appended or prepended. */
const entryKey = (e: StreamEntry) => e.replyId ??
  (e.kind === "delegate" && e.agent ? `delegate:${e.agent}` : `${e.kind}|${e.createdAt ?? e.seq}`);

const StreamRow = memo(function StreamRow({ entry: e, density, ...disclosure }: { entry: StreamEntry; density?: ThreadDensity } & ReplyToggle) {
  if (e.kind === "delegate") return <DelegateActivityRow entry={e} />;
  const isPartial = e.kind === "orchestrator" && Boolean(e.partial);
  return (
    <li
      className={`orch-entry orch-${e.kind}${isPartial ? " orch-entry-partial" : ""}`}
      data-kind={e.kind}
      data-partial={isPartial ? "true" : undefined}
    >
      <ChatMessageContent {...e} disclosure={disclosure} />
    </li>
  );
});

export function OrchestratorPageView(p: OrchestratorPageViewProps) {
  const entries = capStream(p.entries);
  const pill = p.threadPills?.find(item => item.active);
  const thread = p.activeSideChatId ?? p.target?.id ?? pill?.id ?? "";
  const side = p.sideChats?.find(item => item.id === thread);
  const replyKey = (entry: StreamEntry) => entry.replyId ?? JSON.stringify([thread, entry.seq]);
  const output = useReplyDisclosure(
    "",
    entries.filter(e => e.kind === "orchestrator").map(e => ({
      id: replyKey(e),
      streaming: e.streaming ?? (e.status === "streaming" || e.status === "running" ||
        (!e.status && p.state.status === "running" && e === entries[entries.length - 1] &&
          !e.partial && !e.finishReason)),
    })),
  );
  const stage = p.executionStage;
  const stageCollapsed = Boolean(p.stageCollapsed);
  const stageTitle = stage?.title || ORCHESTRATOR_PAGE_CONFIG.defaultStageTitle;
  const lockedAuto = p.experienceMode !== undefined && isOrchestratorLockedAutomatic(p.experienceMode);
  const density: ThreadDensity = p.density ?? "text";
  const preset = resolveThreadDensityPreset(density, p.customLayout);
  return (
    <section
      className={`orch-page orch-${p.layout} orch-density-${preset}`}
      role="dialog"
      aria-modal={p.layout === "fullscreen" ? "true" : undefined}
      aria-label="Orchestrator"
      data-layout={p.layout} data-density={density}
    >
      <header className="orch-top" style={{ position: "sticky", top: 0 }}>
        <button type="button" className="orch-back" onClick={p.onBack}>← Back</button>
        <strong>Orchestrator</strong>
        <HostBadge name={p.hostName} className="orch-pill" />
        <span className={`orch-pill orch-${p.state.status}`} role="status">● {formatStatusPill(p.state)}</span>
        {output.toolbar}
        {p.onDensityChange && <ThreadDensityToggle density={density} onChange={p.onDensityChange} customLayout={p.customLayout} className="orch-density-toggle" />}
      </header>
      {p.contextThreadId && <ThreadContextActions key={p.contextThreadId} threadId={p.contextThreadId}
        disabled={p.sending || p.readOnly} />}
      {p.threadPills && p.threadPills.length > 0 && (
        <div className="orch-thread-strip" role="tablist" aria-label="Chat threads">
          {p.threadPills.map((pill) => {
            const fullTitle = pill.title || pill.id;
            const compactLabel = formatCompactThreadLabel(fullTitle, { isSubagent: pill.isSubagent });
            return (
              <button
                key={pill.id}
                type="button"
                role="tab"
                className={`orch-thread-pill${pill.active ? " is-active" : ""}${pill.isSubagent ? " is-subagent" : ""}`}
                aria-selected={Boolean(pill.active)}
                data-thread-id={pill.id}
                title={fullTitle}
                onClick={() => p.onSelectThread?.(pill.id)}
              >
                {compactLabel}
              </button>
            );
          })}
        </div>
      )}
      {p.readOnly && (
        <div className="orch-readonly" role="alert">
          Read-only: no write endpoint is wired. Prompts cannot be sent from this page.
        </div>
      )}
      <TailList as="ol" className="orch-stream" aria-live="polite" aria-label="Orchestrator events" listRef={p.streamRef} onScroll={p.onStreamScroll}
        items={entries} scope={p.activeSideChatId ?? thread} identity={entryKey}
        renderItem={e => <StreamRow key={entryKey(e)} entry={e} density={preset} {...output.props(replyKey(e))} />} />
      {p.error && (
        <div className="orch-error" role="alert">
          {p.error}
        </div>
      )}
      {stage && stage.items.length > 0 && (
        <section
          className={`orch-stage-card${stageCollapsed ? " is-collapsed" : ""}`}
          aria-label={stageTitle}
          data-stage-card="true"
          data-stage-collapsed={stageCollapsed ? "true" : "false"}
        >
          <div className="orch-stage-head">
            <div className="orch-stage-title-group">
              <span className="orch-stage-title">{stageTitle}</span>
              {stage.phase && <span className="orch-stage-phase">{stage.phase}</span>}
              <span className="orch-stage-count">{formatStageSummary(stage.items)}</span>
            </div>
            <button
              type="button"
              className="orch-stage-toggle"
              aria-expanded={!stageCollapsed}
              aria-controls={ORCHESTRATOR_PAGE_CONFIG.stageBodyId}
              onClick={p.onToggleStageCollapsed}
            >
              {stageCollapsed ? "Expand" : "Collapse"}
            </button>
          </div>
          {!stageCollapsed && (
            <ul className="orch-stage-list" id={ORCHESTRATOR_PAGE_CONFIG.stageBodyId}>
              {stage.items.map((item) => {
                const rawLabel = item.label || item.id;
                const compactLabel = formatCompactThreadLabel(rawLabel, { isSubagent: item.isSubagent ?? true });
                return (
                  <li key={item.id} className="orch-stage-item" data-stage-item-id={item.id}>
                    <span className="orch-stage-chip" title={rawLabel}>{compactLabel}</span>
                    {item.status && <span className="orch-stage-status">{item.status}</span>}
                    {item.detail && <span className="orch-stage-detail">{item.detail}</span>}
                  </li>
                );
              })}
            </ul>
          )}
        </section>
      )}
      {showNewChip(p.atBottom ?? true, p.unread ?? 0) && (
        <button type="button" className="orch-new-chip" onClick={p.onJumpToBottom}>↓ New{(p.unread ?? 0) > 1 ? ` (${p.unread})` : ""}</button>
      )}
      {p.sideChats && p.sideChats.length > 0 && p.onSelectSideChat && (
        <SideChatsStrip
          items={p.sideChats}
          activeId={p.activeSideChatId}
          onSelect={p.onSelectSideChat}
          onInspectSubagents={p.onInspectSubagents}
        />
      )}
      <footer className="orch-composer" {...attachmentEvents(p)}>
        <ChatTarget id={thread} host={p.hostName} title={p.target?.title || side?.title || (pill?.id === thread ? pill.title : null)}
          route={lockedAuto ? AUTOMATIC_ORCHESTRATOR_LABEL : [p.target?.provider,
            p.route?.model?.trim() || p.target?.model || side?.model || p.state.model, p.route?.effort ?? p.target?.effort].filter(Boolean).join(" · ")} />
        <div className="orch-pills" style={{ display: "flex", flexWrap: "nowrap", overflowX: "auto" }}>
          <button type="button" className="orch-pill-btn" aria-pressed={p.clarify} onClick={p.onToggleClarify} disabled={p.readOnly}>
            {formatClarifyLabel(p.clarify)}
          </button>
          {!lockedAuto && p.changeRoute && !p.readOnly &&
            <ThreadRouteFields route={p.route} changeRoute={p.changeRoute} modelPinned={p.modelPinned} levels={p.effortLevels} />}
          <span className="orch-delegate-wrap">
            {lockedAuto ? (
              <span
                className="orch-pill-btn"
                data-testid="orch-automatic-badge"
                data-orchestrator-locked="true"
              >
                Orchestrator: {AUTOMATIC_ORCHESTRATOR_LABEL}
              </span>
            ) : (
              <button type="button" className="orch-pill-btn" aria-haspopup="menu" aria-expanded={!!p.menuOpen} onClick={p.onToggleMenu} disabled={p.readOnly}>
                {formatDelegateLabel({ mode: p.delegateMode, streams: p.delegateStreams })} ▾
              </button>
            )}
          </span>
        </div>
        {!lockedAuto && p.menuOpen && !p.readOnly && (
          <div className="orch-menu" role="menu" aria-label="Auto-Delegate" data-presentation={p.layout === "fullscreen" ? "sheet" : "popover"}>
            <div className="orch-menu-group" role="group" aria-label="Streams">
              {DELEGATE_STREAM_OPTIONS.map((s) => (
                <button key={String(s)} type="button" role="menuitemradio" aria-checked={p.delegateStreams === s} className="orch-menu-item" onClick={() => p.onPickStreams?.(s)}>
                  {formatStreamsOption(s)}
                </button>
              ))}
            </div>
            <StreamInput label="Parallel workstreams" value={p.delegateStreams}
              onCommit={n => p.onPickStreams?.(n)} />
            {p.onAlwaysDelegate && <label className="orch-menu-item">
              <input type="checkbox" checked={!!p.alwaysDelegate} disabled={p.delegateMode === "off"}
                onChange={e => p.onAlwaysDelegate?.(e.target.checked)} /> Always delegate while on
            </label>}
            <div className="orch-menu-group" role="group" aria-label="Mode">
              {DELEGATE_MODES.map((m) => (
                <button key={m.value} type="button" role="menuitemradio" aria-checked={p.delegateMode === m.value} className="orch-menu-item" onClick={() => p.onPickMode?.(m.value)}>
                  {m.label}
                </button>
              ))}
            </div>
          </div>
        )}
        {p.notice && <div className="orch-queue" role="status">{p.notice}</div>}
        {p.resume && <div className="orch-queue" role="status">
          Queue paused after disconnect.
          <button type="button" className="orch-pill-btn" disabled={p.readOnly} onClick={p.resume}>Resume queue</button>
        </div>}
        {p.failure && <div className="orch-queue" role="alert">
          <span>{p.failure.reason}</span>
          <span className="orch-queue-text" title={p.failure.text}>{p.failure.text}</span>
          {p.failure.retry && <button type="button" className="orch-pill-btn" disabled={p.readOnly}
            onClick={p.failure.retry}>Retry steer</button>}
          <button type="button" className="orch-pill-btn" disabled={p.readOnly || !p.failure.restore}
            onClick={p.failure.restore}>Restore draft</button>
          <button type="button" className="orch-pill-btn" disabled={p.readOnly}
            onClick={p.failure.dismiss}>Dismiss</button>
        </div>}
        <PromptInput key={p.activeSideChatId ?? ""} {...p} />
      </footer>
    </section>
  );
}

export function OrchestratorPage(props: OrchestratorPageProps) {
  const readOnly = isReadOnly(props.onSendPrompt);
  const [choices, setChoices] = useState<Record<string, RouteChoice>>({});
  const thread = !props.activeSideChatId || props.activeSideChatId === props.routeThread?.id
    ? props.routeThread : undefined;
  const id = thread && ["auto", "codex", "claude", "agy", "gemini"].includes(thread.provider) ? thread.id : undefined;
  const typed = id ? choices[id] : undefined;
  const effort = useThreadEffort(id ? thread : undefined, typed?.model, props.onSaveEffort);
  const route = effort.saves ? { ...typed, effort: effort.shown } : typed;
  const [clarify, setClarify] = useState(false);
  const lockedAuto = props.experienceMode !== undefined && isOrchestratorLockedAutomatic(props.experienceMode);
  const { mode, streams, always, pick, syncError } = useDelegateSettings(!!props.syncDelegation && !readOnly);
  const target = props.activeSideChatId ?? thread?.id ?? null;
  const composer = usePromptQueue(target, effort.afterSave(props.onSendPrompt), props.activeSideChatId !== undefined);
  const initialWidth = props.viewportWidthPx ?? (typeof window !== "undefined" ? window.innerWidth : ORCHESTRATOR_PAGE_CONFIG.mobileBreakpointPx + 1);
  const [width, setWidth] = useState<number>(initialWidth);
  const [stageCollapsed, setStageCollapsed] = useState<boolean>(() =>
    loadStageCollapsed(pageLayout(initialWidth) === "fullscreen"),
  );

  const toggleStageCollapsed = () => {
    setStageCollapsed((prev) => {
      const next = !prev;
      saveStageCollapsed(next);
      return next;
    });
  };

  // eslint-disable-next-line no-restricted-syntax -- window resize listener, removed on cleanup.
  useEffect(() => {
    const track = props.viewportWidthPx === undefined && typeof window !== "undefined";
    const on = () => setWidth(window.innerWidth);
    if (track) window.addEventListener("resize", on);
    return () => { if (track) window.removeEventListener("resize", on); };
  }, [props.viewportWidthPx]);

  const send = (sendMode?: SendMode) => { jumpToBottom(); return composer.submit({
    clarify,
    delegate: lockedAuto
      ? { mode: "smart", streams: "auto", ...(always ? { always } : {}) }
      : { mode, streams, ...(always ? { always } : {}) },
    ...(!lockedAuto && route?.model?.trim() ? { model: route.model.trim() } : {}),
    ...(!lockedAuto && effort.toSend(typed?.effort)),
  }, sendMode); };

  const [menuOpen, setMenuOpen] = useState(false);
  const [density, setDensity] = useThreadDensity();
  const [customLayout] = useCustomThreadLayout();
  const [atBottom, setAtBottom] = useState(true);
  const [unread, setUnread] = useState(0);
  const streamRef = useRef<HTMLOListElement>(null);
  const atBottomRef = useRef(true);
  const seenSeq = useRef(-1);
  const { entries, onBack, disableEscape } = props;
  const shownTarget = useRef(target);
  useRepin(streamRef, atBottomRef);

  // Autoscroll stays on at bottom; scrolled up, incoming entries raise the "↓ New" chip.
  // Layout effect: a newly opened thread paints at the bottom, never jumping from the top.
  useLayoutEffect(() => {
    if (shownTarget.current !== target) { shownTarget.current = target; atBottomRef.current = true; setAtBottom(true); }
    const maxSeq = entries.reduce((a, e) => Math.max(a, e.seq), -1);
    if (atBottomRef.current) {
      const el = streamRef.current;
      if (el) el.scrollTop = el.scrollHeight;
      seenSeq.current = maxSeq;
      setUnread(0);
    } else {
      setUnread(countUnread(entries, seenSeq.current));
    }
  }, [entries, target]);

  const onStreamScroll = () => {
    const el = streamRef.current;
    if (!el) return;
    const near = isNearBottom(el);
    atBottomRef.current = near;
    setAtBottom(near);
    if (near) {
      seenSeq.current = entries.reduce((a, e) => Math.max(a, e.seq), seenSeq.current);
      setUnread(0);
    }
  };

  const jumpToBottom = () => {
    const el = streamRef.current;
    if (el) el.scrollTop = el.scrollHeight;
    atBottomRef.current = true;
    setAtBottom(true);
    seenSeq.current = entries.reduce((a, e) => Math.max(a, e.seq), seenSeq.current);
    setUnread(0);
  };

  // Escape closes the delegate menu first; with it closed, Escape goes back.
  // eslint-disable-next-line no-restricted-syntax -- document Escape listener, removed on cleanup.
  useEffect(() => {
    if (typeof document === "undefined") return;
    const on = (ev: globalThis.KeyboardEvent) => {
      if (ev.key !== "Escape" || ev.defaultPrevented || ev.isComposing || disableEscape) return;
      if (escapeAction(menuOpen && !readOnly) === "close-menu") { ev.stopPropagation(); setMenuOpen(false); }
      else onBack?.();
    };
    document.addEventListener("keydown", on);
    return () => document.removeEventListener("keydown", on);
  }, [menuOpen, onBack, disableEscape, readOnly]);

  const resolvedStage = props.executionStage === undefined
    ? deriveExecutionStage(props.entries)
    : props.executionStage;

  return (
    <OrchestratorPageView
      layout={pageLayout(props.viewportWidthPx ?? width)}
      state={props.state}
      route={route} target={thread}
      contextThreadId={thread?.id === target ? thread?.id : undefined}
      modelPinned={thread?.model !== "auto"}
      effortLevels={effort.levels}
      changeRoute={id ? patch => effort.saves && patch.effort !== undefined ? effort.pick(patch.effort)
        : setChoices(prev => ({ ...prev, [id]: { ...prev[id], ...patch } })) : undefined}
      entries={props.entries} draft={composer.draft}
      files={composer.files} onFilesChange={composer.onFilesChange}
      clarify={clarify} delegateMode={mode} delegateStreams={streams}
      readOnly={readOnly} sending={composer.sending}
      notice={composer.notice} resume={composer.resume} failure={composer.failure}
      error={composer.error ?? effort.error ?? syncError}
      threadPills={props.threadPills}
      onSelectThread={props.onSelectThread}
      executionStage={resolvedStage}
      stageCollapsed={stageCollapsed}
      onToggleStageCollapsed={toggleStageCollapsed}
      onBack={props.onBack}
      onDraftChange={composer.onDraftChange}
      onToggleClarify={() => setClarify((c) => !c)}
      menuOpen={menuOpen}
      unread={unread}
      atBottom={atBottom}
      streamRef={streamRef}
      onToggleMenu={() => setMenuOpen((o) => !o)}
      alwaysDelegate={always}
      onAlwaysDelegate={props.syncDelegation ? on => pick({ always: on }) : undefined}
      onPickMode={(m) => { pick({ mode: m }); if (m === "off") setMenuOpen(false); }}
      onPickStreams={(s) => { pick({ streams: s }); setMenuOpen(false); }}
      onStreamScroll={onStreamScroll}
      onJumpToBottom={jumpToBottom}
      onSend={send}
      sideChats={props.sideChats}
      hostName={thread?.host_name ?? props.sideChats?.find(chat => chat.id === props.activeSideChatId)?.hostName}
      activeSideChatId={props.activeSideChatId}
      onSelectSideChat={props.onSelectSideChat}
      onInspectSubagents={props.onInspectSubagents}
      experienceMode={props.experienceMode} density={density} onDensityChange={setDensity} customLayout={customLayout}
    />
  );
}
