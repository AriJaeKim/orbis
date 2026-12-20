// Read-only document links in chat. The caller supplies the shared preview controls.
(function () {
  "use strict";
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

  async function viewDocument(button, { path, line }, { previewDialog, showPreview }) {
    const dialog = previewDialog(path);
    const controller = new AbortController();
    const body = document.createElement("pre");
    body.className = "fw-document-preview";
    body.textContent = "Loading…";
    dialog.append(document.createTextNode(path), body);
    showPreview(button, dialog, () => controller.abort());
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

  function documentLink(parent, raw, label, controls) {
    const doc = parseDocument(raw);
    if (!doc) return false;
    const button = controls.miniButton(label);
    button.title = raw;
    button.addEventListener("click", () => viewDocument(button, doc, controls));
    parent.appendChild(button);
    return true;
  }
  window.fwThreadDocuments = Object.freeze({ parseDocument, viewDocument, documentLink });
})();
