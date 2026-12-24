import { useChatLayoutEffect } from "./useChatLayoutEffect";
import { TailList, useStickToBottom } from "../../chatViewport";
import { PendingAttachment, useAttachmentStore, useLiveChatAttachments, type AttachmentStore } from "./LiveChatAttachments";
import { COMPOSER_FILE_ACCEPT } from "../../composerUploads";
import { modelEffort } from "../../carbon";
import type { SendMode } from "../../midTurn";
import { type ReplyToggle, useReplyDisclosure } from "../ReplyDisclosure";
import { useId, useRef, useState, type ChangeEvent, type KeyboardEvent } from "react";
import "./live-chat.css";
import { ActivityCard, ChatMessageContent } from "../ChatMessageContent";
import "../orchestrator-page/orchestratorPage.css";
import { loadProviderConnectConfigs, validateProviderConfig } from "../provider-connect/providerConnectPanelModel";
import {
  AUTOMATIC_ORCHESTRATOR_LABEL,
  PUBLIC_BRAND_TITLE,
  isModelPickerVisibleInComposer,
  isOrchestratorLockedAutomatic,
  type UiComplexityMode,
} from "../../releaseUx";
import {
  contextUsagePct,
  formatAutoDelegateLabel,
  formatBytes,
  formatContextMeter,
  shouldSendOnKeyDown,
  type LiveChatAction,
} from "./liveChatState";
import { useLiveChatComposer, type LiveChatComposerPanelProps } from "./useLiveChatComposer";
import {
  AUTO_DELEGATE_PRESETS,
  CLARIFY_MODES,
  EFFORT_LEVELS,
  MODELS_BY_FAMILY,
  PROVIDER_FAMILIES,
  type AutoDelegatePreset,
  type ChatMessage,
  type EffortLevel,
  type LiveChatState,
  type ProviderFamily,
  type ToolCallCard,
} from "./types";

export type { LiveChatComposerPanelProps } from "./useLiveChatComposer";

export interface LiveChatComposerViewProps {
  state: LiveChatState;
  dispatch: (action: LiveChatAction) => void;
  recordedThread?: boolean;
  attachmentStore?: AttachmentStore;
  onSend?: (files?: readonly File[], mode?: SendMode) => void;
  onCancelRun?: () => void;
  cancellingRun?: boolean;
  onApproveTool?: (messageId: string, cardId: string) => void;
  onRejectTool?: (messageId: string, cardId: string) => void;
  pendingToolIds?: ReadonlySet<string>;
  onCompactNow?: () => void;
  onRestoreSubmission?: (messageId: string) => void;
  onResumeFollowUps?: () => void;
  onClearWithHandoff?: () => void;
  onToggleVoice?: () => void;
  /** Active UI mode: Default/Creative/Vibe locks Orchestrator to Automatic. */
  experienceMode?: UiComplexityMode;
}

function voiceLabel(state: LiveChatState["voice"]): string {
  if (state.status === "listening") return `Voice: Listening (${state.engine})`;
  if (state.status === "unavailable") return `Voice: Unavailable (${state.engine})`;
  return `Voice: ${state.engine} Ready`;
}

function toolStatusLabel(status: ToolCallCard["status"]): string {
  switch (status) {
    case "pending_approval":
      return "Needs Approval";
    case "approved":
      return "Approved";
    case "rejected":
      return "Rejected";
    case "running":
      return "Running";
    case "completed":
      return "Completed";
    case "failed":
      return "Failed";
  }
}

