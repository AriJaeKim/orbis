export type ThreadRunState =
  | "starting"
  | "working"
  | "waiting"
  | "completed"
  | "failed"
  | "cancelled"
  | "idle";

export type ThreadFilter = "all" | "active" | "completed" | "archived";

export interface ThreadSummaryView {
  id: string;
  title: string;
  provider: string;
  model: string;
  createdAtEpochS: number;
  updatedAtEpochS: number;
  messageCount: number | null;
  runState: ThreadRunState;
  parentThreadId: string | null;
  unreadCount: number;
  category?: string;
  /** The computer that runs this thread. */
  hostName?: string;
  /** True for the permanent Main Console thread (pinned first, shown with a "Main" pill). */
  isMain?: boolean;
  orchestratorProject?: string;
  pinned?: boolean;
  starred?: boolean;
  archived?: boolean;
  persisted?: boolean;
}
