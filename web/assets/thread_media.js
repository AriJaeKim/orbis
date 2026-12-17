// Authenticated local raster images only. Never navigate to a filesystem URL.
(function () {
  "use strict";
  const MEDIA_PATH = "/v1" + "/media/local?path=";
  const IMAGE = /\.(?:png|jpe?g|gif|webp)$/i;
  function localPath(raw) {
    let path = raw;
    if (/^file:\/\/\//i.test(path)) {
      try { path = decodeURIComponent(path.slice("file://".length)); }
      catch { return null; }
    }
    path = path.replace(/^\/(?=[a-z]:\/)/i, "");
    if (!/^(?:[a-z]:[\\/]|\/(?![\\/]))/i.test(path) || !IMAGE.test(path)
        || /[\x00-\x1f]/.test(path) || path.split(/[\\/]/).includes("..")
        || /^\/(?:api|v1)\//.test(path)) return null;
    return path;
  }

  function zoom(button, image) {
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
    dialog.append(close, image);
    document.body.append(dialog);
    dialog.showModal();
  }

  function append(parent, raw, alt) {
    const path = localPath(raw);
    if (!path) return false;
    const url = MEDIA_PATH + encodeURIComponent(path);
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
        const response = await fwPrivateFetch(url);
        if (!response.ok) return unavailable();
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
    button.addEventListener("click", () => zoom(button, image));
    parent.appendChild(button);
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

  window.fwThreadMedia = Object.freeze({ append, documentLink, shellText, parseDocument });
})();
