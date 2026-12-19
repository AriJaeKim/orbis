import type { DaemonThreadMessage, DaemonThreadRecord } from "./daemonThreads";
import { checkedImageSource, type DaemonImageSource, MANAGED_UPLOAD_PREFIX } from "./daemonMedia";
import { isObj } from "./daemonValues";
import "../../web/assets/thread_transcript.js";

export interface TranscriptStep {
  id: string;
  title: string;
  detail: string;
  status: string;
}

type ProjectedMessage = DaemonThreadMessage & {
  message_id?: string;
  attachments?: unknown;
  activity?: TranscriptStep[];
  streaming?: boolean;
  status?: string;
};

export interface TranscriptMedia {
  images?: readonly DaemonImageSource[];
}

/** Keep daemon IDs separate from the original message used for copy and replay. */
export function indexedImages(message: Pick<ProjectedMessage, "metadata" | "attachments">): DaemonImageSource[] {
  const images: DaemonImageSource[] = [];
  function add(source: DaemonImageSource) {
    try {
      images.push(checkedImageSource(source));
    } catch {
      // A malformed attachment should not hide the rest of a message.
    }
  }
  const uploads = message.metadata?.upload_ids;
  if (Array.isArray(uploads)) {
    for (const id of uploads.slice(0, 16)) {
      if (typeof id === "string") add({ kind: "local", value: MANAGED_UPLOAD_PREFIX + id });
    }
  }
  if (Array.isArray(message.attachments)) {
    for (const item of message.attachments.slice(0, 16)) {
      if (isObj(item) && item.type === "image" && typeof item.id === "string") {
        add({ kind: "t3", value: item.id });
      }
    }
  }
  return images;
}

interface Transcript {
  project(messages: DaemonThreadMessage[], traces: unknown, isT3: boolean): ProjectedMessage[];
  time(value: unknown): number;
}

const { fwThreadTranscript } = globalThis as typeof globalThis & { fwThreadTranscript: Transcript };

export function projectThread(thread: DaemonThreadRecord): ProjectedMessage[] {
  const isT3 = thread.source?.toLowerCase() === "t3" || thread.id.startsWith("t3:") ||
    thread.id.startsWith("t3del_") || thread.provider?.toLowerCase() === "t3";
  if (!isT3 && !thread.traces?.length) return thread.messages;
  return fwThreadTranscript.project(thread.messages, thread.traces, isT3).map((message, index) => {
    const stamp = fwThreadTranscript.time(message.created_at);
    return {
      ...message,
      id: message.id ?? message.message_id ?? `activity:${message.activity?.[0]?.id ?? index}`,
      created_at: Number.isFinite(stamp) ? new Date(stamp).toISOString() : "",
    };
  });
}
