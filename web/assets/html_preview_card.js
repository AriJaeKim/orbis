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
  function render(card, spec) {
    card.replaceChildren();
    card.className = "fw-visual-card";
    const details = document.createElement("details");
    details.open = true;
    details.className = "fw-rich-card";
    const header = document.createElement("summary");
    const title = document.createElement("strong");
    title.className = "fw-visual-title";
    title.textContent = spec.title || "HTML Preview";
    header.append("HTML · ", title, " · Sandboxed");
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
      frame.hidden = !source.hidden || !frame.hasAttribute("srcdoc");
      toggle.textContent = source.hidden ? "View source" : "Show preview";
      toggle.setAttribute("aria-pressed", String(!source.hidden));
    });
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
      const link = document.createElement("a");
      link.download = title.textContent.replace(/\.html?$/i, "") + ".html";
      link.href = URL.createObjectURL(new Blob([code.textContent], { type: "text/html" }));
      link.click();
      setTimeout(() => URL.revokeObjectURL(link.href), 60000);
    });
    let revision = 0;
    async function load() {
      const current = ++revision;
      frame.hidden = true;
      frame.removeAttribute("srcdoc");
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
        const response = await (window.fwPrivateFetch || window.fetch)(V1_ROUTES.postPreviewHtmlPrepare, {
          method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(request)
        });
        const result = await response.json();
        if (current !== revision) return;
        if (!response.ok || !locked(result) || (spec.path && typeof result.source !== "string")) throw Error();
        if (spec.path) code.textContent = result.source;
        frame.srcdoc = result.srcdoc;
        frame.hidden = !source.hidden;
        copy.disabled = download.disabled = false;
        status.hidden = true;
      } catch {
        if (current === revision) status.textContent = "HTML preview could not be validated.";
      }
    }
    load();
  }
  window.__fwBuildSandboxedSrcdoc = buildSandboxedSrcdoc;
  window.fwHtmlPreview = { render };
})();
