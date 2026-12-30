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
    return { card, tools, meta, body, status };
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
    card.open = !!line || lines.length <= 30;
    const pre = el("pre");
    body.replaceChildren(pre);
    if (line) {
      if (line > lines.length) pre.textContent = "Line outside preview\n" + raw;
      else {
        const mark = el("mark", lines[line - 1] || " ");
        pre.append(lines.slice(0, line - 1).join("\n") + (line > 1 ? "\n" : ""),
          mark, "\n" + lines.slice(line).join("\n"));
        mark.scrollIntoView?.({ block: "nearest" });
      }
    } else if (/^(diff|patch)$/.test(type)) {
      for (const text of lines) {
        const style = text.startsWith("@@") ? "hunk" : text.startsWith("+") ? "add" :
          text.startsWith("-") ? "remove" : "";
        pre.append(el("span", text + "\n", style));
      }
    } else if (/^(md|mdx|markdown)$/.test(type) && window.fwRichMarkdown) {
      // Keep workspace prose inert. Do not recursively fetch links or run preview fences.
      body.replaceChildren();
      const md = window.fwRichMarkdown;
      for (let i = 0; i < lines.length;) {
        if (md.isTableStart(lines, i)) {
          const table = md.renderMarkdownTable(lines, i, document, (node, text) => { node.textContent = text; });
          body.append(table.element);
          i = table.nextIndex;
        } else {
          const text = lines[i++], heading = /^(#{1,6})\s+(.+)/.exec(text);
          body.append(heading ? el("h" + heading[1].length, heading[2]) : el("div", text));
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
      const formatted = body.firstChild, source = el("pre", raw);
      source.hidden = true;
      body.append(source);
      const toggle = window.fwThreadDocuments.miniButton("Raw");
      toggle.onclick = () => {
        formatted.hidden = !formatted.hidden;
        source.hidden = !formatted.hidden;
        toggle.textContent = source.hidden ? "Raw" : "Formatted";
      };
      tools.append(toggle);
    } else pre.textContent = raw;
  }

  function bounded(ui, type, raw, line, truncated = false) {
    const limit = 128 * 1024;
    const bytes = new TextEncoder().encode(raw.slice(0, limit));
    const text = new TextDecoder().decode(bytes.subarray(0, limit), { stream: true });
    fill(ui, type, text, line);
    ui.status.textContent = truncated || text.length < raw.length ? "Preview truncated" : "";
  }

  function inline(parent, type, raw) {
    bounded(shell(parent, type, "Snippet"), type, raw);
  }

  async function workspace(parent, { path, line }) {
    const name = path.split(/[\\/]/).pop();
    const type = name.split(".").pop().toLowerCase();
    if (/^html?$/.test(type) && !line) {
      window.fwHtmlPreview.render(parent, { title: name, path });
      return;
    }
    const ui = shell(parent, type, name + (line ? ":" + line : ""));
    const controller = new AbortController();
    ui.status.textContent = "Loading…";
    const observer = new MutationObserver(() => {
      if (!parent.isConnected) { controller.abort(); observer.disconnect(); }
    });
    observer.observe(document.body, { subtree: true, childList: true });
    try {
      const response = await window.fwFetchWorkspaceFile(path, null, controller.signal);
      const data = await response.json();
      if (controller.signal.aborted) return;
      if (!response.ok || !data.ok || data.binary || typeof data.content !== "string") throw Error();
      bounded(ui, type, data.content, line, data.truncated);
    } catch { ui.status.textContent = "Document unavailable or blocked by file policy."; }
    finally { observer.disconnect(); }
  }
  window.fwArtifacts = { shell, inline, workspace };
})();
