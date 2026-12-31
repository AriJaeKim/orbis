  function moveItemToGroup(token, targetOwnerEl, targetGroupKey, beforeEl, save) {
    const rec = innerItemRegistry.get(token);
    if (!rec || !rec.el || !targetOwnerEl) return false;
    if (rec.el === targetOwnerEl || rec.el === beforeEl || rec.el.contains(targetOwnerEl)) return false;
    const prevParent = rec.el.parentElement;
    const prevGroupKey = prevParent && originalInner.has(prevParent) ? originalInner.get(prevParent).key : null;
    const wasOnGrid = prevParent && prevParent.classList && prevParent.classList.contains("fw-size-grid") && rec.el.classList.contains("fw-detached-card");
    if (wasOnGrid) stripDetachedCardChrome(rec.el);
    const targetEntry = originalInner.get(targetOwnerEl);
    const anchor = targetEntry && targetEntry.anchor && targetEntry.anchor.parentElement === targetOwnerEl ? targetEntry.anchor : null;
    if (beforeEl && beforeEl.parentElement === targetOwnerEl) targetOwnerEl.insertBefore(rec.el, beforeEl);
    else if (anchor) targetOwnerEl.insertBefore(rec.el, anchor);
    else targetOwnerEl.appendChild(rec.el);
    rec.el.dataset.fwInnerItem = targetGroupKey;
    rec.el.draggable = fullEdit;
    if (save) {
      if (targetGroupKey === rec.originKey) {
        delete detachedItems[token];
      } else {
        detachedItems[token] = { mode: "group", targetKey: targetGroupKey };
      }
      store.set(sizeKey + ".detached", detachedItems);
      saveGroupOrder(targetOwnerEl, targetGroupKey);
      if (prevGroupKey && prevGroupKey !== targetGroupKey && prevParent) saveGroupOrder(prevParent, prevGroupKey);
      if (wasOnGrid && prevParent) resolveCollisions(prevParent, null, true);
      if (targetGroupKey !== rec.originKey) toast("Element moved out to another container");
    }
    return true;
  }
  function wireGridDropTarget(c) {
    if (!c || c.dataset.fwGridExtractWired === "1") return;
    c.dataset.fwGridExtractWired = "1";
    c.addEventListener("dragover", (e) => {
      if (!fullEdit || !e.dataTransfer.types.includes("text/fw-inner")) return;
      if (e.target && e.target.closest && e.target.closest("[data-fw-inner-item]")) return;
      e.preventDefault();
      c.classList.add("fw-grid-extract-over");
    });
    c.addEventListener("dragleave", (e) => {
      if (!c.contains(e.relatedTarget)) c.classList.remove("fw-grid-extract-over");
    });
    c.addEventListener("drop", (e) => {
      if (!fullEdit) return;
      const token = e.dataTransfer.getData("text/fw-inner") || activeInnerDragToken || "";
      c.classList.remove("fw-grid-extract-over");
      if (!token || !innerItemRegistry.has(token)) return;
      e.preventDefault();
      e.stopPropagation();
      extractItemToGrid(token, c, e.clientX, e.clientY, true);
    });
  }
  function applyDetachedPlacements() {
    Object.keys(detachedItems).forEach((token) => {
      const spec = detachedItems[token];
      const rec = innerItemRegistry.get(token);
      if (!spec || !rec || !rec.el) return;
      if (spec.mode === "grid") {
        const gridEl = findGridByKey(spec.gridKey);
        if (gridEl && rec.el.parentElement !== gridEl) {
          extractItemToGrid(token, gridEl, NaN, NaN, false);
        }
      } else if (spec.mode === "group") {
        const target = innerGroupsByKey.get(spec.targetKey);
        if (target && target.ownerEl && rec.el.parentElement !== target.ownerEl) {
          moveItemToGroup(token, target.ownerEl, spec.targetKey, null, false);
        }
      }
    });
    innerGroupsByKey.forEach(({ ownerEl, anchor }, groupKey) => {
      const order = innerOrders[groupKey];
      if (!Array.isArray(order) || !ownerEl.isConnected) return;
      order.forEach((entry) => {
        let el = null;
        if (typeof entry === "string") {
          const rec = innerItemRegistry.get(entry);
          if (rec && rec.el && rec.el.parentElement === ownerEl) el = rec.el;
        } else if (typeof entry === "number") {
          const orig = originalInner.get(ownerEl);
          if (orig && orig.children[entry] && orig.children[entry].parentElement === ownerEl) el = orig.children[entry];
        }
        if (el) {
          if (anchor && anchor.parentElement === ownerEl) ownerEl.insertBefore(el, anchor);
          else ownerEl.appendChild(el);
        }
      });
    });
  }
  function wireInnerGroup(ownerEl, groupKey, anchorEl) {
    if (!ownerEl || originalInner.has(ownerEl)) return;
    const children = Array.from(ownerEl.children).filter(n => !n.matches(INNER_NON_ITEM));
    if (children.length < 1) return;
    const entryObj = { key: groupKey, ownerEl, anchor: anchorEl || null, children };
    originalInner.set(ownerEl, entryObj);
    innerGroupsByKey.set(groupKey, entryObj);
    if (!ownerEl.dataset.fwGroupDropWired) {
      ownerEl.dataset.fwGroupDropWired = "1";
      ownerEl.addEventListener("dragover", (e) => {
        if (!fullEdit || !e.dataTransfer.types.includes("text/fw-inner")) return;
        e.preventDefault();
        e.stopPropagation();
        ownerEl.classList.add("fw-group-drop-over");
      });
      ownerEl.addEventListener("dragleave", (e) => {
        if (!ownerEl.contains(e.relatedTarget)) ownerEl.classList.remove("fw-group-drop-over");
      });
      ownerEl.addEventListener("drop", (e) => {
        if (!fullEdit) return;
        const token = e.dataTransfer.getData("text/fw-inner") || activeInnerDragToken || "";
        ownerEl.classList.remove("fw-group-drop-over");
        if (!token || !innerItemRegistry.has(token)) return;
        e.preventDefault();
        e.stopPropagation();
        moveItemToGroup(token, ownerEl, groupKey, null, true);
      });
    }
    children.forEach((n, idx) => {
      const token = groupKey + "|" + idx;
      n.dataset.fwInnerItem = groupKey;
      n.dataset.fwInnerToken = token;
      innerItemRegistry.set(token, { el: n, originKey: groupKey, originIndex: idx });
      n.addEventListener("dragstart", e => {
        if (!fullEdit || !n.draggable) {
          if (e.target === n) e.preventDefault();
          return;
        }
        e.stopPropagation();
        activeInnerDragToken = token;
        n.classList.add("is-inner-dragging");
        e.dataTransfer.effectAllowed = "move";
        e.dataTransfer.setData("text/fw-inner", token);
      });
      n.addEventListener("dragend", () => {
        activeInnerDragToken = null;
        n.classList.remove("is-inner-dragging");
        clearInnerDropHighlights();
      });
      n.addEventListener("dragover", e => {
        if (fullEdit && e.dataTransfer.types.includes("text/fw-inner")) {
          e.preventDefault();
          e.stopPropagation();
          n.classList.add("fw-inner-drop-over");
        }
      });
      n.addEventListener("dragleave", () => n.classList.remove("fw-inner-drop-over"));
      n.addEventListener("drop", e => {
        if (!fullEdit) return;
        const draggedToken = e.dataTransfer.getData("text/fw-inner") || activeInnerDragToken || "";
        n.classList.remove("fw-inner-drop-over");
        if (!draggedToken || draggedToken === token || !innerItemRegistry.has(draggedToken)) return;
        const currentParent = n.parentElement;
        if (!currentParent || !originalInner.has(currentParent)) return;
        const targetKey = originalInner.get(currentParent).key;
        e.preventDefault();
        e.stopPropagation();
        moveItemToGroup(draggedToken, currentParent, targetKey, n, true);
      });
      n.draggable = fullEdit;
    });
  }
  function startCardDrag2d(ev, el, c) {
    if (!fullEdit || !desktop.matches || ev.button !== 0) return;
    ev.stopPropagation();
    ev.preventDefault();
    const pointerId = ev.pointerId;
    const startX = ev.clientX;
    const startY = ev.clientY;
    const startRect = readCardRect(el);
    const m = getGridMetrics(c);
    const elBox = el.getBoundingClientRect();
    const relLeft = elBox.left - m.box.left;
    const relTop = elBox.top - m.box.top;
    let active = false;
    let preview = null;
    let targetCol = startRect.col;
    let targetRow = startRect.row;

    const cleanup = (commit) => {
      window.removeEventListener("pointermove", onMove, true);
      window.removeEventListener("pointerup", onUp, true);
      window.removeEventListener("pointercancel", onCancel, true);
      cancelDrag2d = null;
      if (preview) { preview.remove(); preview = null; }
      el.classList.remove("is-grid-dragging");
      el.style.removeProperty("--fw-drag-dx");
      el.style.removeProperty("--fw-drag-dy");
      document.body.classList.remove("fwx-grid-dragging");
      if (active) {
        const swallow = (ce) => { ce.stopPropagation(); ce.preventDefault(); };
        window.addEventListener("click", swallow, { capture: true, once: true });
        setTimeout(() => window.removeEventListener("click", swallow, { capture: true }), 0);
        if (commit) {
          writeCardRect(el, { col: targetCol, row: targetRow, w: startRect.w, h: startRect.h, customH: startRect.customH }, true);
          resolveCollisions(c, el, true);
          toast("2D layout saved");
        } else {
          writeCardRect(el, startRect, false);
        }
      }
    };
    const onMove = (mv) => {
      if (mv.pointerId !== pointerId) return;
      const dx = mv.clientX - startX;
      const dy = mv.clientY - startY;
      if (!active) {
        if (Math.hypot(dx, dy) < 5) return;
        active = true;
        document.body.classList.add("fwx-grid-dragging");
        el.classList.add("is-grid-dragging");
        preview = document.createElement("div");
        preview.className = "fw-grid-drop-preview";
        preview.setAttribute("aria-hidden", "true");
        c.appendChild(preview);
      }
      mv.preventDefault();
      el.style.setProperty("--fw-drag-dx", (dx / m.scale) + "px");
      el.style.setProperty("--fw-drag-dy", (dy / m.scale) + "px");
      targetCol = clampInt(Math.round((relLeft + dx) / m.colPitch) + 1, 1, GRID_COLS + 1 - startRect.w);
      targetRow = Math.max(1, Math.round((relTop + dy) / m.rowPitch) + 1);
      if (preview) {
        preview.style.gridColumn = targetCol + " / span " + startRect.w;
        preview.style.gridRow = targetRow + " / span " + startRect.h;
      }
      const badge = el.querySelector(":scope > .fw-size-readout");
      if (badge) badge.textContent = "C" + targetCol + " R" + targetRow + " · " + startRect.w + "×" + startRect.h;
    };
    const onUp = (uv) => { if (uv.pointerId === pointerId) cleanup(true); };
    const onCancel = () => cleanup(false);
    cancelDrag2d = () => cleanup(false);
    window.addEventListener("pointermove", onMove, true);
    window.addEventListener("pointerup", onUp, true);
    window.addEventListener("pointercancel", onCancel, true);
  }
  // Preserve expanded geometry separately from the temporary compact layout.
  // Full Edit always operates on the expanded layout, including collision saves.
  const expandedRects = new WeakMap();
  function isCollapsedCard(el) {
    return el.classList.contains("is-minimized") || (el.tagName === "DETAILS" && !el.open)
      || !!el.querySelector(":scope > [data-min-id].is-minimized");
  }
  function syncAutoRowSpans(c) {
    if (!desktop.matches || !c || !c.classList.contains("fw-size-grid")) return;
    const { rowGap } = getGridGaps(c);
    const cards = Array.from(c.children).filter(el => el.dataset.sizeCard && el.offsetParent !== null);
    const compact = !fullEdit && cards.some(isCollapsedCard);
    const entries = cards.map(el => {
      const base = expandedRects.get(el) || readCardRect(el);
      if (compact) expandedRects.set(el, base);
      else expandedRects.delete(el);
      const collapsed = compact && isCollapsedCard(el);
      el.toggleAttribute("data-fw-collapsed", collapsed);
      return { el, base, collapsed };
    });
    // Measure only after removing custom-height stretch. Track the first free
    // row in each column so a wide panel never overlaps either neighbour.
    const nextRow = Array(GRID_COLS + 1).fill(1);
    const affected = Array(GRID_COLS + 1).fill(false);
    entries.sort((a, b) => a.base.row - b.base.row || a.base.col - b.base.col);
    for (const { el, base, collapsed } of entries) {
      const { col, w } = base;
      const customH = base.customH && !collapsed;
      const rows = Math.ceil((el.offsetHeight + rowGap) / (GRID_ROW_H + rowGap));
      const h = el.classList.contains("fw-settings-tier-head") ? 1 : customH ? base.h : Math.max(collapsed ? 1 : 3, rows);
      const floor = Math.max(...nextRow.slice(col, col + w));
      const movesUp = affected.slice(col, col + w).some(Boolean);
      const row = movesUp ? floor : Math.max(floor, base.row);
      if (collapsed || movesUp) affected.fill(true, col, col + w);
      nextRow.fill(row + h, col, col + w);
      const prev = readCardRect(el);
      if (prev.row !== row || prev.h !== h || prev.customH !== customH) {
        writeCardRect(el, { col, row, w, h, customH }, false);
      }
    }
  }
  function commitCompactResize(el, c, axis, w, h) {
    const base = expandedRects.get(el);
    if (!base) return false;
    // Resize handles also work outside Full Edit. Save only the user's change
    // against the expanded rectangle, never the temporary rows of its neighbours.
    const next = { ...base, w };
    if (axis.includes("y") && !isCollapsedCard(el)) {
      next.h = h;
      next.customH = true;
    }
    expandedRects.set(el, next);
    writeCardRect(el, next, true);
    store.set(sizeKey, sizes);
    syncAutoRowSpans(c);
    return true;
  }
  function installResizeGrid() {
    if (!desktop.matches) return;
    for (const el of originalInner.keys()) if (!el.isConnected) originalInner.delete(el);
    stampIds();
    // A filtered Settings list has temporary coordinates, never measure it as a saved grid.
    const kcs = keyedContainers().filter(({c}) => !c.matches("#settingsSheet.is-searching *"));
    kcs.forEach(({c, items}) => {
      // Generated list rows are content, not individually resizable panels.
      if (!c.getClientRects().length || c.matches("#fleet-plugins, #fleet-skills")) return;
      const uninitialized = items.filter(({el,id}) => id && el.offsetWidth && !el.matches(".fwx-reset-foot,button,.fw-grid-drop-preview") && !el.hasAttribute("data-size-card"));
      if (!uninitialized.length) {
        return;
      }
      const cRect = c.getBoundingClientRect();
      const m = getGridMetrics(c);
      const pitchY = (GRID_ROW_H + m.rowGap) * m.scale;
      const measured = uninitialized.map(({el, id}) => {
        const r = el.getBoundingClientRect();
        return { el, id, r };
      });
      c.classList.add("fw-size-grid");
      wireGridDropTarget(c);
      measured.forEach(({el, id, r}) => {
        el.dataset.sizeCard = id;
        const minRows = 3;
        const minCols = cardMinCols(el);
        const startCol = clampInt(Math.round((r.left - cRect.left) / m.colPitch) + 1, 1, GRID_COLS);
        const endCol = clampInt(Math.round((r.right - cRect.left + m.colGap * m.scale) / m.colPitch) + 1, startCol + minCols, GRID_COLS + 1);
        const startW = clampInt(endCol - startCol, minCols, GRID_COLS);
        const startH = Math.max(minRows, Math.ceil((r.height + m.rowGap * m.scale) / pitchY));
        const startRow = Math.max(1, Math.round((r.top - cRect.top) / pitchY) + 1);
        if (el.classList.contains("fw-settings-tier-head")) {
          writeCardRect(el, { row: startRow }, false);
          return;
        }
        const saved = sizes[id];
        const initRect = {
          col: (saved && Number.isFinite(Number(saved.col))) ? Number(saved.col) : startCol,
          row: (saved && Number.isFinite(Number(saved.row))) ? Number(saved.row) : startRow,
          w: (saved && Number.isFinite(Number(saved.w))) ? Number(saved.w) : startW,
          h: (saved && Number.isFinite(Number(saved.h))) ? Number(saved.h) : startH,
          customH: Boolean(saved && (saved.customH || (saved.h && saved.col != null)))
        };
        const badgeHost = (el.tagName === "DETAILS" && el.querySelector(":scope > summary")) || el;
        const badge = document.createElement("span");
        badge.className = "fw-size-readout";
        badge.setAttribute("aria-hidden", "true");
        badgeHost.append(badge);
        writeCardRect(el, initRect, false);

        const dragHandle = document.createElement("button");
        dragHandle.type = "button";
        dragHandle.className = "fw-grid-drag-handle";
        dragHandle.setAttribute("aria-label", "Drag card on 2D grid");
        dragHandle.title = "Drag to move card anywhere on the 2D grid";
        dragHandle.innerHTML = '<svg width="14" height="8" viewBox="0 0 14 8" fill="currentColor" aria-hidden="true"><circle cx="2" cy="2" r="1.15"/>' +
          '<circle cx="7" cy="2" r="1.15"/><circle cx="12" cy="2" r="1.15"/><circle cx="2" cy="6" r="1.15"/><circle cx="7" cy="6" r="1.15"/><circle cx="12" cy="6" r="1.15"/></svg>';
        dragHandle.addEventListener("pointerdown", (ev) => {
          if (!fullEdit) return;
          ev.stopPropagation();
          startCardDrag2d(ev, el, c);
        });
        dragHandle.addEventListener("click", (ev) => {
          ev.preventDefault();
          ev.stopPropagation();
        });
        badgeHost.append(dragHandle);

        if (!el.dataset.fw2dHeadWired) {
          el.dataset.fw2dHeadWired = "1";
          el.addEventListener("pointerdown", (ev) => {
            if (!fullEdit || !desktop.matches || ev.button !== 0) return;
            if (ev.target.closest(HEADER_INTERACTIVE_SEL)) return;
            const headHit = ev.target.closest(HEADER_DRAG_SEL);
            if (!headHit || !el.contains(headHit)) return;
            if (headHit.closest("[data-size-card]") !== el) return;
            startCardDrag2d(ev, el, c);
          });
        }

        for(const [axis,label] of [["x","Resize width"],["y","Resize height"],["xy","Drag corner to resize card"]]){
          const edge=document.createElement("button");
          edge.className="fw-resize-edge";edge.dataset.axis=axis;edge.type="button";edge.setAttribute("aria-label",label);edge.title=label;
          if (axis === "xy") {
            edge.innerHTML = '<svg viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" aria-hidden="true">' +
              '<path d="M10.5 4.5L4.5 10.5"/><path d="M10.5 8.2L8.2 10.5"/></svg>';
          }
          edge.onpointerdown=e=>{
            if (!fullEdit || !desktop.matches || e.button !== 0) return;
            e.stopPropagation();e.preventDefault();edge.setPointerCapture(e.pointerId);
            el.classList.add("is-resizing");
            const x=e.clientX,y=e.clientY;
            const startRect = readCardRect(el);
            const curH = el.dataset.fwCustomH === "1"
              ? startRect.h
              : Math.max(minRows, Math.ceil((el.offsetHeight + m.rowGap) / (GRID_ROW_H + m.rowGap)));
            const hadCustomH = el.dataset.fwCustomH === "1";
            const gm = getGridMetrics(c);
            const move=(v,save)=>{
              const maxColsHere = GRID_COLS + 1 - startRect.col;
              const nextW = axis.includes("x")
                ? clampInt(startRect.w + Math.round((v.clientX - x) / gm.colPitch), minCols, maxColsHere)
                : startRect.w;
              const nextH = axis.includes("y")
                ? Math.max(minRows, curH + Math.round((v.clientY - y) / gm.rowPitch))
                : curH;
              if (save && commitCompactResize(el, c, axis, nextW, nextH)) return;
              writeCardRect(el, { col: startRect.col, row: startRect.row, w: nextW, h: nextH, customH: axis.includes("y") || hadCustomH }, save);
              if (save) resolveCollisions(c, el, true);
            };
            const done=(v,commit)=>{
              el.classList.remove("is-resizing");
              edge.onpointermove=edge.onpointerup=edge.onpointercancel=edge.onlostpointercapture=null;
              cancelResize=null;
              if(commit)move(v,true);
              else { writeCardRect(el, { ...startRect, h: curH, customH: hadCustomH }, false); }
              if(edge.hasPointerCapture(e.pointerId))edge.releasePointerCapture(e.pointerId);
            };
            cancelResize=()=>done(null,false);
            edge.onpointermove=v=>move(v,false);edge.onpointerup=v=>done(v,true);
            edge.onpointercancel=edge.onlostpointercapture=cancelResize;
          };
          el.append(edge);
        }
        wireInnerGroup(el, id, badge);
        el.querySelectorAll(".pc-body, .pc-subagents, .quick-actions, .fwx-prov-grid, .fwx-qgrid, .fwx-agrid").forEach((sub, si) => {
          wireInnerGroup(sub, id + "__sub" + si, null);
        });
      });
      resolveCollisions(c, null, false);
    });
    // Bottom-up pass so nested grids (e.g. .fw-proj-primary-grid -> #overviewLiveWorkStack -> .timeline-stack) propagate natural heights cleanly
    for (let i = kcs.length - 1; i >= 0; i--) {
      const c = kcs[i].c;
      if (c.getClientRects().length && c.classList.contains("fw-size-grid")) {
        syncAutoRowSpans(c);
      }
    }
    // Also wire top-level Live Execution Console body if mounted outside a sized card
    const pcBody = document.getElementById("promptConsoleBody");
    if (pcBody) wireInnerGroup(pcBody, "promptConsoleBody", null);
    applyDetachedPlacements();
  }
