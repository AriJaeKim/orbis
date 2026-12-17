import type { DaemonThreadMessage, DaemonThreadRecord } from "./daemonThreads";
import "../../web/assets/thread_transcript.js";

export interface TranscriptStep {
  id: string;
  title: string;
  detail: string;
  status: string;
}

type ProjectedMessage = DaemonThreadMessage & {
  message_id?: string;
  activity?: TranscriptStep[];
  streaming?: boolean;
  status?: string;
};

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
