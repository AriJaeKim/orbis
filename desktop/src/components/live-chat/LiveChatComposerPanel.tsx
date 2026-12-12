import { type ReplyToggle, ReplyDisclosure, useReplyDisclosure } from "../ReplyDisclosure";
import { useEffect, useId, useRef, useState, type ChangeEvent, type KeyboardEvent } from "react";
import "./live-chat.css";
import { RagTraceCard } from "../rag-trace";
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
  type SafeAttachment,
  type ToolCallCard,
} from "./types";

export type { LiveChatComposerPanelProps } from "./useLiveChatComposer";

export interface LiveChatComposerViewProps {
  state: LiveChatState;
  dispatch: (action: LiveChatAction) => void;
  onSend?: () => void;
  onCancelRun?: () => void;
  cancellingRun?: boolean;
  onApproveTool?: (messageId: string, cardId: string) => void;
  onRejectTool?: (messageId: string, cardId: string) => void;
  pendingToolIds?: ReadonlySet<string>;
  onCompactNow?: () => void;
  onRestoreSubmission?: (messageId: string) => void;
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

function PendingAttachment({ attachment, file, remove }: {
  attachment: SafeAttachment;
  file?: File;
  remove: () => void;
}) {
  // Desktop allows data: images. Keep preview bytes out of chat history and requests.
  const [preview, setPreview] = useState("");
  useEffect(() => {
    if (!file) return;
    const reader = new FileReader();
    reader.onload = () => setPreview(String(reader.result));
    reader.readAsDataURL(file);
    return () => reader.abort();
  }, [file]);

  const { filename, sizeBytes } = attachment;
  const size = formatBytes(sizeBytes);
  return (
    <span className={preview ? "lc-thumb" : "lc-file-chip"} title={filename + " (" + size + ")"}>
      {preview ? <img src={preview} alt={filename} onError={() => setPreview("")} /> : (
        <>
          <span className="lc-file-name">{filename}</span>
          <span className="lc-file-size">{size}</span>
        </>
      )}
      <button type="button" className="lc-chip-remove" aria-label={"Remove " + filename} onClick={remove}>
        ×
      </button>
    </span>
  );
}

export function LiveChatComposerView({
  state,
  dispatch,
  onSend,
  onCancelRun,
  cancellingRun = false,
  onApproveTool,
  onRejectTool,
  pendingToolIds,
  onCompactNow,
  onRestoreSubmission,
  onClearWithHandoff,
  onToggleVoice,
  experienceMode,
}: LiveChatComposerViewProps) {
  const baseId = useId();
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const seqRef = useRef(1);
  const pendingImages = useRef(new Map<string, File>());
  useEffect(() => {
    for (const id of pendingImages.current.keys()) {
      if (!state.attachments.some((item) => item.id === id)) pendingImages.current.delete(id);
    }
  });
  const lockedAuto = experienceMode !== undefined && isOrchestratorLockedAutomatic(experienceMode);
  const showModelPicker = experienceMode === undefined || isModelPickerVisibleInComposer(experienceMode);

  const api = showModelPicker ? loadProviderConnectConfigs().codex_api : null;
  const apiEnabled = api?.enabled && validateProviderConfig(api).length === 0;
  const familyModels = MODELS_BY_FAMILY[state.config.family] ?? MODELS_BY_FAMILY.auto;
  const isStreaming = state.streamingRunId !== null;
  const ctxPct = contextUsagePct(state.context.usedTokens, state.context.windowTokens);
  const ctxText = formatContextMeter(state.context.usedTokens, state.context.windowTokens);

  function autoResizeTextarea(el: HTMLTextAreaElement) {
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 220)}px`;
  }

  function handleSend() {
    if (!onSend || isStreaming || state.context.clearing) return;
    if (!state.draft.trim() && state.attachments.length === 0) return;
    if (textareaRef.current) {
      textareaRef.current.style.height = "auto";
    }
    onSend();
  }

  function handleKeyDown(e: KeyboardEvent<HTMLTextAreaElement>) {
    const native = e.nativeEvent as { isComposing?: boolean };
    if (shouldSendOnKeyDown(e.key, e.shiftKey, native.isComposing === true)) {
      e.preventDefault();
      handleSend();
    }
  }

  function attachFiles(files: FileList) {
    for (const file of Array.from(files)) {
      const id = "att-" + seqRef.current++;
      if (file.type.startsWith("image/") || /\.(avif|bmp|gif|heic|heif|jpe?g|png|svg|webp)$/i.test(file.name)) {
        pendingImages.current.set(id, file);
      }
      dispatch({
        type: "ADD_ATTACHMENT",
        candidate: {
          id,
          filename: file.name,
          sizeBytes: file.size,
          mimeType: file.type || undefined,
        },
      });
    }
  }

  function handleFileChange(e: ChangeEvent<HTMLInputElement>) {
    if (e.target.files) attachFiles(e.target.files);
    e.target.value = "";
  }

  const output = useReplyDisclosure(state.threadId, state.messages.filter(m => m.role === "assistant"));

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
            disabled={state.context.compacting || state.context.clearing}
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

      <div className="lc-feed" role="log" aria-live="polite" aria-label="Thread messages">
        {state.messages.length === 0 ? (
          <div className="lc-empty">
            Describe your goal to start a live thread. Press Enter to send, Shift+Enter for a newline.
          </div>
        ) : (
          state.messages.map((msg) => (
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
          ))
        )}
      </div>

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
                file={pendingImages.current.get(att.id)}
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
                multiple
                className="lc-file-input"
                tabIndex={-1}
                aria-hidden="true"
                onChange={handleFileChange}
              />

              <div className="lc-delegate-wrap">
                {lockedAuto ? (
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
                    value={state.config.effort}
                    onChange={(e) => dispatch({ type: "SET_EFFORT", effort: e.target.value as EffortLevel })}
                  >
                    {EFFORT_LEVELS.map((opt) => (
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

              {isStreaming ? (
                <button
                  type="button"
                  className="lc-btn lc-btn-danger"
                  disabled={cancellingRun}
                  onClick={onCancelRun}
                >
                  {cancellingRun ? "Stopping…" : "Stop / Cancel Run"}
                </button>
              ) : (
                <button
                  type="button"
                  className="lc-btn lc-btn-primary"
                  disabled={!onSend || cancellingRun || state.context.clearing || (!state.draft.trim() && state.attachments.length === 0)}
                  onClick={handleSend}
                >
                  Send
                </button>
              )}
            </div>
          </div>

          {!onSend && !isStreaming && (
            <p className="lc-status">Live sending is unavailable. You can still draft a prompt.</p>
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
  const roleLabel =
    message.role === "user" ? "You" : message.role === "assistant" ? "Agent" : "System";

  return (
    <article className={`lc-msg lc-msg-${message.role}`}>
      <div className="lc-msg-head">
        <span className="lc-msg-role">{roleLabel}</span>
        {message.streaming && <span className="lc-streaming-pill">Streaming</span>}
      </div>

      {message.role === "assistant" ? (
        <ReplyDisclosure {...disclosure} text={message.text}>
          {message.ragTrace && <RagTraceCard trace={message.ragTrace} />}
          {message.text && <p className="lc-msg-body">{message.text}</p>}
        </ReplyDisclosure>
      ) : message.text && <p className="lc-msg-body">{message.text}</p>}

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
              <div
                key={card.id}
                className={`lc-tool-card${isPending ? " lc-tool-pending" : ""}`}
              >
                <button
                  type="button"
                  className="lc-tool-toggle"
                  aria-expanded={expanded}
                  onClick={() => onToggleCard(card.id)}
                >
                  <span className="lc-tool-title">{card.toolName}</span>
                  <span className={`lc-tool-status lc-tool-status-${card.status}`}>
                    {toolStatusLabel(card.status)}
                  </span>
                </button>

                {expanded && (
                  <div className="lc-tool-details">
                    <p className="lc-tool-summary">{card.summary}</p>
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
                  </div>
                )}
              </div>
            );
          })}
        </div>
      )}
    </article>
  );
}

export function LiveChatComposerPanel(props: LiveChatComposerPanelProps) {
  return <ThreadLiveChatComposer key={props.threadId} {...props} />;
}

function ThreadLiveChatComposer(props: LiveChatComposerPanelProps) {
  return <LiveChatComposerView {...useLiveChatComposer(props)} />;
}
