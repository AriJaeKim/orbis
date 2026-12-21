import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import { isObj } from "../../daemonValues";
import type { MessageEnvelope, MessageKind, MessageUrgency } from "../../generated/v1-mailbox";
import { formatLifecycleError } from "../context-lifecycle/lifecycleClient";
import type { MailboxClient } from "./mailboxClient";
import {
  buildRecipientMap,
  DELEGATES_CAP,
  isClaudeBoundView,
  isClaudeRecipient,
  isClaudeText,
  isCompletePage,
  isDeliverableAddress,
  isProfileExcluded,
  MAX_BODY_BYTES,
  MAX_SUBJECT_BYTES,
  PAGE_LIMIT,
  replyParentIsTainted,
  resolveRecipient,
  splitRefs,
  T3_THREADS_CAP,
  THREAD_SUMMARY_CAP,
  utf8Bytes,
  validMailboxPage,
  type RecipientEntry,
} from "./mailboxIsolation";

export function useThreadMailbox(opts: { client: MailboxClient; liveActiveId: string }) {
  const { client, liveActiveId } = opts;
  const activeRef = useRef(liveActiveId);
  activeRef.current = liveActiveId;
  const lastActiveRef = useRef(liveActiveId);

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

  const [recipients, setRecipients] = useState<RecipientEntry[]>([]);
  const [directoryVerified, setDirectoryVerified] = useState(false);
  const [senderMlExcluded, setSenderMlExcluded] = useState(true);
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
  const recipientMapRef = useRef<Map<string, RecipientEntry>>(new Map());
  const messageByIdRef = useRef<Map<string, MessageEnvelope>>(new Map());
  const replyToRef = useRef("");
  replyToRef.current = replyTo;
  const mountedRef = useRef(true);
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
  const effectiveMlTainted = mlToggle || replyMlTainted || senderMlExcluded;

  useEffect(() => { if (replyMlTainted) setMlToggle(true); }, [replyMlTainted]);
  useEffect(() => {
    if (!effectiveMlTainted || !recipientSelect) return;
    const selected = recipientMap.get(recipientSelect);
    if (selected && isClaudeRecipient(selected)) setRecipientSelect("");
  }, [effectiveMlTainted, recipientSelect, recipientMap]);

  const claudeView = isClaudeBoundView({
    directoryVerified,
    toFilter: toFilterRef.current,
    activeThreadId: liveActiveId,
    recipientMap,
  });

  const invalidateInbox = useCallback((summary: string | null, resetDir: boolean) => {
    if (resetDir || activeRef.current !== lastActiveRef.current) {
      directoryVerifiedRef.current = false;
      setDirectoryVerified(false);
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
    const filterAtStart = toFilterRef.current.trim();
    directoryVerifiedRef.current = false;
    setDirectoryVerified(false);

    const { threadsRes, t3Res, delegatesRes, senderProfile } = await client.loadDirectorySources();
    const stillCurrent = () => (
      mountedRef.current
      && dirGen === viewGenRef.current
      && seq === dirSeqRef.current
      && activeRef.current === activeAtStart
      && toFilterRef.current.trim() === filterAtStart
    );
    if (!stillCurrent()) {
      directoryVerifiedRef.current = false;
      if (mountedRef.current) setDirectoryVerified(false);
      return false;
    }

    const delItems = delegatesRes?.delegates ?? delegatesRes?.items;
    let verified =
      isCompletePage(threadsRes, threadsRes?.threads, THREAD_SUMMARY_CAP)
      && isCompletePage(t3Res, t3Res?.threads, T3_THREADS_CAP)
      && isCompletePage(delegatesRes, delItems, DELEGATES_CAP);
    const nextSenderExcluded = isProfileExcluded(senderProfile, "orbis:main-console");

    const list: RecipientEntry[] = [];
    const addEntry = (item: unknown, prefix: "orbis:" | "t3:" | "delegate:") => {
      if (!isObj(item) || typeof item.id !== "string" || !item.id.trim()) { verified = false; return; }
      const rawId = item.id;
      const addr = prefix === "t3:" ? prefix + rawId : rawId.startsWith(prefix) ? rawId : prefix + rawId;
      const title = typeof item.title === "string" && item.title ? item.title : rawId;
      list.push({
        address: addr,
        label: `${title} (${addr})`,
        provider: typeof item.provider === "string" ? item.provider : "",
        model: typeof item.model === "string" ? item.model : "",
        claude_bound: item.claude_bound === true,
        ml_claude_excluded: item.ml_claude_excluded === true,
      });
    };

    for (const t of Array.isArray(threadsRes?.threads) ? threadsRes.threads : []) {
      if (!isObj(t) || typeof t.id !== "string" || !t.id.trim()) { verified = false; continue; }
      if (t.source !== "t3" && t.source !== "delegate") addEntry(t, "orbis:");
    }
    for (const t of Array.isArray(t3Res?.threads) ? t3Res.threads : []) addEntry(t, "t3:");
    for (const d of Array.isArray(delItems) ? delItems : []) {
      if (!isObj(d) || typeof d.id !== "string" || !d.id.trim()) { verified = false; continue; }
      if (d.target_node || d.remote_id || (d.id.includes(":") && !d.id.startsWith("delegate:"))) continue;
      addEntry({ ...d, title: "" }, "delegate:");
    }

    const viewKeys = new Set<string>();
    for (const raw of [activeAtStart, filterAtStart]) {
      if (!raw) continue;
      for (const entry of list) {
        if (!entry.address.startsWith("delegate:") && (entry.address === raw || (!raw.includes(":") && entry.address === `orbis:${raw}`))) {
          viewKeys.add(entry.address);
        }
      }
    }

    if (viewKeys.size > 0) {
      const keys = [...viewKeys];
      const profs = await Promise.all(
        keys.map((k) => (k === "orbis:main-console" ? Promise.resolve(senderProfile) : client.getThreadProfile(k).catch(() => null))),
      );
      if (!stillCurrent()) {
        directoryVerifiedRef.current = false;
        if (mountedRef.current) setDirectoryVerified(false);
        return false;
      }
      keys.forEach((k, i) => {
        if (isProfileExcluded(profs[i], k)) {
          for (const entry of list) if (entry.address === k) entry.ml_claude_excluded = true;
        }
      });
    }

    recipientMapRef.current = buildRecipientMap(list);
    directoryVerifiedRef.current = verified;
    setSenderMlExcluded(nextSenderExcluded);
    setRecipients(list);
    setDirectoryVerified(verified);
    return true;
  }, [client]);

  const loadPage = useCallback(async (reconcileTo: number | null, claudeAtStart: boolean): Promise<string> => {
    if (activeRef.current !== lastActiveRef.current) invalidateInbox(null, true);
    const gen = viewGenRef.current;
    const active = lastActiveRef.current;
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

    const staleView = () => {
      if (mountedRef.current && gen === viewGenRef.current && activeRef.current === active) return false;
      if (mountedRef.current) invalidateInbox("Active thread changed; reload mailbox messages.", true);
      return true;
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
        if (staleView()) return "Mailbox view changed; discarded stale page";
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
          if (staleView()) return "Mailbox view changed; discarded stale page";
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
      if (mountedRef.current) invalidateInbox("Mailbox load failed; reload mailbox messages.", false);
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
    if (activeRef.current !== lastActiveRef.current) invalidateInbox(null, true);
    const ok = await loadDirectory();
    if (!ok || activeRef.current !== lastActiveRef.current) {
      if (activeRef.current !== lastActiveRef.current) invalidateInbox("Active thread changed; reload mailbox messages.", true);
      return "Mailbox view changed; discarded stale refresh";
    }
    const nowClaude = isClaudeBoundView({
      directoryVerified: directoryVerifiedRef.current,
      toFilter: toFilterRef.current,
      activeThreadId: activeRef.current,
      recipientMap: recipientMapRef.current,
    });
    const prevCursor = cursorRef.current;
    if (prevCursor > 0 && nowClaude !== renderedClaudeRef.current) {
      invalidateInbox(null, false);
      return loadPage(0, nowClaude);
    }
    return loadPage(mode === "refresh" ? prevCursor : null, nowClaude);
  }, [invalidateInbox, loadDirectory, loadPage]);

  const runAction = useCallback(async (fn: () => Promise<string>) => {
    setBusy(true);
    try {
      const msg = await fn();
      if (mountedRef.current && msg) setStatusText(msg);
    } catch (err) {
      if (mountedRef.current) setStatusText(formatLifecycleError(err));
    } finally {
      if (mountedRef.current) setBusy(false);
    }
  }, []);

  useEffect(() => {
    if (liveActiveId !== lastActiveRef.current) invalidateInbox("Active thread changed; reload mailbox messages.", true);
    void runAction(() => verifyAndLoad("refresh"));
  }, [liveActiveId, invalidateInbox, runAction, verifyAndLoad]);

  const handleApplyFilter = (ev: FormEvent) => {
    ev.preventDefault();
    void runAction(() => {
      toFilterRef.current = toFilterInput.trim();
      includeRefusedRef.current = includeRefusedInput;
      invalidateInbox(null, false);
      return verifyAndLoad("next");
    });
  };

  const handleAck = (msg: MessageEnvelope) => {
    void runAction(async () => {
      const acked = await client.ackMessage(msg.id);
      const updated = acked?.message;
      if (!isObj(updated) || updated.id !== msg.id || updated.state !== "acked") {
        throw new Error("Invalid daemon acknowledgement response");
      }
      setMessages((prev) => prev.map((m) => (m.id === msg.id ? { ...m, state: updated.state } : m)));
      return `Acknowledged ${msg.id} (${updated.state})`;
    });
  };

  const handleReplyClick = (msg: MessageEnvelope) => {
    setReplyTo(msg.id);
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
      const target = customTo.trim() || recipientSelect.trim();
      if (!target) throw new Error("Recipient is required");
      if (utf8Bytes(subject.trim()) > MAX_SUBJECT_BYTES) throw new Error("Subject exceeds 256 UTF-8 byte cap");
      if (utf8Bytes(body) > MAX_BODY_BYTES) throw new Error("Body exceeds 4096 UTF-8 byte cap");
      const tainted = mlToggle || replyParentIsTainted(replyTo, messageByIdRef.current) || senderMlExcluded;
      const known = resolveRecipient(target, recipientMapRef.current);
      if (tainted && ((known && isClaudeRecipient(known)) || isClaudeText(target))) {
        throw new Error("Claude-bound recipient is disabled for ML-tainted messages");
      }
      if (tainted && !directoryVerifiedRef.current && !target.includes(":")) {
        throw new Error("Directory incomplete; use an explicit recipient address for ML-tainted messages");
      }
      const outcome = await client.sendMessage({
        to: target,
        kind,
        urgency,
        subject: subject.trim(),
        body,
        refs: splitRefs(refsText),
        ml_tainted: tainted,
        ...(replyTo.trim() ? { reply_to: replyTo.trim() } : {}),
      });
      if (outcome.refused) {
        const code = outcome.error?.code || "claude_ml_context_excluded";
        const rid = outcome.receipt?.id || "unknown";
        setRefusalNotice(`Delivery refused (${code}) · scrubbed receipt ${rid}`);
        return `Refused: ${code} (${rid})`;
      }
      const sent = outcome.data?.message;
      const sentId = typeof sent?.id === "string" ? sent.id.trim() : "";
      const sentTo = typeof sent?.to === "string" ? sent.to.trim() : "";
      const okTo = target.includes(":")
        ? sentTo === target
        : [target, `delegate:${target}`, `orbis:${target}`].includes(sentTo);
      if (!sentId || !okTo) throw new Error("Invalid daemon send response");
      setSubject("");
      setBody("");
      setReplyTo("");
      setRefsText("");
      setCustomTo("");
      return `Sent ${sentId}`;
    });
  };

  const deliverableRecipients = useMemo(
    () => [...recipientMap.values()].filter((entry) => isDeliverableAddress(entry.address)),
    [recipientMap],
  );

  return {
    toFilterInput, includeRefusedInput, messages, inboxSummary, discardedNotice, hasMore,
    statusText, busy, senderMlExcluded, refusalNotice, deliverableRecipients,
    recipientSelect, customTo, kind, urgency, subject, body, bodyBytes, bodyOverCap,
    replyTo, refsText, mlToggle, effectiveMlTainted, claudeView,
    setToFilterInput, setIncludeRefusedInput, setKind, setUrgency, setSubject, setBody,
    setReplyTo, setRefsText, setMlToggle,
    onRecipientSelectChange: (v: string) => { setRecipientSelect(v); if (v) setCustomTo(""); },
    onCustomToChange: (v: string) => { setCustomTo(v); if (v.trim()) setRecipientSelect(""); },
    onRefresh: () => void runAction(() => verifyAndLoad("refresh")),
    onLoadNext: () => void runAction(() => verifyAndLoad("next")),
    handleApplyFilter, handleAck, handleReplyClick, handleSend,
  };
}
