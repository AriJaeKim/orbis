// Authenticated local raster images only. Never navigate to a filesystem URL.
(function () {
  "use strict";
  // Classic-script callers render synchronously, even before modules load or offline.
  const API_VERSION = "/v1";
  let mediaRoute = API_VERSION + "/media/local";
  let t3Prefix = API_VERSION + "/integrations/t3/attachments/";
  const routes = () => import("./generated/v1-routes.js");
  if (window.document?.currentScript) {
    routes().then(({ V1_ROUTES }) => {
      if (V1_ROUTES.getMediaLocal) mediaRoute = V1_ROUTES.getMediaLocal;
      t3Prefix = V1_ROUTES.getIntegrationsT3AttachmentsId?.replace(/\{id\}$/, "") || t3Prefix;
    }).catch(() => { /* keep the offline route */ });
  }
  const localMediaUrl = path => mediaRoute + "?path=" + encodeURIComponent(path);
  const IMAGE = /\.(?:png|jpe?g|gif|webp)$/i;
  const UPLOAD = /^att-[a-z0-9_-]{1,85}\.(?:png|jpe?g|gif|webp)$/i;
  const UPLOADS = API_VERSION + "/uploads/";
  const MAX_PROMPT_ATTACHMENTS = 8; // web_host_routes::MAX_PROMPT_ATTACHMENTS
  const RETRY_DELAYS_MS = [1000, 4000];
  // Mirrors the daemon's T3 attachment ID rule.
  const T3_ATTACHMENT_ID = /^[a-z0-9][a-z0-9_-]{0,255}$/i;
  const isT3Attachment = url => typeof url === "string" && url.startsWith(t3Prefix) && T3_ATTACHMENT_ID.test(url.slice(t3Prefix.length));
  const HOME = /^%userprofile%[\\/]/i;
  function localPath(raw) {
    let path = String(raw || "").trim();
    if (path.startsWith(localMediaUrl(""))) {
      path = path.slice(localMediaUrl("").length);
      if (/[&#]/.test(path)) return null;
      path = path.replace(/\+/g, " ");
    }
    if (/^file:\/\//i.test(path)) {
      if (!/^file:\/\/\//i.test(path)) return null;
      path = path.slice(7);
    }
    // Older redaction rewrote home folders to %USERPROFILE%; the daemon expands it.
    const home = HOME.exec(path);
    if (home) path = path.slice(home[0].length);
    try { path = decodeURIComponent(path); } catch { return null; }
    if (home) {
      path = path.replace(/\\/g, "/");
      if (/^[\\/]|:/.test(path)) return null;
      path = "%USERPROFILE%/" + path;
    }
    path = path.replace(/\\/g, "/").replace(/^\/(?=[a-z]:\/)/i, "").replace(/^(?:\.\/)+/, "")
      .replace(/^[a-z]:\//, drive => drive.toUpperCase());
    if (!IMAGE.test(path) || /[\x00-\x1f]/.test(path) || path.startsWith("//")
        || path.split("/").includes("..")) return null;
    const upload = /^(?:\/(?:v1|api)\/uploads\/|uploads\/)([^/]+)$/.exec(path);
    if (upload && UPLOAD.test(upload[1])) return UPLOADS + upload[1];
    if (/^\/(?:api|v1)\//.test(path) || path.replace(/^(?:[a-z]:\/|workspace:\/\/)/i, "").includes(":")) return null;
    return path;
  }

  // References omitted from a clipped T3 message must use the same managed
  // destinations as the daemon. A hidden preview cannot name an arbitrary file.
  function imageReferences(refs) {
    if (!Array.isArray(refs)) return [];
    const accepted = new Set();
    for (const url of refs.slice(0, 16)) {
      if (isT3Attachment(url)) accepted.add(url);
      else if (typeof url === "string" && url.length <= 4096 && url.startsWith(localMediaUrl(""))) {
        const path = localPath(url);
        if (path && (/^media\/[a-z0-9_-][a-z0-9_.-]*$/i.test(path) || path.startsWith(UPLOADS))) {
          accepted.add(localMediaUrl(path));
        }
      }
    }
    return [...accepted];
  }

  function withUploads(text, attachments) {
    for (const item of attachments) {
      const id = item?.upload_id;
      if (typeof id !== "string" || !UPLOAD.test(id)) continue;
      const markdown = "![Attached image](" + UPLOADS + id + ")";
      if (!text.includes(markdown)) text += "\n\n" + markdown;
    }
    return text;
  }

  // Run after rich text. IDs on buttons survive blob loads, retries and zoom.
  function appendMetadataUploads(parent, message) {
    const ids = message?.metadata?.upload_ids;
    if (!parent || !Array.isArray(ids) || !ids.length) return;
    const seen = new Set(Array.from(parent.querySelectorAll("[data-fw-upload-id]"), node => node.dataset.fwUploadId));
    for (const id of ids.slice(0, MAX_PROMPT_ATTACHMENTS)) {
      if (typeof id !== "string" || !UPLOAD.test(id) || seen.has(id)) continue;
      seen.add(id);
      append(parent, UPLOADS + id, "Attached image");
    }
  }

  // Keep unstaged previews out of the transcript and composer blob URL lifecycle.
  function appendInlineUploads(parent, attachments) {
    if (!parent) return;
    for (const item of attachments) {
      if (!item?.upload_id && /^data:image\/(?:png|jpe?g|gif|webp);base64,[a-z0-9+/=]+$/i.test(item?.data_url)) {
        thumbnail(parent, item.data_url, "Attached image", false);
      }
    }
  }

  const outputPaths = () => window.fwThreadDocuments?.outputPaths?.(localPath, HOME) || (line => line);

  function standalone(parent, line) {
    let path = String(line || "").trim();
    const attached = /^attached file:\s*(.+)$/i.exec(path);
    if (attached) return append(parent, attached[1], "Attached image");
    if (/^['"`]/.test(path) && path.indexOf(path[0], 1) === path.length - 1) path = path.slice(1, -1).trim();
    // Bare drive paths can contain literal percent signs. URL destinations stay strict.
    if (/^[a-z]:[\\/]/i.test(path)) path = path.replace(/%(?![\da-f]{2})/gi, "%25");
    return /^(?:file:\/\/\/|workspace:\/\/|%userprofile%[\\/]|[a-z]:[\\/]|\/(?![\\/])|(?:uploads|output|media|artifacts|reports|scratch)\/|\.\/)/i.test(path)
      && append(parent, path, "Local image");
  }

  function downloadButton(url, name) {
    if (window.fwThreadDocuments?.downloadButton) {
      return window.fwThreadDocuments.downloadButton(url, name, IMAGE);
    }
    return Object.assign(document.createElement("button"), {
      type: "button", className: "mini-btn fw-media-download", textContent: "Download",
    });
  }

  const zoom = (button, image, url, name) => window.fwThreadDocuments?.zoom?.(button, image, url, name, IMAGE);

  function hasT3Button(parent, id) {
    for (const node of parent?.querySelectorAll?.("[data-fw-t3-id]") || []) {
      if (node.dataset?.fwT3Id === id) return true;
    }
    return false;
  }

  function append(parent, raw, alt) {
    if (isT3Attachment(raw)) {
      const t3Id = raw.slice(t3Prefix.length);
      if (hasT3Button(parent, t3Id)) return true;
      return thumbnail(parent, raw, alt, true, alt || "", null, t3Id);
    }
    const path = localPath(raw);
    if (!path) return false;
    // Managed uploads are path references resolved by the local media handler.
    return thumbnail(parent, localMediaUrl(path), alt, true, path, path.startsWith(UPLOADS) ? path.slice(UPLOADS.length) : null);
  }

  // Build T3 image paths from validated IDs. Ignore the server-provided URL.
  async function t3Attachments(parent, attachments) {
    if (!parent || !Array.isArray(attachments) || !attachments.length) return 0;
    // Deduplicate against already-mounted Markdown or image_refs T3 buttons.
    const seen = new Set(Array.from(parent.querySelectorAll?.("[data-fw-t3-id]") || [], node => node.dataset?.fwT3Id));
    let shown = 0;
    for (const item of attachments.slice(0, 16)) {
      if (item?.type !== "image" || typeof item.id !== "string" || !T3_ATTACHMENT_ID.test(item.id) || seen.has(item.id)) continue;
      seen.add(item.id);
      const url = t3Prefix + item.id;
      const name = typeof item.name === "string" && item.name.trim() ? item.name.trim() : "T3 image";
      if (thumbnail(parent, url, name, true, typeof item.name === "string" ? item.name : "", null, item.id)) shown += 1;
    }
    return shown;
  }

  // Match Desktop's TranscriptImages. Share in-flight bytes only. Each reader owns its blob URL and retries.
  const MAX_READS = 3, MAX_LIVE_BLOBS = 128, MEDIA_SELECTOR = ".fw-media-thumb, .fw-media-retry";
  const waiting = new Map(), active = new Set(), liveBlobs = new Map(), phases = new WeakMap();
  const mounts = new WeakMap(), reconnectHandlers = new WeakMap(), parked = new Set(), reconnectable = new Set();
  let authRefresh = null;
  const isAndroidWebView = () => /OrbisNativeFailover/i.test(window.navigator?.userAgent || "");
  async function refreshAuth() {
    if (!authRefresh) {
      authRefresh = (async () => {
        if (typeof window.__fwCheckAuthGate === "function") await window.__fwCheckAuthGate();
        else if (typeof window.fetch === "function") {
          await window.fetch("/", { method: "GET", credentials: "same-origin", cache: "no-store" });
        }
      })().catch(() => {}).finally(() => { authRefresh = null; });
    }
    await authRefresh;
  }
  // Reclaim only under pressure, and never interrupt a connected co-reader.
  function makeRoom() {
    if (active.size < MAX_READS) return true;
    for (const job of active) {
      if ([...job.readers.keys()].some(button => button.isConnected)) continue;
      active.delete(job); // Reserve the slot before abort or stale completion can drain the queue.
      for (const pause of job.readers.values()) pause();
      return true;
    }
    return false;
  }
  function drain(finished) {
    if (finished && !active.delete(finished)) return;
    for (const [url, group] of waiting) {
      for (const start of group) if (start()) group.delete(start);
      if (group.size) break;
      waiting.delete(url);
    }
  }
  async function read(job) {
    try {
      let response = await job.send(job.url, { cache: "no-store", signal: job.controller?.signal });
      if (job.controller?.signal.aborted) return {};
      if (response.status === 401) {
        await refreshAuth();
        if (job.controller?.signal.aborted) return {};
        response = await job.send(job.url, { cache: "no-store", signal: job.controller?.signal });
        if (job.controller?.signal.aborted) return {};
      }
      if (!response.ok) {
        const transient = [404, 408, 425, 429].includes(response.status)
          || response.status >= 500 || (response.status === 403 && isAndroidWebView());
        return { retry: transient, retryOnReconnect: transient || response.status === 403 };
      }
      if (!/^image\/(?:png|jpeg|gif|webp)(?:;|$)/i.test(response.headers.get("Content-Type"))) return {};
      return { data: await response.blob() };
    } catch { return { retry: true, retryOnReconnect: true }; }
  }
  function remount(root = document) {
    for (const button of parked) mounts.get(button)?.();
    for (const node of root?.querySelectorAll?.(MEDIA_SELECTOR) || []) mounts.get(node)?.();
  }
  function onReconnect() {
    remount();
    if (window.navigator?.onLine === false) return;
    for (const button of [...reconnectable]) {
      if (!button.isConnected) { reconnectable.delete(button); continue; }
      reconnectHandlers.get(button)?.();
    }
  }
  if (typeof window.fwOnReconnect === "function") window.fwOnReconnect(onReconnect);
  else {
    window.addEventListener?.("online", onReconnect);
    document.addEventListener?.("visibilitychange", () => { if (!document.hidden) remount(); });
  }
  // Only the saved Main Console snapshot keeps detached rows alive.
  const nearby = window.IntersectionObserver && new window.IntersectionObserver(entries => {
    for (const entry of entries) mounts.get(entry.target)?.(entry.isIntersecting);
  }, { rootMargin: "300px" });
  if (window.MutationObserver && document.documentElement) {
    let snapshot;
    new window.MutationObserver(records => {
      if (snapshot !== window.__fwSavedMainConsoleHtml) {
        snapshot = window.__fwSavedMainConsoleHtml;
        for (const button of parked) mounts.get(button)?.();
      }
      for (const record of records) for (const node of [...record.removedNodes, ...record.addedNodes]) {
        if (node.nodeType !== 1) continue;
        mounts.get(node)?.();
        if (node.childElementCount) for (const child of node.querySelectorAll(MEDIA_SELECTOR)) mounts.get(child)?.();
      }
    }).observe(document.documentElement, { childList: true, subtree: true });
  }

  function thumbnail(parent, url, alt, privateMedia, name = "", uploadId = null, t3Id = null) {
    const button = document.createElement("button");
    button.type = "button";
    if (uploadId) button.setAttribute("data-fw-upload-id", uploadId);
    if (t3Id) button.setAttribute("data-fw-t3-id", t3Id);
    const image = Object.assign(document.createElement("img"), {
      alt: alt || "Local image", loading: "eager", decoding: "async", referrerPolicy: "no-referrer",
    });
    // Keep retry state on this thumbnail so a poll cannot reset its budget.
    let phase = "direct", retries = 0, redecodeRetries = 0, reconnectRetries = 0;
    let timer = null, blob = null, fallback = false, canReconnect = false, job;
    const setPhase = next => { phase = next; phases.set(button, next); };
    setPhase("direct");
    function showImage() {
      button.className = "fw-media-thumb";
      button.setAttribute("aria-label", "Enlarge " + image.alt);
      if (image.parentNode !== button) {
        button.textContent = "";
        button.append(image);
      }
    }
    function dequeue() {
      const group = waiting.get(url);
      if (group?.delete(start) && !group.size) waiting.delete(url);
    }
    function revokeBlob() {
      liveBlobs.delete(button);
      if (blob) { URL.revokeObjectURL(blob); blob = null; }
    }
    function evictBlob() {
      revokeBlob();
      if (phase === "ready" || phase === "decoding") {
        setPhase("waiting");
        image.removeAttribute("src");
        if (button.isConnected) mount();
        else if (retained()) parked.add(button);
      }
    }
    function trackBlob(nextBlob) {
      revokeBlob();
      blob = nextBlob;
      liveBlobs.set(button, { evict: evictBlob, image });
      while (liveBlobs.size > MAX_LIVE_BLOBS) {
        let victim = null;
        for (const [node, entry] of liveBlobs) {
          if (node !== button && !entry.image.closest?.("dialog[open]") && entry.image.parentNode === node) {
            victim = entry.evict;
            break;
          }
        }
        if (!victim) break;
        victim();
      }
    }
    function releaseJob() {
      parked.delete(button);
      dequeue();
      nearby?.unobserve(button);
      if (job?.readers.delete(button) && !job.readers.size) {
        job.controller?.abort();
        drain(job);
      }
      job = null;
    }
    function release() {
      releaseJob();
      revokeBlob();
    }
    function clearRowFailed() {
      const row = button.closest?.(".orch-entry");
      if (!row?.dataset?.mediaFailed) return;
      const thumbs = row.querySelectorAll?.(MEDIA_SELECTOR) || [];
      if ([...thumbs].every(node => phases.get(node) === "ready")) delete row.dataset.mediaFailed;
    }
    function unavailable(transient, retryOnReconnect = false) {
      const row = button.closest?.(".orch-entry");
      release();
      setPhase("failed");
      canReconnect = Boolean(transient || retryOnReconnect);
      if (canReconnect) reconnectable.add(button);
      else reconnectable.delete(button);
      if (row) row.dataset.mediaFailed = "1";
      button.disabled = false;
      const dialog = image.closest?.("dialog.fw-media-zoom");
      if (dialog) { image.remove(); dialog.close(); }
      if (!privateMedia) return button.replaceWith(document.createTextNode("[image unavailable: " + image.alt + "]"));
      button.className = "mini-btn fw-media-retry";
      button.setAttribute("aria-label", "Retry " + image.alt);
      button.textContent = "Image unavailable · Retry";
      if (transient && retries < RETRY_DELAYS_MS.length) timer = setTimeout(loadPrivate, RETRY_DELAYS_MS[retries++]);
    }
    function retained() {
      const saved = window.__fwSavedMainConsoleHtml;
      return button.isConnected || (Array.isArray(saved) && saved.some(node => node.contains(button)));
    }
    function pause() {
      if (phase === "ready" && retained()) { parked.add(button); return; }
      setPhase("waiting");
      image.removeAttribute("src");
      release();
      if (retained()) parked.add(button);
    }
    function mount(visible) {
      if (!button.isConnected) {
        dequeue();
        nearby?.unobserve(button);
        if (job && waiting.size) drain();
        if (retained()) return parked.add(button);
        reconnectable.delete(button);
        if (timer === null && phase === "failed") return parked.delete(button);
        if (timer !== null) clearTimeout(timer);
        timer = null;
        return pause();
      }
      parked.delete(button);
      if (phase !== "waiting") return;
      if (visible === false) return dequeue();
      if (nearby && visible === undefined) return nearby.observe(button);
      if (!start()) {
        if (!waiting.has(url)) waiting.set(url, new Set());
        waiting.get(url).add(start);
      }
    }
    function loadPrivate(visible) {
      fallback = true;
      timer = null;
      setPhase("waiting");
      button.disabled = true;
      mount(visible);
      return job?.promise;
    }
    reconnectHandlers.set(button, () => {
      if (phase !== "failed" || !canReconnect || timer !== null || reconnectRetries >= RETRY_DELAYS_MS.length) return;
      timer = setTimeout(loadPrivate, RETRY_DELAYS_MS[reconnectRetries++]);
    });
    function start() {
      if (!button.isConnected) return true;
      const send = window.fwPrivateFetch || fwPrivateFetch;
      const bearer = !!send.hasBearer?.(), auth = send.mediaAuthEpoch;
      const scope = button.closest?.("[data-reply-thread], [data-thread-id], article, .orch-entry")
        || button.closest?.(".fw-md") || parent;
      const direct = !bearer && !fallback;
      job = direct ? null : [...active].find(j => !j.direct && j.scope === scope &&
        j.send === send && j.auth === auth && j.bearer === bearer && j.url === url);
      if (!job) {
        if (!makeRoom()) return false;
        job = { direct, send, auth, bearer, scope, url, readers: new Map() };
        active.add(job);
        if (!direct) {
          if (typeof AbortController === "function") job.controller = new AbortController();
          job.promise = read(job).finally(drain.bind(null, job));
        }
      }
      job.readers.set(button, pause);
      dequeue();
      nearby?.unobserve(button);
      if (direct) {
        setPhase("direct");
        button.disabled = false;
        image.src = url;
      } else {
        setPhase("fetch");
        button.disabled = true;
        const current = job;
        job.promise.then(result => {
          if (job !== current) return;
          job = null;
          if (!retained()) return mount();
          if (send !== (window.fwPrivateFetch || fwPrivateFetch) || auth !== send.mediaAuthEpoch ||
              bearer !== !!send.hasBearer?.()) return loadPrivate();
          if (!result.data) return unavailable(result.retry, result.retryOnReconnect);
          try {
            trackBlob(URL.createObjectURL(result.data));
            setPhase("decoding");
            image.src = blob;
            showImage();
            button.disabled = false;
          } catch { unavailable(true); }
        });
      }
      return true;
    }
    image.addEventListener("load", () => {
      if (phase === "decoding" || phase === "direct") {
        releaseJob();
        setPhase("ready");
        reconnectable.delete(button);
        clearRowFailed();
      }
    });
    image.addEventListener("error", () => {
      if (phase === "direct" && privateMedia) { release(); return loadPrivate(true); }
      if (phase === "direct") return unavailable(false);
      if (phase === "decoding") return unavailable(true);
      if (phase === "ready") {
        if (!button.isConnected && !retained()) return;
        if (!privateMedia) return unavailable(false);
        if (redecodeRetries < RETRY_DELAYS_MS.length) {
          redecodeRetries++;
          release();
          return loadPrivate(true);
        }
        return unavailable(false);
      }
    });
    button.addEventListener("click", () => {
      if (phase === "failed") {
        if (timer !== null) clearTimeout(timer);
        retries = redecodeRetries = reconnectRetries = 0;
        return loadPrivate(true);
      }
      if (phase !== "fetch" && phase !== "waiting") zoom(button, image, url, name);
    });
    showImage();
    parent.appendChild(button);
    parent.appendChild(downloadButton(url, name));
    if (privateMedia && window.fwPrivateFetch?.hasBearer) {
      setPhase("waiting");
      mounts.set(button, mount);
      if (button.isConnected) mount();
    } else image.src = url;
    return true;
  }
  const canRender = raw => isT3Attachment(raw) || Boolean(localPath(raw));
  const parseDocument = raw => window.fwThreadDocuments?.parseDocument(raw);
  const documentLink = (parent, raw, label) => window.fwThreadDocuments?.documentLink(parent, raw, label) || false;
  const shellText = (command, text) => window.fwThreadDocuments?.shellText?.(command, text) ?? text;

  window.fwThreadMedia = Object.freeze({
    append, canRender, localMediaUrl, documentLink, parseDocument, shellText, standalone, outputPaths, withUploads,
    appendMetadataUploads, appendInlineUploads, t3Attachments, isT3Attachment, imageReferences, remount
  });
})();
