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

  // Scope a reply's output folder to this render and validate each relative link.
  function outputPaths() {
    let folder = "", waiting = false;
    return line => {
      if (line == null) { folder = ""; waiting = false; return; }
      const label = /^\s*(?:\*\*)?output (?:directory|folder)(?:\*\*)?\s*:\s*(?:\*\*)?\s*(.*)$/i.exec(line);
      if (label || waiting) {
        const raw = (label ? label[1] : line).trim();
        waiting = !raw;
        const dir = raw.replace(/^([`"'])(.*)\1$/, "$2").replace(/[\\/]+$/, "");
        folder = /^(?:file:\/\/\/|workspace:\/\/|%userprofile%[\\/]|[a-z]:[\\/]|\/(?![\\/])|(?:output|media|artifacts|reports|scratch)(?:\/|$)|\.\/)/i.test(dir)
          && !/[`\r\n]/.test(dir) ? dir : "";
        return line;
      }
      if (!folder) return line;
      function qualify(name) {
        const relative = localPath(name);
        if (!relative || relative.startsWith("/") || relative.includes(":") || HOME.test(relative)
            || /^(?:~|\$HOME|uploads)\//i.test(relative) || relative.includes("`")) return null;
        // append() decodes once. Escape literal percentages and Markdown delimiters.
        const path = (folder + "/" + relative.replace(/%/g, "%25")).replace(/\)/g, "%29");
        return localPath(path) ? path : null;
      }
      const attached = /^(\s*attached file:\s*)(.+)$/i.exec(line);
      if (attached) {
        const path = qualify(attached[2].trim().replace(/^([`"'])(.*)\1$/, "$2"));
        if (path) return attached[1] + path;
      }
      // Match whole tokens once so labels and destinations stay together.
      let matched = false;
      const expanded = line.replace(/!?\[([^\[\]\n]*)\]\(([^)\n]+)\)|`([^`\n]+)`|"([^"\n]+)"|'([^'\n]+)'/g,
        (token, label, href, code, double, single) => {
          matched = true;
          const path = qualify(href ?? code ?? double ?? single);
          if (!path) return token;
          return href ? "![" + label + "](" + path + ")" : "`" + path + "`";
        });
      return matched ? expanded : qualify(line) || line;
    };
  }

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

  function miniButton(textContent, className = "mini-btn") {
    return Object.assign(document.createElement("button"), { type: "button", className, textContent });
  }
  function downloadButton(url, name) {
    const button = miniButton("Download", "mini-btn fw-media-download");
    button.addEventListener("click", async () => {
      button.disabled = true;
      try {
        const response = url.startsWith("data:") ? await fetch(url)
          : await fwPrivateFetch(url, { cache: "no-store" });
        if (!response.ok) throw new Error("Image unavailable");
        const blob = await response.blob();
        const type = /^image\/(png|jpeg|gif|webp)$/i.exec(blob.type);
        if (!type) throw new Error("Unsupported image");
        const base = name.split(/[\\/]/).pop().replace(IMAGE, "")
          .replace(/[^\p{L}\p{N} _-]/gu, "_").trim().slice(0, 100);
        const link = document.createElement("a");
        link.download = (base || "image") + "." + type[1].toLowerCase().replace("jpeg", "jpg");
        link.href = URL.createObjectURL(blob);
        try {
          document.body.append(link);
          link.click();
          button.textContent = "Download";
        } finally {
          link.remove();
          // Allow mobile browsers to start reading before releasing the blob.
          setTimeout(() => URL.revokeObjectURL(link.href), 60000);
        }
      } catch {
        button.textContent = "Retry download";
      } finally {
        button.disabled = false;
      }
    });
    return button;
  }

  function previewDialog(label) {
    const dialog = document.createElement("dialog"), close = miniButton("Close");
    dialog.className = "fw-media-zoom";
    dialog.setAttribute("aria-label", label);
    close.addEventListener("click", () => dialog.close());
    dialog.append(close);
    return dialog;
  }
  function showPreview(button, dialog, cleanup) {
    // Watch only the source's ancestors, and let synchronous moves settle.
    const observer = new window.MutationObserver(() => {
      if (!button.isConnected && dialog.open) dialog.close();
    });
    for (let parent = button.parentNode; parent; parent = parent.parentNode) {
      observer.observe(parent, { childList: true });
    }
    dialog.addEventListener("close", () => {
      observer.disconnect();
      cleanup();
      dialog.remove();
      if (button.isConnected) button.focus();
    }, { once: true });
    document.body.append(dialog);
    dialog.showModal();
  }

  function zoom(button, image, url, name) {
    const dialog = previewDialog(image.alt || "Image preview");
    dialog.addEventListener("click", event => { if (event.target === dialog) dialog.close(); });
    dialog.append(downloadButton(url, name), image);
    showPreview(button, dialog, () => { if (image.parentNode === dialog) button.append(image); });
  }

  function append(parent, raw, alt) {
    if (isT3Attachment(raw)) return thumbnail(parent, raw, alt, true, alt || "");
    const path = localPath(raw);
    if (!path) return false;
    // Managed uploads are path references resolved by the local media handler.
    return thumbnail(parent, localMediaUrl(path), alt, true, path, path.startsWith(UPLOADS) ? path.slice(UPLOADS.length) : null);
  }

  // Build T3 image paths from validated IDs. Ignore the server-provided URL.
  async function t3Attachments(parent, attachments) {
    if (!parent || !Array.isArray(attachments) || !attachments.length) return 0;
    // Use the same generated prefix and offline default as Markdown. The
    // caller keeps this row across polls, even if the module never arrives.
    let shown = 0;
    for (const item of attachments.slice(0, 16)) {
      if (item?.type !== "image" || typeof item.id !== "string" || !T3_ATTACHMENT_ID.test(item.id)) continue;
      const url = t3Prefix + item.id;
      const name = typeof item.name === "string" && item.name.trim() ? item.name.trim() : "T3 image";
      if (thumbnail(parent, url, name, true, typeof item.name === "string" ? item.name : "")) shown += 1;
    }
    return shown;
  }

  // Match Desktop's TranscriptImages. Share in-flight bytes only. Each reader owns its blob URL and retries.
  const MAX_READS = 3, waiting = new Map(), active = new Set();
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
      const response = await job.send(job.url, { cache: "no-store", signal: job.controller?.signal });
      if (job.controller?.signal.aborted) return {};
      if (!response.ok) return { retry: [404, 408, 425, 429].includes(response.status) || response.status >= 500 };
      if (!/^image\/(?:png|jpeg|gif|webp)(?:;|$)/i.test(response.headers.get("Content-Type"))) return {};
      return { data: await response.blob() };
    } catch { return { retry: true }; }
  }
  // Only the saved Main Console snapshot keeps detached rows alive.
  const mounts = new WeakMap(), parked = new Set();
  const nearby = window.IntersectionObserver && new window.IntersectionObserver(entries => {
    for (const entry of entries) mounts.get(entry.target)?.(entry.isIntersecting);
  }, { rootMargin: "300px" });
  if (window.MutationObserver && document.documentElement) {
    const selector = ".fw-media-thumb, .fw-media-retry";
    let snapshot;
    new window.MutationObserver(records => {
      if (snapshot !== window.__fwSavedMainConsoleHtml) {
        snapshot = window.__fwSavedMainConsoleHtml;
        for (const button of parked) mounts.get(button)?.();
      }
      for (const record of records) for (const node of [...record.removedNodes, ...record.addedNodes]) {
        if (node.nodeType !== 1) continue;
        mounts.get(node)?.();
        if (node.childElementCount) for (const child of node.querySelectorAll(selector)) mounts.get(child)?.();
      }
    }).observe(document.documentElement, { childList: true, subtree: true });
  }

  function thumbnail(parent, url, alt, privateMedia, name = "", uploadId = null) {
    const button = document.createElement("button");
    button.type = "button";
    if (uploadId) button.setAttribute("data-fw-upload-id", uploadId);
    const image = Object.assign(document.createElement("img"), {
      alt: alt || "Local image", loading: "eager", decoding: "async", referrerPolicy: "no-referrer",
    });
    // Keep retry state on this thumbnail so a poll cannot reset its budget.
    let phase = "direct", retries = 0, timer = null, blob = null, fallback = false, job;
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
    function release() {
      parked.delete(button);
      dequeue();
      nearby?.unobserve(button);
      if (job?.readers.delete(button) && !job.readers.size) {
        job.controller?.abort();
        drain(job);
      }
      job = null;
      if (blob) URL.revokeObjectURL(blob);
      blob = null;
    }
    function unavailable(transient) {
      release();
      phase = "failed";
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
      phase = "waiting";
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
      phase = "waiting";
      button.disabled = true;
      mount(visible);
      return job?.promise;
    }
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
        phase = "direct";
        button.disabled = false;
        image.src = url;
      } else {
        phase = "fetch";
        button.disabled = true;
        const current = job;
        job.promise.then(result => {
          if (job !== current) return;
          job = null;
          if (!retained()) return mount();
          if (send !== (window.fwPrivateFetch || fwPrivateFetch) || auth !== send.mediaAuthEpoch ||
              bearer !== !!send.hasBearer?.()) return loadPrivate();
          if (!result.data) return unavailable(result.retry);
          try {
            blob = URL.createObjectURL(result.data);
            phase = "decoding";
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
        release();
        phase = "ready";
        mounts.delete(button);
      }
    });
    image.addEventListener("error", () => {
      if (phase === "direct" && privateMedia) { release(); return loadPrivate(true); }
      if (phase === "direct") return unavailable(false);
      if (phase === "decoding") unavailable(true);
    });
    button.addEventListener("click", () => {
      if (phase === "failed") {
        if (timer !== null) clearTimeout(timer);
        return loadPrivate(true);
      }
      if (phase !== "fetch" && phase !== "waiting") zoom(button, image, url, name);
    });
    showImage();
    parent.appendChild(button);
    parent.appendChild(downloadButton(url, name));
    if (privateMedia && window.fwPrivateFetch?.hasBearer) {
      phase = "waiting";
      mounts.set(button, mount);
      if (button.isConnected) mount();
    } else image.src = url;
    return true;
  }
  function parseDocument(raw) {
    return window.fwThreadDocuments?.parseDocument(raw);
  }
  function documentLink(parent, raw, label) {
    return window.fwThreadDocuments?.documentLink(parent, raw, label, { miniButton, previewDialog, showPreview }) || false;
  }
  document.addEventListener?.("click", event => {
    const button = event.target?.closest?.("button[data-fw-doc]");
    if (!button) return;
    const doc = parseDocument(button.dataset.fwDoc);
    if (doc) window.fwThreadDocuments.viewDocument(button, doc, { previewDialog, showPreview });
  });

  // Only repair complete UTF-8 sequences misdecoded by Windows PowerShell.
  // Keep valid Unicode and unrelated command output unchanged.
  function shellText(command, text) {
    if (!/\bpowershell(?:\.exe)?\b/i.test(command) || !/[\u00c3\u00c2\u00e2\u00f0]/.test(text)) return text;
    const high = "\u20ac\u0081\u201a\u0192\u201e\u2026\u2020\u2021\u02c6\u2030\u0160\u2039\u0152\u008d\u017d\u008f" +
      "\u0090\u2018\u2019\u201c\u201d\u2022\u2013\u2014\u02dc\u2122\u0161\u203a\u0153\u009d\u017e\u0178";
    const sequence = /[\u00c3\u00c2\u00e2\u00f0][\x80-\xbf\u0152\u0153\u0160\u0161\u0178\u017d\u017e\u0192\u02c6\u02dc\u2013-\u2026\u2030\u2039\u203a\u20ac\u2122]{1,3}/g;
    return text.replace(sequence, seq => {
      const bytes = Array.from(seq, c => high.includes(c) ? 128 + high.indexOf(c) : c.charCodeAt(0));
      try { return new TextDecoder("utf-8", { fatal: true }).decode(Uint8Array.from(bytes)); }
      catch { return seq; }
    });
  }


  window.fwThreadMedia = Object.freeze({
    append, localMediaUrl, documentLink, parseDocument, shellText, standalone, outputPaths, withUploads, appendMetadataUploads,
    appendInlineUploads, t3Attachments, isT3Attachment, imageReferences
  });
})();
