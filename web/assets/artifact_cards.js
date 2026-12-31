(() => {
  "use strict";
  const el = (tag, textContent = "", className = "") =>
    Object.assign(document.createElement(tag), { textContent, className });
  function shell(parent, type, title) {
    const card = el("details", "", "fw-rich-card");
    const header = el("summary"), tools = el("div", "", "fw-card-tools");
    const meta = el("small"), status = el("div"), body = el("div", "", "fw-card-body");
    status.setAttribute("role", "status");
    header.append(el("b", type.toUpperCase()), el("strong", title), meta);
    card.addEventListener("toggle", () => header.setAttribute("aria-expanded", String(card.open)));
    header.setAttribute("aria-expanded", "false");
    card.append(header, tools, body);
    parent.append(card, status);
    return { card, tools, meta, body, status, header };
  }

  function table(raw, separator) {
    const grid = el("table");
    let row = el("tr"), quoted = false, cell = "";
    for (let i = 0; i <= raw.length && grid.rows.length < 200; i++) {
      const c = raw[i];
      if (c === '"') {
        if (quoted && raw[i + 1] === '"') { cell += '"'; i++; }
        else quoted = !quoted;
      } else if (!c || (!quoted && (c === separator || c === "\n"))) {
        if (!c && !cell && !row.cells.length) break;
        if (row.cells.length < 24) row.append(el(grid.rows.length ? "td" : "th", cell));
        cell = "";
        if (c !== separator) { grid.append(row); row = el("tr"); }
      } else if (c !== "\r") cell += c;
    }
    return grid;
  }

  function fill(ui, type, raw, line) {
    const { card, body, meta, tools } = ui;
    const lines = raw.split("\n");
    meta.textContent = lines.length + " lines";

    const pre = el("pre");
    body.textContent = "";
    body.append(pre);
    if (line) {
      if (line > lines.length) pre.textContent = "Line outside preview\n" + raw;
      else {
        const mark = el("mark", lines[line - 1] || " ");
        pre.append(lines.slice(0, line - 1).join("\n") + (line > 1 ? "\n" : ""),
          mark, "\n" + lines.slice(line).join("\n"));
      }
    } else if (/^(diff|patch)$/.test(type)) {
      for (const text of lines) {
        const style = text.startsWith("@@") ? "hunk" : text.startsWith("+") ? "add" :
          text.startsWith("-") ? "remove" : "";
        pre.append(el("span", text + "\n", style));
      }
    } else if (/^(md|mdx|markdown)$/.test(type) && window.fwRichMarkdown) {
      // Keep workspace prose inert. Do not recursively fetch links or run preview fences.
      const rendered = el("div");
      body.textContent = "";
      body.append(rendered);
      const md = window.fwRichMarkdown;
      for (let i = 0; i < lines.length;) {
        if (md.isTableStart(lines, i)) {
          const table = md.renderMarkdownTable(lines, i, document, (node, text) => { node.textContent = text; });
          rendered.append(table.element);
          i = table.nextIndex;
        } else {
          const text = lines[i++], heading = /^(#{1,6})\s+(.+)/.exec(text);
          rendered.append(heading ? el("h" + heading[1].length, heading[2]) : el("div", text));
        }
      }
    } else if (/^(csv|tsv|json)$/.test(type)) {
      if (type === "json") {
        try { pre.textContent = JSON.stringify(JSON.parse(raw), null, 2); }
        catch { pre.textContent = raw; return; }
      } else {
        const grid = table(raw, type === "csv" ? "," : "\t");
        meta.textContent = grid.rows.length + " rows shown · up to 24 columns";
        pre.replaceWith(grid);
      }
    } else { pre.textContent = raw; return; }
    if (!line && /^(md|mdx|markdown|csv|tsv|json)$/.test(type)) {
      const formatted = body.firstChild, source = el("pre", raw);
      source.hidden = true;
      body.append(source);
      const toggle = window.fwThreadDocuments.miniButton("Raw");
      toggle.onclick = () => {
        formatted.hidden = !formatted.hidden;
        source.hidden = !formatted.hidden;
        toggle.textContent = source.hidden ? "Raw" : type.startsWith("m") ? "Rendered" : "Formatted";
      };
      tools.append(toggle);
    }
  }

  function download(url, name) {
    const link = el("a");
    link.download = name.replace(/[<>:"/\\|?*\x00-\x1f\u202a-\u202e\u2066-\u2069]/g, "_")
      .replace(/^\.+|[. ]+$/g, "").replace(/^(con|prn|aux|nul|com\d|lpt\d)(\.|$)/i, "_$&") || "download";
    link.href = url;
    document.body.append(link);
    try { link.click(); }
    finally { link.remove(); setTimeout(() => URL.revokeObjectURL(url), 60000); }
  }

  function bounded(ui, type, raw, line, truncated = false, name = "snippet." + type, expanded = false) {
    const limit = 128 * 1024;
    const bytes = new TextEncoder().encode(raw.slice(0, limit));
    const text = new TextDecoder().decode(bytes.subarray(0, limit), { stream: true });
    fill(ui, type, text, line);
    ui.card.open = expanded || text.split("\n").length <= 30;
    const mark = line && ui.body.querySelector("mark");
    if (mark) {
      const center = () => { if (ui.card.open) mark.scrollIntoView?.({ block: "center" }); };
      if (ui.card.open) center();
      else ui.card.addEventListener("toggle", center);
    }
    const { miniButton } = window.fwThreadDocuments;
    const copy = miniButton("Copy"), save = miniButton("Download");
    copy.onclick = async () => {
      try { await navigator.clipboard.writeText(text); copy.textContent = "Copied"; }
      catch { copy.textContent = "Retry copy"; }
    };
    save.onclick = () => download(URL.createObjectURL(new Blob([text], { type: "text/plain" })), name);
    ui.tools.append(copy, save);
    ui.status.textContent = truncated || text.length < raw.length ? "Preview truncated" : "";
  }

  function inline(parent, type, raw) {
    bounded(shell(parent, type, "Snippet"), type, raw);
  }

  function documentCard(parent, path, line, data, { label, expanded = false } = {}) {
    const name = path.split(/[\\/]/).pop(), type = name.split(".").pop().toLowerCase();
    const target = path + (line ? ":" + line : "");
    const title = label || name + (line ? ":" + line : "");
    if (!data && /^html?$/.test(type) && !line) {
      window.fwHtmlPreview.render(parent, { title, path });
      return;
    }
    const ui = shell(parent, type, title);
    ui.header.title = target;
    if (data) return bounded(ui, type, data.content, line, data.truncated, name, expanded);
    let loaded = false, pending;
    ui.card.addEventListener("toggle", async () => {
      if (!ui.card.open) { pending?.abort(); return; }
      if (loaded) return;
      const controller = pending = new AbortController();
      ui.status.textContent = "Loading\u2026";
      const observer = new MutationObserver(() => {
        if (!ui.card.isConnected) controller.abort();
      });
      observer.observe(document.body, { subtree: true, childList: true });
      try {
        const response = await window.fwThreadDocuments.fetchDocument(path, controller.signal);
        if (!response.ok) throw await refusal(response);
        const file = await response.json();
        if (controller.signal.aborted || !ui.card.open) return;
        if (!file.ok || file.binary || typeof file.content !== "string") throw Error();
        bounded(ui, type, file.content, line, file.truncated, name, true);
        loaded = true;
      } catch (error) {
        if (!controller.signal.aborted) ui.status.textContent = error.reason || "Document unavailable or blocked by file policy.";
      } finally {
        if (pending === controller) {
          pending = null;
          if (controller.signal.aborted) ui.status.textContent = "";
        }
        observer.disconnect();
      }
    });
  }
  function workspace(parent, { path, line }, label) {
    documentCard(parent, path, line, null, { label: label === path ? null : label });
  }
  function reason(data, status) {
    const messages = { __proto__: null,
      media_denied: "Access to this media was denied.",
      media_too_large: "This file exceeds the preview size limit.",
      unsupported_media_type: "This media format is unsupported.",
      viewport_height_unit: "Use a fixed pixel height or let the content set its height.",
      not_html_document: "Expected an HTML document beginning with <!doctype html> or <html>.",
      file_policy_blocked: "File access is blocked by policy.",
      416: "The requested byte range is unavailable."
    };
    const aliases = { __proto__: null, viewport_height_not_allowed: "viewport_height_unit",
      invalid_html_document: "not_html_document", payload_too_large: "media_too_large" };
    const code = data?.error?.code || data?.error || data?.code || data?.refusal_reason || data?.reason;
    return Object.assign(Error(), { reason: messages[aliases[code] || code] || messages[status] });
  }
  async function refusal(response) {
    return reason(await response.json().catch(() => null), response.status);
  }
  window.fwArtifacts = { reason, refusal, shell, inline, workspace, documentCard, download };
})();
