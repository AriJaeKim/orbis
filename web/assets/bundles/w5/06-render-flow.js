  function renderFlow(tile) {
    tile.body.replaceChildren();
    const list = el("ol", "fw5-pipeline");
    list.setAttribute("aria-label", "Delivery flow");
    [["Worktrees", fmt(model.worktrees, model.partialWorktrees ? "+" : "")], ["Open PRs", fmt(model.open)],
      ["Queued gates", fmt(model.queued)], ["Running gates", fmt(model.running)], ["Merged PRs", fmt(model.merged)]]
      .forEach(([n, v]) => { const li = el("li"); li.append(el("strong", "", n), el("span", "", v)); list.append(li); });
    tile.body.append(list);
  }
  function teardown(tile) {
    if (tile.raf) { cancelAnimationFrame(tile.raf); tile.raf = 0; }
    if (tile.pulse) { tile.pulse.destroy(); tile.pulse = null; }
    if (tile.pz) { tile.pz.destroy(); tile.pz = null; }
    if (tile.mo) { tile.mo.disconnect(); tile.mo = null; }
    if (tile.rag) { tile.rag.destroy(); tile.rag = null; }
    tile.graphState = null;
    tile.body.replaceChildren();
    tile.painted = null;
  }
  function paint(tile) {
    if (tile.mode === "pulse") {
      if (!tile.pulse) { tile.body.replaceChildren(); const host = el("div", "fw5-tile-pulse"); tile.body.append(host); tile.pulse = PRO.mountAbstractPulse(host, telemetry); }
      return;
    }
    if (tile.mode === "rag") {
      const rag = model ? model.rag : null;
      if (!tile.rag) { tile.body.replaceChildren(); const host = el("div", "fw5-tile-rag"); tile.body.append(host); tile.rag = (window.FW_RAG_VISUAL ? window.FW_RAG_VISUAL.mount :
        PRO.mountRagDirectory)(host, rag); }
      else tile.rag.update(rag);
      return;
    }
    if (!model) { tile.body.replaceChildren(el("p", "fw5-wait", "Waiting for snapshot…")); return; }
    if (tile.mode === "graph") {
      // Never yank the canvas out from under an active hover, focus or drag.
      if (tile.painted && (tile.hovered || tile.body.contains(document.activeElement))) return;
      tile.painted = model;
      renderGraph(tile);
    } else if (tile.mode === "charts") renderCharts(tile);
    else renderFlow(tile);
  }
  function syncDupButtons() {
    const full = tiles.length + 1 >= CFG5.limit;
    if (primary.dup) { primary.dup.disabled = full; primary.dup.title = full ? "Maximum of " + CFG5.limit + " Visualizers open" :
      "Open another independent Visualizer tile (up to " + CFG5.limit + ")"; }
    tiles.forEach((t) => { t.dup.disabled = full; });
    if (grid) grid.hidden = tiles.length === 0;
  }
  function nextMode() {
    const w = W3();
    const used = new Set(tiles.map((t) => t.mode).concat(w ? [w.state().viz] : []));
    return CFG5.preferred.find((m) => !used.has(m)) || CFG5.preferred[tiles.length % CFG5.preferred.length];
  }
  function ensureGrid() {
    if (grid) return grid;
    const shell = $("orbStageShell");
    if (!shell || !shell.parentElement) return null;
    grid = el("div", "fw5-dup-grid");
    grid.id = "fw5VizDupGrid";
    grid.dataset.minId = "wave5-visualizer-tiles";
    grid.setAttribute("aria-label", "Duplicated Visualizers");
    grid.hidden = true;
    shell.after(grid);
    return grid;
  }
  function moveTile(tile, target) {
    const from = tiles.indexOf(tile);
    if (from < 0 || target < 0 || target >= tiles.length || from === target) return;
    const anchor = tiles[target].card;
    if (from < target) anchor.after(tile.card); else anchor.before(tile.card);
    tiles.splice(from, 1);
    tiles.splice(target, 0, tile);
    relabel();
    writeStore();
  }
  function relabel() { tiles.forEach((t, i) => { t.caption.textContent = "Visualizer " + (i + 2); }); }
  function addTile(mode, persist) {
    if (tiles.length + 1 >= CFG5.limit || !ensureGrid()) return null;
    if (!MODE_IDS.has(mode)) mode = "graph";
    const card = el("section", "fw5-tile");
    card.setAttribute("aria-label", "Visualizer tile");
    const header = el("header", "fw5-tile-head");
    const isFullEdit = () => !!(document.body && document.body.classList.contains("fw-full-edit"));
    const handle = el("button", "fw5-tile-handle", "⠿");
    handle.type = "button";
    handle.draggable = isFullEdit();
    handle.title = "Drag to move this Visualizer, or use the arrow keys";
    handle.setAttribute("aria-label", "Move Visualizer");
    const caption = el("strong", "fw5-tile-title", "Visualizer");
    const select = el("select", "orb-bar-select fw5-viz-select");
    select.setAttribute("aria-label", "Visualizer mode");
    CFG5.modes.forEach(([id, label]) => { const o = el("option", "", label); o.value = id; select.append(o); });
    select.value = mode;
    const dup = el("button", "fw5-dup-btn", "+ Duplicate");
    dup.type = "button";
    const remove = el("button", "fw5-remove-btn", "× Remove");
    remove.type = "button";
    const body = el("div", "fw5-tile-body");
    header.append(handle, caption, select, dup, remove);
    card.append(header, body);
    const tile = { card, body, mode, select, dup, caption, pz: null, pulse: null, rag: null, mo: null, painted: null, hovered: false };
    body.addEventListener("pointerenter", () => { tile.hovered = true; });
    body.addEventListener("pointerleave", () => { tile.hovered = false; if (tile.mode === "graph" && tile.painted !== model) paint(tile); });
    select.addEventListener("change", () => { if (!MODE_IDS.has(select.value)) return; teardown(tile); tile.mode = select.value; paint(tile); writeStore(); });
    dup.addEventListener("click", () => { const t = addTile(tile.mode === "pulse" ? nextMode() : tile.mode, true); if (t) t.select.focus(); });
    remove.addEventListener("click", () => {
      const i = tiles.indexOf(tile);
      teardown(tile);
      tiles.splice(i, 1);
      card.remove();
      relabel();
      syncDupButtons();
      writeStore();
      const next = tiles[Math.min(i, tiles.length - 1)];
      (next ? next.select : primary.select || document.body).focus();
    });
    handle.addEventListener("keydown", (ev) => {
      if (!isFullEdit()) return;
      const off = { ArrowLeft: -1, ArrowUp: -1, ArrowRight: 1, ArrowDown: 1 }[ev.key];
      if (!off) return;
      ev.preventDefault();
      moveTile(tile, tiles.indexOf(tile) + off);
      handle.focus();
    });
    handle.addEventListener("dragstart", (ev) => {
      if (!isFullEdit()) { ev.preventDefault(); dragging = null; return; }
      dragging = tile; ev.dataTransfer.setData("text/plain", "Visualizer"); ev.dataTransfer.effectAllowed = "move";
    });
    handle.addEventListener("dragend", () => { dragging = null; });
    card.addEventListener("dragover", (ev) => { if (isFullEdit() && dragging && dragging !== tile) ev.preventDefault(); });
    card.addEventListener("drop", (ev) => { if (!isFullEdit() || !dragging) { dragging = null; return; } ev.preventDefault(); moveTile(dragging, tiles.indexOf(tile)); dragging = null; });
    tiles.push(tile);
    grid.append(card);
    relabel();
    syncDupButtons();
    paint(tile);
    if (persist) writeStore();
    return tile;
  }

  /* ── Live feed from the W3 suite ── */
  function onLive(d) {
    if (!d || typeof d !== "object") return;
    model = derive(d);
    history.push(model);
    if (history.length > CFG5.historyMax) history.shift();
    tiles.forEach((t) => safe(() => paint(t), "tile paint"));
    const w = W3();
    if (w && w.state().viz === "rag") syncPrimaryRag();
  }

  let booted = false;
  function boot() {
    if (booted) return;
    if (!initHeader()) return;
    booted = true;
    safe(initPrimaryGraph, "pan/zoom");
    const w = W3();
    const saved = readStore();
    if (saved.primary && saved.primary !== w.state().viz && PRIMARY_MODE_IDS.has(saved.primary)) {
      safe(() => w.setViz(saved.primary, false), "restore mode");
    } else if (!PRIMARY_MODE_IDS.has(w.state().viz)) {
      safe(() => w.setViz("3d", true), "fallback mode");
    }
    const d = snapshot();
    if (d) onLive(d);
    saved.duplicates.forEach((m) => addTile(m, false));
    syncDupButtons();
    onMode(w.state().viz);
  }
  window.fwW5 = {
    on(kind, value) {
      if (kind === "mode") safe(() => { if (booted) onMode(value); }, "mode");
      else if (kind === "live") safe(() => { if (booted) initPrimaryGraph(); onLive(value); }, "live");
    },
    tiles: () => tiles.map((t) => t.mode),
    addTile: (mode) => addTile(mode || nextMode(), true),
    primaryPanZoom: () => primary.pz,
    telemetry
  };
  CFG5.bootRetriesMs.forEach((ms) => setTimeout(() => safe(boot, "boot"), ms));
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", () => safe(boot, "boot"));
})();
