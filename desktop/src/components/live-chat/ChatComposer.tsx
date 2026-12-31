import type { Ref } from "react";
import type { SendMode } from "../../midTurn";
import { shouldSendOnKeyDown } from "./liveChatState";

type Actions = {
  disabled: boolean;
  hasFiles: boolean;
  send: (mode?: SendMode) => void;
};

export function ChatPrompt({ inputRef, id, className, draft, change, readOnly, placeholder, canSteer,
  disabled, hasFiles, send }: Actions & {
  inputRef?: Ref<HTMLTextAreaElement>;
  id?: string;
  className: string;
  draft: string;
  change: (text: string, input: HTMLTextAreaElement) => void;
  readOnly?: boolean;
  placeholder: string;
  canSteer: boolean;
}) {
  return <textarea ref={inputRef} id={id} className={className} rows={2} aria-label="Prompt"
    value={draft} readOnly={readOnly} placeholder={placeholder}
    onChange={event => change(event.currentTarget.value, event.currentTarget)}
    onKeyDown={event => {
      if (!shouldSendOnKeyDown(event.key, event.shiftKey, event.nativeEvent.isComposing)) return;
      event.preventDefault();
      if (readOnly || disabled || event.repeat) return;
      if (canSteer && (event.ctrlKey || event.metaKey)) {
        if (!hasFiles) send("steer");
      } else send();
    }} />;
}

export function FollowUpActions({ className, disabled, hasFiles, send }: Actions & { className: string }) {
  return <>
    <button type="button" className={className} title="Send after the current turn"
      onClick={() => send("queue")} disabled={disabled}>Queue</button>
    <button type="button" className={className} disabled={disabled || hasFiles}
      title={hasFiles ? "Files cannot join a running turn. Queue them instead." : "Send to the running turn (Ctrl+Enter)"}
      onClick={() => send("steer")}>Steer</button>
  </>;
}