export function LiveChatComposerView({
  state,
  dispatch,
  recordedThread,
  attachmentStore,
  onSend,
  onCancelRun,
  cancellingRun = false,
  onApproveTool,
  onRejectTool,
  pendingToolIds,
  onCompactNow,
  onRestoreSubmission,
  onResumeFollowUps,
  onClearWithHandoff,
  onToggleVoice,
  experienceMode,
}: LiveChatComposerViewProps) {
  const baseId = useId();
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const { attachFiles, selectedFiles, fileFor } = useLiveChatAttachments(state, dispatch, recordedThread, attachmentStore);
  const lockedAuto = experienceMode !== undefined && isOrchestratorLockedAutomatic(experienceMode);
  const showModelPicker = !recordedThread && (experienceMode === undefined || isModelPickerVisibleInComposer(experienceMode));

  const api = showModelPicker ? loadProviderConnectConfigs().codex_api : null;
  const apiEnabled = api?.enabled && validateProviderConfig(api).length === 0;
  const familyModels = MODELS_BY_FAMILY[state.config.family] ?? MODELS_BY_FAMILY.auto;
  const isStreaming = state.streamingRunId !== null;
  const canSteer = isStreaming && !!recordedThread && !!onSend;
  const sendDisabled = !onSend || cancellingRun || state.context.clearing || (!state.draft.trim() && state.attachments.length === 0);
  const ctxPct = contextUsagePct(state.context.usedTokens, state.context.windowTokens);
  const ctxText = formatContextMeter(state.context.usedTokens, state.context.windowTokens);

  function autoResizeTextarea(el: HTMLTextAreaElement) {
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 220)}px`;
  }

  function handleSend(mode?: SendMode) {
    if (!onSend || cancellingRun || state.context.clearing) return;
    if (!state.draft.trim() && state.attachments.length === 0) return;
    if (textareaRef.current) {
      textareaRef.current.style.height = "auto";
    }
    if (recordedThread) onSend(selectedFiles(), mode);
    else onSend();
  }

  function handleKeyDown(e: KeyboardEvent<HTMLTextAreaElement>) {
    const native = e.nativeEvent as { isComposing?: boolean };
    if (canSteer && e.key === "Enter" && (e.ctrlKey || e.metaKey) && !e.shiftKey && !native.isComposing) {
      e.preventDefault();
      if (!e.repeat && !state.attachments.length) handleSend("steer");
      return;
    }
    if (shouldSendOnKeyDown(e.key, e.shiftKey, native.isComposing === true)) {
      e.preventDefault();
      if (!e.repeat) handleSend();
    }
  }

  function handleFileChange(e: ChangeEvent<HTMLInputElement>) {
    if (e.target.files) attachFiles(e.target.files);
    e.target.value = "";
  }

  const output = useReplyDisclosure(state.threadId, state.messages.filter(m => m.role === "assistant"));
  const sent = state.messages.filter(m => m.role === "user");
  const feed = useStickToBottom<HTMLElement>(state.threadId, state.messages, sent[sent.length - 1]?.id);

  return (
    <section className="lc-panel" aria-label="Live thread chat and prompt composer">
      <div className="lc-context-bar" role="region" aria-label="Thread context meter">
        <div className="lc-context-info">
          <div className="lc-context-meta">
            <span className="lc-context-label">Context</span>
            <span className="lc-context-value" data-testid="context-meter-text">
              {ctxText}
            </span>
          </div>
          <div
            className={`lc-context-track${ctxPct === null ? " lc-unknown" : ""}`}
            role="progressbar"
            aria-label="Context window usage"
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={ctxPct ?? undefined}
          >
            {ctxPct !== null && <div className="lc-context-fill" style={{ width: `${ctxPct}%` }} />}
          </div>
        </div>
        <div className="lc-context-actions">
          {output.toolbar}
          <button
            type="button"
            className="lc-btn"
            disabled={!onCompactNow || state.context.compacting || state.context.clearing}
            onClick={() => onCompactNow?.()}
          >
            {state.context.compacting ? "Compacting…" : "Compact Now"}
          </button>
          <button
            type="button"
            className="lc-btn"
            disabled={!onClearWithHandoff || isStreaming || cancellingRun || state.context.clearing || state.context.compacting}
            onClick={() => onClearWithHandoff?.()}
          >
            {state.context.clearing ? "Clearing…" : "Clear with Handoff"}
          </button>
        </div>
      </div>

      <TailList as="div" className="lc-feed" role="log" aria-live="polite" aria-label="Thread messages"
        listRef={feed.ref} onScroll={feed.onScroll} items={state.messages} scope={state.threadId} identity={msg => msg.id}
        empty={<div className="lc-empty">
          {!recordedThread && "Describe your goal to start a live thread. "}Press Enter to send, Shift+Enter for a newline.
        </div>}
        renderItem={msg => (
          <MessageItem
            key={msg.id}
            message={msg}
            disclosure={output.props(msg.id)}
            onToggleCard={(cardId) => dispatch({ type: "TOGGLE_TOOL_CARD", messageId: msg.id, cardId })}
            onApprove={msg.streaming && onApproveTool ? (cardId) => onApproveTool(msg.id, cardId) : undefined}
            onReject={msg.streaming && onRejectTool ? (cardId) => onRejectTool(msg.id, cardId) : undefined}
            pendingToolIds={msg.streaming ? pendingToolIds : undefined}
            onRestore={onRestoreSubmission ? () => onRestoreSubmission(msg.id) : undefined}
          />
        )} />

      {onResumeFollowUps && (
        <div className="lc-status" role="status">
          Follow-ups paused. Check the previous message before continuing.
          <button type="button" className="lc-restore-btn" onClick={onResumeFollowUps}>Resume queued messages</button>
        </div>
      )}
      {state.error && (
        <div className="lc-error" role="alert" aria-live="assertive">
          {state.error}
        </div>
      )}
      {state.attachmentError && (
        <div className="lc-error" role="alert" aria-live="assertive">
          {state.attachmentError}
        </div>
      )}
      {state.statusNotice && (
        <div className="lc-status" role="status" aria-live="polite">
          {state.statusNotice}
        </div>
      )}

      <div
        className="lc-composer"
        onDragOver={(e) => { if (e.dataTransfer.types.includes("Files")) e.preventDefault(); }}
        onDrop={(e) => {
          if (!e.dataTransfer.files.length) return;
          e.preventDefault();
          attachFiles(e.dataTransfer.files);
        }}
        onPaste={(e) => {
          if (!e.clipboardData.files.length) return;
          e.preventDefault();
          attachFiles(e.clipboardData.files);
        }}
      >
        {state.attachments.length > 0 && (
          <div className="lc-chips" aria-label="Attached files">
            {state.attachments.map((att) => (
              <PendingAttachment
                key={att.id}
                attachment={att}
                file={fileFor(att.id)}
                remove={() => dispatch({ type: "REMOVE_ATTACHMENT", id: att.id })}
              />
            ))}
          </div>
        )}
        <label htmlFor={`${baseId}-prompt`} className="sr-only">
          Prompt
        </label>
        <textarea
          ref={textareaRef}
          id={`${baseId}-prompt`}
          className="lc-textarea"
          rows={2}
          placeholder={`What should ${PUBLIC_BRAND_TITLE} build or check next?`}
          value={state.draft}
          onChange={(e) => {
            dispatch({ type: "SET_DRAFT", draft: e.target.value });
            autoResizeTextarea(e.target);
          }}
          onKeyDown={handleKeyDown}
        />

        <div className="lc-controls">
          <div className="lc-composer-bar" data-testid="lc-composer-bar">
            <div className="lc-composer-left" role="group" aria-label="Attach and tools">
              <button
                type="button"
                className="lc-btn lc-icon-btn lc-attach-btn"
                aria-label="Attach files"
                title="Attach files"
                onClick={() => fileInputRef.current?.click()}
              >
                <span aria-hidden="true">+</span>
              </button>
              <input
                ref={fileInputRef}
                type="file"
                accept={recordedThread ? COMPOSER_FILE_ACCEPT : undefined}
                multiple
                className="lc-file-input"
                tabIndex={-1}
                aria-hidden="true"
                onChange={handleFileChange}
              />

              <div className="lc-delegate-wrap">
                {recordedThread ? <span>Thread routing</span> : lockedAuto ? (
                  <span
                    className="lc-btn lc-tools-btn"
                    data-testid="lc-orchestrator-auto"
                    data-orchestrator-locked="true"
                  >
                    Orchestrator: {AUTOMATIC_ORCHESTRATOR_LABEL}
                  </span>
                ) : (
                  <button
                    type="button"
                    className="lc-btn lc-tools-btn"
                    aria-haspopup="listbox"
                    aria-expanded={state.autoDelegateOpen}
                    aria-controls={`${baseId}-delegate-popover`}
                    onClick={() => dispatch({ type: "TOGGLE_AUTO_DELEGATE_POPOVER" })}
                  >
                    Auto-Delegate: {formatAutoDelegateLabel(state.config.autoDelegate)}
                  </button>
                )}
              </div>
            </div>

            <div
              className="lc-composer-actions"
              role="group"
              aria-label="Model, voice, and send"
              data-testid="lc-composer-actions"
            >
              {showModelPicker && (
                <div className="lc-picker" role="group" aria-label="Provider and model" data-testid="lc-model-picker">
                  <label htmlFor={`${baseId}-family`} className="sr-only">
                    Provider
                  </label>
                  <select
                    id={`${baseId}-family`}
                    className="lc-select lc-picker-select"
                    title="Provider"
                    value={state.config.family}
                    onChange={(e) => dispatch({ type: "SET_FAMILY", family: e.target.value as ProviderFamily })}
                  >
                    {PROVIDER_FAMILIES.filter((opt) => opt.value !== "codex_api" || apiEnabled).map((opt) => (
                      <option key={opt.value} value={opt.value}>
                        {opt.label}
                      </option>
                    ))}
                  </select>

                  <label htmlFor={`${baseId}-model`} className="sr-only">
                    Model
                  </label>
                  <select
                    id={`${baseId}-model`}
                    className="lc-select lc-picker-select"
                    title="Model"
                    value={state.config.model}
                    onChange={(e) => dispatch({ type: "SET_MODEL", model: e.target.value })}
                  >
                    {state.config.family === "codex_api" && api?.defaultModel &&
                      !familyModels.some((m) => m.value === api.defaultModel) && (
                        <option value={api.defaultModel}>{api.defaultModel}</option>
                      )}
                    {familyModels.map((opt) => (
                      <option key={opt.value} value={opt.value}>
                        {opt.label}
                      </option>
                    ))}
                  </select>

                  <label htmlFor={`${baseId}-effort`} className="sr-only">
                    Effort
                  </label>
                  <select
                    id={`${baseId}-effort`}
                    className="lc-select lc-picker-select"
                    title="Effort"
                    value={modelEffort(state.config.model, state.config.effort)}
                    onChange={(e) => dispatch({ type: "SET_EFFORT", effort: e.target.value as EffortLevel })}
                  >
                    {EFFORT_LEVELS.filter(opt => modelEffort(state.config.model, opt.value) === opt.value).map((opt) => (
                      <option key={opt.value} value={opt.value}>
                        {opt.label}
                      </option>
                    ))}
                  </select>
                </div>
              )}

              <div className="lc-tools-wrap">
                <button
                  type="button"
                  className="lc-btn"
                  disabled={recordedThread}
                  aria-haspopup="dialog"
                  aria-expanded={state.toolsOpen}
                  aria-controls={`${baseId}-tools-popover`}
                  onClick={() => dispatch({ type: "TOGGLE_TOOLS_POPOVER" })}
                >
                  Tools
                </button>
                {state.toolsOpen && (
                  <div
                    id={`${baseId}-tools-popover`}
                    className="lc-tools-popover"
                    role="dialog"
                    aria-label="Tools"
                  >
                    <div className="lc-tool-row">
                      <span className="lc-tool-label" id={`${baseId}-clarify-label`}>Clarify</span>
                      <div className="lc-segmented" role="radiogroup" aria-labelledby={`${baseId}-clarify-label`}>
                        {CLARIFY_MODES.map((opt) => (
                          <button
                            key={opt.value}
                            type="button"
                            role="radio"
                            aria-checked={state.config.clarify === opt.value}
                            className="lc-seg-btn"
                            onClick={() => dispatch({ type: "SET_CLARIFY", mode: opt.value })}
                          >
                            {opt.label}
                          </button>
                        ))}
                      </div>
                    </div>
                    <div className="lc-tool-row">
                      <span className="lc-tool-label" id={`${baseId}-backlog-label`}>Save to Backlog</span>
                      <div className="lc-segmented" role="radiogroup" aria-labelledby={`${baseId}-backlog-label`}>
                        {([false, true] as const).map((on) => (
                          <button
                            key={String(on)}
                            type="button"
                            role="radio"
                            aria-checked={state.config.saveToBacklog === on}
                            className="lc-seg-btn"
                            onClick={() => dispatch({ type: "SET_SAVE_TO_BACKLOG", on })}
                          >
                            {on ? "On" : "Off"}
                          </button>
                        ))}
                      </div>
                    </div>
                  </div>
                )}
              </div>

              <button
                type="button"
                className={`lc-voice-badge lc-icon-btn lc-voice-${state.voice.status}`}
                aria-pressed={state.voice.status === "listening"}
                title={voiceLabel(state.voice)}
                disabled={state.voice.status === "unavailable"}
                onClick={() => onToggleVoice?.()}
              >
                <svg aria-hidden="true" focusable="false" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                  <rect x="9" y="3" width="6" height="11" rx="3" />
                  <path d="M5 11a7 7 0 0 0 14 0M12 18v3" />
                </svg>
                <span className="sr-only">{voiceLabel(state.voice)}</span>
              </button>

              {isStreaming && (
                <button
                  type="button"
                  className="lc-btn lc-btn-danger"
                  disabled={cancellingRun}
                  onClick={onCancelRun}
                >
                  {cancellingRun ? "Stopping…" : recordedThread ? "Stop waiting" : "Stop / Cancel Run"}
                </button>
              )}
              {canSteer && (
                <>
                  <button type="button" className="lc-btn" title="Send after the current turn"
                    disabled={sendDisabled} onClick={() => handleSend("queue")}>Queue</button>
                  <button type="button" className="lc-btn"
                    title={state.attachments.length ? "Files cannot join a running turn. Queue them instead." : "Send to the running turn (Ctrl+Enter)"}
                    disabled={sendDisabled || state.attachments.length > 0} onClick={() => handleSend("steer")}>Steer</button>
                </>
              )}
              {(!isStreaming || onSend) && (
                <button
                  type="button"
                  className="lc-btn lc-btn-primary"
                  disabled={sendDisabled}
                  onClick={() => handleSend()}
                >
                  Send
                </button>
              )}
            </div>
          </div>

          {!onSend && !isStreaming && (
            <p className="lc-status">{recordedThread
              ? "Draft only. Connect and select an active thread to send."
              : "Live sending is unavailable. You can still draft a prompt."}</p>
          )}

          {!lockedAuto && state.autoDelegateOpen && (
            <div
              id={`${baseId}-delegate-popover`}
              className="lc-popover"
              role="listbox"
              aria-label="Auto-Delegate presets"
            >
              {AUTO_DELEGATE_PRESETS.map((preset) => {
                const selected = state.config.autoDelegate === preset.value;
                return (
                  <button
                    key={String(preset.value)}
                    type="button"
                    role="option"
                    aria-selected={selected}
                    className="lc-preset-btn"
                    onClick={() =>
                      dispatch({ type: "SET_AUTO_DELEGATE", preset: preset.value as AutoDelegatePreset })
                    }
                  >
                    {preset.label}
                  </button>
                );
              })}
            </div>
          )}
        </div>
      </div>
    </section>
  );
}

interface MessageItemProps {
  message: ChatMessage;
  disclosure: ReplyToggle;
  onToggleCard: (cardId: string) => void;
  onApprove?: (cardId: string) => void;
  onReject?: (cardId: string) => void;
  onRestore?: () => void;
  pendingToolIds?: ReadonlySet<string>;
}

function MessageItem({ message, disclosure, onToggleCard, onApprove, onReject, pendingToolIds, onRestore }: MessageItemProps) {
  const kind = message.role === "assistant" ? "orchestrator" : message.role;
  const roleLabel =
    message.role === "user" ? "You" : message.role === "assistant" ? "Agent" : "System";

  return (
    <article className={`orch-entry orch-${kind} lc-msg lc-msg-${message.role}`}>
      <div className="lc-msg-head">
        <span className="lc-msg-role">{roleLabel}</span>
        {message.streaming && <span className="lc-streaming-pill">Streaming</span>}
      </div>

      <ChatMessageContent kind={kind} images={message.images}
        text={message.text} createdAt={message.createdAt} ragTrace={message.ragTrace} disclosure={disclosure} />

      {message.attachments && message.attachments.length > 0 && (
        <div className="lc-chips" aria-label="Message attachments">
          {message.attachments.map((att) => (
            <span key={att.id} className="lc-file-chip">
              <span className="lc-file-name">{att.filename}</span>
              <span className="lc-file-size">{formatBytes(att.sizeBytes)}</span>
            </span>
          ))}
        </div>
      )}

      {message.delivery === "waiting" && <div className="lc-delivery" role="status">Queued for next turn</div>}
      {message.delivery === "steering" && <div className="lc-delivery" role="status">Sending follow-up?</div>}
      {message.delivery === "steered" && <div className="lc-delivery" role="status">Steered</div>}
      {message.delivery === "queued" && <div className="lc-delivery" role="status">Queued for current turn</div>}
      {message.delivery === "pending" && <div className="lc-delivery" role="status">Pending</div>}
      {message.delivery === "rejected" && (
        <div className="lc-delivery lc-delivery-rejected" role="status">
          <span>Not sent{message.deliveryReason ? `: ${message.deliveryReason}` : "."}</span>
          {onRestore && !message.restored && (
            <button type="button" className="lc-restore-btn" onClick={onRestore}>Restore to composer</button>
          )}
          {message.restored && <span>Restored to composer.</span>}
        </div>
      )}
      {message.delivery === "unknown" && (
        <div className="lc-delivery lc-delivery-unknown" role="status">
          Delivery unknown: the host may have received this. It was not resent automatically.
          {message.clientRequestId && onRestore && !message.restored && (
            <button type="button" className="lc-restore-btn" onClick={onRestore}>Restore for retry</button>
          )}
        </div>
      )}
      {message.interrupted && (
        <div className="lc-delivery lc-delivery-interrupted" role="status">Run interrupted; partial output kept.</div>
      )}

      {message.toolCalls && message.toolCalls.length > 0 && (
        <div className="lc-tool-list">
          {message.toolCalls.map((card) => {
            const expanded = !(card.collapsed ?? false);
            const isPending = card.status === "pending_approval";
            const waitingForHost = pendingToolIds?.has(card.id) ?? false;
            return (
              <ActivityCard key={card.id} title={card.toolName} status={card.status}
                label={toolStatusLabel(card.status)} expanded={expanded} onToggle={() => onToggleCard(card.id)}
                summary={card.summary}>
                {card.argsPreview && <pre className="lc-tool-pre">{card.argsPreview}</pre>}
                {card.diffLines && card.diffLines.length > 0 && (
                  <pre className="lc-tool-pre">{card.diffLines.join("\n")}</pre>
                )}
                {isPending && (
                  <div className="lc-tool-actions">
                    <button
                      type="button"
                      className="lc-btn lc-btn-approve"
                      disabled={!onApprove || waitingForHost}
                      onClick={() => onApprove?.(card.id)}
                    >
                      Approve
                    </button>
                    <button
                      type="button"
                      className="lc-btn lc-btn-danger"
                      disabled={!onReject || waitingForHost}
                      onClick={() => onReject?.(card.id)}
                    >
                      Reject
                    </button>
                    {waitingForHost && <span role="status">Waiting for host confirmation…</span>}
                    {!onApprove && !onReject && <span>Tool decisions require an active run and a host backend.</span>}
                  </div>
                )}
              </ActivityCard>
            );
          })}
        </div>
      )}
    </article>
  );
}

export function LiveChatComposerPanel(props: LiveChatComposerPanelProps) {
  if (props.recordedThread) return <RecordedComposers {...props} />;
  return <ThreadLiveChatComposer key={props.threadId} {...props} />;
}

function ThreadLiveChatComposer(props: LiveChatComposerPanelProps) {
  return <LiveChatComposerView {...useLiveChatComposer(props)} />;
}

// Keep controllers with local work alive during selection changes. Only the
// selected view mounts DOM, loads media or receives history and routing props.
function RecordedComposers(props: LiveChatComposerPanelProps) {
  const [retained] = useState(() => new Set<string>());
  const ids = new Set(retained);
  ids.add(props.threadId);
  return <>{Array.from(ids, id => (
    <RecordedComposer key={id} retained={retained} writable={!!props.onSend}
      selected={id === props.threadId} props={id === props.threadId ? props : { threadId: id, recordedThread: true }} />
  ))}</>;
}

function RecordedComposer({ props, selected, retained, writable }: {
  props: LiveChatComposerPanelProps; selected: boolean; retained: Set<string>; writable: boolean;
}) {
  // A different selection cannot attest that an archived thread is writable
  // or that a remote-only stream has ended. Wait for this thread's next page.
  const canContinue = useRef(false);
  const page = props.recordedMessages;
  const tail = page?.[page.length - 1];
  useChatLayoutEffect(() => {
    if (selected) canContinue.current = writable && !tail?.streaming;
  }, [selected, writable, tail?.streaming]);
  const view = useLiveChatComposer(props, !selected, writable && (selected || canContinue.current));
  const store = useAttachmentStore(view.state);
  const { draft, attachments, messages } = view.state;
  useChatLayoutEffect(() => {
    if (!selected) return;
    if (draft || attachments.length || messages.some(msg => msg.delivery)) retained.add(props.threadId);
    else retained.delete(props.threadId);
  }, [retained, props.threadId, selected, draft, attachments, messages]);
  return selected ? <LiveChatComposerView {...view} attachmentStore={store} /> : null;
}
