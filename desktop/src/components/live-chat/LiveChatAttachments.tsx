import { useEffect, useState } from "react";
import { readComposerFile, validateComposerFiles } from "../../composerUploads";
import { formatBytes, type LiveChatAction } from "./liveChatState";
import type { LiveChatState, SafeAttachment } from "./types";

export interface AttachmentStore { next: number; files: Map<string, File> }

export function useAttachmentStore({ attachments, messages }: LiveChatState) {
  const [storage] = useState<AttachmentStore>(() => ({ next: 1, files: new Map() }));
  // This component is keyed by thread. Hold the original File objects through
  // optimistic removal so the shared uploader can reuse their receipts on retry.
  const pendingFiles = storage.files;
  // eslint-disable-next-line no-restricted-syntax -- release File objects after the view no longer needs them for a retry.
  useEffect(() => {
    if (!pendingFiles.size) return;
    if (pendingFiles.size === attachments.length && attachments.every(att => pendingFiles.has(att.id))) return;
    const keep = new Set(attachments.map(att => att.id));
    for (const msg of messages) {
      if (msg.restored || (msg.delivery !== "waiting" && msg.delivery !== "pending" && msg.delivery !== "rejected"
        && !(msg.delivery === "unknown" && msg.clientRequestId))) continue;
      msg.attachments?.forEach(att => keep.add(att.id));
    }
    for (const id of pendingFiles.keys()) if (!keep.has(id)) pendingFiles.delete(id);
  });

  return storage;
}

export function useLiveChatAttachments(
  state: LiveChatState,
  dispatch: (action: LiveChatAction) => void,
  recordedThread = false,
  store?: AttachmentStore,
) {
  const { attachments } = state;
  const fallback = useAttachmentStore(state);
  const storage = store ?? fallback;
  const pendingFiles = storage.files;

  function selectedFiles() {
    return attachments.map(att => pendingFiles.get(att.id)).filter((file): file is File => !!file);
  }

  function attachFiles(files: FileList) {
    const incoming = Array.from(files);
    if (recordedThread) {
      try {
        validateComposerFiles([...selectedFiles(), ...incoming]);
      } catch (err) {
        dispatch({ type: "SET_ERROR", error: err instanceof Error ? err.message : "Could not attach files." });
        return;
      }
      dispatch({ type: "SET_ERROR", error: null });
    }
    for (const file of incoming) {
      const id = "att-" + storage.next++;
      pendingFiles.set(id, file);
      dispatch({
        type: "ADD_ATTACHMENT",
        recordedThread,
        candidate: {
          id,
          filename: file.name,
          sizeBytes: file.size,
          mimeType: file.type || undefined,
        },
      });
    }
  }

  return { attachFiles, selectedFiles, fileFor: (id: string) => pendingFiles.get(id) };
}

export function PendingAttachment({ attachment, file, remove }: {
  attachment: SafeAttachment;
  file?: File;
  remove: () => void;
}) {
  // Desktop allows data: images. Keep preview bytes out of chat history and requests.
  const [preview, setPreview] = useState("");
  // eslint-disable-next-line no-restricted-syntax -- ignore FileReader callbacks after a switch or removal.
  useEffect(() => {
    if (!file || !(file.type.startsWith("image/") || /\.(avif|bmp|gif|heic|heif|jpe?g|png|svg|webp)$/i.test(file.name))) return;
    let current = true;
    readComposerFile(file).then(url => { if (current) setPreview(url); }, () => { /* retain the file chip */ });
    return () => { current = false; };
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
