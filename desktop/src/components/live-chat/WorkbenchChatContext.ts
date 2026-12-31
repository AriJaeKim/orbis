import { createContext } from "react";
import type { DaemonThreadRecord } from "../../daemonThreads";

// App owns selection and connection freshness. Keep the selection during a
// disconnect so an unconfirmed draft survives until the same thread reconnects.
export const WorkbenchChatContext = createContext<{
  thread: DaemonThreadRecord | null;
  live: boolean;
}>({ thread: null, live: false });
