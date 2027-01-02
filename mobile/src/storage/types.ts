import type { ProviderQuota, ThreadPage, ThreadSummary } from '../api/contracts';
import type { DaemonClient } from '../api/daemonClient';

// Wave 3D entry point: await openMobileStorage() from ./native. Times are epoch ms.
// A switch, edit or removal invalidates the previous session. Rebind UI by uuid.
export type HostProfile = Readonly<{
  uuid: string;
  name: string;
  url: string;
  allowPrivateHttp: boolean;
  createdAt: number;
  lastConnectedAt: number | null;
}>;
export type HostInput = Pick<HostProfile, 'name' | 'url' | 'allowPrivateHttp'> & { token: string };
export type Peer = Readonly<{ id: string; status: string }>;
export type CacheSnapshot = Readonly<{
  threads: readonly ThreadSummary[];
  quotas: readonly ProviderQuota[];
  peers: readonly Peer[];
  lastEventId: string | null;
  lastSyncedAt: number | null;
}>;
export type Prompt = Readonly<{
  threadId: string; prompt: string; uploadIds?: readonly string[];
  deliveryMode?: 'prompt' | 'steer'; expectedRequestId?: string;
}>;
export type OutboxItem = Prompt & Readonly<{
  clientRequestId: string;
  unconfirmed?: boolean;
  createdAt: number;
  state: 'pending' | 'held' | 'failed';
  error: string | null;
}>;
export type Requeued = Readonly<{
  id: string;
  /** Another row of the thread still owns a pause. */
  paused: boolean;
  /** Pending rows of the thread that precede this one in send order. */
  ahead: readonly string[];
}>;
export type Draft = Readonly<{ id: string; threadId: string; text: string; uploadIds?: readonly string[] }>;
export interface DurableOutbox {
  drafts: {
    id(): string;
    list(): Promise<Draft[]>;
    save(draft: Draft): Promise<void>;
  };
  /** Resolves after SQLite commit. Call flush after enqueue and on reconnect. */
  enqueue(prompt: Prompt, draftId?: string): Promise<string>;
  list(): Promise<OutboxItem[]>;
  flush(): Promise<void>;
  confirmHeld(url: string): Promise<void>;
  /** Like markFailed, still commits when the session ends first. Neither can cause a send. */
  discard(clientRequestId: string, pause?: { threadId: string; action: 'keep' | 'release' }): Promise<void>;
  /** Stops a pending prompt from ever being sent again until requeue. */
  markFailed(clientRequestId: string, error: string, pause?: boolean): Promise<void>;
  setDelivery(clientRequestId: string, mode: 'prompt' | 'steer', expectedRequestId?: string): Promise<void>;
  resumeThread(threadId: string): Promise<void>;
  /** The user asked to resend a failed prompt. Releases only this row's pause. A new
   *  request ID replaces the old one in place, so the message keeps its queue position. */
  requeue(clientRequestId: string, newId?: boolean): Promise<Requeued>;
}
export type WatchOptions = Readonly<{
  /** Default true. False leaves every send to the caller. */
  autoFlush?: boolean;
}>;
export interface HostSession {
  readonly profile: HostProfile;
  readonly client: DaemonClient;
  readonly outbox: DurableOutbox;
  snapshot(): Promise<CacheSnapshot>;
  /** Includes streamed text the cache does not hold yet. */
  tail(threadId: string): Promise<ThreadPage | null>;
  /** Moves whenever a sync or a streamed chunk may have changed snapshot() or tail(). */
  revision(): number;
  sync(): Promise<void>;
  /** Runs until aborted or invalidated. A transient error is reported before retry. */
  watch(signal: AbortSignal, onChange: (error?: unknown) => void, options?: WatchOptions): Promise<void>;
}
export interface HostProfiles {
  list(): Promise<HostProfile[]>;
  active(): Promise<HostSession | null>;
  add(input: HostInput): Promise<HostProfile>;
  /** A changed origin requires an explicitly supplied credential. */
  edit(uuid: string, changes: Partial<HostInput>): Promise<HostProfile>;
  switchTo(uuid: string): Promise<HostSession>;
  remove(uuid: string): Promise<void>;
  close(): Promise<void>;
}
