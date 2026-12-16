// Shared GFM markdown table and safe local/env path chip helpers for fwRenderRichText.
(function (root) {
  "use strict";

  const LOCAL_PATH_RE = /^(?:file:\/\/\/|[A-Za-z]:[\\/]|%[A-Za-z_][A-Za-z0-9_]*%[\\/]|~[\\/]|\$HOME[\\/]|\.{1,2}[\\/]|\/(?!\/))[^)\n]+$/;
  const UNSAFE_SCHEME_RE = /^\s*(?:javascript|vbscript|data):/i;
  const SEP_CELL_RE = /^:?-{3,}:?$/;
  const MAX_TABLE_COLUMNS = 32;
  const MAX_TABLE_CELLS = 2000;

  function splitTableRow(line) {
    const raw = String(line || "").trim();
    if (!raw.includes("|")) return [];
    let body = raw;
    if (body.startsWith("|")) body = body.slice(1);
    if (body.endsWith("|") && !body.endsWith("\\|")) body = body.slice(0, -1);
    const cells = [];
    let current = "";
    for (let i = 0; i < body.length; i++) {
      if (body[i] === "\\" && body[i + 1] === "|") {
        current += "|";
        i++;
      } else if (body[i] === "|") {
        cells.push(current.trim());
        current = "";
      } else {
        current += body[i];
      }
    }
    cells.push(current.trim());
    return cells;
  }

  function parseTableAlignments(sepCells) {
    return sepCells.map((cell) => {
      const left = cell.startsWith(":");
      const right = cell.endsWith(":");
      if (left && right) return "center";
      if (right) return "right";
      if (left) return "left";
      return "";
    });
  }

  function isTableStart(lines, index) {
    if (!Array.isArray(lines) || index + 1 >= lines.length) return false;
    const headerLine = String(lines[index] || "");
    const sepLine = String(lines[index + 1] || "");
    if (!headerLine.includes("|") || !sepLine.includes("|")) return false;
    const headerCells = splitTableRow(headerLine);
    const sepCells = splitTableRow(sepLine);
    if (
      headerCells.length < 1 ||
      headerCells.length > MAX_TABLE_COLUMNS ||
      sepCells.length !== headerCells.length
    ) {
      return false;
    }
    return sepCells.every((c) => SEP_CELL_RE.test(c));
  }

  function renderMarkdownTable(lines, startIndex, doc, appendInline) {
    const headerCells = splitTableRow(lines[startIndex]);
    const sepCells = splitTableRow(lines[startIndex + 1]);
    const alignments = parseTableAlignments(sepCells);
    const colCount = headerCells.length;

    if (colCount === 0 || colCount > MAX_TABLE_COLUMNS) {
      let i = startIndex + 2;
      const rawLines = [String(lines[startIndex] || ""), String(lines[startIndex + 1] || "")];
      while (i < lines.length) {
        const rowLine = String(lines[i] || "");
        const trimmed = rowLine.trim();
        if (!trimmed || trimmed.startsWith("```") || !rowLine.includes("|")) break;
        rawLines.push(rowLine);
        i++;
      }
      const fallback = doc.createElement("pre");
      fallback.className = "fw-md-table-fallback";
      fallback.textContent = rawLines.join("\n");
      return { element: fallback, nextIndex: i };
    }

    const wrap = doc.createElement("div");
    wrap.className = "fw-md-table-wrap";
    const table = doc.createElement("table");
    table.className = "fw-md-table";

    const thead = doc.createElement("thead");
    const headTr = doc.createElement("tr");
    for (let c = 0; c < colCount; c++) {
      const th = doc.createElement("th");
      if (alignments[c]) th.style.textAlign = alignments[c];
      appendInline(th, headerCells[c]);
      headTr.appendChild(th);
    }
    thead.appendChild(headTr);
    table.appendChild(thead);

    const tbody = doc.createElement("tbody");
    let renderedCells = colCount;
    let skippedRows = 0;
    let i = startIndex + 2;
    while (i < lines.length) {
      const rowLine = String(lines[i] || "");
      const trimmed = rowLine.trim();
      if (!trimmed || trimmed.startsWith("```") || !rowLine.includes("|")) break;
      const rowCells = splitTableRow(rowLine);
      if (rowCells.length === 0) break;
      if (renderedCells + colCount > MAX_TABLE_CELLS) {
        skippedRows++;
        i++;
        continue;
      }
      const tr = doc.createElement("tr");
      for (let c = 0; c < colCount; c++) {
        const td = doc.createElement("td");
        if (alignments[c]) td.style.textAlign = alignments[c];
        appendInline(td, rowCells[c] !== undefined ? rowCells[c] : "");
        tr.appendChild(td);
      }
      renderedCells += colCount;
      tbody.appendChild(tr);
      i++;
    }
    if (tbody.childNodes && tbody.childNodes.length > 0) {
      table.appendChild(tbody);
    }
    wrap.appendChild(table);
    if (skippedRows > 0) {
      const note = doc.createElement("div");
      note.className = "fw-md-table-truncated";
      note.textContent = `Table truncated (${skippedRows} more row${skippedRows === 1 ? "" : "s"} omitted; max ${MAX_TABLE_CELLS} cells)`;
      wrap.appendChild(note);
    }
    return { element: wrap, nextIndex: i };
  }

  function isSafeLocalPath(href) {
    const s = String(href || "");
    if (!s || UNSAFE_SCHEME_RE.test(s)) return false;
    return LOCAL_PATH_RE.test(s);
  }

  function createPathChipEl(doc, label, href) {
    const chip = doc.createElement("span");
    chip.className = "fw-md-path-chip";
    chip.textContent = String(label || "");
    if (isSafeLocalPath(href)) {
      chip.title = String(href);
    }
    return chip;
  }

  const api = {
    LOCAL_PATH_LINK_SOURCE:
      /(?:file:\/\/\/|[A-Za-z]:[\\/]|%[A-Za-z_][A-Za-z0-9_]*%[\\/]|~[\\/]|\$HOME[\\/]|\.{1,2}[\\/]|\/(?!\/))[^)\n]+/.source,
    MAX_TABLE_COLUMNS,
    MAX_TABLE_CELLS,
    splitTableRow,
    parseTableAlignments,
    isTableStart,
    renderMarkdownTable,
    isSafeLocalPath,
    createPathChipEl,
  };

  root.fwRichMarkdown = api;
  if (typeof module !== "undefined" && module.exports) {
    module.exports = api;
  }
})(typeof globalThis !== "undefined" ? globalThis : window);
