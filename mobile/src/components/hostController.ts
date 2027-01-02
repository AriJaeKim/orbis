import { unauthorized } from '../api/hostSession';
import type { ThreadPage } from '../api/contracts';
import type { DaemonClient } from '../api/daemonClient';
import { DISCARD_FAILED, ThreadOutbox } from '../screens/threadOutbox';
import type { ProfileStorage } from '../storage/hostProfiles';
import { serial } from '../storage/sql';
import type { CacheSnapshot, HostInput, HostProfile, HostSession } from '../storage/types';

export type ConnectionState = 'connecting' | 'live' | 'offline' | 'paused';
export type HeldPrompt = Readonly<{ id: string; threadId: string; text: string }>;
export type HostView = Readonly<{
  /** Changes with every session. Remount anything that captured its client. */
  key: string;
  profile: HostProfile;
  client: DaemonClient;
  snapshot: CacheSnapshot;
  connection: ConnectionState;
  connectionError: string;
  threadId?: string;
  tail: ThreadPage | null;
  boxes: readonly ThreadOutbox[];
  held: readonly HeldPrompt[];
  unsent: number;
}>;
export type HostState = Readonly<{
  status: 'opening' | 'ready' | 'failed';
  pendingCleanup?: number;
  profiles: readonly HostProfile[];
  active?: HostView;
  switchingTo?: string;
  refreshing: boolean;
  foreground: boolean;
  error: string;
}>;

type Boxes = Map<string, ThreadOutbox>;
type Host = {
  session: HostSession; view: HostView; boxes: Boxes; previous?: Boxes;
  unsubscribers: (() => void)[];
  closed: boolean; stop?: AbortController; watching: Promise<void>; reading: boolean; stale: boolean;
  /** The session revision the view was read at. */
  revision: number;
};
const message = (error: unknown) => error instanceof Error ? error.message : 'Something went wrong.';
const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
let sessions = 0;

/** Binds the active host's SQLite cache, event stream and outboxes to one view. */
export class HostController {
  private state: HostState = { status: 'opening', profiles: [], refreshing: false, foreground: false, error: '' };
  private listeners = new Set<() => void>();
  private storage?: ProfileStorage;
  private host?: Host;
  private readonly run = serial();
  private readonly authRequired = new Set<string>();
  private readonly selected = new Map<string, string>();
  private readonly boxes = new Map<string, Boxes>();

  constructor(private readonly open: () => Promise<ProfileStorage>, private readonly now: () => number = Date.now) {}

