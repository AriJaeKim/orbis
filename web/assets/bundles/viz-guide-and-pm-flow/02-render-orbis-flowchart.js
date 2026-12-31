  const pmViews = new WeakMap();
  window.renderPmAnimatedFlowchart = function renderPmAnimatedFlowchart(mount, snap) {
    if (!mount) return;
    const stages = buildPmStages(snap);
    // Compare derived stages, including activity pulses, rather than the snapshot timestamp.
    const signature = JSON.stringify(stages);
    const previous = pmViews.get(mount);
    if (previous?.wrap.parentNode === mount && previous.signature === signature) return;
    const focus = mount.ownerDocument.activeElement;
    const focusedStage = mount.contains(focus) ? focus.dataset.stageId : null;
    const focusedZoom = [...mount.querySelectorAll(".fw-pmf-zoom button")].indexOf(focus);
    const stageCount = (stage, unknown = "Unknown") => stage.count == null ? unknown : stage.count + (stage.partial ? "+" : "");
    if (!stages.some((s) => s.id === pmSelectedStage)) pmSelectedStage = stages[0].id;
    const bottlenecks = stages.filter((s) => s.bottleneck).length;
    const totalActive = (stages[1].count || 0) + (stages[2].count || 0) + (stages[3].count || 0);
    const anyStageLiveActive = stages.some((s) => !!s.liveActive);

    const wrap = document.createElement("div");
    wrap.className = "fw-pmf-wrap";

    // Top bar
    const bar = document.createElement("div");
    bar.className = "fw-pmf-bar";
    const tWrap = document.createElement("div");
    tWrap.className = "fw-pmf-title-wrap";
    const title = document.createElement("span");
    title.className = "fw-pmf-title";
    title.textContent = "PM Pipeline Flow";
    const activePill = document.createElement("span");
    activePill.className = "fw-pmf-pill" + (anyStageLiveActive ? " is-ok" : "");
    activePill.textContent = (anyStageLiveActive ? "Live" : stages[1].partial ? "Partial" : "Idle") + " · " +
      (stages[1].partial ? (totalActive ? totalActive + "+" : "?") : totalActive) + " items";
    const bnPill = document.createElement("span");
    bnPill.className = "fw-pmf-pill" + (bottlenecks > 0 ? " is-warn" : "");
    bnPill.textContent = bottlenecks > 0 ? (bottlenecks + " Bottleneck" + (bottlenecks > 1 ? "s" : "")) : (anyStageLiveActive ? "Flow Smooth" : "Calm / Still");
    tWrap.append(title, activePill, bnPill);

    const zWrap = document.createElement("div");
    zWrap.className = "fw-pmf-zoom";
    const zOut = document.createElement("button"); zOut.type = "button"; zOut.textContent = "−"; zOut.title = "Zoom out";
    const zFit = document.createElement("button"); zFit.type = "button"; zFit.textContent = Math.round(pmZoom * 100) + "%"; zFit.title = "Fit 100%";
    const zIn = document.createElement("button"); zIn.type = "button"; zIn.textContent = "+"; zIn.title = "Zoom in";
    zWrap.append(zOut, zFit, zIn);
    bar.append(tWrap, zWrap);

    // SVG Canvas
    const vp = document.createElement("div");
    vp.className = "fw-pmf-viewport";
    const W = 1160, H = 310;
    const svg = sv("svg", { viewBox: "0 0 " + W + " " + H, role: "img", "aria-label": "Live PM pipeline flowchart" }, "fw-pmf-svg");
    svg.style.transform = "scale(" + pmZoom + ")";

    const defs = sv("defs");
    const marker = sv("marker", { id: "fwPmfArrow", viewBox: "0 0 10 10", refX: "8", refY: "5", markerWidth: "6", markerHeight: "6", orient: "auto-start-reverse" });
    marker.appendChild(sv("path", { d: "M 0 1 L 10 5 L 0 9 z", fill: "rgba(56,189,248,0.7)" }));
    defs.appendChild(marker);
    svg.appendChild(defs);

    const cardW = 190, cardH = 148, gap = 42, startX = 22, startY = 74;
    const positions = stages.map((st, i) => ({
      stage: st,
      x: startX + i * (cardW + gap),
      y: startY + (i % 2 === 1 ? 14 : 0)
    }));

    // Cubic Bezier connectors: particles ONLY animate on edges with real active traffic (calm/still when idle).
    const gConn = sv("g");
    for (let i = 0; i < positions.length - 1; i++) {
      const a = positions[i], b = positions[i + 1];
      const x1 = a.x + cardW, y1 = a.y + cardH / 2;
      const x2 = b.x, y2 = b.y + cardH / 2;
      const cx1 = x1 + gap * 0.55, cx2 = x2 - gap * 0.55;
      const dPath = "M " + x1 + " " + y1 + " C " + cx1 + " " + y1 + ", " + cx2 + " " + y2 + ", " + x2 + " " + y2;
      const pathId = "fwPmfPath" + i;
      const isBn = a.stage.bottleneck || b.stage.bottleneck;
      const edgeLive = (i === 0 && b.stage.liveActive)
        || (i === 1 && a.stage.liveActive && ((b.stage.count || 0) > 0 || b.stage.liveActive))
        || (i === 2 && b.stage.liveActive)
        || (i === 3 && b.stage.liveActive);
      const pathCls = "fw-pmf-conn" + (isBn ? " is-bottleneck" : "") + (edgeLive ? "" : " is-idle");
      const pathEl = sv("path", { id: pathId, d: dPath, "marker-end": "url(#fwPmfArrow)" }, pathCls);
      gConn.appendChild(pathEl);

      // Travelling particles ONLY when real work is actively flowing across this edge
      if (edgeLive) {
        const count = ((a.stage.count || 0) > 0 && (b.stage.count || 0) > 0) ? 2 : 1;
        for (let p = 0; p < count; p++) {
          const dot = sv("circle", { r: isBn ? 4.2 : 3.5 }, "fw-pmf-particle" + (isBn ? " is-bottleneck" : ""));
          const anim = sv("animateMotion", {
            dur: (isBn ? "2.6s" : "1.9s"),
            begin: (p * 0.95) + "s",
            repeatCount: "indefinite",
            path: dPath
          });
          dot.appendChild(anim);
          gConn.appendChild(dot);
        }
      }
    }

    // Subtle feedback arc from CORE Gate back to In Progress when bottleneck/hold exists
    if (positions[3].stage.bottleneck) {
      const gX = positions[3].x + cardW / 2, gY = positions[3].y + cardH;
      const pX = positions[1].x + cardW / 2, pY = positions[1].y + cardH;
      const fbPath = "M " + gX + " " + (gY + 2) + " C " + gX + " " + (gY + 58) + ", " + pX + " " + (pY + 58) + ", " + pX + " " + (pY + 2);
      gConn.appendChild(sv("path", { d: fbPath, "marker-end": "url(#fwPmfArrow)" }, "fw-pmf-conn-feedback"));
    }
    svg.appendChild(gConn);

    // Stage Inspector updater
    const insp = document.createElement("div");
    insp.className = "fw-pmf-inspector";
    function renderInspector(stageId) {
      pmSelectedStage = stageId;
      svg.querySelectorAll(".fw-pmf-node").forEach((n) => n.classList.toggle("is-selected", n.getAttribute("data-stage-id") === stageId));
      const st = stages.find((x) => x.id === stageId) || stages[0];
      insp.textContent = "";
      const ih = document.createElement("div");
      ih.className = "fw-pmf-insp-head";
      const it = document.createElement("span");
      it.className = "fw-pmf-insp-title";
      it.textContent = "Stage " + st.step + " · " + st.label + " (" + stageCount(st) + ")";
      const badge = document.createElement("span");
      badge.className = "fw-pmf-pill" + (st.bottleneck ? " is-warn" : " is-ok");
      badge.textContent = st.status;
      ih.append(it, badge);
      insp.appendChild(ih);

      const list = document.createElement("div");
      list.className = "fw-pmf-insp-list";
      if (!st.items.length) {
        const empty = document.createElement("div");
        empty.className = "fw-pmf-item-meta";
        empty.textContent = st.partial ? "Worktree scan unavailable." : "No live items currently in " + st.label + ".";
        list.appendChild(empty);
      } else {
        st.items.forEach((item) => {
          const card = document.createElement("div");
          card.className = "fw-pmf-item";
          const name = document.createElement("div");
          name.className = "fw-pmf-item-name";
          name.textContent = item.name;
          const meta = document.createElement("div");
          meta.className = "fw-pmf-item-meta";
          meta.textContent = item.meta;
          card.append(name, meta);
          list.appendChild(card);
        });
      }
      insp.appendChild(list);
    }

    // Milestone Stage Nodes
    const gNodes = sv("g");
    positions.forEach(({ stage: st, x, y }) => {
      const g = sv("g", {
        transform: "translate(" + x + "," + y + ")",
        tabindex: "0",
        role: "button",
        "data-stage-id": st.id,
        "aria-label": st.label + ": " + stageCount(st) + " items, " + st.status
      }, "fw-pmf-node" + (st.bottleneck ? " is-bottleneck" : "") + (st.id === pmSelectedStage ? " is-selected" : ""));

      g.appendChild(sv("rect", { width: cardW, height: cardH, rx: 14 }, "fw-pmf-card"));
      g.appendChild(sv("rect", { x: 14, y: 0, width: cardW - 28, height: 3.5, rx: 2, fill: st.bottleneck ? "#fb923c" : st.accent }));

      const stepTxt = sv("text", { x: 14, y: 24, fill: "#94a3b8", "font-size": "10.5", "font-family": "ui-monospace, monospace", "font-weight": "700" });
      stepTxt.textContent = "STAGE " + st.step;
      g.appendChild(stepTxt);

      const stPill = sv("text", { x: cardW - 14, y: 24, "text-anchor": "end", fill: st.bottleneck ? "#fdba74" : st.accent, "font-size": "10", "font-family":
        "ui-monospace, monospace", "font-weight": "700" });
      stPill.textContent = st.status;
      g.appendChild(stPill);

      const lbl = sv("text", { x: 14, y: 48, fill: "#f1f5f9", "font-size": "14.5", "font-weight": "700" });
      lbl.textContent = st.label;
      g.appendChild(lbl);

      const cnt = sv("text", { x: 14, y: 86, fill: "#ffffff", "font-size": "30", "font-weight": "800", "font-family": "ui-monospace, monospace" });
      cnt.textContent = stageCount(st, "—");
      g.appendChild(cnt);

      const p1 = sv("text", { x: 14, y: 112, fill: "#cbd5e1", "font-size": "11" });
      p1.textContent = st.items[0] ? clip(st.items[0].name, 26) : "No active items";
      g.appendChild(p1);

      const p2 = sv("text", { x: 14, y: 130, fill: "#94a3b8", "font-size": "10.5" });
      p2.textContent = st.items[1] ? clip(st.items[1].name, 26) : (st.items.length === 1 ? clip(st.items[0].meta, 26) : "Click to inspect");
      g.appendChild(p2);

      g.addEventListener("click", () => renderInspector(st.id));
      g.addEventListener("keydown", (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); renderInspector(st.id); } });
      gNodes.appendChild(g);
    });
    svg.appendChild(gNodes);

    const setZoom = (z) => {
      pmZoom = Math.max(0.6, Math.min(1.6, Math.round(z * 10) / 10));
      svg.style.transform = "scale(" + pmZoom + ")";
      zFit.textContent = Math.round(pmZoom * 100) + "%";
    };
    zOut.addEventListener("click", () => setZoom(pmZoom - 0.1));
    zIn.addEventListener("click", () => setZoom(pmZoom + 0.1));
    zFit.addEventListener("click", () => setZoom(1));

    vp.appendChild(svg);
    wrap.append(bar, vp, insp);
    renderInspector(pmSelectedStage);
    mount.replaceChildren(wrap);
    pmViews.set(mount, { wrap, signature });
    const restore = focusedStage
      ? [...gNodes.children].find(node => node.dataset.stageId === focusedStage)
      : zWrap.children[focusedZoom];
    restore?.focus({ preventScroll: true });
  };
})();
