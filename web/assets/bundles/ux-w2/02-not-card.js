  const NOT_CARD = "script, style, template, span, .fwx-grid-bar, .fwx-apply-bar, .fwx-subtabs, .fleet-head-row, .sub-tabs, .safety-pro-head, " +
    ".fleet-subpanel, .pipeline-head, #fwxProvShell, .fw-grid-drop-preview";
  const IGNORE = "button, input, select, textarea, a, label, summary, canvas, svg, [role='switch'], [role='button'], [role='radio'], [role='tab'], " +
    "[contenteditable], .fwx-grid-bar, .orb-stage-canvas-wrap, .fwx-viz-mount, .fwx-viz-modes, .fw-grid-drag-handle, .fw-resize-edge";
  const defaultOrder = new Map();
  const gridSection = new Map();
  let resetDesktopSections = null;
  function containers() {
    const out = [];
    SECTIONS.forEach((s) => s.grids.forEach((sel) => document.querySelectorAll(sel).forEach((el) => {
      if (out.includes(el)) return;
      out.push(el);
      if (!gridSection.has(el)) gridSection.set(el, s.key);
    })));
    return out;
  }
  function sectionContainers(key) { return containers().filter((c) => gridSection.get(c) === key); }
  function isCard(el) { return !!(el && el.nodeType === 1 && !el.matches(NOT_CARD)); }
  function cardsOf(container) { return Array.from(container.children).filter(isCard); }
  function stampIds() {
    containers();
    SECTIONS.forEach((s) => sectionContainers(s.key).forEach((c, gi) => {
      if (!defaultOrder.has(c)) defaultOrder.set(c, cardsOf(c));
      cardsOf(c).forEach((el, i) => {
        if (!el.dataset.fwxCid) el.dataset.fwxCid = s.key + "-g" + gi + "-" + i;
      });
    }));
  }
  function cardId(el) {
    const raw = el.getAttribute("data-min-id") ||
      (el.getAttribute("data-overview-block") ? "ov-" + el.getAttribute("data-overview-block") : "") ||
      el.id || el.dataset.fwxCid || "";
    const id = raw.replace(/[^A-Za-z0-9_-]/g, "-").replace(/^[^A-Za-z0-9]+/, "").slice(0, 40);
    return SAFE_ID.test(id) ? id : null;
  }
  function placeCards(container, ordered) {
    const current = cardsOf(container);
    if (ordered.length !== current.length || ordered.every((el, i) => el === current[i])) return;
    const marks = current.map((el) => { const m = document.createComment("fwx"); el.before(m); return m; });
    ordered.forEach((el, i) => marks[i].replaceWith(el));
  }
  // Layout ids are unique across every container: a repeated card id gets a container suffix.
  function keyedContainers(onlyKey) {
    const seen = new Set();
    const out = [];
    containers().forEach((c, ci) => {
      const items = cardsOf(c).map((el) => {
        let id = cardId(el);
        if (id && seen.has(id)) { const sfx = "-c" + ci; id = id.slice(0, 40 - sfx.length) + sfx; }
        if (id && SAFE_ID.test(id) && !seen.has(id)) seen.add(id); else id = null;
        return { el, id };
      });
      if (!onlyKey || gridSection.get(c) === onlyKey) out.push({ c, items });
    });
    return out;
  }
  function applyLayout(ids, onlyKey) {
    if (!Array.isArray(ids) || !ids.length) return;
    const rank = new Map(ids.map((id, i) => [id, i]));
    keyedContainers(onlyKey).forEach(({ c, items }) => {
      const known = items.filter((it) => rank.has(it.id)).sort((a, b) => rank.get(a.id) - rank.get(b.id));
      let k = 0;
      placeCards(c, items.map((it) => (rank.has(it.id) ? known[k++].el : it.el)));
    });
  }
  function sectionLayout(key) {
    const ids = [];
    keyedContainers(key).forEach(({ items }) => items.forEach((it) => { if (it.id) ids.push(it.id); }));
    return ids;
  }
  function readLayouts() {
    const map = store.get(LAYOUTS_KEY);
    if (map && typeof map === "object" && !Array.isArray(map)) return map;
    const legacy = store.get(CFG.layoutKey);
    return Array.isArray(legacy) && legacy.length ? { overview: legacy } : {};
  }
  // grid_layout on the server is one flat list (max CFG.gridMax): the section just changed first, then the rest.
  function flatten(map, firstKey) {
    const order = [firstKey].concat(SECTIONS.map((s) => s.key)).filter((k, i, a) => k && a.indexOf(k) === i);
    const out = [];
    order.forEach((k) => (Array.isArray(map[k]) ? map[k] : []).forEach((id) => {
      if (typeof id === "string" && SAFE_ID.test(id) && !out.includes(id)) out.push(id);
    }));
    return out.slice(0, CFG.gridMax);
  }
  function currentLayout() { return flatten(readLayouts(), "overview"); }
  async function saveLayout(key) {
    const map = readLayouts();
    map[key] = sectionLayout(key);
    store.set(LAYOUTS_KEY, map);
    store.del(CFG.layoutKey);
    return post({ grid_layout: flatten(map, key) });
  }
  function resetSection(key, quiet) {
    const targets = key === "all" ? SECTIONS.map((s) => s.key) : (SECTION_ALIASES[key] || [key]);
    const map = readLayouts();
    targets.forEach((tk) => {
      sectionContainers(tk).forEach((c) => {
        const orig = defaultOrder.get(c);
        if (!orig) return;
        const cards = cardsOf(c);
        const known = orig.filter((el) => el.parentElement === c);
        let k = 0;
        placeCards(c, cards.map((el) => (known.includes(el) ? known[k++] : el)));
      });
      delete map[tk];
    });
    if (typeof resetDesktopSections === "function") resetDesktopSections(targets, key === "all");
    store.set(LAYOUTS_KEY, map);
    store.del(CFG.layoutKey);
    post({ grid_layout: flatten(map, null) });
    if (!quiet) toast("Layout reset");
  }
  function resetLayout() {
    resetSection("all", true);
    store.del(LAYOUTS_KEY);
    store.del(CFG.layoutKey);
    post({ grid_layout: [] });
    toast("Layout reset");
  }
  function addBars() {
    const HINT_KEY = "fw.gridHintDismissed";
    let hintDismissed = false;
    try { hintDismissed = localStorage.getItem(HINT_KEY) === "1"; } catch (_) {}
    SECTIONS.forEach((s) => {
      const root = document.querySelector(s.root);
      if (!root) return;
      if (!root.querySelector(":scope > .fwx-grid-bar")) {
        const bar = document.createElement("div");
        bar.className = "fwx-grid-bar" + (hintDismissed ? " is-dismissed" : "");
        bar.dataset.fwxSection = s.key;
        if (s.key === "overview") bar.id = "fwxGridBar";
        bar.innerHTML = '<span class="fwx-grid-hint">Hold any card to rearrange</span><button class="fwx-grid-hint-close" type="button" ' +
          'aria-label="Dismiss rearrange hint" title="Dismiss">&times;</button>';
        root.insertBefore(bar, root.firstChild);
        bar.querySelector(".fwx-grid-hint-close").addEventListener("click", () => {
          try { localStorage.setItem(HINT_KEY, "1"); } catch (_) {}
          document.querySelectorAll(".fwx-grid-bar").forEach((el) => el.classList.add("is-dismissed"));
        });
      }
      if (!root.querySelector(":scope > .fwx-reset-foot")) {
        const foot = document.createElement("div");
        foot.className = "fwx-reset-foot";
        foot.innerHTML = '<button class="keycap-btn" type="button" data-fwx-reset="' + s.key + '"' +
          (s.key === "overview" ? ' id="fwxGridReset"' : "") + ">Reset Layout</button>";
        root.appendChild(foot);
        foot.querySelector("[data-fwx-reset]").addEventListener("click", () => resetSection(s.key));
      }
    });
    window.__fwResetSection = resetSection;
    window.__fwResetSectionKeys = SECTIONS.map((s) => s.key);
  }
  const sizeKey = "fw.desktopGrid.v1";
  const desktop = matchMedia("(min-width:1024px)");
  const sizes = store.get(sizeKey) || {};
  const innerOrders = store.get(sizeKey + ".order") || {};
  const detachedItems = store.get(sizeKey + ".detached") || {};
  const originalInner = new Map();
  const innerGroupsByKey = new Map();
  const innerItemRegistry = new Map();
  let fullEdit = false;
  let cancelResize = null;
  let cancelDrag2d = null;
  let activeInnerDragToken = null;
  const GRID_COLS = 24;
  const GRID_ROW_H = 16;
  const INNER_DETACH_DEFAULT_COLS = 8;
  const INNER_DETACH_DEFAULT_ROWS = 6;
  const DETACH_CARD_PREFIX = "detached::";
  const INNER_NON_ITEM = ".fw-size-tools,.fw-size-readout,.fw-resize-edge,.fw-grid-drag-handle,.fw-grid-drop-preview,.fw-detach-return-btn," +
    "[data-size-card],.fw-size-grid,.panel-head,.orb-panel-head,.kpi-box-head,.simple-status-eyebrow,.fw-proj-header,.orb-stage-header-bar,.fleet-head-row,.fw-declutter-summary,script,style,summary";
  const HEADER_DRAG_SEL =
    ".panel-head, .orb-panel-head, .orb-bezel-top, .orb-bezel, .orbit-prompter-top, .fw-declutter-summary, .kpi-box-head, .fleet-delegate-strip, " +
      ".fw-proj-header, .orb-stage-header-bar, .simple-status-eyebrow, .simple-rocker-card, .orb-kpi-grid";
  const HEADER_INTERACTIVE_SEL =
    "button, a, input, select, textarea, label, [role='switch'], [role='button'], [role='tab'], .fw-resize-edge, .fw-min-btn, .orb-power-toggle, " +
      ".fw-quickjump-dismiss-btn, .fw-help-btn, .mini-btn, .keycap-btn, .orb-bar-btn, .orb-guide-btn, .orb-density-pill, .orb-bar-select";
  function clampInt(v, min, max) { return Math.max(min, Math.min(max, Math.round(v))); }
  function getGridGaps(c) {
    const cs = getComputedStyle(c);
    const cg = parseFloat(cs.columnGap);
    const rg = parseFloat(cs.rowGap);
    const isOrbConsole = c.classList && c.classList.contains("orb-console");
    return {
      colGap: Number.isFinite(cg) ? cg : (isOrbConsole ? 4 : 8),
      rowGap: Number.isFinite(rg) ? rg : (isOrbConsole ? 10 : 8)
    };
  }
  function getGridMetrics(c) {
    const box = c.getBoundingClientRect();
    const scale = box.width / Math.max(1, c.offsetWidth || box.width);
    const { colGap, rowGap } = getGridGaps(c);
    const colPitch = Math.max(4, (box.width + colGap * scale) / GRID_COLS);
    const rowPitch = Math.max(8, (GRID_ROW_H + rowGap) * scale);
    return { box, scale, colGap, rowGap, colPitch, rowPitch };
  }
  function cardMinCols(el) { return el.matches(".list-row") ? 4 : 3; }
  function readCardRect(el) {
    const w = clampInt(Number(el.style.getPropertyValue("--fw-columns")) || 24, cardMinCols(el), GRID_COLS);
    const col = clampInt(Number(el.style.getPropertyValue("--fw-col")) || 1, 1, GRID_COLS + 1 - w);
    const h = Math.max(1, Math.round(Number(el.style.getPropertyValue("--fw-rows")) || 3));
    const row = Math.max(1, Math.round(Number(el.style.getPropertyValue("--fw-row")) || 1));
    return { col, row, w, h, customH: el.dataset.fwCustomH === "1" };
  }
  function writeCardRect(el, rect, save) {
    // Keep headings in collision calculations, but ignore saved card sizes.
    const heading = el.classList.contains("fw-settings-tier-head");
    if (heading) rect = { row: rect.row, col: 1, w: GRID_COLS, h: 1 };
    const minCols = cardMinCols(el);
    const w = clampInt(rect.w, minCols, GRID_COLS);
    const col = clampInt(rect.col || 1, 1, GRID_COLS + 1 - w);
    const h = Math.max(heading || el.hasAttribute("data-fw-collapsed") ? 1 : 3, Math.round(rect.h || 3));
    const row = Math.max(1, Math.round(rect.row || 1));
    el.style.setProperty("--fw-col", String(col));
    el.style.setProperty("--fw-row", String(row));
    el.style.setProperty("--fw-columns", String(w));
    el.style.setProperty("--fw-rows", String(h));
    if (rect.customH) el.dataset.fwCustomH = "1";
    else delete el.dataset.fwCustomH;
    const label = "C" + col + " R" + row + " · " + w + "×" + h;
    el.dataset.fwSizeLabel = label;
    const badge = el.querySelector(":scope > .fw-size-readout");
    if (badge) badge.textContent = label;
    if (save && !heading && el.dataset.sizeCard) {
      sizes[el.dataset.sizeCard] = { col, row, w, h, customH: !!rect.customH };
    }
    return { col, row, w, h, customH: !!rect.customH };
  }
  function rectsOverlap(a, b) {
    return a.col < b.col + b.w && a.col + a.w > b.col && a.row < b.row + b.h && a.row + a.h > b.row;
  }
  function resolveCollisions(c, pinnedEl, save) {
    const cards = Array.from(c.children).filter(
      (el) => el.hasAttribute("data-size-card") && el.offsetParent !== null && getComputedStyle(el).display !== "none"
    );
    if (!cards.length) return;
    const entries = cards.map((el, idx) => ({ el, idx, rect: readCardRect(el) }));
    const placed = [];
    if (pinnedEl) {
      const pEntry = entries.find((e) => e.el === pinnedEl);
      if (pEntry) placed.push(pEntry);
    }
    const others = entries
      .filter((e) => e.el !== pinnedEl)
      .sort((a, b) => (a.rect.row - b.rect.row) || (a.rect.col - b.rect.col) || (a.idx - b.idx));
    others.forEach((item) => {
      let moved = true;
      while (moved) {
        moved = false;
        for (let i = 0; i < placed.length; i++) {
          if (rectsOverlap(item.rect, placed[i].rect)) {
            item.rect.row = placed[i].rect.row + placed[i].rect.h;
            moved = true;
          }
        }
      }
      placed.push(item);
    });
    placed.forEach((item) => writeCardRect(item.el, item.rect, save));
    if (save) store.set(sizeKey, sizes);
  }
  function gridContainerKey(c) {
    if (!c) return "";
    if (c.id) return "#" + c.id;
    const sec = c.closest("[data-tab-panel], section[id]");
    const secId = sec && sec.id ? sec.id : "root";
    const all = Array.from(document.querySelectorAll(".fw-size-grid"));
    const idx = all.indexOf(c);
    return secId + "::grid" + (idx >= 0 ? idx : 0);
  }
  function findGridByKey(gridKey) {
    if (!gridKey) return null;
    if (gridKey.startsWith("#")) return document.getElementById(gridKey.slice(1));
    const all = Array.from(document.querySelectorAll(".fw-size-grid"));
    return all.find((c) => gridContainerKey(c) === gridKey) || null;
  }
  function clearInnerDropHighlights() {
    document.querySelectorAll(".fw-inner-drop-over").forEach((x) => x.classList.remove("fw-inner-drop-over"));
    document.querySelectorAll(".fw-group-drop-over").forEach((x) => x.classList.remove("fw-group-drop-over"));
    document.querySelectorAll(".fw-grid-extract-over").forEach((x) => x.classList.remove("fw-grid-extract-over"));
  }
  function saveGroupOrder(ownerEl, groupKey) {
    const tokens = Array.from(ownerEl.children)
      .filter((k) => k.dataset && k.dataset.fwInnerToken)
      .map((k) => k.dataset.fwInnerToken);
    innerOrders[groupKey] = tokens;
    store.set(sizeKey + ".order", innerOrders);
  }
  function stripDetachedCardChrome(el) {
    if (!el) return;
    const cardId = el.dataset.sizeCard;
    if (cardId && cardId.startsWith(DETACH_CARD_PREFIX)) {
      delete sizes[cardId];
      store.set(sizeKey, sizes);
    }
    el.querySelectorAll(":scope > .fw-size-readout, :scope > .fw-resize-edge, :scope > .fw-grid-drag-handle, :scope > .fw-detach-return-btn").forEach((n) => n.remove());
    el.classList.remove("fw-detached-card", "is-resizing", "is-grid-dragging");
    delete el.dataset.sizeCard;
    delete el.dataset.fwCustomH;
    delete el.dataset.fwSizeLabel;
    el.style.removeProperty("--fw-col");
    el.style.removeProperty("--fw-row");
    el.style.removeProperty("--fw-columns");
    el.style.removeProperty("--fw-rows");
  }
  function returnDetachedItemToOrigin(token, save) {
    const rec = innerItemRegistry.get(token);
    if (!rec || !rec.el) return;
    const originGroup = innerGroupsByKey.get(rec.originKey);
    if (!originGroup || !originGroup.ownerEl || !originGroup.ownerEl.isConnected) return;
    const prevParent = rec.el.parentElement;
    stripDetachedCardChrome(rec.el);
    rec.el.dataset.fwInnerItem = rec.originKey;
    rec.el.draggable = fullEdit;
    const anchor = originGroup.anchor && originGroup.anchor.parentElement === originGroup.ownerEl ? originGroup.anchor : null;
    if (anchor) originGroup.ownerEl.insertBefore(rec.el, anchor);
    else originGroup.ownerEl.appendChild(rec.el);
    if (save) {
      delete detachedItems[token];
      store.set(sizeKey + ".detached", detachedItems);
      saveGroupOrder(originGroup.ownerEl, rec.originKey);
      if (prevParent && prevParent.classList && prevParent.classList.contains("fw-size-grid")) {
        resolveCollisions(prevParent, null, true);
      }
      toast("Element returned to original container");
    }
  }
  function attachDetachedCardChrome(el, gridEl, token, initRect) {
    const cardId = DETACH_CARD_PREFIX + token;
    el.classList.add("fw-detached-card");
    el.dataset.sizeCard = cardId;
    el.dataset.fwInnerItem = "__detached__";
    const saved = sizes[cardId];
    const rect = {
      col: (saved && Number.isFinite(Number(saved.col))) ? Number(saved.col) : initRect.col,
      row: (saved && Number.isFinite(Number(saved.row))) ? Number(saved.row) : initRect.row,
      w: (saved && Number.isFinite(Number(saved.w))) ? Number(saved.w) : initRect.w,
      h: (saved && Number.isFinite(Number(saved.h))) ? Number(saved.h) : initRect.h,
      customH: Boolean(saved ? saved.customH : initRect.customH)
    };
    const badge = document.createElement("span");
    badge.className = "fw-size-readout";
    badge.setAttribute("aria-hidden", "true");
    el.append(badge);
    writeCardRect(el, rect, false);

    const retBtn = document.createElement("button");
    retBtn.type = "button";
    retBtn.className = "fw-detach-return-btn";
    retBtn.textContent = "↩ Return";
    retBtn.title = "Return this element to its original container";
    retBtn.addEventListener("pointerdown", (ev) => ev.stopPropagation());
    retBtn.addEventListener("click", (ev) => {
      ev.stopPropagation();
      returnDetachedItemToOrigin(token, true);
    });
    el.append(retBtn);

    const dragHandle = document.createElement("button");
    dragHandle.type = "button";
    dragHandle.className = "fw-grid-drag-handle";
    dragHandle.setAttribute("aria-label", "Drag detached element on 2D grid");
    dragHandle.title = "Drag to move element anywhere on the 2D grid";
    dragHandle.innerHTML = '<svg width="14" height="8" viewBox="0 0 14 8" fill="currentColor" aria-hidden="true"><circle cx="2" cy="2" r="1.15"/>' +
      '<circle cx="7" cy="2" r="1.15"/><circle cx="12" cy="2" r="1.15"/><circle cx="2" cy="6" r="1.15"/><circle cx="7" cy="6" r="1.15"/><circle cx="12" cy="6" r="1.15"/></svg>';
    dragHandle.addEventListener("pointerdown", (ev) => {
      if (!fullEdit) return;
      ev.stopPropagation();
      startCardDrag2d(ev, el, gridEl);
    });
    el.append(dragHandle);

    const minRows = 3;
    const minCols = cardMinCols(el);
    for (const [axis, label] of [["x", "Resize width"], ["y", "Resize height"], ["xy", "Drag corner to resize card"]]) {
      const edge = document.createElement("button");
      edge.className = "fw-resize-edge";
      edge.dataset.axis = axis;
      edge.type = "button";
      edge.setAttribute("aria-label", label);
      edge.title = label;
      if (axis === "xy") {
        edge.innerHTML = '<svg viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" aria-hidden="true">' +
          '<path d="M10.5 4.5L4.5 10.5"/><path d="M10.5 8.2L8.2 10.5"/></svg>';
      }
      edge.onpointerdown = (e) => {
        if (!fullEdit || !desktop.matches || e.button !== 0) return;
        e.stopPropagation(); e.preventDefault(); edge.setPointerCapture(e.pointerId);
        el.classList.add("is-resizing");
        const x = e.clientX, y = e.clientY;
        const startRect = readCardRect(el);
        const gm = getGridMetrics(gridEl);
        const curH = el.dataset.fwCustomH === "1"
          ? startRect.h
          : Math.max(minRows, Math.ceil((el.offsetHeight + gm.rowGap) / (GRID_ROW_H + gm.rowGap)));
        const hadCustomH = el.dataset.fwCustomH === "1";
        const move = (v, save) => {
          const maxColsHere = GRID_COLS + 1 - startRect.col;
          const nextW = axis.includes("x")
            ? clampInt(startRect.w + Math.round((v.clientX - x) / gm.colPitch), minCols, maxColsHere)
            : startRect.w;
          const nextH = axis.includes("y")
            ? Math.max(minRows, curH + Math.round((v.clientY - y) / gm.rowPitch))
            : curH;
          writeCardRect(el, { col: startRect.col, row: startRect.row, w: nextW, h: nextH, customH: axis.includes("y") || hadCustomH }, save);
          if (save) resolveCollisions(gridEl, el, true);
        };
        const done = (v, commit) => {
          el.classList.remove("is-resizing");
          edge.onpointermove = edge.onpointerup = edge.onpointercancel = edge.onlostpointercapture = null;
          cancelResize = null;
          if (commit) move(v, true);
          else writeCardRect(el, { ...startRect, h: curH, customH: hadCustomH }, false);
          if (edge.hasPointerCapture(e.pointerId)) edge.releasePointerCapture(e.pointerId);
        };
        cancelResize = () => done(null, false);
        edge.onpointermove = (v) => move(v, false);
        edge.onpointerup = (v) => done(v, true);
        edge.onpointercancel = edge.onlostpointercapture = cancelResize;
      };
      el.append(edge);
    }
  }
  function extractItemToGrid(token, gridEl, clientX, clientY, save) {
    const rec = innerItemRegistry.get(token);
    if (!rec || !rec.el || !gridEl) return false;
    if (rec.el === gridEl || rec.el.contains(gridEl)) return false;
    const prevParent = rec.el.parentElement;
    const prevGroupKey = prevParent && originalInner.has(prevParent) ? originalInner.get(prevParent).key : null;
    stripDetachedCardChrome(rec.el);
    const m = getGridMetrics(gridEl);
    const col = Number.isFinite(clientX)
      ? clampInt(Math.round((clientX - m.box.left) / m.colPitch) + 1, 1, GRID_COLS + 1 - INNER_DETACH_DEFAULT_COLS)
      : 1;
    const row = Number.isFinite(clientY)
      ? Math.max(1, Math.round((clientY - m.box.top) / m.rowPitch) + 1)
      : 1;
    gridEl.appendChild(rec.el);
    const initRect = { col, row, w: INNER_DETACH_DEFAULT_COLS, h: INNER_DETACH_DEFAULT_ROWS, customH: false };
    attachDetachedCardChrome(rec.el, gridEl, token, initRect);
    writeCardRect(rec.el, readCardRect(rec.el), !!save);
    resolveCollisions(gridEl, rec.el, !!save);
    if (save) {
      detachedItems[token] = { mode: "grid", gridKey: gridContainerKey(gridEl) };
      store.set(sizeKey + ".detached", detachedItems);
      if (prevGroupKey && prevParent) saveGroupOrder(prevParent, prevGroupKey);
      toast("Element extracted onto grid");
    }
    return true;
  }
