// Read-only document links in chat. The caller supplies the shared preview controls.
(function () {
  "use strict";
  const ready = document.currentScript && Promise.all([
    import("./media_lightbox.js"), import("./media_players.js"),
    import("./html_preview_card.js"), import("./artifact_cards.js")
  ]).catch(() => false);
  if (ready) document.head.append(Object.assign(document.createElement("link"), {
    rel: "stylesheet", href: "/assets/styles/rich_media_cards.css"
  }));

  function mountCard(parent, render, uploadId) {
    const slot = document.createElement("span");
    slot.textContent = "Loading preview…";
    if (uploadId) slot.dataset.fwUploadId = uploadId;
    parent.appendChild(slot);
    const mount = () => {
      try { slot.textContent = ""; render(slot); }
      catch { slot.textContent = "Preview unavailable."; }
    };
    if (ready) ready.then(mount);
    else mount();
    return true;
  }

  function parseDocument(raw) {
    if (typeof raw !== "string") return null;
    let path = raw;
    if ((ready || window.fwPlayers) && /\.(?:mp4|mov|webm|wav|mp3|ogg|oga|opus|m4a|pdf)$/i.test(path)
        && window.fwThreadMedia?.canRender(path)) return { path, media: true };
    if (/^file:\/\/\//i.test(path) || /^\/?[a-z]:\//i.test(path)) {
      try { path = decodeURIComponent(path.replace(/^file:\/\//i, "")); } catch { return null; }
    }
    path = path.replace(/^\/(?=[a-z]:\/)/i, "");
    const match = /:([1-9]\d{0,7})$/.exec(path);
    if (match) path = path.slice(0, match.index);
    const mirror = /[\\/]\.fleet-watch[\\/]ARCHITECTURE_MAP\.md$/.test(path);
    if (!/^(?:workspace:\/\/[a-z0-9_-]+\/(?=[^/])|[a-z]:[\\/]|\/(?![\\/])|(?:output|artifacts|reports|scratch|media)\/)/i.test(path) ||
        /[\x00-\x1f:]/.test(path.replace(/^(?:workspace:|[a-z]:)/i, "")) ||
        path.split(/[\\/]/).some(part => part.startsWith(".") && !(mirror && part === ".fleet-watch")) ||
        !/\.(?:md|mdx|markdown|txt|rst|rs|py|[cm]?[jt]sx?|css|html?|diff|patch|tsv|toml|json|ya?ml|csv|log|sql|sh|ps1|go|java|kt|swift|cpp|c|h)$/i.test(path)) return null;
    return { path, line: match ? Number(match[1]) : null };
  }

  function fetchDocument(path, signal) {
    const scoped = /^workspace:\/\/([a-z0-9_-]+)\/(.+)$/i.exec(path);
    return window.fwFetchWorkspaceFile(scoped ? scoped[2] : path, scoped?.[1] || null, signal);
  }

  async function viewDocument(button, { path, line }, { previewDialog, showPreview }) {
    const dialog = previewDialog(path);
    const controller = new AbortController();
    let body = document.createElement("pre");
    body.className = "fw-document-preview";
    body.textContent = "Loading…";
    dialog.append(document.createTextNode(path), body);
    showPreview(button, dialog, () => controller.abort());
    try {
      const response = await fetchDocument(path, controller.signal);
      if (controller.signal.aborted) return;
      if (!response.ok) throw new Error();
      const data = await response.json();
      if (controller.signal.aborted) return;
      if (!data.ok || data.binary || typeof data.content !== "string") throw new Error();
      if (ready) await ready;
      if (controller.signal.aborted) return;
      body.textContent = "";
      if (window.fwArtifacts) {
        const container = document.createElement("div");
        container.className = body.className;
        body.replaceWith(container);
        body = container;
        window.fwArtifacts.documentCard(body, path, line, data, { expanded: true });
        return;
      }
      const pre = body;
      const lines = data.content.split("\n");
      if (line && line <= lines.length) {
        const mark = document.createElement("mark");
        mark.textContent = lines[line - 1] || " ";
        pre.append(lines.slice(0, line - 1).join("\n") + (line > 1 ? "\n" : ""),
          mark, "\n" + lines.slice(line).join("\n"));
        mark.scrollIntoView({ block: "center" });
      } else {
        pre.textContent = (line ? "Line outside preview\n" : "") + data.content;
      }
      if (data.truncated) pre.append("\n[Preview truncated]");
    } catch {
      if (controller.signal.aborted) return;
      body.textContent = "Document unavailable or blocked by file policy.";
    }
  }

  function miniButton(textContent, className = "mini-btn") {
    return Object.assign(document.createElement("button"), { type: "button", className, textContent });
  }

  function downloadButton(url, name, imageRe = /\.(?:png|jpe?g|gif|webp)$/i) {
    const button = miniButton("Download", "mini-btn fw-media-download");
    button.addEventListener("click", async () => {
      button.disabled = true;
      try {
        const send = typeof window.fwPrivateFetch === "function" ? window.fwPrivateFetch
          : (typeof fwPrivateFetch === "function" ? fwPrivateFetch : fetch);
        const response = url.startsWith("data:") ? await fetch(url)
          : await send((ready || window.fwLightbox) && url.startsWith(window.fwThreadMedia.localMediaUrl("")) ? url + "&download=1" : url, { cache: "no-store" });
        if (!response.ok) throw new Error("Image unavailable");
        const blob = await response.blob();
        const type = /^image\/(png|jpeg|gif|webp|svg\+xml)$/i.exec(blob.type.split(";")[0]);
        if (!type) throw new Error("Unsupported image");
        const base = name.split(/[\\/]/).pop().replace(imageRe, "")
          .replace(/[^\p{L}\p{N} _-]/gu, "_").trim().slice(0, 100);
        const link = document.createElement("a");
        link.download = (base || "image") + "." + type[1].toLowerCase().replace("jpeg", "jpg").replace("svg+xml", "svg");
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

  async function showImageDimensions(dialog, url) {
    if (typeof window.fwPrivateFetch !== "function" || !url.startsWith("/")) return;
    try {
      const { V1_ROUTES } = await import("./generated/v1-routes.js");
      const prefix = V1_ROUTES.getMediaLocal + "?path=";
      if (!dialog.open || !url.startsWith(prefix)) return;
      const response = await window.fwPrivateFetch(V1_ROUTES.getMediaProbe + "?path=" + url.slice(prefix.length),
        { cache: "no-store" });
      if (!response.ok) return;
      const info = await response.json();
      if (dialog.open && info.ok && info.kind === "image" && Number.isInteger(info.width) &&
          Number.isInteger(info.height) && info.width > 0 && info.height > 0) {
        const size = document.createElement("span");
        size.textContent = info.width + " \u00d7 " + info.height;
        dialog.append(size);
      }
    } catch { /* Missing metadata must not prevent zooming. */ }
  }

  function zoom(button, image, url, name, imageRe) {
    if (window.fwLightbox) return window.fwLightbox.open(button, image, url, name);
    const dialog = previewDialog(image.alt || "Image preview");
    dialog.addEventListener("click", event => { if (event.target === dialog) dialog.close(); });
    dialog.append(downloadButton(url, name, imageRe), image);
    void showImageDimensions(dialog, url);
    showPreview(button, dialog, () => { if (image.parentNode === dialog) button.append(image); });
  }

  // Scope a reply's output folder to this render and validate each relative link.
  function outputPaths(localPath, homeRe) {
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
        if (!relative || relative.startsWith("/") || relative.includes(":") || homeRe.test(relative)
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

  function documentLink(parent, raw, label, controls) {
    const doc = parseDocument(raw);
    if (!doc) return false;
    if (doc.media) return window.fwThreadMedia.append(parent, raw, label);
    if (!controls && (ready || window.fwArtifacts)) {
      return mountCard(parent, node => window.fwArtifacts.workspace(node, doc, label));
    }
    const ui = controls || { miniButton, previewDialog, showPreview };
    const button = ui.miniButton(label);
    button.title = raw;
    button.addEventListener("click", () => viewDocument(button, doc, ui));
    parent.appendChild(button);
    return true;
  }

  document.addEventListener?.("click", event => {
    const button = event.target?.closest?.("button[data-fw-doc]");
    if (!button) return;
    if (ready || window.fwArtifacts) {
      const slot = document.createElement("span");
      const raw = button.dataset.fwDoc;
      if (window.fwThreadMedia?.append(slot, raw, button.textContent) ||
          documentLink(slot, raw, button.textContent)) button.replaceWith(slot);
      return;
    }
    const doc = parseDocument(button.dataset.fwDoc);
    if (doc) viewDocument(button, doc, { previewDialog, showPreview });
  });

  window.fwThreadDocuments = Object.freeze({
    rich: Boolean(ready), mountCard, parseDocument, fetchDocument, viewDocument, documentLink, miniButton, downloadButton,
    previewDialog, showPreview, zoom, outputPaths, shellText
  });
})();
