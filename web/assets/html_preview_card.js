(() => {
  "use strict";
  const policy = "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; " +
    "img-src data: blob:; media-src data: blob:; font-src data:; connect-src 'none'; " +
    "frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none';";
  const marker = /^\s*(?:<!--\s*orbis_html_(?:preview|render)\s*-->\s*)+/i;
  function buildSandboxedSrcdoc(raw) {
    const doc = new DOMParser().parseFromString(raw.replace(marker, ""), "text/html");
    doc.querySelectorAll('base,meta[http-equiv="Content-Security-Policy" i]').forEach(node => node.remove());
    const meta = doc.createElement("meta");
    meta.httpEquiv = "Content-Security-Policy";
    meta.content = policy;
    doc.head.prepend(meta);
    return "<!doctype html>" + doc.documentElement.outerHTML;
  }
  function locked(result) {
    if (result.ok !== true || result.sandbox !== "allow-scripts" || typeof result.srcdoc !== "string") return false;
    const doc = new DOMParser().parseFromString(result.srcdoc, "text/html");
    const meta = doc.head.querySelector('meta[http-equiv="Content-Security-Policy" i]');
    return meta?.content === policy && !doc.querySelector("base") &&
      ![...doc.head.children].slice(0, [...doc.head.children].indexOf(meta))
        .some(node => !node.matches("meta[charset]"));
  }
  const documents = new WeakMap();
  window.addEventListener("message", event => {
    if (event.origin !== "null" || !event.ports[0] || typeof event.data?.preview !== "string") return;
    for (const frame of document.querySelectorAll("iframe.fw-visual-iframe")) {
      const entry = documents.get(frame);
      if (entry && frame.contentWindow === event.source && entry.key === event.data.preview) {
        event.ports[0].postMessage(entry.html);
        return;
      }
    }
  });
  function show(frame, html) {
    const key = "#" + crypto.getRandomValues(new Uint32Array(4)).join("-");
    documents.set(frame, { key, html });
    frame.setAttribute("sandbox", "allow-scripts");
    frame.setAttribute("referrerpolicy", "no-referrer");
    frame.src = "/assets/preview-frame.html" + key;
  }
  function render(card, spec) {
    card.replaceChildren();
    card.className = "fw-visual-card";
    const details = document.createElement("details");
    details.open = !spec.path;
    details.className = "fw-rich-card";
    const header = document.createElement("summary");
    const title = document.createElement("strong");
    title.className = "fw-visual-title";
    title.textContent = spec.title || "HTML Preview";
    const size = document.createElement("small");
    if (spec.path) header.title = spec.path;
    header.append("HTML · ", title, " · Sandboxed", size);
    const tools = document.createElement("div");
    tools.className = "fw-card-tools";
    const status = document.createElement("p");
    status.className = "fw-visual-status";
    status.setAttribute("role", "status");
    const frame = document.createElement("iframe");
    frame.className = "fw-visual-iframe";
    frame.title = title.textContent;
    frame.setAttribute("sandbox", "allow-scripts");
    frame.setAttribute("referrerpolicy", "no-referrer");
    frame.setAttribute("loading", "lazy");
    frame.style.height = Math.max(160, Math.min(720, Number(spec.height) || 360)) + "px";
    const source = document.createElement("pre"), code = document.createElement("code");
    source.className = "fw-visual-source";
    code.textContent = spec.html || "";
    source.append(code);
    source.hidden = true;
    details.append(header, tools, status, frame, source);
    card.append(details);
    function action(label, fn) {
      const button = document.createElement("button");
      button.type = "button";
      button.className = "mini-btn";
      button.textContent = label;
      button.onclick = fn;
      tools.append(button);
      return button;
    }
    const toggle = action("View source", () => {
      source.hidden = !source.hidden;
      frame.hidden = !source.hidden || !frame.hasAttribute("src");
      toggle.textContent = source.hidden ? "View source" : "Show preview";
      toggle.setAttribute("aria-pressed", String(!source.hidden));
    });
    toggle.setAttribute("aria-pressed", "false");
    toggle.classList.add("fw-visual-toggle-btn");
    for (const width of ["390px", "768px", "100%"]) action(width, () => { frame.style.width = width; });
    const full = action("Fullscreen", () => {
      const ui = window.fwThreadDocuments;
      const dialog = ui.previewDialog(title.textContent);
      dialog.classList.add("fw-full-preview");
      dialog.append(details);
      full.disabled = true;
      ui.showPreview(card, dialog, () => { card.append(details); full.disabled = false; full.focus(); });
    });
    action("Reload", load);
    const copy = action("Copy source", async () => {
      try { await navigator.clipboard.writeText(code.textContent); copy.textContent = "Copied"; }
      catch { copy.textContent = "Retry copy"; }
    });
    const download = action("Download", () => {
      const name = (spec.path?.split(/[\\/]/).pop() || title.textContent).replace(/\.html?$/i, "") + ".html";
      window.fwArtifacts.download(URL.createObjectURL(new Blob([code.textContent], { type: "text/html" })), name);
    });
    let revision = 0;
    async function load() {
      const current = ++revision;
      size.textContent = "";
      frame.hidden = true;
      documents.delete(frame);
      frame.removeAttribute("src");
      copy.disabled = download.disabled = true;
      status.hidden = false;
      status.textContent = "Checking HTML preview…";
      try {
        const request = { title: title.textContent };
        if (spec.path) request.path = spec.path;
        else {
          if (new Blob([spec.html]).size > 2 * 1024 * 1024) {
            status.textContent = "HTML preview exceeds the size limit.";
            return;
          }
          const raw = spec.html.replace(marker, "");
          request.html = /^\s*<(?:!doctype\s+html|html)\b/i.test(raw) || !/^\s*<[a-z]/i.test(raw)
            ? raw : "<!doctype html><html><head></head><body>" + raw + "</body></html>";
        }
        const { V1_ROUTES } = await import("./generated/v1-routes.js");
        const send = window.fwPrivateFetch || window.fetch;
        const response = await send(V1_ROUTES.postPreviewHtmlPrepare, {
          method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(request)
        });
        let result;
        if (response.status === 404 || response.status === 501) {
          if (current !== revision) return;
          let html = request.html;
          if (spec.path) {
            const file = await window.fwThreadDocuments.fetchDocument(spec.path);
            if (!file.ok) throw await window.fwArtifacts.refusal(file);
            const data = await file.json();
            if (!data.ok || data.binary || data.truncated || typeof data.content !== "string")
              throw window.fwArtifacts.reason(data);
            html = data.content;
          }
          // Older daemons expose the raw validator alongside the generated prepare route.
          const validate = V1_ROUTES.postPreviewHtmlPrepare.replace(/\/prepare$/, "/validate");
          const check = await send(validate, {
            method: "POST", headers: { "Content-Type": "text/plain; charset=utf-8" }, body: html
          });
          if (!check.ok) throw await window.fwArtifacts.refusal(check);
          const verdict = await check.json();
          if (verdict.ok !== true) throw window.fwArtifacts.reason(verdict);
          result = { ok: true, sandbox: "allow-scripts", srcdoc: buildSandboxedSrcdoc(html),
            source: html, byte_len: new Blob([html]).size };
        } else {
          if (!response.ok) throw await window.fwArtifacts.refusal(response);
          result = await response.json();
        }
        if (current !== revision) return;
        if (!locked(result) || (spec.path && typeof result.source !== "string")) throw window.fwArtifacts.reason(result);
        if (Number.isSafeInteger(result.byte_len)) size.textContent = " " + result.byte_len.toLocaleString() + " B";
        if (spec.path) code.textContent = result.source;
        show(frame, result.srcdoc);
        frame.hidden = !source.hidden;
        copy.disabled = download.disabled = false;
        status.hidden = true;
      } catch (error) {
        if (current === revision) status.textContent = error.reason || "HTML preview could not be validated.";
      }
    }
    if (spec.path) {
      details.addEventListener("toggle", () => {
        if (details.open && !revision) load();
      });
    } else load();
  }
  window.__fwBuildSandboxedSrcdoc = buildSandboxedSrcdoc;
  window.fwHtmlPreview = { render, locked, buildSandboxedSrcdoc, show };
})();
