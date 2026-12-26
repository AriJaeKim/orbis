import { useEffect, useRef, useSyncExternalStore, type HTMLAttributes, type KeyboardEvent } from "react";
import { isLiveTauri } from "../../api";
import { COMPOSER_FILE_ACCEPT, composerFileType, readComposerFile } from "../../composerUploads";
import type { OrchestratorPageViewProps } from "./OrchestratorPage";
import { canSend, shouldSendOnKey } from "./orchestratorPageModel";
import { pendingReceipt, subscribeToReceipts } from "./recordedTurn";

export function attachmentEvents(p: OrchestratorPageViewProps): HTMLAttributes<HTMLElement> {
  function receive(event: { preventDefault(): void }, files: FileList) {
    if (!files?.length) return;
    event.preventDefault();
    if (!p.readOnly) p.onFilesChange?.([...(p.files ?? []), ...Array.from(files)]);
  }
  return {
    onPaste: event => receive(event, event.clipboardData.files),
    onDragOver: event => { if (event.dataTransfer.types?.includes("Files")) event.preventDefault(); },
    onDrop: event => receive(event, event.dataTransfer.files),
  };
}

function Preview({ file }: { file: File }) {
  const image = useRef<HTMLImageElement>(null);
  // eslint-disable-next-line no-restricted-syntax -- keep browser resources scoped to the current preview.
  useEffect(() => {
    const node = image.current;
    if (!node) return;
    if (!isLiveTauri() && typeof URL.createObjectURL === "function") {
      const url = URL.createObjectURL(file);
      node.src = url;
      return () => URL.revokeObjectURL(url);
    }
    node.removeAttribute("src");
    let current = true;
    readComposerFile(file).then(url => { if (current) node.src = url; }, () => { /* filename stays visible */ });
    return () => { current = false; };
  }, [file]);
  return <img ref={image} width={48} height={48} alt={file.name} />;
}

export function PromptInput(p: Pick<OrchestratorPageViewProps,
  "activeSideChatId" | "draft" | "sending" | "readOnly" | "onSend" | "onDraftChange" | "files" | "onFilesChange">) {
  const picker = useRef<HTMLInputElement>(null);
  const refreshReceipt = useSyncExternalStore(subscribeToReceipts,
    () => pendingReceipt(p.activeSideChatId), () => undefined);
  const files = p.files ?? [];
  const locked = p.readOnly;
  const enabled = canSend(p.draft, p.readOnly, false, files.length);
  return <>
    {refreshReceipt && <div className="orch-queue" role="status">
      The sent prompt may be missing from this view.
      <button type="button" className="orch-pill-btn" disabled={locked || p.sending}
        onClick={() => p.onSend?.({ refreshReceipt })}>Refresh thread history</button>
    </div>}
    {files.length > 0 && <ul className="orch-files" aria-label="Attachments">
      {files.map((file, index) => (
        <li key={index}>
          {composerFileType(file).startsWith("image/") && <Preview file={file} />}
          <span title={file.name}>{file.name}</span>
          <button type="button" className="orch-pill-btn" aria-label={`Remove ${file.name}`} disabled={locked}
            onClick={() => p.onFilesChange?.(files.filter((_, i) => i !== index))}>×</button>
        </li>
      ))}
    </ul>}
    <div className="orch-input-row">
      {p.onFilesChange && <>
        <input hidden multiple type="file" accept={COMPOSER_FILE_ACCEPT} ref={picker} disabled={locked}
          aria-label="Choose attachments" onChange={event => {
            const selected = Array.from(event.currentTarget.files ?? []);
            event.currentTarget.value = "";
            if (selected.length && !locked) p.onFilesChange?.([...files, ...selected]);
          }} />
        <button type="button" className="orch-pill-btn" disabled={locked}
          aria-label="Attach files" title="Attach files" onClick={() => picker.current?.click()}>+</button>
      </>}
      <textarea
        className="orch-textarea"
        aria-label="Prompt"
        value={p.draft}
        readOnly={p.readOnly}
        placeholder={p.readOnly ? "Read-only" : p.sending ? "Send a short steer or queue a follow-up" : "Message the orchestrator"}
        onChange={ev => p.onDraftChange?.(ev.target.value)}
        onKeyDown={(ev: KeyboardEvent<HTMLTextAreaElement>) => {
          if (p.sending && ev.key === "Enter" && (ev.ctrlKey || ev.metaKey) && !ev.shiftKey && !ev.nativeEvent.isComposing) {
            ev.preventDefault();
            if (enabled && !files.length && !ev.repeat) p.onSend?.("steer");
          } else if (shouldSendOnKey({ key: ev.key, shiftKey: ev.shiftKey, isComposing: ev.nativeEvent.isComposing })) {
            ev.preventDefault();
            if (enabled) p.onSend?.();
          }
        }}
      />
      {p.sending && !p.readOnly && <>
        <button type="button" className="orch-pill-btn" title="Send after the current turn"
          onClick={() => p.onSend?.("queue")} disabled={!enabled}>Queue</button>
        <button type="button" className="orch-pill-btn" disabled={!enabled || files.length > 0}
          title={files.length ? "Files cannot join a running turn. Queue them instead." : "Send to the running turn (Ctrl+Enter)"}
          onClick={() => p.onSend?.("steer")}>Steer</button>
      </>}
      <button type="button" className="orch-send" onClick={() => p.onSend?.()} disabled={!enabled}>Send</button>
    </div>
  </>;
}
