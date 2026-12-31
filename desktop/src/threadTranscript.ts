import type { DaemonThreadMessage, DaemonThreadRecord } from "./daemonThreads";
import { checkedImageSource, type DaemonImageSource, MANAGED_UPLOAD_PREFIX } from "./daemonMedia";
import { V1_ROUTES } from "./generated/v1-client";
import { isObj } from "./daemonValues";
import "../../web/assets/thread_transcript.js";

const MEDIA_QUERY = V1_ROUTES.getMediaLocal + "?path=";
const T3_ATTACHMENT_PREFIX = V1_ROUTES.getIntegrationsT3AttachmentsId.replace("{id}", "");
const MAX_IMAGE_REF_LENGTH = 4096;
const MANAGED_MEDIA_REF = /^media\/[a-z0-9_-][a-z0-9_.-]*$/i;

export interface TranscriptStep {
  id: string;
  title: string;
  detail: string;
  status: string;
}

type ProjectedMessage = DaemonThreadMessage & {
  message_id?: string;
  attachments?: unknown;
  image_refs?: unknown;
  activity?: TranscriptStep[];
  streaming?: boolean;
  status?: string;
};

export interface TranscriptMedia {
  images?: readonly DaemonImageSource[];
}

/** Keep daemon IDs separate from the original message used for copy and replay. */
export function indexedImages(message: Pick<ProjectedMessage, "metadata" | "attachments" | "image_refs">): DaemonImageSource[] {
  const images: DaemonImageSource[] = [];
  const seen = new Set<string>();
  function add(source: DaemonImageSource) {
    try {
      const checked = checkedImageSource(source);
      const key = checked.kind + ":" + checked.value;
      if (seen.has(key)) return;
      seen.add(key);
      images.push(checked);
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
  if (Array.isArray(message.image_refs)) {
    for (const ref of message.image_refs.slice(0, 16)) {
      if (typeof ref !== "string" || ref.length > MAX_IMAGE_REF_LENGTH) continue;
      if (ref.startsWith(T3_ATTACHMENT_PREFIX)) {
        add({ kind: "t3", value: ref.slice(T3_ATTACHMENT_PREFIX.length) });
        continue;
      }
      if (ref.startsWith(MEDIA_QUERY)) {
        const rawQuery = ref.slice(MEDIA_QUERY.length);
        if (/[&#]/.test(rawQuery)) continue;
        let decoded: string;
        try {
          decoded = decodeURIComponent(rawQuery.replace(/\+/g, " ")).replace(/\\/g, "/");
        } catch {
          continue;
        }
        const normalized = decoded.replace(/^\/api\/uploads\//, MANAGED_UPLOAD_PREFIX);
        if (MANAGED_MEDIA_REF.test(normalized) || normalized.startsWith(MANAGED_UPLOAD_PREFIX)) {
          add({ kind: "local", value: normalized });
        }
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
