// Authenticated local raster images only. Never navigate to a filesystem URL.
(function () {
  "use strict";
  const MEDIA_PATH = "/v1" + "/media/local?path=";
  const IMAGE = /\.(?:png|jpe?g|gif|webp)$/i;
  const UPLOAD = /^att-[a-z0-9_-]{1,85}\.(?:png|jpe?g|gif|webp)$/i;
  const UPLOADS = "/v1" + "/uploads/";
  // Mirrors the daemon's T3 attachment ID rule.
  const T3_ATTACHMENT_ID = /^[a-z0-9][a-z0-9_-]{0,255}$/i;
  const HOME = /^%userprofile%[\\/]/i;
  function localPath(raw) {
    let path = String(raw || "").trim();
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
    path = path.replace(/^\/(?=[a-z]:\/)/i, "").replace(/\\/g, "/").replace(/^\.\//, "");
    if (!IMAGE.test(path) || /[\x00-\x1f]/.test(path) || path.startsWith("//")
        || path.split("/").includes("..")) return null;
    const upload = /^(?:\/(?:v1|api)\/uploads\/|uploads\/)([^/]+)$/.exec(path);
    if (upload && UPLOAD.test(upload[1])) return UPLOADS + upload[1];
    if (/^\/(?:api|v1)\//.test(path) || path.replace(/^(?:[a-z]:\/|workspace:\/\/)/i, "").includes(":")) return null;
    return path;
  }

  function withUploads(text, attachments) {
    for (const item of attachments) {
      const id = item?.upload_id;
      if (typeof id === "string" && UPLOAD.test(id)) text += "\n\n![Attached image](" + UPLOADS + id + ")";
    }
    return text;
  }

  // A legacy inline upload has no ID until the daemon stages the prompt.
  // Keep its preview out of the transcript and the composer blob URL lifecycle.
  function appendInlineUploads(parent, attachments) {
    if (!parent) return;
    for (const item of attachments) {
      if (!item?.upload_id && /^data:image\/(?:png|jpe?g|gif|webp);base64,[a-z0-9+/=]+$/i.test(item?.data_url)) {
        thumbnail(parent, item.data_url, "Attached image", false);
      }
    }
  }

  function standalone(parent, line) {
    let path = String(line || "").trim();
    const attached = /^attached file:\s*(.+)$/i.exec(path);
    if (attached) return append(parent, attached[1], "Attached image");
    if (path.length >= 2 && ((path.startsWith("`") && path.endsWith("`") && !path.slice(1, -1).includes("`"))
        || (path.startsWith("\"") && path.endsWith("\"") && !path.slice(1, -1).includes("\""))
        || (path.startsWith("'") && path.endsWith("'") && !path.slice(1, -1).includes("'")))) {
      path = path.slice(1, -1).trim();
    }
    return /^(?:file:\/\/\/|workspace:\/\/|%userprofile%[\\/]|[a-z]:[\\/]|\/(?![\\/])|(?:uploads|output|media|artifacts|reports|scratch)\/|\.\/)/i.test(path)
      && append(parent, path, "Local image");
  }

  function downloadButton(url, name) {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "mini-btn fw-media-download";
    button.textContent = "Download";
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

  function zoom(button, image, url, name) {
    const dialog = document.createElement("dialog");
    dialog.className = "fw-media-zoom";
    dialog.setAttribute("aria-label", image.alt || "Image preview");
    const close = document.createElement("button");
    close.type = "button";
    close.textContent = "Close";
    close.className = "mini-btn";
    close.addEventListener("click", () => dialog.close());
    dialog.addEventListener("click", event => { if (event.target === dialog) dialog.close(); });
    dialog.addEventListener("close", () => {
      button.append(image);
      dialog.remove();
      button.focus();
    }, { once: true });
    dialog.append(close, downloadButton(url, name), image);
    document.body.append(dialog);
    dialog.showModal();
  }

  function append(parent, raw, alt) {
    const path = localPath(raw);
    if (!path) return false;
    const privateMedia = !path.startsWith(UPLOADS);
    return thumbnail(parent, privateMedia ? MEDIA_PATH + encodeURIComponent(path) : path, alt, privateMedia, path);
  }

  // T3 message images. The ID is checked here and by v1Route, which builds the
  // path from the generated table. The server-provided `url` is never used.
  async function t3Attachments(parent, attachments) {
    if (!parent || !Array.isArray(attachments) || !attachments.length) return 0;
    const { v1Route } = await import("./generated/v1-routes.js");
    let shown = 0;
    for (const item of attachments.slice(0, 16)) {
      if (item?.type !== "image" || !T3_ATTACHMENT_ID.test(item.id)) continue;
      const url = v1Route("getIntegrationsT3AttachmentsId", item.id);
      const name = typeof item.name === "string" && item.name.trim() ? item.name.trim() : "T3 image";
      if (thumbnail(parent, url, name, true, typeof item.name === "string" ? item.name : "")) shown += 1;
    }
    return shown;
  }

  function thumbnail(parent, url, alt, privateMedia, name = "") {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "fw-media-thumb";
    button.setAttribute("aria-label", "Enlarge " + (alt || "image"));
    const image = document.createElement("img");
    image.alt = alt || "Local image";
    image.loading = "lazy";
    image.referrerPolicy = "no-referrer";
    // Native lazy loading uses the same-origin session. A private listener
    // may require the connected bearer instead, never a credential in the URL.
    const unavailable = () => button.replaceWith(document.createTextNode("[image unavailable: " + image.alt + "]"));
    image.addEventListener("error", async () => {
      try {
        if (!privateMedia) return unavailable();
        const response = await fwPrivateFetch(url, { cache: "no-store" });
        if (!response.ok || !/^image\/(?:png|jpeg|gif|webp)$/i.test(response.headers.get("Content-Type"))) return unavailable();
        const blob = URL.createObjectURL(await response.blob());
        const release = () => URL.revokeObjectURL(blob);
        image.addEventListener("load", release, { once: true });
        image.addEventListener("error", () => { release(); unavailable(); }, { once: true });
        image.loading = "eager";
        image.src = blob;
      } catch { unavailable(); }
    }, { once: true });
    image.src = url;
    button.append(image);
    button.addEventListener("click", () => zoom(button, image, url, name));
    parent.appendChild(button);
    parent.appendChild(downloadButton(url, name));
    return true;
  }
  function parseDocument(raw) {
    let path = raw;
    if (/^file:\/\/\//i.test(path) || /^\/?[a-z]:\//i.test(path)) {
      try { path = decodeURIComponent(path.replace(/^file:\/\//i, "")); } catch { return null; }
    }
    path = path.replace(/^\/(?=[a-z]:\/)/i, "");
    const match = /:([1-9]\d{0,7})$/.exec(path);
    if (match) path = path.slice(0, match.index);
    const mirror = /[\\/]\.fleet-watch[\\/]ARCHITECTURE_MAP\.md$/.test(path);
    if (!/^(?:[a-z]:[\\/]|\/(?![\\/]))/i.test(path) ||
        /[\x00-\x1f:]/.test(path.replace(/^[a-z]:/i, "")) ||
        path.split(/[\\/]/).some(part => part.startsWith(".") && !(mirror && part === ".fleet-watch")) ||
        !/\.(?:md|mdx|txt|rst|rs|py|[cm]?[jt]sx?|css|html|toml|json|ya?ml|csv|log|sql|sh|ps1|go|java|kt|swift|cpp|c|h)$/i.test(path)) return null;
    return { path, line: match ? Number(match[1]) : null };
  }

  async function viewDocument(button, { path, line }) {
    const dialog = document.createElement("dialog");
    dialog.className = "fw-media-zoom";
    dialog.setAttribute("aria-label", path);
    const controller = new AbortController();
    const close = document.createElement("button");
    close.type = "button";
    close.textContent = "Close";
    close.addEventListener("click", () => dialog.close());
    dialog.addEventListener("close", () => {
      controller.abort();
      dialog.remove();
      button.focus();
    }, { once: true });
    const body = document.createElement("pre");
    body.className = "fw-document-preview";
    body.textContent = "Loading…";
    dialog.append(close, document.createTextNode(path), body);
    document.body.append(dialog);
    dialog.showModal();
    try {
      const response = await window.fwFetchWorkspaceFile(path, null, controller.signal);
      if (controller.signal.aborted) return;
      if (!response.ok) throw new Error();
      const data = await response.json();
      if (controller.signal.aborted) return;
      if (!data.ok || data.binary || typeof data.content !== "string") throw new Error();
      const lines = data.content.split("\n");
      body.textContent = "";
      if (line && line <= lines.length) {
        const mark = document.createElement("mark");
        mark.textContent = lines[line - 1] || " ";
        body.append(lines.slice(0, line - 1).join("\n") + (line > 1 ? "\n" : ""),
          mark, "\n" + lines.slice(line).join("\n"));
        mark.scrollIntoView({ block: "center" });
      } else {
        body.textContent = (line ? "Line outside preview\n" : "") + data.content;
      }
      if (data.truncated) body.append("\n[Preview truncated]");
    } catch {
      if (controller.signal.aborted) return;
      body.textContent = "Document unavailable or blocked by file policy.";
    }
  }

  function documentLink(parent, raw, label) {
    const doc = parseDocument(raw);
    if (!doc) return false;
    const button = document.createElement("button");
    button.type = "button";
    button.className = "mini-btn";
    button.textContent = label;
    button.title = raw;
    button.addEventListener("click", () => viewDocument(button, doc));
    parent.appendChild(button);
    return true;
  }
  document.addEventListener?.("click", event => {
    const button = event.target?.closest?.("button[data-fw-doc]");
    if (!button) return;
    const doc = parseDocument(button.dataset.fwDoc);
    if (doc) viewDocument(button, doc);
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

  window.fwThreadMedia = Object.freeze({ append, documentLink, shellText, parseDocument, standalone, withUploads, appendInlineUploads, t3Attachments });
})();
