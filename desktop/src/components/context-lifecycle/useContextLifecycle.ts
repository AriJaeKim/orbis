import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import type { ThreadBookmarkResponse, ThreadBookmarkSaveResponse } from "../../generated/v1-threads";
import type { OverridePatch, ThreadHealthResponse, ThreadProfileResponse } from "../../generated/v1-work";
import {
  applyProfileToDraft,
  buildBookmarkPayload,
  buildDirtyOverrides,
  buildEvaluationPayload,
  formatBookmarkView,
  formatEvaluationResult,
  formatHealthSummary,
} from "./lifecycleActions";
import {
  errorHttpStatus,
  formatLifecycleError,
  initialThreadSelection,
  isPolicyConflictError,
  isRestoreInFlightError,
  isValidationError,
  lastNativeMessageId,
  parseThreadKey,
  runtimeBookmarkSha,
  validBookmarkResponse,
  validClearResponse,
  validHealthResponse,
  validProfileResponse,
  type LifecycleClient,
  type ParsedThreadKey,
} from "./lifecycleClient";
import { DEFAULT_EVAL_DRAFT, EMPTY_PROFILE_DRAFT, type EvalDraft, type ProfileDraft } from "./ContextLifecycleSections";

export function useContextLifecycle(opts: {
  client: LifecycleClient;
  liveActiveId: string;
  confirmAction?: (message: string) => boolean;
  copyToClipboard?: (text: string) => Promise<void>;
}) {
  const { client, liveActiveId, confirmAction, copyToClipboard } = opts;
  const activeRef = useRef(liveActiveId);
  activeRef.current = liveActiveId;
  const lastActiveRef = useRef(liveActiveId);

  const initSelRef = useRef(initialThreadSelection(liveActiveId));
  const [keyInput, setKeyInput] = useState(initSelRef.current.raw);
  const keyInputRef = useRef(initSelRef.current.raw);
  const currentRef = useRef<ParsedThreadKey | null>(initSelRef.current.parsed);
  const [loadedKey, setLoadedKey] = useState<string | null>(null);
  const [threadLoaded, setThreadLoaded] = useState(false);
  const threadLoadedRef = useRef(false);
  const [canResetConflict, setCanResetConflict] = useState(false);
  const [busy, setBusy] = useState(false);
  const inFlightRef = useRef(0);
  const [statusText, setStatusText] = useState("Ready.");
  const [profileError, setProfileError] = useState("");
  const [mlExcluded, setMlExcluded] = useState(false);
  const [healthSummary, setHealthSummary] = useState("Observed context: —");
  const [healthWarnings, setHealthWarnings] = useState("Warnings: none");
  const [profileDraft, setProfileDraft] = useState<ProfileDraft>(EMPTY_PROFILE_DRAFT);
  const [effectivePolicy, setEffectivePolicy] = useState<Record<string, unknown>>({});
  const [overriddenFields, setOverriddenFields] = useState<ReadonlySet<string>>(new Set());
  const [evalDraft, setEvalDraft] = useState<EvalDraft>(DEFAULT_EVAL_DRAFT);
  const [evalOutput, setEvalOutput] = useState("No evaluation run yet.");
  const [bookmarkInfo, setBookmarkInfo] = useState("No bookmark loaded.");
  const [bookmarkPreview, setBookmarkPreview] = useState("");
  const [bookmarkStale, setBookmarkStale] = useState(false);
  const [bookmarkSummary, setBookmarkSummary] = useState("");
  const [bookmarkGoals, setBookmarkGoals] = useState("");
  const [bookmarkNext, setBookmarkNext] = useState("");
  const [clearLastMsg, setClearLastMsg] = useState("");
  const [clearHandoff, setClearHandoff] = useState("");
  const [restoreSha, setRestoreSha] = useState("");
  const [restorePrompt, setRestorePrompt] = useState("");

  const loadSeqRef = useRef(0);
  const loadedKeyRef = useRef<string | null>(null);
  const loadedBookmarkShaRef = useRef("");
  const latestProfileRef = useRef<ThreadProfileResponse | null>(null);
  const latestBookmarkRef = useRef<ThreadBookmarkResponse | null>(null);
  const sawRuntimeShaRef = useRef(false);
  const latestHealthShaRef = useRef("");
  const latestHealthClearedRef = useRef(false);
  const dirtyProfileRef = useRef<Set<string>>(new Set());
  const dirtyGroupsRef = useRef({ bookmark: false, clear: false, restore: false });
  const mountedRef = useRef(true);
  // eslint-disable-next-line no-restricted-syntax -- track mount lifecycle to guard async daemon responses
  useEffect(() => { mountedRef.current = true; return () => { mountedRef.current = false; }; }, []);

  const updateKeyInput = useCallback((val: string) => { keyInputRef.current = val; setKeyInput(val); }, []);
  const updateThreadLoaded = useCallback((loaded: boolean) => { threadLoadedRef.current = loaded; setThreadLoaded(loaded); }, []);

  const clearRestorePrompt = useCallback(() => { setRestorePrompt(""); }, []);
  const invalidateBookmark = useCallback((msg: string) => {
    clearRestorePrompt();
    setBookmarkStale(true);
    latestBookmarkRef.current = null;
    loadedBookmarkShaRef.current = "";
    setBookmarkInfo(msg);
    setBookmarkPreview("");
    if (!dirtyGroupsRef.current.restore) setRestoreSha("");
  }, [clearRestorePrompt]);

  const resetThreadState = useCallback(() => {
    updateThreadLoaded(false); setCanResetConflict(false); setBookmarkStale(false);
    setLoadedKey(null); loadedKeyRef.current = null;
    latestProfileRef.current = null; latestBookmarkRef.current = null;
    loadedBookmarkShaRef.current = ""; latestHealthShaRef.current = "";
    latestHealthClearedRef.current = false; sawRuntimeShaRef.current = false;
    dirtyProfileRef.current.clear();
    dirtyGroupsRef.current = { bookmark: false, clear: false, restore: false };
    setProfileError(""); setMlExcluded(false);
    setHealthSummary("Observed context: —"); setHealthWarnings("Warnings: none");
    setProfileDraft(EMPTY_PROFILE_DRAFT); setEffectivePolicy({}); setOverriddenFields(new Set());
    setEvalOutput("No evaluation run yet.");
    setBookmarkInfo("No bookmark loaded."); setBookmarkPreview("");
    setBookmarkSummary(""); setBookmarkGoals(""); setBookmarkNext("");
    setClearLastMsg(""); setClearHandoff(""); setRestoreSha(""); setRestorePrompt("");
  }, [updateThreadLoaded]);

  const surfacePolicyError = useCallback((err: unknown) => {
    const msg = formatLifecycleError(err);
    if (isPolicyConflictError(err)) setProfileError(`Policy conflict (409 invalid_effective_policy): ${msg}`);
    else if (isValidationError(err)) setProfileError(`Validation error (400): ${msg}`);
  }, []);

  const enterConflict = useCallback((err: unknown, targetKey: string) => {
    updateThreadLoaded(false); surfacePolicyError(err);
    setCanResetConflict(true); setLoadedKey(targetKey); loadedKeyRef.current = targetKey;
  }, [surfacePolicyError, updateThreadLoaded]);

  const rtGone = (obj: unknown) => Boolean(
    sawRuntimeShaRef.current && obj && typeof obj === "object" && "runtime" in obj && !runtimeBookmarkSha(obj),
  );

  const renderHealth = useCallback((
    health: ThreadHealthResponse, profile: ThreadProfileResponse | null, targetKey: string, checkProfileSha = false,
  ) => {
    const hSha = runtimeBookmarkSha(health);
    const pSha = checkProfileSha ? runtimeBookmarkSha(profile) : "";
    if (hSha || pSha) sawRuntimeShaRef.current = true;
    latestHealthShaRef.current = hSha || pSha;
    latestHealthClearedRef.current = rtGone(health) || (checkProfileSha && rtGone(profile));
    if (loadedBookmarkShaRef.current && ((hSha && hSha !== loadedBookmarkShaRef.current)
      || (pSha && pSha !== loadedBookmarkShaRef.current) || latestHealthClearedRef.current)) {
      invalidateBookmark(`Bookmark changed for ${targetKey} · reload required.`);
    }
    const view = formatHealthSummary(health, profile);
    setMlExcluded(view.mlExcluded); setHealthSummary(view.summary); setHealthWarnings(view.warnings);
  }, [invalidateBookmark]);

  const renderProfile = useCallback((profile: ThreadProfileResponse, preserveDirty = false) => {
    latestProfileRef.current = profile;
    setEffectivePolicy(profile.effective_policy ?? {});
    setOverriddenFields(new Set(Array.isArray(profile.overridden_fields) ? profile.overridden_fields : []));
    setProfileDraft((prev) => applyProfileToDraft(prev, profile, dirtyProfileRef.current, preserveDirty));
    const pSha = runtimeBookmarkSha(profile);
    if (pSha) sawRuntimeShaRef.current = true;
    if (loadedBookmarkShaRef.current && ((pSha && pSha !== loadedBookmarkShaRef.current) || rtGone(profile))) {
      invalidateBookmark(`Bookmark changed for ${profile.thread_key} · reload required.`);
    }
  }, [invalidateBookmark]);

  const renderBookmark = useCallback((
    data: ThreadBookmarkResponse | ThreadBookmarkSaveResponse,
    targetKey: string,
    bOpts: { defaultNeedsRestore?: boolean; skipRestoreSha?: boolean } = {},
  ) => {
    const view = formatBookmarkView(data, targetKey, Boolean(bOpts.defaultNeedsRestore));
    setBookmarkStale(view.stale);
    latestBookmarkRef.current = data.bookmark ? (data as ThreadBookmarkResponse) : null;
    if (loadedBookmarkShaRef.current && view.sha !== loadedBookmarkShaRef.current) clearRestorePrompt();
    loadedBookmarkShaRef.current = view.sha;
    if (!bOpts.skipRestoreSha) setRestoreSha(view.sha);
    setBookmarkInfo(view.info);
    setBookmarkPreview(view.preview);
  }, [clearRestorePrompt]);

  const isSwitched = (activeBefore: string, targetKey: string) =>
    activeRef.current !== activeBefore || currentRef.current?.key !== targetKey;

  const loadAll = useCallback(async (lOpts: { reset?: boolean; fromForm?: boolean } = {}): Promise<string> => {
    const { reset = false, fromForm = false } = lOpts;
    const liveAtStart = activeRef.current;
    if (fromForm) lastActiveRef.current = liveAtStart;
    else if (liveAtStart !== lastActiveRef.current) {
      lastActiveRef.current = liveAtStart;
      initSelRef.current = initialThreadSelection(liveAtStart);
      currentRef.current = initSelRef.current.parsed;
      updateKeyInput(initSelRef.current.raw);
      resetThreadState();
    }
    const cur = currentRef.current;
    if (!cur) {
      resetThreadState();
      if (initSelRef.current.error) {
        setProfileError(`Unsupported thread key: ${initSelRef.current.raw} (${initSelRef.current.error})`);
        return `Unsupported thread key: ${initSelRef.current.raw}`;
      }
      return "No valid thread selected";
    }
    const seq = ++loadSeqRef.current;
    const targetKey = cur.key;
    const preserveDrafts = !reset && loadedKeyRef.current === targetKey;
    if (!preserveDrafts) resetThreadState();
    try {
      const [pRes, hRes, bRes, nRes] = await Promise.allSettled([
        client.getProfile(targetKey), client.getHealth(targetKey), client.getBookmark(targetKey),
        cur.kind === "orbis" && cur.nativeId ? client.getNativeThread(cur.nativeId).catch(() => null) : Promise.resolve(null),
      ]);
      if (!mountedRef.current || seq !== loadSeqRef.current) return "";
      if (!fromForm && activeRef.current !== liveAtStart) return loadAll({ reset: true });
      const pVal = pRes.status === "fulfilled" && validProfileResponse(pRes.value, targetKey) ? pRes.value : null;
      const hVal = hRes.status === "fulfilled" && validHealthResponse(hRes.value, targetKey) ? hRes.value : null;
      const bVal = bRes.status === "fulfilled" && validBookmarkResponse(bRes.value, targetKey) ? bRes.value : null;
      const pSha = runtimeBookmarkSha(pVal);
      const hSha = runtimeBookmarkSha(hVal);
      if (pSha || hSha) sawRuntimeShaRef.current = true;
      const bChanged = Boolean(
        bVal && (!bVal.bookmark || (bVal.content_sha256 || bVal.bookmark.content_sha256 || "") !== loadedBookmarkShaRef.current),
      );
      const drift = () => {
        if (loadedBookmarkShaRef.current && ((hSha && hSha !== loadedBookmarkShaRef.current)
          || (pSha && pSha !== loadedBookmarkShaRef.current) || rtGone(hVal) || rtGone(pVal) || bChanged)) {
          invalidateBookmark(`Bookmark changed for ${targetKey} · reload required.`);
        }
      };
      const errRes = [pRes, hRes, bRes].find((r) => r.status === "rejected" && isPolicyConflictError(r.reason))
        || [pRes, hRes, bRes].find((r) => r.status === "rejected");
      if (errRes && errRes.status === "rejected") { drift(); throw errRes.reason; }
      if (!pVal || !hVal || !bVal) { drift(); throw new Error("Invalid daemon lifecycle response"); }
      renderProfile(pVal, preserveDrafts);
      renderBookmark(bVal, targetKey, { skipRestoreSha: preserveDrafts && dirtyGroupsRef.current.restore });
      renderHealth(hVal, pVal, targetKey, true);
      if (cur.kind === "orbis" && cur.nativeId && !(preserveDrafts && dirtyGroupsRef.current.clear)) {
        setClearLastMsg(lastNativeMessageId(nRes.status === "fulfilled" ? nRes.value : null, cur.nativeId));
      }
      setCanResetConflict(false); setProfileError(""); updateThreadLoaded(true);
      setLoadedKey(targetKey); loadedKeyRef.current = targetKey;
      return `Loaded lifecycle state for ${targetKey}`;
    } catch (err) {
      if (!mountedRef.current || seq !== loadSeqRef.current) return "";
      if (!fromForm && activeRef.current !== liveAtStart) return loadAll({ reset: true });
      if (!preserveDrafts || isPolicyConflictError(err)) {
        if (!preserveDrafts) resetThreadState();
        if (isPolicyConflictError(err)) enterConflict(err, targetKey);
      }
      throw err;
    }
  }, [client, enterConflict, invalidateBookmark, renderBookmark, renderHealth, renderProfile, resetThreadState, updateKeyInput, updateThreadLoaded]);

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

  // eslint-disable-next-line no-restricted-syntax -- synchronize thread lifecycle state with daemon on mount and active thread switch
  useEffect(() => {
    if (liveActiveId !== lastActiveRef.current) { clearRestorePrompt(); updateThreadLoaded(false); setCanResetConflict(false); }
    void runAction(() => loadAll());
  }, [liveActiveId, loadAll, runAction, clearRestorePrompt, updateThreadLoaded]);

  const refreshHealth = async (
    okMsg: string, targetKey: string, profile: ThreadProfileResponse | null, activeBefore: string, seq: number,
  ): Promise<string> => {
    try {
      const health = await client.getHealth(targetKey);
      if (!validHealthResponse(health, targetKey)) throw new Error("Invalid daemon health response");
      if (isSwitched(activeBefore, targetKey)) {
        clearRestorePrompt(); await loadAll({ reset: true }).catch(() => "");
        return "";
      }
      if (seq !== loadSeqRef.current) return "";
      renderHealth(health, profile, targetKey);
      return okMsg;
    } catch (err) {
      const msg = `${okMsg} (health refresh failed: ${formatLifecycleError(err)})`;
      if (isSwitched(activeBefore, targetKey)) { clearRestorePrompt(); await loadAll({ reset: true }).catch(() => ""); return ""; }
      if (seq !== loadSeqRef.current) return "";
      if (isPolicyConflictError(err)) enterConflict(err, targetKey);
      return msg;
    }
  };

  const keyMatches = threadLoaded && Boolean(currentRef.current) && liveActiveId === lastActiveRef.current && keyInput.trim() === loadedKey;
  const resetMatches = canResetConflict && Boolean(currentRef.current) && liveActiveId === lastActiveRef.current && keyInput.trim() === loadedKey;
  const isNative = currentRef.current?.kind === "orbis";

  const patchProfile = async (overrides: OverridePatch | null, prefix: string): Promise<string> => {
    const recovering = overrides === null && resetMatches;
    if (!recovering && !keyMatches) throw new Error("Load a thread before modifying lifecycle state");
    const targetKey = currentRef.current!.key;
    const activeBefore = activeRef.current;
    const seq = loadSeqRef.current;
    setProfileError("");
    try {
      const saved = await client.patchProfile(targetKey, { overrides });
      if (!validProfileResponse(saved, targetKey)) throw new Error("Invalid daemon profile response");
      if (isSwitched(activeBefore, targetKey)) {
        clearRestorePrompt(); await loadAll({ reset: true }).catch(() => "");
        return "";
      }
      if (seq !== loadSeqRef.current) return "";
      if (recovering) {
        renderProfile(saved, true);
        setCanResetConflict(false);
        try { await loadAll(); return `${prefix}${targetKey}`; }
        catch (err) { return `${prefix}${targetKey} (reload failed: ${formatLifecycleError(err)})`; }
      }
      dirtyProfileRef.current.clear(); renderProfile(saved, false);
      return refreshHealth(`${prefix}${targetKey}`, targetKey, saved, activeBefore, seq);
    } catch (err) {
      if (!mountedRef.current || seq !== loadSeqRef.current) return "";
      if (!isSwitched(activeBefore, targetKey)) {
        if (isPolicyConflictError(err)) enterConflict(err, targetKey);
        else surfacePolicyError(err);
      }
      throw err;
    }
  };

  const handleLoadSubmit = (ev: FormEvent) => {
    ev.preventDefault();
    void runAction(async () => {
      loadSeqRef.current++; currentRef.current = null; resetThreadState();
      const parsed = parseThreadKey(keyInput);
      currentRef.current = parsed; updateKeyInput(parsed.key);
      return loadAll({ reset: true, fromForm: true });
    });
  };

  const handleSaveProfile = (ev: FormEvent) => {
    ev.preventDefault();
    void runAction(async () => {
      if (!keyMatches) throw new Error("Load a thread before modifying lifecycle state");
      if (dirtyProfileRef.current.size === 0) return "No profile changes to save.";
      return patchProfile(buildDirtyOverrides(profileDraft, dirtyProfileRef.current), "Saved profile for ");
    });
  };

  const handleEvaluate = (ev: FormEvent) => {
    ev.preventDefault();
    void runAction(async () => {
      if (!keyMatches) throw new Error("Load a thread before modifying lifecycle state");
      const targetKey = currentRef.current!.key;
      const activeBefore = activeRef.current;
      const seq = loadSeqRef.current;
      let res;
      try { res = await client.evaluateLifecycle(targetKey, buildEvaluationPayload(evalDraft)); }
      catch (err) {
        if (!mountedRef.current || seq !== loadSeqRef.current) return "";
        if (!isSwitched(activeBefore, targetKey) && isPolicyConflictError(err)) enterConflict(err, targetKey);
        throw err;
      }
      if (typeof res.decision !== "string" || !res.decision.trim()) throw new Error("Invalid daemon evaluate response");
      const msg = `Evaluated ${targetKey}: ${res.decision}`;
      if (isSwitched(activeBefore, targetKey)) { clearRestorePrompt(); await loadAll({ reset: true }).catch(() => ""); return ""; }
      if (seq !== loadSeqRef.current) return "";
      setEvalOutput(formatEvaluationResult(res));
      return msg;
    });
  };

  const handleSaveBookmark = (ev: FormEvent) => {
    ev.preventDefault();
    void runAction(async () => {
      if (!keyMatches) throw new Error("Load a thread before modifying lifecycle state");
      const targetKey = currentRef.current!.key;
      const activeBefore = activeRef.current;
      const seq = loadSeqRef.current;
      const summary = bookmarkSummary.trim();
      if (!summary) throw new Error("Bookmark summary is required");
      const saved = await client.saveBookmark(targetKey, buildBookmarkPayload(summary, bookmarkGoals, bookmarkNext));
      if (!validBookmarkResponse(saved, targetKey) || !saved.bookmark || !saved.content_sha256?.trim()) {
        throw new Error("Invalid daemon bookmark response");
      }
      if (isSwitched(activeBefore, targetKey)) { clearRestorePrompt(); await loadAll({ reset: true }).catch(() => ""); return ""; }
      if (seq !== loadSeqRef.current) return "";
      clearRestorePrompt(); setBookmarkSummary(""); setBookmarkGoals(""); setBookmarkNext("");
      dirtyGroupsRef.current.bookmark = false; dirtyGroupsRef.current.restore = false;
      renderBookmark(saved, targetKey, { defaultNeedsRestore: true });
      return refreshHealth(`Saved bookmark for ${targetKey}`, targetKey, latestProfileRef.current, activeBefore, seq);
    });
  };

  const handleClear = (ev: FormEvent) => {
    ev.preventDefault();
    void runAction(async () => {
      if (!keyMatches) throw new Error("Load a thread before modifying lifecycle state");
      const cur = currentRef.current!;
      if (cur.kind !== "orbis" || !cur.nativeId) throw new Error("Clear is only available for native orbis:* threads");
      const expectedLast = clearLastMsg.trim();
      const handoff = clearHandoff.trim();
      if (!expectedLast || !handoff) throw new Error("Expected last message ID and handoff summary are required");
      const ask = confirmAction ?? ((m: string) => (typeof window !== "undefined" ? window.confirm(m) : false));
      if (!ask(`Clear native thread ${cur.key} and keep only the handoff summary?`)) return "Clear canceled";
      const activeBefore = activeRef.current;
      const seq = loadSeqRef.current;
      const cleared = await client.clearThread(cur.nativeId, { expected_last_message_id: expectedLast, handoff_summary: handoff });
      if (!validClearResponse(cleared, cur.nativeId)) throw new Error("Invalid daemon clear response");
      if (isSwitched(activeBefore, cur.key) || seq !== loadSeqRef.current) return "";
      invalidateBookmark(`Cleared ${cur.key} · reload required.`);
      setClearLastMsg(""); setClearHandoff(""); dirtyGroupsRef.current.clear = false;
      try { await loadAll({ reset: false }); return `Cleared ${cur.key}`; }
      catch (err) { return `Cleared ${cur.key} (reload failed: ${formatLifecycleError(err)})`; }
    });
  };

  const handleRestore = (ev: FormEvent) => {
    ev.preventDefault();
    void runAction(async () => {
      if (!keyMatches) throw new Error("Load a thread before modifying lifecycle state");
      if (bookmarkStale) throw new Error("Bookmark state cleared; refresh or save a bookmark first");
      const targetKey = currentRef.current!.key;
      const sha = restoreSha.trim();
      const activeBefore = activeRef.current;
      const seq = loadSeqRef.current;
      let bundle;
      try { bundle = await client.restoreBookmark(targetKey, sha ? { expected_sha256: sha } : {}); }
      catch (err) {
        if (!mountedRef.current || seq !== loadSeqRef.current) return "";
        if (!isSwitched(activeBefore, targetKey)) {
          const status = errorHttpStatus(err);
          if (isRestoreInFlightError(err)) clearRestorePrompt();
          else if (status === 409 || status === 404) invalidateBookmark(`Bookmark conflict or removed for ${targetKey} · reload required.`);
          else clearRestorePrompt();
        }
        throw err;
      }
      const nextSha = bundle?.content_sha256;
      if (!validBookmarkResponse(bundle, targetKey) || !bundle.bookmark || typeof nextSha !== "string"
        || !nextSha.trim() || (sha && nextSha !== sha) || typeof bundle.restore_prompt !== "string" || !bundle.restore_prompt.trim()) {
        if (seq === loadSeqRef.current && !isSwitched(activeBefore, targetKey)) clearRestorePrompt();
        throw new Error("Invalid daemon restore response");
      }
      if (isSwitched(activeBefore, targetKey)) { clearRestorePrompt(); await loadAll({ reset: true }).catch(() => ""); return ""; }
      if (seq !== loadSeqRef.current) return "";
      dirtyGroupsRef.current.restore = false;
      const base = nextSha === (latestBookmarkRef.current?.content_sha256 || latestBookmarkRef.current?.bookmark?.content_sha256)
        ? latestBookmarkRef.current : null;
      latestHealthShaRef.current = ""; latestHealthClearedRef.current = false;
      const msg = await refreshHealth(`Restored bookmark for ${targetKey}`, targetKey, latestProfileRef.current, activeBefore, seq);
      if (!mountedRef.current || seq !== loadSeqRef.current || isSwitched(activeBefore, targetKey)) return "";
      if (!threadLoadedRef.current || keyInputRef.current.trim() !== targetKey) {
        clearRestorePrompt();
        return msg;
      }
      if ((latestHealthShaRef.current && latestHealthShaRef.current !== nextSha) || latestHealthClearedRef.current) {
        invalidateBookmark(`Bookmark changed for ${targetKey} · reload required.`);
        try { await loadAll({ reset: false }); return `Bookmark changed during restore for ${targetKey}; reloaded`; }
        catch (err) { return `Bookmark changed during restore for ${targetKey} (reload failed: ${formatLifecycleError(err)})`; }
      }
      renderBookmark({
        ...(base ?? {}), ...bundle, bookmark: bundle.bookmark,
        restore_state: { generation: bundle.generation, needs_restore: false },
      }, targetKey);
      setRestorePrompt(bundle.restore_prompt);
      return msg;
    });
  };

  const handleCopyPrompt = () => {
    void runAction(async () => {
      if (!keyMatches) { clearRestorePrompt(); return "Active thread changed; restore prompt cleared"; }
      if (!restorePrompt) return "No restore prompt to copy";
      if (copyToClipboard) { await copyToClipboard(restorePrompt); return "Restore prompt copied"; }
      if (typeof navigator === "undefined" || !navigator.clipboard?.writeText) return "Clipboard unavailable";
      await navigator.clipboard.writeText(restorePrompt);
      return "Restore prompt copied";
    });
  };

  return {
    keyInput, loadedKey, busy, statusText, profileError, mlExcluded, healthSummary, healthWarnings,
    profileDraft, effectivePolicy, overriddenFields, evalDraft, evalOutput,
    bookmarkInfo, bookmarkPreview, bookmarkStale, bookmarkSummary, bookmarkGoals, bookmarkNext,
    clearLastMsg, clearHandoff, restoreSha, restorePrompt, keyMatches, resetMatches, isNative,
    setEvalDraft,
    onKeyChange: (val: string) => { updateKeyInput(val); if (val.trim() !== loadedKey) clearRestorePrompt(); },
    onRefresh: () => void runAction(() => loadAll()),
    onFieldChange: (field: keyof ProfileDraft, dirtyKey: string, value: string) => {
      dirtyProfileRef.current.add(dirtyKey); setProfileDraft((prev) => ({ ...prev, [field]: value }));
    },
    onResetOverrides: () => void runAction(() => patchProfile(null, "Overrides reset for ")),
    onBookmarkSummaryChange: (v: string) => { dirtyGroupsRef.current.bookmark = true; setBookmarkSummary(v); },
    onBookmarkGoalsChange: (v: string) => { dirtyGroupsRef.current.bookmark = true; setBookmarkGoals(v); },
    onBookmarkNextChange: (v: string) => { dirtyGroupsRef.current.bookmark = true; setBookmarkNext(v); },
    onClearLastMsgChange: (v: string) => { dirtyGroupsRef.current.clear = true; setClearLastMsg(v); },
    onClearHandoffChange: (v: string) => { dirtyGroupsRef.current.clear = true; setClearHandoff(v); },
    onRestoreShaChange: (v: string) => { dirtyGroupsRef.current.restore = true; setRestoreSha(v); },
    handleLoadSubmit, handleSaveProfile, handleEvaluate, handleSaveBookmark, handleClear, handleRestore, handleCopyPrompt,
  };
}