  snapshot = () => this.state;
  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  };
  private update(change: Partial<HostState>) {
    this.state = { ...this.state, ...change };
    for (const listener of this.listeners) listener();
  }
  // An old session can still settle a request. It must never paint the new host.
  private show(host: Host, change: Partial<HostView>) {
    if (host.closed) return;
    host.view = { ...host.view, ...change };
    if (this.host === host) this.update({ active: host.view });
  }

  start = () => this.run(async () => {
    if (this.storage) return;
    this.update({ status: 'opening', error: '' });
    try {
      this.storage = await this.open();
      await this.rebind(this.storage);
      this.update({ status: 'ready' });
    } catch (error) {
      // A missing credential still leaves a list to repair from Settings.
      this.update({ status: this.storage ? 'ready' : 'failed', error: message(error) });
    }
  });

  switchTo = (uuid: string) => this.change(uuid, async storage => {
    if (this.host?.view.profile.uuid === uuid) return;
    await this.enter(storage, uuid);
  });
  add = (input: HostInput) => this.change(undefined, async storage => {
    const { uuid } = await storage.add(input);
    this.update({ profiles: await storage.list() });
    await this.enter(storage, uuid);
  });
  edit = (uuid: string, changes: Partial<HostInput>) => this.change(undefined, async storage => {
    // An edit ends the active session even when a later step of it fails.
    const url = this.state.profiles.find(profile => profile.uuid === uuid)?.url;
    try {
      const updated = await storage.edit(uuid, changes);
      if (changes.token !== undefined) this.authRequired.delete(uuid);
      if (updated.url !== url) {
        // Drafts, notices and the open thread belong to the old address, like its cache.
        if (this.host?.view.profile.uuid === uuid) this.unbind();
        this.boxes.delete(uuid);
        this.selected.delete(uuid);
      }
    }
    finally { await this.rebind(storage); }
  });
  remove = (uuid: string) => this.change(undefined, async storage => {
    try { await storage.remove(uuid); }
    finally {
      try { await this.rebind(storage); }
      finally {
        if (!this.state.profiles.some(profile => profile.uuid === uuid)) {
          this.authRequired.delete(uuid);
          this.selected.delete(uuid);
          this.boxes.delete(uuid);
        }
      }
    }
  });

  retryCleanup = () => this.change(undefined, async storage => {
    await storage.retryCleanup();
    const pendingCleanup = await storage.pendingCleanup();
    this.update({ pendingCleanup });
    if (pendingCleanup) throw new Error('Some host data could not be removed. Retry cleanup.');
  });

  private change(switchingTo: string | undefined, work: (storage: ProfileStorage) => Promise<void>) {
    return this.run(async () => {
      if (!this.storage) throw new Error('Storage is not open.');
      this.update({ switchingTo, error: '' });
      try { await work(this.storage); }
      catch (error) {
        this.update({ error: message(error) });
        throw error;
      } finally { this.update({ switchingTo: undefined }); }
    });
  }

  // Opening a session closes the previous one, so its cache can fail to read only
  // after there is nothing left to stay on. Open the previous host again instead.
  private async enter(storage: ProfileStorage, uuid: string) {
    const previous = this.host?.view.profile.uuid;
    try { await this.bind(await storage.switchTo(uuid)); }
    catch (error) {
      try {
        if (previous) await this.bind(await storage.switchTo(previous));
        else this.unbind();
      } catch { this.unbind(); }
      throw error;
    }
  }

  private async rebind(storage: ProfileStorage) {
    const profiles = await storage.list();
    this.update({ profiles, pendingCleanup: await storage.pendingCleanup() });
    try {
      const session = await storage.active() ?? (profiles.length ? await storage.switchTo(profiles[0].uuid) : null);
      if (session) await this.bind(session);
      else this.unbind();
    } catch (error) {
      this.unbind();
      throw error;
    }
  }

  private retire() {
    const { host } = this;
    if (!host) return;
    // Closed first, so nothing below repaints the outgoing host.
    host.closed = true;
    host.stop?.abort();
    host.unsubscribers.splice(0).forEach(unsubscribe => unsubscribe());
    host.boxes.forEach(box => box.dispose());
    this.boxes.set(host.view.profile.uuid, new Map([...(host.previous ?? []), ...host.boxes]));
    this.host = undefined;
  }
  private unbind() {
    this.retire();
    this.update({ active: undefined });
  }

  // Read everything the first frame needs, then replace the old host in one update.
  private async bind(session: HostSession) {
    if (this.host?.session === session) return;
    const { uuid } = session.profile;
    // Taken before the reads, so a change that lands during them is read again.
    const revision = session.revision();
    const [snapshot, rows, drafts] = await Promise.all([
      session.snapshot(), session.outbox.list(), session.outbox.drafts.list(),
    ]);
    const remembered = this.selected.get(uuid);
    const threadId = snapshot.threads.some(thread => thread.id === remembered) ? remembered : snapshot.threads[0]?.id;
    const tail = threadId ? await session.tail(threadId) : null;
    this.retire();
    const host: Host = {
      session, boxes: new Map(), unsubscribers: [], previous: this.boxes.get(uuid),
      closed: false, watching: Promise.resolve(), reading: false, stale: false, revision,
      view: {
        key: uuid + ':' + (++sessions), profile: session.profile, client: session.client, snapshot, threadId, tail,
        connection: this.state.foreground ? 'connecting' : 'paused', connectionError: '',
        boxes: [], held: [], unsent: 0,
      },
    };
    const threads = new Set(rows.map(row => row.threadId));
    for (const draft of drafts) threads.add(draft.threadId);
    if (threadId) threads.add(threadId);
    for (const id of threads) {
      this.addBox(host, id, rows.filter(row => row.threadId === id), drafts.filter(draft => draft.threadId === id));
    }
    this.host = host;
    this.publishBoxes(host);
    void this.connect(host);
  }

  private addBox(host: Host, threadId: string, rows?: Awaited<ReturnType<HostSession['outbox']['list']>>,
    drafts?: Awaited<ReturnType<HostSession['outbox']['drafts']['list']>>) {
    if (host.boxes.has(threadId)) return;
    const box = new ThreadOutbox(threadId, {
      client: host.session.client, durable: host.session.outbox, rows, drafts, previous: host.previous?.get(threadId), now: this.now,
    });
    host.boxes.set(threadId, box);
    box.setOnline(host.view.connection === 'live', this.authRequired.has(host.view.profile.uuid));
    host.unsubscribers.push(box.subscribe(() => this.publishBoxes(host)));
  }

  private publishBoxes(host: Host) {
    const boxes = [...host.boxes.values()];
    let unsent = 0;
    const held: HeldPrompt[] = [];
    for (const box of boxes) {
      const { saving, prompt, steering, queue, blocked, failed } = box.snapshot();
      unsent += saving.length + queue.length + blocked.length + failed.length + Number(!!prompt) + Number(!!steering);
      for (const { id, text } of blocked) held.push({ id, text, threadId: box.threadId });
    }
    const { view } = host;
    // Every keystroke in a draft lands here. Only counts and rows matter to the shell.
    if (this.state.active === view && view.unsent === unsent && view.boxes.length === boxes.length
      && same(view.held, held)) return;
    this.show(host, { boxes: view.boxes.length === boxes.length ? view.boxes : boxes, held, unsent });
  }

  select = async (threadId: string) => {
    const { host } = this;
    if (!host) return;
    const { uuid } = host.view.profile;
    // First, so a tap back to the current thread cancels one that is still loading.
    this.selected.set(uuid, threadId);
    if (host.view.threadId === threadId) return;
    let tail: ThreadPage | null = null;
    try { tail = await host.session.tail(threadId); }
    catch (error) { if (!host.closed) this.update({ error: message(error) }); }
    if (host.closed || this.selected.get(uuid) !== threadId) return;
    this.addBox(host, threadId);
    this.show(host, { threadId, tail, boxes: [...host.boxes.values()] });
  };

  /** The one path that sends a held prompt: the user confirmed this exact address. */
  confirmHeld = async (url: string) => {
    const { host } = this;
    if (!host) return;
    await host.session.outbox.confirmHeld(url);
    host.boxes.forEach(box => box.release('blocked'));
  };
  discardHeld = async ({ id, threadId }: HeldPrompt) => {
    if (await this.host?.boxes.get(threadId)?.cancel(id) === false) throw new Error(DISCARD_FAILED);
  };

  setForeground = (foreground: boolean) => {
    if (this.state.foreground === foreground) return;
    this.update({ foreground });
    if (!this.host) return;
    if (foreground) void this.connect(this.host);
    else this.pause(this.host);
  };

  private pause(host: Host) {
    host.stop?.abort();
    host.stop = undefined;
    this.connection(host, 'paused');
  }

  private connection(host: Host, connection: ConnectionState, connectionError = '') {
    this.show(host, { connection, connectionError });
    const authRequired = this.authRequired.has(host.view.profile.uuid);
    host.boxes.forEach(box => box.setOnline(connection === 'live', authRequired));
  }

  private async connect(host: Host) {
    // watch() refuses a second caller until the previous one has unwound.
    await host.watching;
    if (host.closed || host.stop || !this.state.foreground) return;
    if (this.authRequired.has(host.view.profile.uuid)) {
      this.connection(host, 'offline', 'Authentication required. Update the token or refresh to retry.');
      return;
    }
    const stop = host.stop = new AbortController();
    this.connection(host, 'connecting');
    // watch() would send through one queue, blind to what a box already has on the
    // wire. The boxes own delivery, so one slow thread never holds back another.
    host.watching = host.session.watch(stop.signal, error => this.changed(host, stop, error),
      { autoFlush: false }).catch(error => {
      if (stop.signal.aborted || host.closed) return;
      host.stop = undefined;
      this.connection(host, 'offline', message(error));
    });
  }

  private changed(host: Host, stop: AbortController, error?: unknown) {
    if (stop.signal.aborted || host.closed) return;
    if (error) {
      if (unauthorized(error)) {
        this.authRequired.add(host.view.profile.uuid);
        this.connection(host, 'offline', 'Authentication required. Update the token or refresh to retry.');
      } else this.connection(host, 'offline', message(error));
      return;
    }
    if (host.view.connection !== 'live') this.connection(host, 'live');
    else host.boxes.forEach(box => box.nudge());
    void this.reload(host);
  }

  // Frames can arrive faster than SQLite answers. One read covers all of them.
  private async reload(host: Host) {
    host.stale = true;
    if (host.reading) return;
    host.reading = true;
    try {
      while (host.stale && !host.closed) {
        host.stale = false;
        const revision = host.session.revision();
        const snapshot = await host.session.snapshot();
        // Streamed text, and two syncs in one millisecond, move the revision but not the sync time.
        const shown = host.view.snapshot;
        if (revision === host.revision && snapshot.lastSyncedAt === shown.lastSyncedAt
          && snapshot.lastEventId === shown.lastEventId) continue;
        host.revision = revision;
        const selected = host.view.threadId;
        let threadId = selected;
        if (!snapshot.threads.some(thread => thread.id === threadId)) threadId = snapshot.threads[0]?.id;
        const tail = threadId ? await host.session.tail(threadId) : null;
        if (host.closed) return;
        if (threadId) this.addBox(host, threadId);
        const { view } = host;
        this.show(host, {
          snapshot, profile: host.session.profile, boxes: [...host.boxes.values()],
          // The user can pick another thread while this one is being read.
          ...(view.threadId === selected && { threadId, tail: same(tail, view.tail) ? view.tail : tail }),
        });
        this.update({ profiles: this.state.profiles.map(row =>
          row.uuid === host.view.profile.uuid ? host.view.profile : row) });
      }
    } catch (error) {
      if (!host.closed) this.update({ error: message(error) });
    } finally { host.reading = false; }
  }

  /** Pull to refresh. Offline, this skips the remaining reconnect delay. */
  refresh = async () => {
    const { host } = this;
    if (!host || this.state.refreshing) return;
    if (host.view.connection !== 'live') {
      this.authRequired.delete(host.view.profile.uuid);
      host.stop?.abort();
      host.stop = undefined;
      await this.connect(host);
      return;
    }
    this.update({ refreshing: true });
    try {
      await host.session.sync();
      await this.reload(host);
    } catch (error) {
      if (!host.closed) {
        if (unauthorized(error)) this.authRequired.add(host.view.profile.uuid);
        // Reconnect, so the stream itself reports whether the host is reachable.
        this.connection(host, 'offline', message(error));
        host.stop?.abort();
        host.stop = undefined;
        void this.connect(host);
      }
    } finally { this.update({ refreshing: false }); }
  };

  dismissError = () => this.update({ error: '' });

  close = () => this.run(async () => { this.unbind(); });
}
