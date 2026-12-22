import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import { isObj } from "../../daemonValues";
import type { MessageEnvelope, MessageKind, MessageUrgency } from "../../generated/v1-mailbox";
import { formatLifecycleError } from "../context-lifecycle/lifecycleClient";
import type { MailboxClient } from "./mailboxClient";
import {
  buildRecipientMap,
  isClaudeBoundView,
  isClaudeRecipient,
  isDeliverableAddress,
  isProfileExcluded,
  makeMailboxDedupeKey,
  MAX_BODY_BYTES,
  PAGE_LIMIT,
  parseMailboxDirectorySources,
  prepareMailboxSend,
  replyParentIsTainted,
  sentTargetMatches,
  utf8Bytes,
  validMailboxPage,
  type RecipientEntry,
} from "./mailboxIsolation";

export function useThreadMailbox(opts: {
  client: MailboxClient;
  liveActiveId: string;
  activeThreadProvider?: string;
  activeThreadModel?: string;
}) {
  const { client, liveActiveId } = opts;
  const activeThreadProvider = opts.activeThreadProvider ?? "";
  const activeThreadModel = opts.activeThreadModel ?? "";
  const bindingKey = `${activeThreadProvider}\u0000${activeThreadModel}`;
  const activeRef = useRef(liveActiveId);
  activeRef.current = liveActiveId;
  const lastActiveRef = useRef(liveActiveId);
  const bindingRef = useRef(bindingKey);
  bindingRef.current = bindingKey;
  const providerRef = useRef(activeThreadProvider);
  providerRef.current = activeThreadProvider;
  const modelRef = useRef(activeThreadModel);
  modelRef.current = activeThreadModel;
  const lastBindingRef = useRef(bindingKey);

  const [toFilterInput, setToFilterInput] = useState("");
  const [includeRefusedInput, setIncludeRefusedInput] = useState(false);
  const toFilterRef = useRef("");
  const includeRefusedRef = useRef(false);

  const [messages, setMessages] = useState<MessageEnvelope[]>([]);
  const [inboxSummary, setInboxSummary] = useState("No mailbox messages loaded.");
  const [discardedNotice, setDiscardedNotice] = useState("");
  const [hasMore, setHasMore] = useState(false);
  const [statusText, setStatusText] = useState("Ready.");
  const [busy, setBusy] = useState(false);
  const inFlightRef = useRef(0);
  const draftRevRef = useRef(0);
  const pendingDedupeRef = useRef<{ fingerprint: string; key: string } | null>(null);

  const [recipients, setRecipients] = useState<RecipientEntry[]>([]);
  const [directoryVerified, setDirectoryVerified] = useState(false);
  const [senderMlExcluded, setSenderMlExcluded] = useState(true);
  const [mlIsolationEnabled, setMlIsolationEnabled] = useState(true);
  const [refusalNotice, setRefusalNotice] = useState("");

  const [recipientSelect, setRecipientSelect] = useState("");
  const [customTo, setCustomTo] = useState("");
  const [kind, setKind] = useState<MessageKind>("note");
  const [urgency, setUrgency] = useState<MessageUrgency>("queue");
  const [subject, setSubject] = useState("");
  const [body, setBody] = useState("");
  const [replyTo, setReplyTo] = useState("");
  const [refsText, setRefsText] = useState("");
  const [mlToggle, setMlToggle] = useState(false);

  const cursorRef = useRef(0);
  const lastDiscardedRef = useRef(0);
  const lastLatestRef = useRef(0);
  const viewGenRef = useRef(0);
  const dirSeqRef = useRef(0);
  const renderedClaudeRef = useRef(true);
  const directoryVerifiedRef = useRef(false);
  const mlIsolationRef = useRef(true);
  const recipientMapRef = useRef<Map<string, RecipientEntry>>(new Map());
  const messageByIdRef = useRef<Map<string, MessageEnvelope>>(new Map());
  const replyToRef = useRef("");
  replyToRef.current = replyTo;
  const mountedRef = useRef(true);
  // eslint-disable-next-line no-restricted-syntax -- track mount lifecycle to guard async daemon responses
  useEffect(() => { mountedRef.current = true; return () => { mountedRef.current = false; }; }, []);

  const recipientMap = useMemo(() => buildRecipientMap(recipients), [recipients]);
  recipientMapRef.current = recipientMap;

  const messageById = useMemo(() => {
    const map = new Map<string, MessageEnvelope>();
    for (const msg of messages) map.set(msg.id, msg);
    return map;
  }, [messages]);
  messageByIdRef.current = messageById;

  const replyMlTainted = useMemo(() => replyParentIsTainted(replyTo, messageById), [replyTo, messageById]);
  const displayMlToggle = mlToggle || replyMlTainted;
  const effectiveMlTainted = displayMlToggle || senderMlExcluded;

  const inTransition = liveActiveId !== lastActiveRef.current || bindingKey !== lastBindingRef.current;
  const effectiveMlIsolation = mlIsolationEnabled || inTransition;

  const selectedRecipient = recipientSelect ? recipientMap.get(recipientSelect) : undefined;
  const effectiveRecipientSelect =
    effectiveMlIsolation && effectiveMlTainted && selectedRecipient && isClaudeRecipient(selectedRecipient)
      ? ""
      : recipientSelect;

  const claudeView = isClaudeBoundView({
    directoryVerified: directoryVerified && !inTransition,
    toFilter: toFilterRef.current,
    activeThreadId: liveActiveId,
    activeThreadProvider,
    activeThreadModel,
    recipientMap,
    mlIsolationEnabled: effectiveMlIsolation,
  });

  const invalidateInbox = useCallback((summary: string | null, resetDir: boolean) => {
    if (resetDir || activeRef.current !== lastActiveRef.current) {
      directoryVerifiedRef.current = false; mlIsolationRef.current = true;
      setDirectoryVerified(false); setMlIsolationEnabled(true);
      dirSeqRef.current++;
    }
    viewGenRef.current++;
    renderedClaudeRef.current = true;
    cursorRef.current = 0;
    lastDiscardedRef.current = 0;
    lastLatestRef.current = 0;
    lastActiveRef.current = activeRef.current;
    messageByIdRef.current = new Map();
    setMessages([]);
    setHasMore(false);
    setDiscardedNotice("");
    if (summary !== null) setInboxSummary(summary);
  }, []);

  const loadDirectory = useCallback(async (): Promise<boolean> => {
    const dirGen = viewGenRef.current;
    const seq = ++dirSeqRef.current;
    const activeAtStart = activeRef.current;
    const bindingAtStart = bindingRef.current;
    const filterAtStart = toFilterRef.current.trim();
    directoryVerifiedRef.current = false; mlIsolationRef.current = true;
    setDirectoryVerified(false); setMlIsolationEnabled(true);

    const sources = await client.loadDirectorySources();
    const stillCurrent = () => (
      mountedRef.current
      && dirGen === viewGenRef.current
      && seq === dirSeqRef.current
      && activeRef.current === activeAtStart
      && bindingRef.current === bindingAtStart
      && toFilterRef.current.trim() === filterAtStart
    );
    if (!stillCurrent()) return false;

    const { list, verified, nextSenderExcluded, mlIsolationEnabled: nextMlIsolation, viewKeys } =
      parseMailboxDirectorySources(sources, activeAtStart, filterAtStart);

    if (viewKeys.length > 0) {
      const profs = await Promise.all(
        viewKeys.map((k) => (k === "orbis:main-console" ? Promise.resolve(sources.senderProfile) : client.getThreadProfile(k).catch(() => null))),
      );
      if (!stillCurrent()) return false;
      viewKeys.forEach((k, i) => {
        if (isProfileExcluded(profs[i], k)) {
          for (const entry of list) if (entry.address === k) entry.ml_claude_excluded = true;
        }
      });
    }

    recipientMapRef.current = buildRecipientMap(list);
    directoryVerifiedRef.current = verified; mlIsolationRef.current = nextMlIsolation;
    setSenderMlExcluded(nextSenderExcluded); setMlIsolationEnabled(nextMlIsolation);
    setRecipients(list); setDirectoryVerified(verified);
    return true;
  }, [client]);

  const loadPage = useCallback(async (reconcileTo: number | null, claudeAtStart: boolean): Promise<string> => {
    if (activeRef.current !== lastActiveRef.current) invalidateInbox(null, true);
    const gen = viewGenRef.current;
    const active = lastActiveRef.current;
    const bindingAtStart = bindingRef.current;
    const reconcile = reconcileTo !== null;
    const filter = toFilterRef.current;
    const incRefused = includeRefusedRef.current;
    let nextSince = reconcile ? 0 : cursorRef.current;
    let data = null;
    let seenDisc: number | null = null;
    let seenLatest = 0;
    let retries = 0;
    let pages = 0;
    const collected: MessageEnvelope[] = [];

    const isSuperseded = () => !mountedRef.current || gen !== viewGenRef.current || bindingRef.current !== bindingAtStart;
    const staleView = () => {
      if (isSuperseded()) return true;
      if (activeRef.current !== active) {
        invalidateInbox("Active thread changed; reload mailbox messages.", true);
        return true;
      }
      return false;
    };
    const hasDrift = (d: number, l: number) => (seenDisc !== null && d > seenDisc) || (seenLatest > 0 && l !== seenLatest);

    try {
      while (true) {
        data = await client.listMessages({
          since: nextSince,
          limit: PAGE_LIMIT,
          ...(filter ? { to: filter } : {}),
          ...(incRefused ? { include_refused: true } : {}),
        });
        if (staleView()) return "";
        if (!validMailboxPage(data, nextSince, filter)) throw new Error("Invalid mailbox page");
        const disc = Number(data.discarded_through) || 0;
        const latest = Number(data.latest_sequence) || 0;
        if (
          !reconcile
          && cursorRef.current > 0
          && (disc > lastDiscardedRef.current || (lastLatestRef.current > 0 && latest !== lastLatestRef.current) || replyToRef.current.trim())
        ) {
          return await loadPage(data.next_since, claudeAtStart);
        }
        if (reconcile && pages > 0 && hasDrift(disc, latest)) {
          seenDisc = disc;
          seenLatest = latest;
          if (retries < 2) { retries++; nextSince = 0; collected.length = 0; pages = 0; continue; }
          throw new Error("Mailbox changed during reconciliation; retry refresh");
        } else if (pages === 0) { seenDisc = disc; seenLatest = latest; }
        pages++;
        for (const msg of data.messages) collected.push(msg);
        if (reconcile && data.has_more === true && data.next_since < reconcileTo && data.next_since > nextSince) {
          nextSince = data.next_since;
          continue;
        }
        const rId = replyToRef.current.trim();
        const rIdx = pages > 1 && rId ? collected.findIndex((m) => m.id === rId) : -1;
        if (rIdx >= 0 && !data.messages.some((m) => m.id === rId)) {
          const rSince = Math.max(0, collected[rIdx].seq - 1);
          const chk = await client.listMessages({
            since: rSince,
            limit: 1,
            ...(filter ? { to: filter } : {}),
            ...(incRefused ? { include_refused: true } : {}),
          });
          if (staleView()) return "";
          if (!validMailboxPage(chk, rSince, filter)) throw new Error("Invalid mailbox page");
          const cDisc = Number(chk.discarded_through) || 0;
          const cLatest = Number(chk.latest_sequence) || 0;
          if (hasDrift(cDisc, cLatest)) {
            seenDisc = cDisc;
            seenLatest = cLatest;
            if (retries < 2) { retries++; nextSince = 0; collected.length = 0; pages = 0; continue; }
            throw new Error("Mailbox changed during reconciliation; retry refresh");
          }
          if (!chk.messages.some((m) => m.id === rId)) collected.splice(rIdx, 1);
        }
        break;
      }
    } catch (err) {
      if (isSuperseded()) return "";
      if (activeRef.current !== active) {
        invalidateInbox("Active thread changed; reload mailbox messages.", true);
        return "";
      }
      invalidateInbox("Mailbox load failed; reload mailbox messages.", false);
      throw err;
    }

    setMessages((prev) => {
      const base = reconcile ? [] : [...prev];
      const seen = new Set(base.map((m) => m.id));
      for (const msg of collected) if (!seen.has(msg.id)) { base.push(msg); seen.add(msg.id); }
      return base;
    });
    cursorRef.current = data.next_since;
    renderedClaudeRef.current = claudeAtStart;
    lastDiscardedRef.current = Number(data.discarded_through) || 0;
    lastLatestRef.current = Number(data.latest_sequence) || 0;
    setHasMore(data.has_more === true);
    setDiscardedNotice(lastDiscardedRef.current > 0 ? `Older messages discarded through sequence ${lastDiscardedRef.current}.` : "");
    setInboxSummary(
      cursorRef.current === 0 && collected.length === 0
        ? "No mailbox messages."
        : `Read through seq ${cursorRef.current}${data.has_more ? " (more messages available)." : " (end of inbox)."}`,
    );
    return `${collected.length} messages loaded`;
  }, [client, invalidateInbox]);

  const verifyAndLoad = useCallback(async (mode: "refresh" | "next"): Promise<string> => {
    if (activeRef.current !== lastActiveRef.current) {
      lastBindingRef.current = bindingRef.current;
      invalidateInbox(null, true);
    } else if (bindingRef.current !== lastBindingRef.current) {
      lastBindingRef.current = bindingRef.current;
      dirSeqRef.current++;
      directoryVerifiedRef.current = false; mlIsolationRef.current = true;
      setDirectoryVerified(false); setMlIsolationEnabled(true);
    }
    const gen = viewGenRef.current;
    const activeAtStart = activeRef.current;
    const bindingAtStart = bindingRef.current;
    let ok = false;
    try {
      ok = await loadDirectory();
    } catch (err) {
      if (!mountedRef.current || gen !== viewGenRef.current || bindingRef.current !== bindingAtStart) return "";
      throw err;
    }
    if (!ok || !mountedRef.current || gen !== viewGenRef.current || activeRef.current !== activeAtStart || bindingRef.current !== bindingAtStart) {
      if (mountedRef.current && gen === viewGenRef.current && activeRef.current !== lastActiveRef.current) {
        invalidateInbox("Active thread changed; reload mailbox messages.", true);
      }
      return "";
    }
    const nowClaude = isClaudeBoundView({
      directoryVerified: directoryVerifiedRef.current,
      toFilter: toFilterRef.current,
      activeThreadId: activeRef.current,
      activeThreadProvider: providerRef.current,
      activeThreadModel: modelRef.current,
      recipientMap: recipientMapRef.current,
      mlIsolationEnabled: mlIsolationRef.current,
    });
    const prevCursor = cursorRef.current;
    if (prevCursor > 0 && nowClaude !== renderedClaudeRef.current) {
      invalidateInbox(null, false);
      return loadPage(0, nowClaude);
    }
    return loadPage(mode === "refresh" ? prevCursor : null, nowClaude);
  }, [invalidateInbox, loadDirectory, loadPage]);

  const runAction = useCallback(async (fn: () => Promise<string>) => {
    inFlightRef.current += 1;
    setBusy(true);
    try {
      const msg = await fn();
      if (mountedRef.current && msg) setStatusText(msg);
    } catch (err) {
      if (mountedRef.current) setStatusText(formatLifecycleError(err));
    } finally {
      inFlightRef.current = Math.max(0, inFlightRef.current - 1);
      if (mountedRef.current) setBusy(inFlightRef.current > 0);
    }
  }, []);

  // eslint-disable-next-line no-restricted-syntax -- synchronize mailbox directory and messages with daemon on mount and active thread/binding changes
  useEffect(() => {
    if (liveActiveId !== lastActiveRef.current) {
      lastBindingRef.current = bindingKey;
      invalidateInbox("Active thread changed; reload mailbox messages.", true);
    } else if (bindingKey !== lastBindingRef.current) {
      lastBindingRef.current = bindingKey;
      dirSeqRef.current++;
      directoryVerifiedRef.current = false; mlIsolationRef.current = true;
      setDirectoryVerified(false); setMlIsolationEnabled(true);
    }
    void runAction(() => verifyAndLoad("refresh"));
  }, [liveActiveId, bindingKey, invalidateInbox, runAction, verifyAndLoad]);

  const handleApplyFilter = (ev: FormEvent) => {
    ev.preventDefault();
    void runAction(() => {
      toFilterRef.current = toFilterInput.trim();
      includeRefusedRef.current = includeRefusedInput;
      invalidateInbox(null, false);
      return verifyAndLoad("next");
    });
  };

  const markDraftEdited = () => { draftRevRef.current += 1; pendingDedupeRef.current = null; };

  const handleAck = (msg: MessageEnvelope) => {
    void runAction(async () => {
      const gen = viewGenRef.current;
      const activeAtStart = activeRef.current;
      const bindingAtStart = bindingRef.current;
      const stale = () => !mountedRef.current || gen !== viewGenRef.current
        || activeRef.current !== activeAtStart || bindingRef.current !== bindingAtStart;
      let acked;
      try { acked = await client.ackMessage(msg.id); }
      catch (err) { if (stale()) return ""; throw err; }
      if (stale()) return "";
      const updated = acked?.message;
      if (!isObj(updated) || updated.id !== msg.id || updated.state !== "acked") {
        throw new Error("Invalid daemon acknowledgement response");
      }
      setMessages((prev) => prev.map((m) => (m.id === msg.id ? { ...m, state: updated.state } : m)));
      return `Acknowledged ${msg.id} (${updated.state})`;
    });
  };

  const handleReplyClick = (msg: MessageEnvelope) => {
    markDraftEdited();
    setReplyTo(msg.id);
    if (replyParentIsTainted(msg.id, messageByIdRef.current)) setMlToggle(true);
    const sender = String(msg.from || "").trim();
    if (sender && isDeliverableAddress(sender) && recipientMap.has(sender)) {
      setRecipientSelect(sender);
      setCustomTo("");
    } else {
      setRecipientSelect("");
      setCustomTo(sender);
    }
  };

  const bodyBytes = utf8Bytes(body);
  const bodyOverCap = bodyBytes > MAX_BODY_BYTES;

  const handleSend = (ev: FormEvent) => {
    ev.preventDefault();
    void runAction(async () => {
      setRefusalNotice("");
      const submittedDraftRev = draftRevRef.current;
      const transitioning = liveActiveId !== lastActiveRef.current || bindingKey !== lastBindingRef.current
        || activeRef.current !== lastActiveRef.current || bindingRef.current !== lastBindingRef.current;
      const target = customTo.trim() || effectiveRecipientSelect.trim();
      const tainted = displayMlToggle || replyParentIsTainted(replyTo, messageByIdRef.current) || senderMlExcluded;
      const { fingerprint, payload } = prepareMailboxSend({
        target, kind, urgency, subject, body, refsText, replyTo, tainted,
        recipientMap: recipientMapRef.current,
        directoryVerified: directoryVerifiedRef.current && !transitioning,
        mlIsolationEnabled: mlIsolationRef.current || transitioning,
      });
      const dedupeKey = pendingDedupeRef.current?.fingerprint === fingerprint
        ? pendingDedupeRef.current.key
        : makeMailboxDedupeKey();
      pendingDedupeRef.current = { fingerprint, key: dedupeKey };
      const outcome = await client.sendMessage({ ...payload, dedupe_key: dedupeKey });
      if (!mountedRef.current) return "";
      if (outcome.refused) {
        if (pendingDedupeRef.current?.key === dedupeKey) pendingDedupeRef.current = null;
        const code = outcome.error?.code || "claude_ml_context_excluded";
        const rid = outcome.receipt?.id || "unknown";
        setRefusalNotice(`Delivery refused (${code}) · scrubbed receipt ${rid}`);
        return `Refused: ${code} (${rid})`;
      }
      const sent = outcome.data?.message;
      const sentId = typeof sent?.id === "string" ? sent.id.trim() : "";
      const sentTo = typeof sent?.to === "string" ? sent.to.trim() : "";
      if (!sentId || !sentTargetMatches(target, sentTo)) throw new Error("Invalid daemon send response");
      if (pendingDedupeRef.current?.key === dedupeKey) pendingDedupeRef.current = null;
      if (draftRevRef.current === submittedDraftRev) {
        setSubject(""); setBody(""); setReplyTo(""); setRefsText(""); setCustomTo("");
      }
      return `Sent ${sentId}`;
    });
  };

  const deliverableRecipients = useMemo(
    () => [...recipientMap.values()].filter((entry) => isDeliverableAddress(entry.address)),
    [recipientMap],
  );

  return {
    toFilterInput, includeRefusedInput, messages, inboxSummary, discardedNotice, hasMore,
    statusText, busy, senderMlExcluded, mlIsolationEnabled: effectiveMlIsolation, refusalNotice, deliverableRecipients,
    recipientSelect: effectiveRecipientSelect, customTo, kind, urgency, subject, body, bodyBytes, bodyOverCap,
    replyTo, refsText, mlToggle: displayMlToggle, effectiveMlTainted, claudeView,
    setToFilterInput, setIncludeRefusedInput,
    setKind: (v: MessageKind) => { markDraftEdited(); setKind(v); },
    setUrgency: (v: MessageUrgency) => { markDraftEdited(); setUrgency(v); },
    setSubject: (v: string) => { markDraftEdited(); setSubject(v); },
    setBody: (v: string) => { markDraftEdited(); setBody(v); },
    setReplyTo: (v: string) => {
      markDraftEdited();
      setReplyTo(v);
      if (replyParentIsTainted(v, messageByIdRef.current)) setMlToggle(true);
    },
    setRefsText: (v: string) => { markDraftEdited(); setRefsText(v); },
    setMlToggle: (checked: boolean) => {
      markDraftEdited();
      setMlToggle(checked);
      const iso = mlIsolationRef.current || liveActiveId !== lastActiveRef.current || bindingKey !== lastBindingRef.current
        || activeRef.current !== lastActiveRef.current || bindingRef.current !== lastBindingRef.current;
      if (checked && iso && recipientSelect) {
        const sel = recipientMapRef.current.get(recipientSelect);
        if (sel && isClaudeRecipient(sel)) setRecipientSelect("");
      }
    },
    onRecipientSelectChange: (v: string) => { markDraftEdited(); setRecipientSelect(v); if (v) setCustomTo(""); },
    onCustomToChange: (v: string) => { markDraftEdited(); setCustomTo(v); if (v.trim()) setRecipientSelect(""); },
    onRefresh: () => void runAction(() => verifyAndLoad("refresh")),
    onLoadNext: () => void runAction(() => verifyAndLoad("next")),
    handleApplyFilter, handleAck, handleReplyClick, handleSend,
  };
}
