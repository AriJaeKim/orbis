import { ChatPrompt, FollowUpActions } from "../live-chat/ChatComposer";
import { useEffect, useRef, useSyncExternalStore, type HTMLAttributes } from "react";
import { isLiveTauri } from "../../api";
import { COMPOSER_FILE_ACCEPT, composerFileType, readComposerFile } from "../../composerUploads";
import type { OrchestratorPageViewProps } from "./OrchestratorPage";
import { canSend } from "./orchestratorPageModel";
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
      <ChatPrompt className="orch-textarea" draft={p.draft} readOnly={p.readOnly}
        placeholder={p.readOnly ? "Read-only" : p.sending ? "Send a short steer or queue a follow-up" : "Message the orchestrator"}
        change={text => p.onDraftChange?.(text)} canSteer={!!p.sending}
        disabled={!enabled} hasFiles={files.length > 0} send={mode => p.onSend?.(mode)} />
      {p.sending && !p.readOnly && <FollowUpActions className="orch-pill-btn"
        disabled={!enabled} hasFiles={files.length > 0} send={mode => p.onSend?.(mode)} />}
      <button type="button" className="orch-send" onClick={() => p.onSend?.()} disabled={!enabled}>Send</button>
    </div>
  </>;
}
